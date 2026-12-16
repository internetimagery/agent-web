# Status / Handoff — 2026-12-17

Snapshot for resuming work on another machine. Branch: `mvp`. This file is a
WIP handoff; delete it when D-029 lands.

## Where we are

D-028 (the wasm trap chain: `current_dir`, `env::vars`, `std::time` panics,
panic-hook placement) is **done and committed** (`f1698a4` code, `7650bdd`
docs — see DECISIONS.md D-028 and PLAN.md P2c).

The user then tested the terminal and hit:

```
$ echo hey > file.txt
error: failed to redirect to /file.txt: operation not supported on this platform
[exit 1]
```

Root cause: brush's `Shell::open_file` (the single seam every brush file open
goes through) ends in `std::fs::OpenOptions::open`, which on
wasm32-unknown-unknown hits brush's `sys::stubs::fs` → "operation not
supported". Graceful error, no trap.

The fix is **D-029: VFS-backed redirection** — a vendored brush-core hook at
`Shell::open_file` plus a `VfsStream` (an in-memory brush `Stream` backed by
the VFS). **Vendor side is DONE and compiles; agent-web side remains.**

## Done (in the WIP commit accompanying this file)

Vendored brush-core **patch #5** (all compile; `cargo check` clean except the
pre-existing host-only `to_json`/`from_json` dead-code warning):

- `vendor/brush-core/src/shell/fs.rs` — added `OpenHint` enum
  (`Read`, `Write` (default), `Append`, `CreateNew`), `VfsOpenHook` type
  (`dyn Fn(OpenHint, &Path) -> Result<Box<dyn openfiles::Stream>, io::Error>
  + Send + Sync`), a thread-local hook slot, `set_vfs_open_hook()`, and a
  `vfs_open_hook()` helper. `open_file()` takes `hint: OpenHint` after
  `options`; the hook is consulted after the `/dev/fd` check and **before**
  `options.open()`, receiving the **raw** (un-absolutized) path.
- `vendor/brush-core/src/shell.rs` + `lib.rs` — re-export `OpenHint`,
  `VfsOpenHook`, `set_vfs_open_hook` (shell.rs re-export + crate-root re-export).
- `vendor/brush-core/src/interp.rs` — two call sites:
  - file-redirect site: binds `raw_target` before removal from
    `expanded_fields`; derives `hint` from `IoFileRedirectKind`
    (Read/DuplicateInput→`Read`; Append→`Append`; ReadAndWrite→`Append`
    best-effort; Write/Clobber/DuplicateOutput→`Write`; Write+noclobber-
    create_new branch→`CreateNew`); passes `raw_target.as_str()`.
  - `setup_redirect_output_and_error_to` (`>&file` form): hint from the
    `append` bool; passes the absolutized path.
- `vendor/brush-core/src/shell/execution.rs` (~line 127, script sourcing)
  and `shell/history.rs` (~line 21, history read): pass `OpenHint::Read`.
- `crates/agent-web-wasm/src/glue/shell.rs` — module doc header updated only
  (says redirection works via the vendored hook + `VfsStream`).

Verify with: `grep -rn "\.open_file(" vendor/brush-core/src/` — all four call
sites take a hint.

## Verified facts (do not re-derive)

- `OpenFile::Stream(Box<dyn Stream>)` exists; the `Stream` trait is
  `std::io::Read + Write + Send + Sync + clone_box`, plus two `cfg(unix)`
  fd methods (`try_clone_to_owned`, `try_borrow_as_fd`) stubbed as `Err` in
  `CaptureStream` (glue/shell.rs ~lines 88–137) — copy that pattern.
- `std::fs::OpenOptions` has **no public accessors** → mode can't be
  introspected → hence the `OpenHint` parameter.
- Hook mechanism is **not** cfg-gated: available on all platforms →
  host-testable; with no hook registered, native behavior is byte-identical.
- `Vfs::read/write/exists/list` all resolve against the VFS's **own** cwd
  (`self.cwd`) → passing raw paths to the hook gives redirection cwd fidelity
  (`cd /tmp; echo x > f.txt` → `/tmp/f.txt`). `normalize()` never lets `..`
  escape `/`.
- History load is safe: `load_history` is only called from
  `initscripts.rs:67` guarded by `let Ok(Some(history))` — a hook error is
  swallowed, so registering the hook before `builder.build()` cannot fail
  `Shell::new`. (At build time the VFS slot is unbound → hook returns Err →
  swallowed.)
- The `Source` builtin releases the VFS lock before `run_string`
  (`with_vfs` read completes first) — no deadlock with a Read-hint open.
- Redirection open failures surface as `Err(String)` from
  `ShellSession::run` (run_string returns Err → run_inner `map_err`), **not**
  as exit codes → tests must use `unwrap_err()`.
- `disallow_overwriting_regular_files_via_output_redirection` defaults false
  → the `CreateNew` hint is practically unreachable but handled anyway.
- Here-docs use `sys::pipes::pipe()`, **not** `open_file` — out of scope
  (pipes on wasm unverified).
- All builtins release the VFS lock before writing stdout (write-through
  design in `VfsStream` must drop the inner lock **before** locking the VFS
  to avoid deadlock).

## Remaining work (in order)

1. **`VfsStream`** in `crates/agent-web-wasm/src/glue/shell.rs`, after the
   `CaptureStream` section:
   - `struct VfsStream { vfs: Arc<Mutex<Vfs>>, path: String,
     inner: Arc<Mutex<VfsStreamState>> }` + `Clone`.
   - `enum VfsStreamState { Read { data: Vec<u8>, pos: usize },
     Write { written: Vec<u8>, prefix: Option<String> } }` + `Clone`.
   - `open(vfs, path, hint)`: `Read` → snapshot `vfs.read` (Err → io
     `NotFound`, message `"{path}: no such file or directory"`); `Append` →
     `prefix = vfs.read(path).ok()`; `Write` → prefix `None`; `CreateNew` →
     `Err(AlreadyExists)` if `vfs.exists(path)` (stabilized 1.83, fine on
     rustc 1.100).
   - `IoWrite`: lock `inner`, extend `written`, `prefix.take()`, **drop the
     inner lock before locking `vfs`**; content = `prefix` +
     `String::from_utf8_lossy(written)`; `vfs.write` → map `Err` to io
     `Other`. `Read` state → `Err(Unsupported)`.
   - `IoRead`: slice from `pos`; `Write` state → `Err(Unsupported)`.
     `flush()` = `Ok(())`.
   - `Stream`: `clone_box` → `Box::new(self.clone())`; unix fd methods →
     `Err` (CaptureStream pattern).
2. **Register the hook** in `ShellSession::new`, after
   `let vfs = Arc::new(Mutex::new(load_vfs()));` (all platforms):
   `brush_core::set_vfs_open_hook(Arc::new(|hint, path| { ... }))` — look up
   `VFS_SLOT` at call time (`.borrow().clone().ok_or_else(...)?`), then
   `VfsStream::open(vfs, &path.to_string_lossy(), hint)` coerced to
   `Box<dyn Stream>`. Slot-based lookup means the closure is session-agnostic
   and always serves the currently-running session (multi-session-safe on one
   thread). Comment it: raw-path convention gives cwd fidelity via Vfs's own
   cwd resolution.
3. **`DEFAULT_SYSTEM_PROMPT`** in `crates/agent-web-wasm/src/lib.rs` (~line
   69): replace "no `>` redirection — use `write <path> <words...>` to save
   files" with redirection-works wording (e.g. "`>`/`>>`/`<` redirection
   works over the VFS").
4. **`vfs.rs` `exists()`** (~lines 87–89): remove `#[allow(dead_code)]`,
   update the comment (now used by `VfsStream::open` for `CreateNew`).
5. **Host tests** in the shell.rs tests module (helper:
   `fn session() -> ShellSession { ShellSession::new().expect("shell session builds") }`):
   - `output_redirection_writes_to_vfs`: `echo hey > file.txt`; `cat file.txt`
     → `hey\n`.
   - `append_and_overwrite_redirection`: `echo a > f`; `echo b >> f` →
     `a\nb`; `echo c > f` → `c`.
   - `input_redirection_feeds_stdin`: `write src.txt hello redirect`;
     `cat < src.txt` → `hello redirect`.
   - `redirection_respects_vfs_cwd`: `mkdir -p /d`; `cd /d`; `echo x >
     f.txt`; `cat /d/f.txt` → `x`; `ls /d` contains `f.txt`.
   - `redirect_from_missing_file_errors`: `s.run("cat < /nope.txt").unwrap_err()`
     contains `no such file`.
6. **`cargo test`** — expect 25 + ~5 new, green.
7. **PATCH.md**: add patch #5 (`vendor/brush-core/PATCH.md` — currently
   documents #1–4): files touched, rationale (std::fs unavailable on wasm;
   native unchanged with no hook; raw-path-to-hook convention for cwd
   fidelity).
8. **Docker rebuild via subagent** (host lacks clang; zstd-sys): delegate;
   subagent may ONLY touch `static/pkg/` + `.docker-cache/`; never commit;
   `make build`; **delete `static/pkg/.gitignore`** (wasm-pack recreates it —
   D-014); expect 0 warnings; report size vs baseline **3,769,924 bytes**;
   `grep -c shell` in `agent_web_wasm.js` > 0.
9. **Node repro**: extend `/tmp/repro_panic.mjs` (start + commands) with
   redirection commands (`echo hey > file.txt`; `cat file.txt`; append;
   `cd` + relative redirect; `cat < file`) — expect working redirection.
   Technique: `pkg.initSync({ module: readFileSync('static/pkg/agent_web_wasm_bg.wasm') })`
   — NOT `fetch(file://)`. On node the provider fails "no window" — expected.
   `/tmp/repro_turn.mjs` exists for the full-turn check vs fake-openai :8790.
10. **Commit** everything (vendor patch #5 files are already in the WIP
    commit — amend or follow up; plus glue/shell.rs, lib.rs, vfs.rs,
    PATCH.md, `static/pkg/`, Cargo.lock if changed). Style: reference D-029,
    the `open_file` seam, `VfsStream`.
11. **Docs**: DECISIONS.md D-029 entry (supersedes D-027's "No file
    redirection (`>`) on wasm" bullet — note the supersession in D-029, don't
    rewrite D-027 history); PLAN.md P2c + §2.7 amendment (add D-029:
    redirection now works via the vendored hook).
12. **Rundown to user**: `>`/`>>`/`<` now work over the VFS (terminal + agent
    shell tool); deviations — truncate-on-first-write (not at open, VFS has
    no truncate primitive; observable behavior same), text-only (VFS stores
    `String`, lossy UTF-8), `<>` best-effort (read side sees no data),
    `>&file` form root-anchored (rare); re-test instructions (hard-reload
    :8443); carried risks — oi-kit confirm-flow `tokio::time::timeout` panics
    on wasm at turn time (confirm-gated host tools; built-in shell tool has
    no confirm gate), pipes/here-docs unverified on wasm.

## Environment / commands (this machine — may not exist on the new one)

- `make test` = `cargo test` (25 currently) + `node --test tests/*.test.mjs`
  (21).
- Wasm build ONLY via Docker (`make build`). Hard rule: **no software
  installs**. Long-running processes in named tmux sessions.
- Servers here: tmux `agent-web` (:8787), `agent-web-https` (:8443, serves
  `static/` live), `fake-openai` (:8790, D-022; non-streaming + streaming
  `/v1/chat/completions`).
- Git: branch `mvp` → `origin` = `git@github.com:internetimagery/agent-web.git`.

## Backlog (later, from PLAN.md)

P2b SSE streaming; P2 real provider/CORS (D-006); P4 allow-always +
subagent; P5 Pages + bookmarklet minify + CI; D-023 settings DEFERRED; voice;
unkernel falsification test; hello-ack origin check; confirm-gate-on-wasm
decision; here-docs/pipe support on wasm (would need `sys::pipes` wasm impl).