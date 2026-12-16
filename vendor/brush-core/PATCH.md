# vendor/brush-core — local patch of brush-core 0.6.0 (MIT)

Upstream: https://github.com/reubeno/brush, crate `brush-core` 0.6.0 from
crates.io. Copied verbatim except for the four patches below, applied
2026-12-17 so brush runs on **wasm32-unknown-unknown** (D-028). Wired in
via `[patch.crates-io]` in the workspace root Cargo.toml.

## Why

`std::time` is not implemented on wasm32-unknown-unknown: both
`SystemTime::now()` and `Instant::now()` panic ("time not implemented on
this platform"). Upstream brush treats wasm32-unknown-unknown as
builds-only (its README), so these panics were never hit upstream — but
they fire on the first `Shell::new()` in the browser, trapping the whole
wasm ("unreachable executed"). brush's own wasm sys layer (src/sys/wasm)
already gates platform calls (`BASHPID` etc.); this patch extends that
pattern to the time calls.

## Patches (all `#[cfg(target_family = "wasm")]`-gated; native builds are
byte-for-byte the upstream behaviour)

1. `src/shell/builder.rs` — `Default for Shell`: `last_stopwatch_time`
   seeded from `UNIX_EPOCH` instead of `SystemTime::now()` (this blocked
   *every* shell construction on wasm).
2. `src/wellknownvars.rs` — `EPOCHREALTIME` getter: reports the epoch
   (`0.000000`) on wasm instead of panicking.
3. `src/wellknownvars.rs` — `EPOCHSECONDS` getter: reports `0` on wasm.
4. `src/wellknownvars.rs` — `SECONDS` getter: same (reads 0; a clockless
   sandbox has no elapsed time to report).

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

To move to a newer brush-core: re-copy the crate, re-apply the four
patches (they are small and localized), re-run `make test` and the node
wasm repro. Do NOT `cargo update` brush-core without re-vendoring — the
patch would be silently dropped.