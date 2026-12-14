# agent_web — research notes

Goal: a browser-hosted agent runtime built from **oi-kit** compiled to WASM,
activated on arbitrary websites via a **bookmarklet**, where the agent can run
JavaScript on the host page.

## Source material

- oi-kit lives in the `aaif-goose/goose` repo (shallow clone used at
  `/tmp/goose-ref` during research). Key crates:
  - `crates/oi-kit-agent` — the agent loop as a composable state machine
    (v0.1.0-alpha.17). **Already builds for `wasm32-unknown-unknown`.**
  - `crates/oi-kit-provider-types` — Provider trait, Conversation,
    MessageStream. Has explicit wasm32 cfg support.
  - `crates/oi-kit-providers` — concrete providers (openai, anthropic,
    google, ollama, openrouter, azure, databricks, local inference).
  - `crates/oi-kit-context-management` — compaction; **does NOT build on
    wasm32 yet** (so no in-band compaction in v1).
- Reference project: **`futurepaul/durable-oi`** (clone at
  `/tmp/durable-oi`) — "oi-kit's agent loop compiled to WebAssembly", running
  in a Cloudflare Durable Object. Compiles against unforked crates.io
  `oi-kit-agent` + `oi-kit-provider-types` with zero patches. Its `src/glue/`
  is the best template for the host glue we need:
  - `glue/turn.rs` — how to assemble a `StateMachine` (operations +
    `InferenceRunner`) and drive it with `step()/apply()/finalize()`.
  - `glue/tools.rs` — `HostTool` trait over oi-kit's `ToolProvider`, with a
    tool journal.
  - `glue/store.rs` — `SessionLoader`/`EffectHandler` implementations
    (they use SQLite; we'd swap for IndexedDB/localStorage or in-memory).
  - WASM build facts from its README: `wasm32-unknown-unknown` target,
    `wasm-bindgen`, `wasm-opt -Os`, `lto=true`, `codegen-units=1`,
    `opt-level="s"`; release bundle ≈ **1.12 MiB gzipped**.
    Needs `clang`/`llvm-ar` on PATH for the transitive `zstd-sys` C dep
    (until goose#12659 makes the bundled model catalog optional).

## Key facts about oi-kit on wasm32 (from oi-kit-agent README)

- Runs **without a tokio runtime**; clock and randomness come from JS
  (`getrandom` wasm_js, `gloo-timers`, `chrono` wasmbind are already wired
  in `oi-kit-provider-types`).
- Traits (`Provider`, `Operation`, `ToolProvider`, `SessionLoader`,
  `EffectHandler`) don't require `Send`/`Sync` on wasm — use
  `#[async_trait(?Send)]` and `MaybeSend`/`MaybeSync` bounds from
  `oi_kit_provider_types::maybe_send`. This means we can await JS promises
  and hold host handles directly.
- `SyncTool`s run inline; cancellation can't interrupt one already started.
- `ProviderRetry` uses `setTimeout` on the host.
- `MessageStream` on wasm is `!Send`:
  `Pin<Box<dyn Stream<Item = Result<(Option<Message>, Option<ProviderUsage>), ProviderError>>>>`.
- `oi-kit-agent` on wasm uses `rmcp` with the `local` feature (no child
  processes / streamable-http transports).
- reqwest 0.13 with `default-features = false` in the workspace; on
  wasm32-unknown-unknown reqwest automatically uses the browser `fetch`
  backend, so provider HTTP goes through CORS-checked fetch.

## Architecture sketch

```
agent_web/
├── Cargo.toml                # workspace
├── crates/
│   └── agent-web-wasm/       # crate-type = ["cdylib"], wasm-bindgen API
│       └── src/
│           ├── lib.rs        # JS-facing surface: init/prompt/steer/cancel
│           ├── glue/         # session store, provider adapter, machine driver
│           └── tools/        # page tools (run JS, read DOM, etc.)
├── static/                   # serveable files
│   ├── index.html            # test/demo harness page
│   ├── agent_web.js          # wasm-bindgen JS glue (wasm-pack output)
│   ├── pkg/                  # .wasm + glue, build output
│   └── bookmarklet.js        # minified bookmarklet source
├── justfile / Makefile       # build: wasm-pack → copy pkg into static/
└── NOTES.md
```

### JS-facing API (wasm-bindgen)

- `init(config)` — API key/model, event callback.
- `prompt(text)` / `steer(text)` / `cancel()` — turn control.
- Events streamed back via a JS callback: message deltas, tool calls,
  tool results, usage, turn status.

### Page tools (the bookmarklet's whole point)

- Register page capabilities as oi-kit `ToolProvider`/`SyncTool`s whose
  handlers call back into the page through `js_sys::Function` handles the
  bookmarklet injects (e.g. `run_js`, `get_selection`, `read_dom`,
  `click_element`). On wasm the tool handler can directly await a JS
  promise — no worker/thread bridge needed.
- Safety: an approval operation (`ToolApprovalOperation`) or at minimum a
  confirmation prompt in the injected UI for `run_js`-style tools.

### Session persistence

- Implement `SessionLoader` + `EffectHandler` over `localStorage` or
  IndexedDB (via `web-sys`), or keep in-memory for v1. durable-oi's
  `store.rs` is the pattern to strip down.

## Open problems / risks

1. **CORS is the big one.** Provider HTTP in the browser goes through
   fetch, so the provider must allow browser origins:
   - Anthropic: works with the `anthropic-dangerous-direct-browser-access`
     opt-in header.
   - OpenAI: does not support direct browser access (needs a proxy or a
     CORS-friendly provider such as OpenRouter — verify).
   - Fallback plan: tiny proxy (e.g. a Cloudflare Worker) that forwards to
     the provider; or Workers AI.
2. **API keys in the browser.** A bookmarklet means keys live in page
   context. Options: user-supplied key stored in their browser storage, or
   proxy with server-side keys.
3. **Bookmarklet delivery.** The bookmarklet must fetch the `.wasm` + JS
   glue from our host with permissive CORS headers, then
   `WebAssembly.instantiateStreaming`. Inject UI via shadow DOM or iframe to
   avoid clashing with page CSS. Some sites' CSP may block wasm/eval;
   `run_js` via injected `<script>` may be blocked where `eval` is.
4. **No compaction on wasm** (oi-kit-context-management doesn't build for
   wasm32) — keep conversations short or summarize manually in v1.
5. **Build deps**: `rustup target add wasm32-unknown-unknown`,
   `wasm-pack` (or wasm-bindgen-cli + wasm-opt), `clang`/`llvm-ar` for
   `zstd-sys`. Note durable-oi pins `wasm-bindgen =0.2.128` and
   `worker =0.8.3` due to a wasm-streams class collision
   (aaif-goose/goose#14037) — that collision was with workers-rs; for a
   plain browser build we shouldn't hit it, but pin versions if it appears.
6. **Size**: ~1.1 MiB gzipped is acceptable but worth watching; first load
   should be lazy (only on bookmarklet click).

## Suggested build order

1. Rust crate skeleton: `oi-kit-agent` + `oi-kit-provider-types` from
   crates.io, `crate-type=["cdylib"]`, minimal `prompt()` echo with a fake
   provider (durable-oi's `demo/fake.rs` pattern) → verify wasm-pack build.
2. Real provider (Anthropic w/ browser header or OpenRouter) + streaming
   events to a JS callback.
3. Session store (in-memory first, then IndexedDB).
4. Page-tool bridge (`run_js` etc.) + confirmation UI.
5. `static/` harness page, then the bookmarklet wrapper.