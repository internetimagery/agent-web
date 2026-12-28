// ---------------------------------------------------------------------------
// Builtins. Each is a parsed-arguments type: `ParseArgs` for the words,
// `Builtin` for the effect. The error type is `std::io::Error`, which
// satisfies brush's `BuiltinError` through its blanket conversions — no
// hand-rolled error type, no coherence hazards.
// ---------------------------------------------------------------------------

use std::io::Write as IoWrite;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use brush_core::builtins::{
    Builtin, ContentOptions, ContentType, Invocation, ParseArgs, UsageError,
};
use brush_core::{
    Error, ExecutionContext, ExecutionExitCode, ExecutionResult, ShellExtensions, SourceInfo,
};
use serde_json::json;

use super::{PAGE_SLOT, io_err, with_vfs};
use crate::bridge::{Approvals, Bridge};
use crate::glue::store::Listener;

fn words(invocation: Invocation<'_>) -> Vec<String> {
    invocation.into_args().into_iter().map(String::from).collect()
}

// ---------------------------------------------------------------------------
// Usage table: the single source for builtin documentation. Each builtin's
// `content()` (the one-liner the shell's help system serves), the `help`
// builtin, and `--help` / `-h` all read from here, so the three can never
// drift apart.
// ---------------------------------------------------------------------------

pub(super) const BUILTIN_USAGE: &[(&str, &str)] = &[
    ("cat", "cat [path...] — print files, or stdin when given no paths"),
    ("cd", "cd [path] — change working directory"),
    ("echo", "echo [words...] — print words"),
    ("false", "false — do nothing, fail"),
    (
        "grep",
        "grep [-i -n -c -v -r] <pattern> [path...] — search for a regex; stdin when no paths",
    ),
    ("help", "help [name] — list builtins, or show one"),
    ("ls", "ls [path] — list directory"),
    ("mkdir", "mkdir [-p] <path> — create directory"),
    ("pwd", "pwd — print working directory"),
    ("rm", "rm [-r] <path> — remove files"),
    (
        "run_js",
        "run_js — evaluate JavaScript on the host page (every call asks first)\n\
         \n\
         \x20 run_js -c '<code>'   evaluate a code snippet\n\
         \x20 run_js <file>        evaluate a script file from the VFS\n\
         \x20 run_js < file        evaluate piped or redirected stdin\n\
         \n\
         The code runs on the host page, not in the shell: its result lands\n\
         on stdout, its error on stderr, and a denied call exits non-zero.",
    ),
    ("source", "source <path> — run a script from the VFS"),
    ("true", "true — do nothing, succeed"),
    ("write", "write <path> <words...> — save text to a file"),
];

/// The usage text for one builtin (the table entry, or a not-found note).
fn usage_for(name: &str) -> &'static str {
    BUILTIN_USAGE
        .iter()
        .find(|(builtin, _)| *builtin == name)
        .map(|(_, usage)| *usage)
        .unwrap_or("no built-in by that name")
}

/// `--help` / `-h` anywhere in the arguments: brush prints the help to
/// stdout and exits with the invalid-usage status (2), as bash does
/// (see `builtins::invoke`).
fn help_request(name: &str, args: &[String]) -> Result<(), UsageError> {
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        return Err(UsageError::help(usage_for(name)));
    }
    Ok(())
}

/// `echo [words...]` — print the words, one line.
pub struct Echo {
    text: Vec<String>,
}

impl ParseArgs for Echo {
    fn content(name: &str, _content_type: ContentType, _options: &ContentOptions) -> Result<String, Error> {
        Ok(usage_for(name).to_owned())
    }
    fn parse(invocation: Invocation<'_>) -> Result<Self, UsageError> {
        let args = words(invocation);
        help_request("echo", &args)?;
        Ok(Echo { text: args })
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
    fn content(name: &str, _content_type: ContentType, _options: &ContentOptions) -> Result<String, Error> {
        Ok(usage_for(name).to_owned())
    }
    fn parse(invocation: Invocation<'_>) -> Result<Self, UsageError> {
        help_request("pwd", &words(invocation))?;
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
    fn content(name: &str, _content_type: ContentType, _options: &ContentOptions) -> Result<String, Error> {
        Ok(usage_for(name).to_owned())
    }
    fn parse(invocation: Invocation<'_>) -> Result<Self, UsageError> {
        let args = words(invocation);
        help_request("cd", &args)?;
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
    fn content(name: &str, _content_type: ContentType, _options: &ContentOptions) -> Result<String, Error> {
        Ok(usage_for(name).to_owned())
    }
    fn parse(invocation: Invocation<'_>) -> Result<Self, UsageError> {
        let args = words(invocation);
        help_request("ls", &args)?;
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
    fn content(name: &str, _content_type: ContentType, _options: &ContentOptions) -> Result<String, Error> {
        Ok(usage_for(name).to_owned())
    }
    fn parse(invocation: Invocation<'_>) -> Result<Self, UsageError> {
        let args = words(invocation);
        help_request("cat", &args)?;
        Ok(Cat { paths: args })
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
    fn content(name: &str, _content_type: ContentType, _options: &ContentOptions) -> Result<String, Error> {
        Ok(usage_for(name).to_owned())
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
        let args = words(invocation);
        help_request("grep", &args)?;
        for arg in args {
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
    fn content(name: &str, _content_type: ContentType, _options: &ContentOptions) -> Result<String, Error> {
        Ok(usage_for(name).to_owned())
    }
    fn parse(invocation: Invocation<'_>) -> Result<Self, UsageError> {
        let mut parents = false;
        let mut path = None;
        let args = words(invocation);
        help_request("mkdir", &args)?;
        for arg in args {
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
    fn content(name: &str, _content_type: ContentType, _options: &ContentOptions) -> Result<String, Error> {
        Ok(usage_for(name).to_owned())
    }
    fn parse(invocation: Invocation<'_>) -> Result<Self, UsageError> {
        let mut recursive = false;
        let mut path = None;
        let args = words(invocation);
        help_request("rm", &args)?;
        for arg in args {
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
    fn content(name: &str, _content_type: ContentType, _options: &ContentOptions) -> Result<String, Error> {
        Ok(usage_for(name).to_owned())
    }
    fn parse(invocation: Invocation<'_>) -> Result<Self, UsageError> {
        let mut args = words(invocation);
        help_request("write", &args)?;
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
    ($name:ident, $cmd:expr, $code:expr) => {
        impl ParseArgs for $name {
            fn content(name: &str, _content_type: ContentType, _options: &ContentOptions) -> Result<String, Error> {
                Ok(usage_for(name).to_owned())
            }
            fn parse(invocation: Invocation<'_>) -> Result<Self, UsageError> {
                help_request($cmd, &words(invocation))?;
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

trivial_builtin!(True, "true", 0);
trivial_builtin!(False, "false", 1);

/// `source <path>` — read a script from the VFS and run it as shell code.
/// This is the seed of scripts-as-tools (PLAN §2.7): a file in the VFS is
/// a command the agent (or user) can invoke by name later.
pub struct Source {
    path: Option<String>,
}

impl ParseArgs for Source {
    fn content(name: &str, _content_type: ContentType, _options: &ContentOptions) -> Result<String, Error> {
        Ok(usage_for(name).to_owned())
    }
    fn parse(invocation: Invocation<'_>) -> Result<Self, UsageError> {
        let args = words(invocation);
        help_request("source", &args)?;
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

/// `help [name]` — list every builtin with its usage, or show one.
/// Reads the same usage table as `--help` and `content()`.
pub struct Help {
    name: Option<String>,
}

impl ParseArgs for Help {
    fn content(name: &str, _content_type: ContentType, _options: &ContentOptions) -> Result<String, Error> {
        Ok(usage_for(name).to_owned())
    }
    fn parse(invocation: Invocation<'_>) -> Result<Self, UsageError> {
        let args = words(invocation);
        help_request("help", &args)?;
        match args.len() {
            0 => Ok(Help { name: None }),
            1 => Ok(Help { name: Some(args.into_iter().next().expect("one arg")) }),
            _ => Err(UsageError::new("help: too many arguments")),
        }
    }
}

impl<SE: ShellExtensions> Builtin<SE> for Help {
    type Error = Error;
    async fn execute(self, context: ExecutionContext<'_, SE>) -> Result<ExecutionResult, Self::Error> {
        let mut out = String::new();
        match &self.name {
            Some(name) => {
                if !BUILTIN_USAGE.iter().any(|(builtin, _)| builtin == name) {
                    writeln!(context.stderr(), "help: no built-in named {name}")?;
                    return Ok(ExecutionResult::new(1));
                }
                out.push_str(usage_for(name));
                out.push('\n');
            }
            None => {
                out.push_str("builtins (run `help <name>` for details):\n");
                for (_, usage) in BUILTIN_USAGE {
                    out.push_str("  ");
                    out.push_str(usage.lines().next().unwrap_or(""));
                    out.push('\n');
                }
            }
        }
        context.stdout().write_all(out.as_bytes())?;
        Ok(ExecutionExitCode::Success.into())
    }
}

// ---------------------------------------------------------------------------
// run_js: the shell's bridge to the host page (D-036).
// ---------------------------------------------------------------------------

/// What the `run_js` builtin needs from the host side: the bridge that
/// posts the code to the page, the approvals that gate the call, and the
/// emitter that raises the `confirm` event. The agent binds one at startup;
/// a session without it (native tests, a shell outside an agent) fails the
/// builtin with a clear error instead of panicking.
#[derive(Clone)]
pub struct PageAccess {
    pub bridge: Arc<Bridge>,
    pub approvals: Arc<Approvals>,
    pub emit: Listener,
}

/// Ids for the `confirm` events the `run_js` builtin raises. Distinct from
/// oi-kit's request ids (which [`PageTools`] uses) but they share the same
/// [`Approvals`] map, so they share the counter space informally — the
/// prefix keeps them distinguishable in the UI log.
static RUN_JS_IDS: AtomicU64 = AtomicU64::new(1);

/// `run_js [-c <code>] [file]` — evaluate JavaScript on the host page,
/// Unix-style (D-036): `-c` takes a snippet, a bare argument is a script
/// file read from the VFS, and with neither, stdin is the code
/// (`echo '1+1' | run_js`, `run_js < script.js`). Every call asks
/// permission first (D-034: per call, nothing remembered); the code runs
/// on the page through the bridge, its result lands on stdout, its error
/// on stderr, and a denied or failed call exits non-zero.
pub struct RunJs {
    code: Option<String>,
    path: Option<String>,
}

impl ParseArgs for RunJs {
    fn content(name: &str, _content_type: ContentType, _options: &ContentOptions) -> Result<String, Error> {
        Ok(usage_for(name).to_owned())
    }
    fn parse(invocation: Invocation<'_>) -> Result<Self, UsageError> {
        let args = words(invocation);
        help_request("run_js", &args)?;
        let mut code = None;
        let mut path = None;
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "-c" | "--code" => {
                    if code.is_some() {
                        return Err(UsageError::new("run_js: -c given more than once"));
                    }
                    code = Some(
                        args.next()
                            .ok_or_else(|| UsageError::new("run_js: -c needs code"))?,
                    );
                }
                other if other.starts_with('-') && other.len() > 1 => {
                    return Err(UsageError::new(format!("run_js: unknown option {other}")));
                }
                _ => {
                    if code.is_some() || path.is_some() {
                        return Err(UsageError::new("run_js: usage: run_js [-c <code>] [file]"));
                    }
                    path = Some(arg);
                }
            }
        }
        Ok(RunJs { code, path })
    }
}

impl<SE: ShellExtensions> Builtin<SE> for RunJs {
    type Error = Error;
    async fn execute(self, context: ExecutionContext<'_, SE>) -> Result<ExecutionResult, Self::Error> {
        // Gather the code: -c snippet, VFS script file, or stdin.
        let code = match (self.code, self.path) {
            (Some(code), None) => code,
            (None, Some(path)) => with_vfs(|vfs| vfs.read(&path)).map_err(io_err)?,
            (None, None) => {
                use std::io::Read as _;
                let mut buf = Vec::new();
                context.stdin().read_to_end(&mut buf)?;
                String::from_utf8_lossy(&buf).into_owned()
            }
            // Parse rejects this; keep the match exhaustive.
            (Some(_), Some(_)) => return Ok(ExecutionResult::new(2)),
        };
        if code.trim().is_empty() {
            writeln!(context.stderr(), "run_js: no code given (use -c, a file, or stdin)")?;
            return Ok(ExecutionResult::new(2));
        }

        // The page half, bound by ShellSession::run for the command's
        // duration. Without it there is nothing to ask and nothing to
        // dispatch to.
        let page = PAGE_SLOT.with(|slot| slot.borrow().clone());
        let Some(page) = page else {
            writeln!(context.stderr(), "run_js: no host page in this context")?;
            return Ok(ExecutionResult::new(1));
        };

        // Per-call permission (D-034): a `confirm` event, then the user's
        // answer. The waiter is registered before the event is emitted so
        // a listener that replies synchronously is not lost (the
        // PageTools pattern). Awaiting here is safe because the command
        // runs on the event loop (D-035): the browser can process the
        // click that answers while this future is parked.
        let id = format!("runjs-{}", RUN_JS_IDS.fetch_add(1, Ordering::Relaxed));
        let decision = page.approvals.wait(&id);
        (page.emit)(json!({
            "type": "confirm",
            "id": id,
            "name": "run_js",
            "args": {"code": code},
            "prompt": "Allow run_js to run JavaScript on this page?",
        }));
        let allowed = decision.await.unwrap_or(false);
        if !allowed {
            writeln!(context.stderr(), "run_js: the user denied the call")?;
            return Ok(ExecutionResult::new(1));
        }

        // Dispatch to the page: the bookmarklet's `run_js` tool evaluates
        // `args.code` and its completion value comes back as a string.
        let args = json!({"code": code});
        let args = args.as_object().cloned().unwrap_or_default();
        match page.bridge.call_tool("run_js", &args).await {
            Ok(result) => {
                context.stdout().write_all(result.as_bytes())?;
                Ok(ExecutionExitCode::Success.into())
            }
            Err(error) => {
                writeln!(context.stderr(), "run_js: {error}")?;
                Ok(ExecutionResult::new(1))
            }
        }
    }
}
