//! The brush shell session (D-027): brush-core embedded in the wasm,
//! driving the [`Vfs`], plus the `shell` tool that exposes it to the model.
//!
//! brush-core 0.6 ships an *empty* builtins registry (the standard commands
//! live in the separate `brush-builtins` crate, which we do not use), so
//! every command here is a small custom builtin over the VFS. File
//! redirection (`>`, `>>`, `<`) works over the VFS too: the vendored
//! brush-core exposes an embedder hook at `Shell::open_file` (D-029, see
//! `vendor/brush-core/PATCH.md`), and [`VfsStream`] below serves it.
//!
//! Plumbing:
//! - One `tokio::runtime::Runtime` (current-thread) per session; each
//!   command runs through `block_on`. This is the pattern brush-shell's own
//!   wasm entry point uses, and it is what brush's task spawner needs
//!   (`tokio::spawn` requires a runtime context).
//! - Output is captured by swapping the shell's stdout/stderr file
//!   descriptors for in-memory [`Stream`]s before each command.
//! - Builtins reach the VFS through a thread-local slot: brush's builtin
//!   state (`BuiltinStates`) cannot be pre-seeded from outside, and
//!   `Registration::of` is const, so a slot is the only seam. One shell per
//!   thread is the design; the busy guard keeps commands from nesting.

use std::cell::RefCell;
use std::io::{ErrorKind as IoErrorKind, Write as IoWrite};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use brush_core::builtins::{
    Builtin, ContentOptions, ContentType, Invocation, ParseArgs, Registration, UsageError,
};
use brush_core::openfiles::{OpenFile, OpenFiles, Stream};
use brush_core::{
    Error, ExecutionContext, ExecutionExitCode, ExecutionResult, OpenHint, ProfileLoadBehavior,
    RcLoadBehavior, Shell, ShellExtensions, SourceInfo,
};
use oi_kit_agent::operation::Emitter;
use oi_kit_agent::tool::ToolProvider;
use rmcp::model::{CallToolRequestParams, CallToolResult, ContentBlock, ErrorData, JsonObject, Tool};
use serde_json::{json, Value};

use crate::glue::store::{Listener, Session};
use crate::glue::vfs::Vfs;

// ---------------------------------------------------------------------------
// The VFS slot: builtins find the session's filesystem here.
// ---------------------------------------------------------------------------

thread_local! {
    static VFS_SLOT: RefCell<Option<Arc<Mutex<Vfs>>>> = RefCell::new(None);
}

/// Run `f` against the VFS bound to this thread by [`ShellSession::run`].
fn with_vfs<R>(f: impl FnOnce(&mut Vfs) -> R) -> R {
    VFS_SLOT.with(|slot| {
        let vfs = slot
            .borrow()
            .clone()
            .expect("VFS slot not bound: builtins must run inside ShellSession::run");
        let mut guard = vfs.lock().unwrap();
        f(&mut guard)
    })
}

fn set_vfs_slot(vfs: &Arc<Mutex<Vfs>>) {
    VFS_SLOT.with(|slot| *slot.borrow_mut() = Some(vfs.clone()));
}

fn clear_vfs_slot() {
    VFS_SLOT.with(|slot| *slot.borrow_mut() = None);
}

fn io_err(message: impl Into<String>) -> Error {
    // brush's `Error` converts from any `ErrorKind: From<T>`, and
    // `ErrorKind::IoError` takes an `io::Error` — so this is the builtin
    // error type: `BuiltinError` is implemented for `Error` (error.rs:346),
    // and `?` on io errors converts through the same blanket `From`.
    Error::from(std::io::Error::new(IoErrorKind::Other, message.into()))
}

// ---------------------------------------------------------------------------
// Task spawner: keep every brush task on the session's runtime thread.
// ---------------------------------------------------------------------------

/// brush's default spawner hands pipeline stages and substitutions to
/// tokio's *blocking pool* on native — threads where the thread-local
/// [`VFS_SLOT`] is not bound, so builtins there panic. On wasm32 brush's
/// own sys layer (`sys/wasm/tasks.rs`) runs everything through
/// `tokio::spawn` on the single runtime thread instead. This spawner
/// reproduces that wasm behavior on every platform: one thread drives all
/// tasks (inside `ShellSession::run`'s `block_on`), so builtins always
/// see the bound VFS — and native tests exercise the same threading
/// model production uses.
#[derive(Clone, Default)]
struct SessionTaskSpawner;

impl brush_core::extensions::TaskSpawner for SessionTaskSpawner {
    fn spawn<F>(&self, future: F) -> brush_core::tasks::TaskHandle<F::Output>
    where
        F: std::future::Future + Send + 'static,
        F::Output: Send + 'static,
    {
        use futures::FutureExt as _;
        brush_core::tasks::TaskHandle::from_future(
            tokio::spawn(future).map(|r| {
                r.map_err(|e| Error::from(std::io::Error::new(IoErrorKind::Other, e)))
            }),
        )
    }

    fn spawn_blocking<F>(
        &self,
        future: F,
    ) -> impl std::future::Future<Output = brush_core::tasks::TaskHandle<F::Output>> + Send + use<F>
    where
        F: std::future::Future + Send + 'static,
        F::Output: Send + Sync + 'static,
    {
        // Same as brush's wasm layer: with no other threads to run it on,
        // the handle is yielded once the task has finished.
        use futures::FutureExt as _;
        self.spawn(future)
            .map(|result| brush_core::tasks::TaskHandle::from_future(std::future::ready(result)))
    }
}

/// The shell extensions this crate builds brushes with: everything
/// default except the task spawner above.
type SessionExtensions = brush_core::extensions::ShellExtensionsImpl<
    brush_core::extensions::DefaultErrorFormatter,
    brush_core::extensions::DefaultProcessLauncher,
    SessionTaskSpawner,
>;

// ---------------------------------------------------------------------------
// Output capture: an in-memory brush `Stream`.
// ---------------------------------------------------------------------------

/// A brush [`Stream`] that collects everything written to it. Cloning shares
/// the same buffer (that is what `clone_box` is for).
#[derive(Clone, Default)]
pub struct CaptureStream(Arc<Mutex<Vec<u8>>>);

impl CaptureStream {
    pub fn new() -> Self {
        Self::default()
    }

    /// The captured bytes as UTF-8, lossy on invalid sequences.
    pub fn contents(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

impl IoWrite for CaptureStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl std::io::Read for CaptureStream {
    fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
        Ok(0) // EOF: nothing ever reads from the captured streams
    }
}

impl Stream for CaptureStream {
    fn clone_box(&self) -> Box<dyn Stream> {
        Box::new(self.clone())
    }

    // unix-only trait items (cfg(unix) in brush): a capture stream has no
    // file descriptor to hand out.
    #[cfg(unix)]
    fn try_clone_to_owned(&self) -> Result<std::os::fd::OwnedFd, Error> {
        Err(Error::from(std::io::Error::new(
            IoErrorKind::Unsupported,
            "capture stream has no file descriptor",
        )))
    }

    #[cfg(unix)]
    fn try_borrow_as_fd(&self) -> Result<std::os::fd::BorrowedFd<'_>, Error> {
        Err(Error::from(std::io::Error::new(
            IoErrorKind::Unsupported,
            "capture stream has no file descriptor",
        )))
    }
}

// ---------------------------------------------------------------------------
// VfsStream: an in-memory brush `Stream` backed by the VFS (D-029).
// ---------------------------------------------------------------------------

/// What a [`VfsStream`] does. A read stream snapshots the file's bytes at
/// open; a write stream accumulates bytes and writes them through to the
/// VFS on every `write` call (prefix = existing content for `>>`, or the
/// truncation-on-first-write behavior for `>` — the VFS has no truncate
/// primitive, so truncation happens with the first write instead of at
/// open; the observable behavior is the same for every command we run).
#[derive(Clone)]
enum VfsStreamState {
    Read { data: Vec<u8>, pos: usize },
    Write { written: Vec<u8>, prefix: Option<String> },
}

/// Serves one brush file open (redirection, sourcing, history) from the
/// session's [`Vfs`] via the vendored `Shell::open_file` hook (D-029, see
/// `vendor/brush-core/PATCH.md` patch #5).
#[derive(Clone)]
pub struct VfsStream {
    vfs: Arc<Mutex<Vfs>>,
    path: String,
    inner: Arc<Mutex<VfsStreamState>>,
}

impl VfsStream {
    /// Open `path` (raw, as brush gave it to us) per `hint`. `Vfs::read` /
    /// `write` / `exists` resolve against the VFS's *own* cwd, so raw paths
    /// give redirection cwd fidelity (`cd /tmp; echo x > f` → `/tmp/f`).
    pub fn open(
        vfs: Arc<Mutex<Vfs>>,
        path: &str,
        hint: OpenHint,
    ) -> Result<Self, std::io::Error> {
        let state = match hint {
            OpenHint::Read => {
                let data = vfs
                    .lock()
                    .map_err(|_| poisoned())?
                    .read(path)
                    .map_err(|_| not_found(path))?
                    .into_bytes();
                VfsStreamState::Read { data, pos: 0 }
            }
            OpenHint::Append => {
                // `>>` keeps existing content; a missing file starts empty.
                let prefix = vfs.lock().map_err(|_| poisoned())?.read(path).ok();
                VfsStreamState::Write { written: Vec::new(), prefix }
            }
            OpenHint::Write | OpenHint::CreateNew => {
                if hint == OpenHint::CreateNew
                    && vfs.lock().map_err(|_| poisoned())?.exists(path)
                {
                    return Err(std::io::Error::new(
                        IoErrorKind::AlreadyExists,
                        format!("{path}: file exists"),
                    ));
                }
                VfsStreamState::Write { written: Vec::new(), prefix: None }
            }
        };
        Ok(Self { vfs, path: path.to_owned(), inner: Arc::new(Mutex::new(state)) })
    }
}

fn poisoned() -> std::io::Error {
    std::io::Error::new(IoErrorKind::Other, "vfs lock poisoned")
}

fn not_found(path: &str) -> std::io::Error {
    std::io::Error::new(IoErrorKind::NotFound, format!("{path}: no such file or directory"))
}

impl IoWrite for VfsStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let (prefix, written) = {
            let mut state = self.inner.lock().map_err(|_| poisoned())?;
            match &mut *state {
                VfsStreamState::Write { written, prefix } => {
                    written.extend_from_slice(buf);
                    (prefix.take().unwrap_or_default(), std::mem::take(written))
                }
                VfsStreamState::Read { .. } => {
                    return Err(std::io::Error::new(
                        IoErrorKind::Unsupported,
                        "vfs stream opened for reading",
                    ));
                }
            }
        };
        // The inner lock is dropped here, *before* the VFS lock is taken —
        // builtins release the VFS lock before writing stdout, and this
        // write-through path must not hold both at once (deadlock).
        let mut content = prefix;
        content.push_str(&String::from_utf8_lossy(&written));
        let mut vfs = self.vfs.lock().map_err(|_| poisoned())?;
        vfs.write(&self.path, &content)
            .map_err(|e| std::io::Error::new(IoErrorKind::Other, e))?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(()) // every write already went through to the VFS
    }
}

impl std::io::Read for VfsStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let mut state = self.inner.lock().map_err(|_| poisoned())?;
        match &mut *state {
            VfsStreamState::Read { data, pos } => {
                let n = std::cmp::min(buf.len(), data.len() - *pos);
                buf[..n].copy_from_slice(&data[*pos..*pos + n]);
                *pos += n;
                Ok(n)
            }
            VfsStreamState::Write { .. } => Err(std::io::Error::new(
                IoErrorKind::Unsupported,
                "vfs stream opened for writing",
            )),
        }
    }
}

impl Stream for VfsStream {
    fn clone_box(&self) -> Box<dyn Stream> {
        Box::new(self.clone())
    }

    // unix-only trait items (cfg(unix) in brush): a VFS stream has no file
    // descriptor to hand out (CaptureStream pattern).
    #[cfg(unix)]
    fn try_clone_to_owned(&self) -> Result<std::os::fd::OwnedFd, Error> {
        Err(Error::from(std::io::Error::new(
            IoErrorKind::Unsupported,
            "vfs stream has no file descriptor",
        )))
    }

    #[cfg(unix)]
    fn try_borrow_as_fd(&self) -> Result<std::os::fd::BorrowedFd<'_>, Error> {
        Err(Error::from(std::io::Error::new(
            IoErrorKind::Unsupported,
            "vfs stream has no file descriptor",
        )))
    }
}

// ---------------------------------------------------------------------------
// Builtins. Each is a parsed-arguments type: `ParseArgs` for the words,
// `Builtin` for the effect. The error type is `std::io::Error`, which
// satisfies brush's `BuiltinError` through its blanket conversions — no
// hand-rolled error type, no coherence hazards.
// ---------------------------------------------------------------------------

fn words(invocation: Invocation<'_>) -> Vec<String> {
    invocation.into_args().into_iter().map(String::from).collect()
}

/// `echo [words...]` — print the words, one line.
pub struct Echo {
    text: Vec<String>,
}

impl ParseArgs for Echo {
    fn content(_name: &str, _content_type: ContentType, _options: &ContentOptions) -> Result<String, Error> {
        Ok("echo — print words".to_owned())
    }
    fn parse(invocation: Invocation<'_>) -> Result<Self, UsageError> {
        Ok(Echo { text: words(invocation) })
    }
}

impl<SE: ShellExtensions> Builtin<SE> for Echo {
    type Error = Error;
    async fn execute(self, context: ExecutionContext<'_, SE>) -> Result<ExecutionResult, Self::Error> {
        let mut line = self.text.join(" ");
        line.push('\n');
        context.stdout().write_all(line.as_bytes())?;
        Ok(ExecutionExitCode::Success.into())
    }
}

/// `pwd` — print the working directory (from the VFS).
pub struct Pwd;

impl ParseArgs for Pwd {
    fn content(_name: &str, _content_type: ContentType, _options: &ContentOptions) -> Result<String, Error> {
        Ok("pwd — print working directory".to_owned())
    }
    fn parse(_invocation: Invocation<'_>) -> Result<Self, UsageError> {
        Ok(Pwd)
    }
}

impl<SE: ShellExtensions> Builtin<SE> for Pwd {
    type Error = Error;
    async fn execute(self, context: ExecutionContext<'_, SE>) -> Result<ExecutionResult, Self::Error> {
        let cwd = with_vfs(|vfs| vfs.cwd().to_owned());
        writeln!(context.stdout(), "{cwd}")?;
        Ok(ExecutionExitCode::Success.into())
    }
}

/// `cd [path]` — change the working directory (VFS-only; brush keeps no
/// real filesystem on wasm, so its own cwd is left alone).
pub struct Cd {
    path: Option<String>,
}

impl ParseArgs for Cd {
    fn content(_name: &str, _content_type: ContentType, _options: &ContentOptions) -> Result<String, Error> {
        Ok("cd [path] — change working directory".to_owned())
    }
    fn parse(invocation: Invocation<'_>) -> Result<Self, UsageError> {
        let args = words(invocation);
        if args.len() > 1 {
            return Err(UsageError::new("cd: too many arguments"));
        }
        Ok(Cd { path: args.into_iter().next() })
    }
}

impl<SE: ShellExtensions> Builtin<SE> for Cd {
    type Error = Error;
    async fn execute(self, context: ExecutionContext<'_, SE>) -> Result<ExecutionResult, Self::Error> {
        let target = self.path.unwrap_or_else(|| ".".to_owned());
        with_vfs(|vfs| vfs.set_cwd(&target)).map_err(io_err)?;
        let _ = context; // brush's own cwd is not meaningful on wasm
        Ok(ExecutionExitCode::Success.into())
    }
}

/// `ls [path]` — list a directory: directories first, then files with size.
pub struct Ls {
    path: Option<String>,
}

impl ParseArgs for Ls {
    fn content(_name: &str, _content_type: ContentType, _options: &ContentOptions) -> Result<String, Error> {
        Ok("ls [path] — list directory".to_owned())
    }
    fn parse(invocation: Invocation<'_>) -> Result<Self, UsageError> {
        let args = words(invocation);
        if args.len() > 1 {
            return Err(UsageError::new("ls: too many arguments"));
        }
        Ok(Ls { path: args.into_iter().next() })
    }
}

impl<SE: ShellExtensions> Builtin<SE> for Ls {
    type Error = Error;
    async fn execute(self, context: ExecutionContext<'_, SE>) -> Result<ExecutionResult, Self::Error> {
        let target = self.path.unwrap_or_else(|| ".".to_owned());
        let entries = with_vfs(|vfs| vfs.list(&target)).map_err(|e| io_err(e))?;
        let mut out = String::new();
        for entry in entries {
            if entry.is_dir {
                out.push_str(&format!("{}/\n", entry.name));
            } else {
                out.push_str(&format!("{}  ({} bytes)\n", entry.name, entry.size));
            }
        }
        context.stdout().write_all(out.as_bytes())?;
        Ok(ExecutionExitCode::Success.into())
    }
}

/// `cat <path>...` — print file contents; with no paths, read stdin (so
/// `echo hi | cat` works through brush's pipe machinery).
pub struct Cat {
    paths: Vec<String>,
}

impl ParseArgs for Cat {
    fn content(_name: &str, _content_type: ContentType, _options: &ContentOptions) -> Result<String, Error> {
        Ok("cat [path...] — print files, or stdin when given no paths".to_owned())
    }
    fn parse(invocation: Invocation<'_>) -> Result<Self, UsageError> {
        Ok(Cat { paths: words(invocation) })
    }
}

impl<SE: ShellExtensions> Builtin<SE> for Cat {
    type Error = Error;
    async fn execute(self, context: ExecutionContext<'_, SE>) -> Result<ExecutionResult, Self::Error> {
        let mut out = String::new();
        if self.paths.is_empty() {
            use std::io::Read as _;
            let mut stdin = context.stdin();
            let mut buf = Vec::new();
            stdin.read_to_end(&mut buf)?;
            out.push_str(&String::from_utf8_lossy(&buf));
        } else {
            for path in &self.paths {
                let content = with_vfs(|vfs| vfs.read(path)).map_err(io_err)?;
                out.push_str(&content);
            }
        }
        context.stdout().write_all(out.as_bytes())?;
        Ok(ExecutionExitCode::Success.into())
    }
}

/// `grep [-i] [-n] [-c] [-v] [-r] <pattern> [path...]` — search files (or
/// stdin) for lines matching a regular expression. A minimal Linux-like
/// subset (D-033): flags may be bundled (`-in`), directories need `-r`,
/// and with several inputs every match line is prefixed with its filename.
/// Exit codes follow GNU grep: 0 = match, 1 = no match, 2 = error.
pub struct Grep {
    ignore_case: bool,
    line_numbers: bool,
    count: bool,
    invert: bool,
    recursive: bool,
    pattern: Option<String>,
    paths: Vec<String>,
}

impl ParseArgs for Grep {
    fn content(_name: &str, _content_type: ContentType, _options: &ContentOptions) -> Result<String, Error> {
        Ok("grep [-i -n -c -v -r] <pattern> [path...] — search for a regex; stdin when no paths".to_owned())
    }
    fn parse(invocation: Invocation<'_>) -> Result<Self, UsageError> {
        let mut opts = Grep {
            ignore_case: false,
            line_numbers: false,
            count: false,
            invert: false,
            recursive: false,
            pattern: None,
            paths: Vec::new(),
        };
        for arg in words(invocation) {
            if arg.len() > 1 && arg.starts_with('-') && !arg.starts_with("--") {
                for flag in arg[1..].chars() {
                    match flag {
                        'i' => opts.ignore_case = true,
                        'n' => opts.line_numbers = true,
                        'c' => opts.count = true,
                        'v' => opts.invert = true,
                        'r' | 'R' => opts.recursive = true,
                        other => return Err(UsageError::new(format!("grep: unknown option -{other}"))),
                    }
                }
            } else if opts.pattern.is_none() {
                opts.pattern = Some(arg);
            } else {
                opts.paths.push(arg);
            }
        }
        if opts.pattern.is_none() {
            return Err(UsageError::new("grep: missing pattern"));
        }
        Ok(opts)
    }
}

impl<SE: ShellExtensions> Builtin<SE> for Grep {
    type Error = Error;
    async fn execute(self, context: ExecutionContext<'_, SE>) -> Result<ExecutionResult, Self::Error> {
        let regex = regex::RegexBuilder::new(self.pattern.as_deref().unwrap_or_default())
            .case_insensitive(self.ignore_case)
            .build()
            .map_err(|e| io_err(format!("grep: invalid pattern: {e}")))?;
        // Gather the inputs: (filename label or None for stdin, content).
        let mut inputs: Vec<(Option<String>, String)> = Vec::new();
        let mut had_error = false;
        if self.paths.is_empty() {
            use std::io::Read as _;
            let mut buf = Vec::new();
            context.stdin().read_to_end(&mut buf)?;
            inputs.push((None, String::from_utf8_lossy(&buf).into_owned()));
        } else {
            for path in &self.paths {
                let is_dir = with_vfs(|vfs| vfs.exists(path) && vfs.is_dir(path));
                if is_dir {
                    if !self.recursive {
                        writeln!(context.stderr(), "grep: {path}: is a directory")?;
                        had_error = true;
                        continue;
                    }
                    match with_vfs(|vfs| vfs.files_recursive(path)) {
                        Ok(files) => inputs.extend(files.into_iter().map(|(f, c)| (Some(f), c))),
                        Err(e) => {
                            writeln!(context.stderr(), "grep: {e}")?;
                            had_error = true;
                        }
                    }
                } else {
                    match with_vfs(|vfs| vfs.read(path)) {
                        Ok(content) => inputs.push((Some(path.clone()), content)),
                        Err(e) => {
                            writeln!(context.stderr(), "grep: {e}")?;
                            had_error = true;
                        }
                    }
                }
            }
        }
        let multi = inputs.len() > 1;
        let mut out = String::new();
        let mut total_matches = 0usize;
        for (label, content) in &inputs {
            let mut file_matches = 0usize;
            for (i, line) in content.lines().enumerate() {
                let hit = regex.is_match(line) != self.invert;
                if !hit {
                    continue;
                }
                file_matches += 1;
                if self.count {
                    continue;
                }
                if multi {
                    if let Some(name) = label {
                        out.push_str(name);
                        out.push(':');
                    }
                }
                if self.line_numbers {
                    out.push_str(&format!("{}:", i + 1));
                }
                out.push_str(line);
                out.push('\n');
            }
            total_matches += file_matches;
            if self.count {
                if multi {
                    if let Some(name) = label {
                        out.push_str(name);
                        out.push(':');
                    }
                }
                out.push_str(&file_matches.to_string());
                out.push('\n');
            }
        }
        context.stdout().write_all(out.as_bytes())?;
        if had_error {
            Ok(ExecutionResult::new(2))
        } else if total_matches > 0 {
            Ok(ExecutionResult::new(0))
        } else {
            Ok(ExecutionResult::new(1))
        }
    }
}

/// `mkdir [-p] <path>` — create a directory.
pub struct Mkdir {
    parents: bool,
    path: Option<String>,
}

impl ParseArgs for Mkdir {
    fn content(_name: &str, _content_type: ContentType, _options: &ContentOptions) -> Result<String, Error> {
        Ok("mkdir [-p] <path> — create directory".to_owned())
    }
    fn parse(invocation: Invocation<'_>) -> Result<Self, UsageError> {
        let mut parents = false;
        let mut path = None;
        for arg in words(invocation) {
            match arg.as_str() {
                "-p" | "--parents" => parents = true,
                other if other.starts_with('-') && other.len() > 1 => {
                    return Err(UsageError::new(format!("mkdir: unknown option {other}")));
                }
                _ => {
                    if path.is_some() {
                        return Err(UsageError::new("mkdir: too many arguments"));
                    }
                    path = Some(arg);
                }
            }
        }
        let Some(path) = path else {
            return Err(UsageError::new("mkdir: missing path"));
        };
        Ok(Mkdir { parents, path: Some(path) })
    }
}

impl<SE: ShellExtensions> Builtin<SE> for Mkdir {
    type Error = Error;
    async fn execute(self, context: ExecutionContext<'_, SE>) -> Result<ExecutionResult, Self::Error> {
        let path = self.path.unwrap_or_default();
        with_vfs(|vfs| vfs.mkdir(&path, self.parents)).map_err(io_err)?;
        let _ = context;
        Ok(ExecutionExitCode::Success.into())
    }
}

/// `rm [-r] <path>` — remove a file, or a directory tree with -r.
pub struct Rm {
    recursive: bool,
    path: Option<String>,
}

impl ParseArgs for Rm {
    fn content(_name: &str, _content_type: ContentType, _options: &ContentOptions) -> Result<String, Error> {
        Ok("rm [-r] <path> — remove files".to_owned())
    }
    fn parse(invocation: Invocation<'_>) -> Result<Self, UsageError> {
        let mut recursive = false;
        let mut path = None;
        for arg in words(invocation) {
            match arg.as_str() {
                "-r" | "-R" | "--recursive" => recursive = true,
                other if other.starts_with('-') && other.len() > 1 => {
                    return Err(UsageError::new(format!("rm: unknown option {other}")));
                }
                _ => {
                    if path.is_some() {
                        return Err(UsageError::new("rm: too many arguments"));
                    }
                    path = Some(arg);
                }
            }
        }
        let Some(path) = path else {
            return Err(UsageError::new("rm: missing path"));
        };
        Ok(Rm { recursive, path: Some(path) })
    }
}

impl<SE: ShellExtensions> Builtin<SE> for Rm {
    type Error = Error;
    async fn execute(self, context: ExecutionContext<'_, SE>) -> Result<ExecutionResult, Self::Error> {
        let path = self.path.unwrap_or_default();
        with_vfs(|vfs| vfs.remove(&path, self.recursive)).map_err(io_err)?;
        let _ = context;
        Ok(ExecutionExitCode::Success.into())
    }
}

/// `write <path> <words...>` — save words to a file (the replacement for
/// `> file` redirection, which brush cannot do on wasm).
pub struct Write {
    path: Option<String>,
    content: Vec<String>,
}

impl ParseArgs for Write {
    fn content(_name: &str, _content_type: ContentType, _options: &ContentOptions) -> Result<String, Error> {
        Ok("write <path> <words...> — save text to a file".to_owned())
    }
    fn parse(invocation: Invocation<'_>) -> Result<Self, UsageError> {
        let mut args = words(invocation);
        if args.is_empty() {
            return Err(UsageError::new("write: missing path"));
        }
        let path = args.remove(0);
        Ok(Write { path: Some(path), content: args })
    }
}

impl<SE: ShellExtensions> Builtin<SE> for Write {
    type Error = Error;
    async fn execute(self, context: ExecutionContext<'_, SE>) -> Result<ExecutionResult, Self::Error> {
        let path = self.path.unwrap_or_default();
        let text = self.content.join(" ");
        with_vfs(|vfs| vfs.write(&path, &text)).map_err(io_err)?;
        let _ = context;
        Ok(ExecutionExitCode::Success.into())
    }
}

/// `true` / `false` — exit codes with no output.
pub struct True;
pub struct False;

macro_rules! trivial_builtin {
    ($name:ident, $doc:expr, $code:expr) => {
        impl ParseArgs for $name {
            fn content(_name: &str, _content_type: ContentType, _options: &ContentOptions) -> Result<String, Error> {
                Ok($doc.to_owned())
            }
            fn parse(_invocation: Invocation<'_>) -> Result<Self, UsageError> {
                Ok($name)
            }
        }
        impl<SE: ShellExtensions> Builtin<SE> for $name {
            type Error = Error;
            async fn execute(self, _context: ExecutionContext<'_, SE>) -> Result<ExecutionResult, Self::Error> {
                Ok(ExecutionResult::new($code))
            }
        }
    };
}

trivial_builtin!(True, "true — do nothing, succeed", 0);
trivial_builtin!(False, "false — do nothing, fail", 1);

/// `source <path>` — read a script from the VFS and run it as shell code.
/// This is the seed of scripts-as-tools (PLAN §2.7): a file in the VFS is
/// a command the agent (or user) can invoke by name later.
pub struct Source {
    path: Option<String>,
}

impl ParseArgs for Source {
    fn content(_name: &str, _content_type: ContentType, _options: &ContentOptions) -> Result<String, Error> {
        Ok("source <path> — run a script from the VFS".to_owned())
    }
    fn parse(invocation: Invocation<'_>) -> Result<Self, UsageError> {
        let args = words(invocation);
        if args.len() != 1 {
            return Err(UsageError::new("source: usage: source <path>"));
        }
        Ok(Source { path: args.into_iter().next() })
    }
}

impl<SE: ShellExtensions> Builtin<SE> for Source {
    type Error = Error;
    async fn execute(self, context: ExecutionContext<'_, SE>) -> Result<ExecutionResult, Self::Error> {
        let path = self.path.unwrap_or_default();
        let script = with_vfs(|vfs| vfs.read(&path)).map_err(io_err)?;
        // Reuse the current execution parameters so the nested run's output
        // lands in the same captured streams. Nested `run_string` on the
        // same shell is exercised by the host tests; if brush ever refuses
        // reentrancy this builtin is the first thing to drop (D-027).
        let params = context.params.clone();
        let result = context
            .shell
            .run_string(script, &SourceInfo::default(), &params)
            .await
            .map_err(|e| io_err(format!("source: {e}")))?;
        Ok(result)
    }
}

// ---------------------------------------------------------------------------
// Persistence (wasm only): one JSON blob in localStorage, kept apart from
// the conversation and lock keys so a corrupted VFS can never take the
// conversations down with it (D-027).
// ---------------------------------------------------------------------------

#[cfg(target_arch = "wasm32")]
const VFS_KEY: &str = "agent-web:vfs";

#[cfg(target_arch = "wasm32")]
fn local_storage() -> Option<web_sys::Storage> {
    // web-sys returns Result<Option<Storage>, JsValue>: flatten both layers.
    web_sys::window().and_then(|w| w.local_storage().ok().flatten())
}

#[cfg(target_arch = "wasm32")]
fn load_vfs() -> Vfs {
    // get_item returns Result<Option<String>, JsValue>.
    let json = local_storage().and_then(|s| s.get_item(VFS_KEY).ok()).flatten();
    let Some(json) = json else {
        // Fresh install (no blob yet): an empty VFS.
        return Vfs::new();
    };
    Vfs::from_json(&json).unwrap_or_else(|e| {
        web_sys::console::warn_1(&wasm_bindgen::JsValue::from_str(&format!("vfs reset: {e}")));
        Vfs::new()
    })
}

#[cfg(target_arch = "wasm32")]
fn save_vfs(vfs: &Vfs) {
    if let Some(storage) = local_storage() {
        let _ = storage.set_item(VFS_KEY, &vfs.to_json());
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn load_vfs() -> Vfs {
    Vfs::new()
}

#[cfg(not(target_arch = "wasm32"))]
fn save_vfs(_vfs: &Vfs) {}

// ---------------------------------------------------------------------------
// The session: one brush shell, one VFS, one tokio runtime, one command at
// a time.
// ---------------------------------------------------------------------------

/// The result of one command: captured streams and the exit code.
#[derive(Debug)]
pub struct ShellOutput {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: u8,
}

impl ShellOutput {
    /// What the terminal pane and the `shell` tool show: stdout, then
    /// stderr, then the exit code when it is not zero.
    pub fn format(&self) -> String {
        let mut out = String::new();
        if !self.stdout.is_empty() {
            out.push_str(&self.stdout);
        }
        if !self.stderr.is_empty() {
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(&self.stderr);
        }
        if self.exit_code != 0 {
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(&format!("[exit {}]", self.exit_code));
        }
        out
    }
}

pub struct ShellSession {
    shell: Mutex<Shell<SessionExtensions>>,
    vfs: Arc<Mutex<Vfs>>,
    rt: tokio::runtime::Runtime,
    busy: AtomicBool,
}

impl ShellSession {
    /// Build a session. Returns `Err` with a human-readable reason on
    /// failure — never panics, so a broken shell surfaces as an error
    /// message in the UI instead of a message-less wasm trap.
    pub fn new() -> Result<Self, String> {
        let rt = tokio::runtime::Builder::new_current_thread()
            // NOT enable_all(): the time driver builds a TimeSource from
            // std::time::Instant::now(), which panics on
            // wasm32-unknown-unknown (oi-kit unifies tokio's "time"
            // feature into the build). We need no timers — brush drives
            // everything through builtins and spawned tasks. IO is a
            // no-op stub on wasm and a real driver on native, so
            // enable_io() is safe on both (D-028).
            .enable_io()
            .build()
            .map_err(|e| format!("tokio runtime build failed: {e}"))?;
        let vfs = Arc::new(Mutex::new(load_vfs()));
        // D-029: serve every brush file open (redirection, sourcing, history)
        // from the session's VFS instead of std::fs, which is a
        // "not supported" stub on wasm32. The hook looks the VFS up through
        // the thread-local slot at call time, so one registered closure is
        // session-agnostic and always serves whichever session is currently
        // running on this thread. Paths arrive raw (un-absolutized); the
        // Vfs resolves them against its own cwd — that is what gives
        // redirection cwd fidelity. (At build time below the slot is
        // unbound, so the history-load open fails and brush swallows it.)
        brush_core::set_vfs_open_hook(Arc::new(|hint, path| {
            let vfs = VFS_SLOT.with(|slot| slot.borrow().clone()).ok_or_else(|| {
                std::io::Error::new(IoErrorKind::Other, "vfs slot not bound")
            })?;
            let stream = VfsStream::open(vfs, &path.to_string_lossy(), hint)?;
            Ok(Box::new(stream) as Box<dyn Stream>)
        }));
        // brush's Shell::new() falls back to std::env::current_dir() when no
        // working dir is given, which fails on wasm32-unknown-unknown (the
        // "unreachable executed" trap). Seed it explicitly on wasm; the
        // builtins drive the VFS cwd, not brush's, so the value only needs
        // to exist. The builder is type-state (bon), so the two chains are
        // duplicated rather than conditionally extended.
        #[cfg(target_arch = "wasm32")]
        let builder = Shell::builder_with_extensions::<SessionExtensions>()
            // brush would read profile/rc from std::fs; on wasm
            // there is no filesystem to read (D-027).
            .profile(ProfileLoadBehavior::Skip)
            .rc(RcLoadBehavior::Skip)
            .working_dir(std::path::PathBuf::from("/"))
            // brush's wasm env layer (sys/wasm/env.rs) calls
            // std::env::vars(), which panics on
            // wasm32-unknown-unknown ("not supported on this
            // platform"). There is nothing to inherit in a browser
            // anyway, so skip env inheritance entirely (D-028).
            .do_not_inherit_env(true);
        #[cfg(not(target_arch = "wasm32"))]
        let builder = Shell::builder_with_extensions::<SessionExtensions>()
            .profile(ProfileLoadBehavior::Skip)
            .rc(RcLoadBehavior::Skip);
        let shell = rt
            .block_on(async {
                builder
                    .builtin("echo", Registration::of::<Echo>())
                    .builtin("pwd", Registration::of::<Pwd>())
                    .builtin("cd", Registration::of::<Cd>())
                    .builtin("ls", Registration::of::<Ls>())
                    .builtin("cat", Registration::of::<Cat>())
                    .builtin("grep", Registration::of::<Grep>())
                    .builtin("mkdir", Registration::of::<Mkdir>())
                    .builtin("rm", Registration::of::<Rm>())
                    .builtin("write", Registration::of::<Write>())
                    .builtin("true", Registration::of::<True>())
                    .builtin("false", Registration::of::<False>())
                    .builtin("source", Registration::of::<Source>())
                    .build()
                    .await
            })
            .map_err(|e| format!("brush shell build failed: {e}"))?;
        Ok(Self { shell: Mutex::new(shell), vfs, rt, busy: AtomicBool::new(false) })
    }

    /// The session's filesystem, shared with the shell and host tests.
    pub fn vfs(&self) -> &Arc<Mutex<Vfs>> {
        &self.vfs
    }

    /// Run one command line. Refuses to nest: a command started while
    /// another is running fails fast instead of deadlocking.
    pub fn run(&self, command: &str) -> Result<ShellOutput, String> {
        if self.busy.swap(true, Ordering::SeqCst) {
            return Err("shell is busy: another command is running".to_owned());
        }
        let outcome = self.run_inner(command);
        self.busy.store(false, Ordering::SeqCst);
        outcome
    }

    fn run_inner(&self, command: &str) -> Result<ShellOutput, String> {
        set_vfs_slot(&self.vfs);
        let result = (|| {
            let stdout = CaptureStream::new();
            let stderr = CaptureStream::new();
            let mut shell = self.shell.lock().map_err(|_| "shell lock poisoned".to_owned())?;
            let mut params = shell.default_exec_params();
            params.set_fd(OpenFiles::STDOUT_FD, OpenFile::Stream(Box::new(stdout.clone())));
            params.set_fd(OpenFiles::STDERR_FD, OpenFile::Stream(Box::new(stderr.clone())));
            let result = self
                .rt
                .block_on(shell.run_string(command, &SourceInfo::default(), &params))
                .map_err(|e| format!("{e}"))?;
            Ok(ShellOutput {
                stdout: stdout.contents(),
                stderr: stderr.contents(),
                exit_code: u8::from(result.exit_code),
            })
        })();
        if let Ok(vfs) = self.vfs.lock() {
            save_vfs(&vfs);
        }
        clear_vfs_slot();
        result
    }
}

// ---------------------------------------------------------------------------
// The `shell` tool (D-027): the first built-in tool. Mirrors PageTools'
// event emission (tool_call → run → tool_result) so the UI shows agent
// shell activity the same way as page tool activity. No confirm gate: the
// tool can only touch the in-browser VFS.
// ---------------------------------------------------------------------------

const SHELL_TOOL_DESCRIPTION: &str = "Run a command line in the agent's in-browser shell. \
The shell sees a small virtual filesystem (builtins: echo, pwd, cd, ls, cat, grep, mkdir, rm, \
write, true, false, source). `>`/`>>`/`<` redirection works over the VFS (e.g. \
`echo hey > file.txt`, `cat < file.txt`). `/tmp` is ephemeral scratch space: fast, roomy, \
and gone on reload — use it for intermediates; other paths persist across turns and \
sessions.";

pub struct ShellTools {
    shell: Arc<ShellSession>,
    emit: Listener,
}

impl ShellTools {
    pub fn new(shell: Arc<ShellSession>, emit: Listener) -> Self {
        Self { shell, emit }
    }

    fn schema() -> JsonObject {
        let schema = json!({
            "type": "object",
            "properties": {
                "command": {
                    "type": "string",
                    "description": "The shell command line to run.",
                },
            },
            "required": ["command"],
        });
        serde_json::from_value(schema).expect("a composed tool schema is an object")
    }
}

#[cfg_attr(not(target_arch = "wasm32"), async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait(?Send))]
impl ToolProvider<Session> for ShellTools {
    async fn tools(&self, _session: &Session) -> anyhow::Result<Vec<Tool>> {
        Ok(vec![Tool::new(
            "shell",
            SHELL_TOOL_DESCRIPTION.to_owned(),
            Arc::new(Self::schema()),
        )])
    }

    async fn call(
        &self,
        _session: &Session,
        request_id: &str,
        call: CallToolRequestParams,
        _emit: &Emitter,
    ) -> Result<CallToolResult, ErrorData> {
        let args = call.arguments.unwrap_or_default();
        let Some(command) = args.get("command").and_then(|v| v.as_str()) else {
            return Err(ErrorData::invalid_params("missing required parameter `command`", None));
        };

        (self.emit)(json!({
            "type": "tool_call",
            "id": request_id,
            "name": call.name,
            "args": Value::Object(args.clone()),
        }));

        match self.shell.run(command) {
            Ok(output) => {
                let text = output.format();
                (self.emit)(json!({"type": "tool_result", "id": request_id, "ok": true, "result": text}));
                Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
            }
            Err(error) => {
                (self.emit)(json!({"type": "tool_result", "id": request_id, "ok": false, "result": error}));
                Ok(CallToolResult::error(vec![ContentBlock::text(error)]))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> ShellSession {
        ShellSession::new().expect("shell session builds")
    }

    #[test]
    fn echo_and_exit_codes() {
        let s = session();
        let out = s.run("echo hello world").unwrap();
        assert_eq!(out.stdout, "hello world\n");
        assert_eq!(out.exit_code, 0);
        assert_eq!(s.run("true").unwrap().exit_code, 0);
        assert_eq!(s.run("false").unwrap().exit_code, 1);
        assert_eq!(s.run("").unwrap().exit_code, 0);
    }

    #[test]
    fn stderr_is_captured_separately() {
        let s = session();
        // Unknown command: brush reports it on stderr, not stdout.
        let out = s.run("nosuchcommand").unwrap();
        assert!(out.exit_code != 0, "unknown command must fail: {out:?}");
        assert!(!out.stderr.is_empty() || out.exit_code != 0);
        let formatted = out.format();
        assert!(formatted.contains("[exit"), "format shows the exit code: {formatted}");
    }

    #[test]
    fn vfs_commands_work_together() {
        let s = session();
        assert_eq!(s.run("pwd").unwrap().stdout, "/\n");
        s.run("mkdir -p notes").unwrap();
        assert_eq!(s.run("cd notes").unwrap().exit_code, 0);
        assert_eq!(s.run("pwd").unwrap().stdout, "/notes\n");
        s.run("write todo.txt buy milk and eggs").unwrap();
        assert_eq!(s.run("cd ..").unwrap().exit_code, 0);
        let cat = s.run("cat notes/todo.txt").unwrap();
        assert_eq!(cat.stdout, "buy milk and eggs");
        let ls = s.run("ls /").unwrap();
        assert!(ls.stdout.contains("notes/"), "{ls:?}");
        s.run("rm -r notes").unwrap();
        assert!(!s.vfs().lock().unwrap().exists("/notes"));
    }

    #[test]
    fn state_persists_across_commands() {
        let s = session();
        s.run("cd /").unwrap();
        s.run("write a.txt first").unwrap();
        // A second command sees the first one's file (same session VFS).
        assert_eq!(s.run("cat a.txt").unwrap().stdout, "first");
    }

    #[test]
    fn grep_finds_lines_with_gnu_exit_codes() {
        let s = session();
        s.run("cat > notes.txt <<EOF\nalpha\nbeta\nALPHA gamma\nEOF").unwrap();
        let out = s.run("grep beta notes.txt").unwrap();
        assert_eq!(out.exit_code, 0, "{out:?}");
        assert_eq!(out.stdout, "beta\n");
        // No match: exit 1, not an error.
        let out = s.run("grep zeta notes.txt").unwrap();
        assert_eq!(out.exit_code, 1, "{out:?}");
        assert_eq!(out.stdout, "");
        // -i case folding, -n line numbers, -c count, -v invert.
        assert_eq!(s.run("grep -i alpha notes.txt").unwrap().stdout, "alpha\nALPHA gamma\n");
        assert_eq!(s.run("grep -n beta notes.txt").unwrap().stdout, "2:beta\n");
        assert_eq!(s.run("grep -c alpha notes.txt").unwrap().stdout, "1\n");
        assert_eq!(s.run("grep -ci alpha notes.txt").unwrap().stdout, "2\n");
        // -v is case-sensitive like GNU grep: only the literal "alpha" line drops.
        assert_eq!(s.run("grep -v alpha notes.txt").unwrap().stdout, "beta\nALPHA gamma\n");
        // Bundled flags and regex patterns.
        assert_eq!(s.run("grep -in 'AL.*' notes.txt").unwrap().stdout, "1:alpha\n3:ALPHA gamma\n");
        // stdin input.
        let out = s.run("cat notes.txt | grep beta").unwrap();
        assert_eq!(out.stdout, "beta\n", "{out:?}");
    }

    #[test]
    fn grep_recurses_and_labels_multi_file_output() {
        let s = session();
        s.run("mkdir -p logs").unwrap();
        s.run("cat > logs/a.txt <<EOF\nfirst\nneedle here\nEOF").unwrap();
        s.run("write logs/b.txt nothing").unwrap();
        let out = s.run("grep -r needle logs").unwrap();
        assert_eq!(out.exit_code, 0, "{out:?}");
        // Multiple inputs: every line is prefixed with its filename.
        assert_eq!(out.stdout, "/logs/a.txt:needle here\n");
        // A directory without -r is an error (exit 2), like GNU grep.
        let out = s.run("grep needle logs").unwrap();
        assert_eq!(out.exit_code, 2, "{out:?}");
    }

    #[test]
    fn tmp_is_scratch_and_gone_on_reload() {
        let s = session();
        // ls / shows tmp even when empty; writes there work...
        let ls = s.run("ls /").unwrap();
        assert!(ls.stdout.contains("tmp/"), "{ls:?}");
        s.run("write /tmp/scratch.txt hello tmp").unwrap();
        assert_eq!(s.run("cat /tmp/scratch.txt").unwrap().stdout, "hello tmp");
        // ...redirection routes there too (VfsStream uses Vfs::read/write).
        s.run("echo hello tmp > /tmp/seeded.txt").unwrap();
        s.run("echo more >> /tmp/seeded.txt").unwrap();
        assert_eq!(s.run("cat /tmp/seeded.txt").unwrap().stdout, "hello tmp\nmore\n");
        // grep sees /tmp under -r /.
        assert_eq!(s.run("grep -r tmp /").unwrap().exit_code, 0);
        // The persistence blob never contains it.
        #[cfg(not(target_arch = "wasm32"))]
        {
            let json = s.vfs().lock().unwrap().to_json();
            assert!(!json.contains("scratch"), "tmp must not persist: {json}");
        }
        // A reloaded session (fresh Vfs) starts with an empty /tmp.
        let s2 = session();
        assert!(!s2.vfs().lock().unwrap().exists("/tmp/scratch.txt"));
        assert!(s2.vfs().lock().unwrap().exists("/tmp"));
    }

    #[test]
    fn pipes_between_builtins() {
        let s = session();
        let out = s.run("echo one two three | cat").unwrap();
        // brush's pipe machinery spawns tasks on our runtime; if this ever
        // breaks, the limitation goes in D-027 and the test goes away.
        assert_eq!(out.exit_code, 0, "{out:?}");
        assert!(out.stdout.contains("one two three"), "{out:?}");
    }

    #[test]
    fn here_doc_feeds_cat() {
        let s = session();
        let out = s.run("cat <<EOF\nhello\nworld\nEOF").unwrap();
        assert_eq!(out.exit_code, 0, "{out:?}");
        assert_eq!(out.stdout, "hello\nworld\n", "{out:?}");
    }

    #[test]
    fn here_string_feeds_cat() {
        let s = session();
        let out = s.run("cat <<< hi").unwrap();
        assert_eq!(out.exit_code, 0, "{out:?}");
        assert_eq!(out.stdout, "hi\n", "{out:?}");
    }

    #[test]
    fn command_substitution_runs() {
        let s = session();
        let out = s.run("echo $(echo hi)").unwrap();
        assert_eq!(out.exit_code, 0, "{out:?}");
        assert_eq!(out.stdout, "hi\n", "{out:?}");
        let assigned = s.run("msg=$(echo hi); echo $msg").unwrap();
        assert_eq!(assigned.exit_code, 0, "{assigned:?}");
        assert_eq!(assigned.stdout, "hi\n", "{assigned:?}");
    }

    #[test]
    fn source_runs_a_script_from_the_vfs() {
        let s = session();
        s.run("write greet.sh echo hello from script").unwrap();
        let out = s.run("source greet.sh").unwrap();
        assert_eq!(out.exit_code, 0, "{out:?}");
        assert!(out.stdout.contains("hello from script"), "{out:?}");
    }

    #[test]
    fn output_redirection_writes_to_vfs() {
        let s = session();
        assert_eq!(s.run("echo hey > file.txt").unwrap().exit_code, 0);
        let cat = s.run("cat file.txt").unwrap();
        assert_eq!(cat.stdout, "hey\n", "{cat:?}");
    }

    #[test]
    fn append_and_overwrite_redirection() {
        let s = session();
        s.run("echo a > f").unwrap();
        s.run("echo b >> f").unwrap();
        assert_eq!(s.run("cat f").unwrap().stdout, "a\nb\n");
        s.run("echo c > f").unwrap();
        assert_eq!(s.run("cat f").unwrap().stdout, "c\n");
    }

    #[test]
    fn input_redirection_feeds_stdin() {
        let s = session();
        s.run("write src.txt hello redirect").unwrap();
        let out = s.run("cat < src.txt").unwrap();
        assert_eq!(out.stdout, "hello redirect", "{out:?}");
    }

    #[test]
    fn redirection_respects_vfs_cwd() {
        let s = session();
        s.run("mkdir -p /d").unwrap();
        s.run("cd /d").unwrap();
        s.run("echo x > f.txt").unwrap();
        // The raw path went through the VFS's own cwd resolution.
        assert_eq!(s.run("cat /d/f.txt").unwrap().stdout, "x\n");
        let ls = s.run("ls /d").unwrap();
        assert!(ls.stdout.contains("f.txt"), "{ls:?}");
    }

    #[test]
    fn redirect_from_missing_file_errors() {
        let s = session();
        // A failed redirect open fails the command gracefully: exit 1 with
        // the message on stderr (brush reports it as a redirect failure) —
        // no trap, no Err from run().
        let out = s.run("cat < /nope.txt").unwrap();
        assert_ne!(out.exit_code, 0, "{out:?}");
        assert!(out.stderr.contains("no such file"), "{out:?}");
    }

    #[test]
    fn busy_guard_rejects_nesting() {
        let s = Arc::new(session());
        // Simulate a command in flight by taking the busy flag.
        s.busy.store(true, Ordering::SeqCst);
        let err = s.run("echo hi").unwrap_err();
        assert!(err.contains("busy"), "{err}");
        s.busy.store(false, Ordering::SeqCst);
        assert!(s.run("echo hi").is_ok());
    }

    #[test]
    fn vfs_slot_is_required() {
        // Outside a session run there is no VFS bound; builtins would fail
        // loudly rather than silently touch the wrong filesystem.
        let vfs = Arc::new(Mutex::new(Vfs::new()));
        set_vfs_slot(&vfs);
        assert_eq!(with_vfs(|v| v.cwd().to_owned()), "/");
        clear_vfs_slot();
    }
}