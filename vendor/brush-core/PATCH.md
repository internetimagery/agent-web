# vendor/brush-core — local patch of brush-core 0.6.0 (MIT)

Upstream: https://github.com/reubeno/brush, crate `brush-core` 0.6.0 from
crates.io. Copied verbatim except for the five patches below, applied
2026-12-17 so brush runs on **wasm32-unknown-unknown** (D-028, D-029).
Wired in via `[patch.crates-io]` in the workspace root Cargo.toml.

## Why

`std::time` is not implemented on wasm32-unknown-unknown: both
`SystemTime::now()` and `Instant::now()` panic ("time not implemented on
this platform"). Upstream brush treats wasm32-unknown-unknown as
builds-only (its README), so these panics were never hit upstream — but
they fire on the first `Shell::new()` in the browser, trapping the whole
wasm ("unreachable executed"). brush's own wasm sys layer (src/sys/wasm)
already gates platform calls (`BASHPID` etc.); this patch extends that
pattern to the time calls.

## Patches

1. `src/shell/builder.rs` — `Default for Shell`: `last_stopwatch_time`
   seeded from `UNIX_EPOCH` instead of `SystemTime::now()` (this blocked
   *every* shell construction on wasm).
2. `src/wellknownvars.rs` — `EPOCHREALTIME` getter: reports the epoch
   (`0.000000`) on wasm instead of panicking.
3. `src/wellknownvars.rs` — `EPOCHSECONDS` getter: reports `0` on wasm.
4. `src/wellknownvars.rs` — `SECONDS` getter: same (reads 0; a clockless
   sandbox has no elapsed time to report).

Patches 1–4 are `#[cfg(target_family = "wasm")]`-gated; native builds are
byte-for-byte the upstream behaviour.

5. **VFS-backed file opens (D-029, not cfg-gated)** — `src/shell/fs.rs`:
   an `OpenHint` enum (`Read` / `Write` (default) / `Append` / `CreateNew`),
   a `VfsOpenHook` type (`dyn Fn(OpenHint, &Path) -> Result<Box<dyn
   openfiles::Stream>, io::Error> + Send + Sync`), a thread-local slot,
   `set_vfs_open_hook()`, and a `vfs_open_hook()` helper. `open_file()`
   takes the hint after `options` and consults the hook after the
   `/dev/fd` check and **before** `options.open()`. Call sites updated to
   pass a hint: `src/interp.rs` (file-redirect site — hint derived from
   `IoFileRedirectKind`, raw un-absolutized path — and the `>&file` form —
   absolutized path), `src/shell/execution.rs` (script sourcing, `Read`),
   `src/shell/history.rs` (history read, `Read`); re-exported from
   `src/shell.rs` and the crate root.

   Rationale: every brush file open funnels through `Shell::open_file` →
   `std::fs::OpenOptions::open`, which on wasm32-unknown-unknown hits
   brush's `sys::stubs::fs` ("operation not supported") — so redirection
   (`>`, `>>`, `<`) failed gracefully-but-deadly in the browser. `std::fs`
   also has no public accessors, so the open mode cannot be introspected
   from the hook — hence the explicit `OpenHint` parameter. The hook
   receives the path **as given by the caller** (raw at the redirect site)
   so the embedder resolves it against its own cwd semantics — that is
   what gives redirection cwd fidelity (`cd /tmp; echo x > f` → `/tmp/f`).
   Not cfg-gated: the hook is available on all platforms (host-testable),
   and with no hook registered the `std::fs` path runs exactly as before —
   native behaviour is byte-identical. The embedder side (agent-web) serves
   opens from its in-browser VFS via `VfsStream`
   (`crates/agent-web-wasm/src/glue/shell.rs`).

## Known-remaining wasm-hostile sites (deliberately NOT patched)

- `src/timing.rs` (`time` builtin / `TIME` shopt output) — we never
  register the `time` builtin and never enable the shopt.
- `src/prompt.rs` (jiff-based prompt rendering) — we never render an
  interactive prompt (`run_string` only).
- `src/history.rs` (history timestamp formatting) — history is disabled
  (non-interactive).

If any of these ever become reachable on wasm, patch them the same way
(cfg-gated `UNIX_EPOCH` / no-op).

## Refreshing

To move to a newer brush-core: re-copy the crate, re-apply the five
patches (they are small and localized), re-run `make test` and the node
wasm repro. Do NOT `cargo update` brush-core without re-vendoring — the
patch would be silently dropped.