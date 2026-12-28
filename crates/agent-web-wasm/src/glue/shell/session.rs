// ---------------------------------------------------------------------------
// Persistence (wasm only): one JSON blob in localStorage, kept apart from
// the conversation and lock keys so a corrupted VFS can never take the
// conversations down with it (D-027).
// ---------------------------------------------------------------------------

use std::io::ErrorKind as IoErrorKind;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use brush_core::builtins::Registration;
use brush_core::openfiles::{OpenFile, OpenFiles, Stream};
use brush_core::{ProfileLoadBehavior, RcLoadBehavior, Shell, SourceInfo};

use super::builtins::{
    Cat, Cd, Echo, False, Grep, Help, Ls, Mkdir, Pwd, Rm, RunJs, Source, True, Write,
};
use super::spawner::SessionExtensions;
use super::streams::{CaptureStream, VfsStream};
use super::{PageAccess, VFS_SLOT, clear_page_slot, clear_vfs_slot, set_page_slot, set_vfs_slot};
use crate::glue::vfs::Vfs;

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
fn save_vfs(vfs: &mut Vfs) {
    if !vfs.is_dirty() {
        return;
    }
    // Only clear the flag when the write actually landed: a quota error
    // (or no storage at all) leaves the blob stale, and the next command
    // retries the save.
    if let Some(storage) = local_storage() {
        match storage.set_item(VFS_KEY, &vfs.to_json()) {
            Ok(()) => vfs.clear_dirty(),
            Err(e) => web_sys::console::warn_1(&wasm_bindgen::JsValue::from_str(&format!(
                "vfs save failed: {e:?}"
            ))),
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn load_vfs() -> Vfs {
    Vfs::new()
}

#[cfg(not(target_arch = "wasm32"))]
fn save_vfs(_vfs: &mut Vfs) {}

// ---------------------------------------------------------------------------
// The session: one brush shell, one VFS, one command at a time.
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
    /// A tokio mutex, not std's: the guard is held across the command's
    /// await points, and only a tokio guard is `Send` (the native
    /// `ToolProvider` impl requires Send futures). The busy flag, not the
    /// mutex, is what keeps commands from nesting.
    shell: tokio::sync::Mutex<Shell<SessionExtensions>>,
    vfs: Arc<Mutex<Vfs>>,
    /// The runtime native commands block on (D-035). On wasm there is no
    /// persistent runtime: the browser event loop drives [`Self::run`].
    #[cfg(not(target_arch = "wasm32"))]
    rt: tokio::runtime::Runtime,
    pub(super) busy: AtomicBool,
    /// Host-page access for the `run_js` builtin (D-036); the agent binds
    /// it once at startup. A session without it fails `run_js` cleanly.
    page: Mutex<Option<PageAccess>>,
}

impl ShellSession {
    /// Build a session. Returns `Err` with a human-readable reason on
    /// failure — never panics, so a broken shell surfaces as an error
    /// message in the UI instead of a message-less wasm trap.
    pub fn new() -> Result<Self, String> {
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
        let builder = builder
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
            .builtin("help", Registration::of::<Help>())
            .builtin("run_js", Registration::of::<RunJs>());

        // NOT enable_all(): the time driver builds a TimeSource from
        // std::time::Instant::now(), which panics on wasm32-unknown-unknown
        // (oi-kit unifies tokio's "time" feature into the build). We need
        // no timers — brush drives everything through builtins and spawned
        // tasks. IO is a no-op stub on wasm and a real driver on native, so
        // enable_io() is safe on both (D-028).
        //
        // The runtime drives the async builder: with profile and rc skipped,
        // `build()` just constructs the shell — it never spawns through the
        // spawner (D-035). Native keeps the runtime and blocks on it
        // (`run_blocking`); on wasm the field is cfg'd out and the runtime
        // is simply dropped — the browser event loop drives `run` directly,
        // and every task a command spawns later goes through
        // SessionTaskSpawner (spawn_local).
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .build()
            .map_err(|e| format!("tokio runtime build failed: {e}"))?;
        let shell = rt
            .block_on(builder.build())
            .map_err(|e| format!("brush shell build failed: {e}"))?;
        Ok(Self {
            shell: tokio::sync::Mutex::new(shell),
            vfs,
            #[cfg(not(target_arch = "wasm32"))]
            rt,
            busy: AtomicBool::new(false),
            page: Mutex::new(None),
        })
    }

    /// The session's filesystem, exposed for the host tests to inspect.
    /// Production code reaches the VFS through the field directly.
    #[cfg(test)]
    pub fn vfs(&self) -> &Arc<Mutex<Vfs>> {
        &self.vfs
    }

    /// Give the session host-page access so the `run_js` builtin can ask
    /// permission and dispatch to the page (D-036). The agent calls this
    /// once at startup; the terminal and the `shell` tool share the result.
    pub fn set_page_access(&self, access: PageAccess) {
        *self.page.lock().unwrap() = Some(access);
    }

    /// Run one command line. Refuses to nest: a command started while
    /// another is running fails fast instead of deadlocking. The returned
    /// future must be driven to completion — or dropped, which the run
    /// guard cleans up after just the same (D-035).
    pub async fn run(&self, command: &str) -> Result<ShellOutput, String> {
        if self.busy.swap(true, Ordering::SeqCst) {
            return Err("shell is busy: another command is running".to_owned());
        }
        let _guard = RunGuard { session: self };
        self.run_inner(command).await
    }

    /// The synchronous entry point for host targets (tests, `cargo check`):
    /// drive [`run`](Self::run) on this session's runtime. Production wasm
    /// never calls this — there is no runtime to block on; the browser
    /// event loop awaits [`run`](Self::run) directly.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn run_blocking(&self, command: &str) -> Result<ShellOutput, String> {
        self.rt.block_on(self.run(command))
    }

    async fn run_inner(&self, command: &str) -> Result<ShellOutput, String> {
        set_vfs_slot(&self.vfs);
        if let Ok(page) = self.page.lock() {
            if let Some(access) = page.as_ref() {
                set_page_slot(access);
            }
        }
        let stdout = CaptureStream::new();
        let stderr = CaptureStream::new();
        let mut shell = self.shell.lock().await;
        let mut params = shell.default_exec_params();
        params.set_fd(OpenFiles::STDOUT_FD, OpenFile::Stream(Box::new(stdout.clone())));
        params.set_fd(OpenFiles::STDERR_FD, OpenFile::Stream(Box::new(stderr.clone())));
        // Hermetic stdin: brush's defaults inherit the host process's
        // stdin, which in a browser (or a TTY-driven test run) is either a
        // stub or something that blocks. A command that wants stdin says
        // so — pipe, heredoc, or `<` redirection — and brush overrides
        // this fd for the command; everything else sees EOF.
        params.set_fd(OpenFiles::STDIN_FD, OpenFile::Stream(Box::new(CaptureStream::new())));
        let result = shell
            .run_string(command, &SourceInfo::default(), &params)
            .await
            .map_err(|e| format!("{e}"))?;
        Ok(ShellOutput {
            stdout: stdout.contents(),
            stderr: stderr.contents(),
            exit_code: u8::from(result.exit_code),
        })
    }
}

/// Clears the per-command state when the run future ends — however it
/// ends. An async future can be dropped mid-await (a cancelled turn),
/// which the old synchronous `block_on` design could not experience; the
/// guard is what makes cleanup unconditional: the VFS is saved if a
/// command changed it, the slots are cleared, and the busy flag goes off
/// last so no new command can start while the slots are still bound.
///
/// Known edge (accepted for MVP): cancelling mid-pipeline leaves brush's
/// already-spawned tasks running against the cleared slots; a builtin in
/// one of them fails its slot lookup. The tasks are short-lived builtins,
/// so the worst case is a console error, not a wedged shell.
struct RunGuard<'a> {
    session: &'a ShellSession,
}

impl Drop for RunGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut vfs) = self.session.vfs.lock() {
            save_vfs(&mut vfs);
        }
        clear_vfs_slot();
        clear_page_slot();
        self.session.busy.store(false, Ordering::SeqCst);
    }
}
