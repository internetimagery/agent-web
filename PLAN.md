# PLAN — agent_web

Browser-hosted agent runtime: oi-kit compiled to wasm, hosted in a
same-origin iframe opened by a bookmarklet, able to run JavaScript on the
host page. Research context lives in `NOTES.md`; binding agreements live
in `DECISIONS.md` — **update both as the plan/decisions evolve.**

The plan has three pillars. Each phase below maps to a pillar.

---

## Design flow (at a glance)

### Who lives where (D-001: same-origin iframe)

```
┌─────────────────────────────── host page (e.g. jira.acme.com) ───────────────────────────────┐
│                                                                                               │
│   page's own JS (we never touch it)                                                           │
│                                                                                               │
│   bookmarklet bridge  ◄──────── postMessage ────────►  ┌─────────────────────────────────┐   │
│   · answers `hello` with                          D-015 │  FRAME — OUR origin (Pages)     │   │
│     { url, tools }                                protocol │  ┌───────────────────────────┐ │   │
│   · runs tool `source` on the page                │     │  │ static/                 │ │   │
│     (page_info, run_js, host tools)               │     │  │  index.html (installer)  │ │   │
│   · enforces tool timeout (30s default)           │     │  │  app.html   (panel/GUI)  │ │   │
│                                                      │     │  │  agent-web.js (handshake)│ │   │
│                                                      │     │  ├───────────────────────────┤ │   │
│                                                      │     │  │ wasm (agent-web-wasm)   │ │   │
│                                                      │     │  │  oi-kit StateMachine     │ │   │
│                                                      │     │  │  provider · tools · glue │ │   │
│                                                      │     │  │  config + API keys       │ │   │
│                                                      │     │  │  localStorage            │ │   │
│                                                      │     │  └───────────────────────────┘ │   │
│                                                      │     └─────────────────────────────────┘   │
└───────────────────────────────────────────────────────────────────────────────────────────────┘
```

The host page only ever runs the tiny bridge. The runtime, GUI, config,
and keys all live on our origin, where localStorage is shared by every
site that opens the bookmarklet.

The frame is an **iframe** on CSP-friendly sites; on sites whose
`frame-src` CSP blocks it (e.g. github.com), the bookmarklet falls back
to a **popup window** (D-020). Same protocol either way: the peer is
`window.parent` when framed, `window.opener` when popped up.

### One turn (what `agent.send(text)` does)

```
 user types          agent-web.js            wasm runtime                    host page
    │                     │                        │                              │
    ├─ send(text) ───────►│                        │                              │
    │                     ├─ start() once ────────►│                              │
    │                     │   (handshake first:    │                              │
    │                     │    hello/hello-ack     │                              │
    │                     │    brings url + tools) │                              │
    │                     │                        │                              │
    │              turn_started ◄── event          │                              │
    │                     │   push user message    │                              │
    │                     │   step machine:        │                              │
    │                     │     system_prompt      │                              │
    │                     │     tool operation ────┼── model call (fake now,      │
    │                     │     inference  ◄───────┼──   provider in P2)          │
    │              message/usage ◄── events        │                              │
    │                     │   ...tool calls? see below...                        │
    │                     │   model answers in words│                             │
    │               turn_done ◄── event            │                              │
    │◄── promise resolves ┤                        │                              │
```

The machine steps until it yields (plain answer), cancels (stop), or hits
the pass guard. Every effect that lands (message, usage) becomes one event
on the single `onEvent` channel (D-003).

### A tool call crossing into the page (D-004/D-015)

```
 wasm (iframe)                          bookmarklet bridge (host page)
     │                                          │
     │  requiresPermission?                     │
     │        │ yes                             │
     │  confirm event ──► GUI shows tool + args │
     │        │            + allow/deny (per    │
     │        │            call, D-034)         │
     │        │            agent.reply(id, allow)
     │        │ denied ──► tool result: "user denied"
     │        ▼                                 │
     │  tool_call event ───────────────────────►│
     │  postMessage {kind:"tool:call", id, name, args}
     │                                          ├─ find tool in DEFAULT_TOOLS
     │                                          ├─ run source via new Function
     │                                          │   (Promise.race with timeout)
     │  oneshot resolved ◄──────────────────────┤
     │  tool_result event ◄── {kind:"tool:result", id, ok, result}
     │        ▼
     │  result goes back into the conversation;
     │  machine steps again (model sees the result)
```

Functions cannot cross postMessage, so tools are pure JSON data (D-015);
only `{id, name, args}` travel to the page, and the page keeps the source.
The peer for both directions is `window.parent` (iframe) or
`window.opener` (popup, D-020); the bridge replies via `event.source`,
so it never needs to know which mode it is in.

---

## Pillar 1 — DevOps: fresh clone → running system

Goal: a new contributor clones the repo, runs **one command**, and has a
working local system (server + built wasm). No tribal knowledge.

### 1.1 Toolchain pinning
- `rust-toolchain.toml` pinning the Rust version **with
  `targets = ["wasm32-unknown-unknown"]`** — rustup auto-installs the wasm
  target on first `cargo` invocation in the repo, so the target is not
  tribal knowledge.
- Pin `oi-kit-agent` / `oi-kit-provider-types` to an **exact version**
  (alphas break; docs themselves warn about this). Bumping is a deliberate
  PR, never `cargo update` drift.
- Pin `wasm-bindgen` exactly (durable-oi pinned 0.2.128 after a
  wasm-streams class collision — aaif-goose/goose#14037).

### 1.2 Single entry point
- `Makefile` at repo root (make is universal; no just dependency):
  - `make setup`   → `scripts/bootstrap.sh` (checks, prints exact install
    commands for anything missing — never auto-installs)
  - `make build`   → wasm build **in Docker** (`scripts/Dockerfile`, D-017)
    → `static/pkg/`; no host toolchain needed. All build-time downloads
    (rustup toolchain, cargo registry) go to `.docker-cache/` in the repo,
    not the global cargo home. Runs as your uid.
  - `make build-native` → same with the host toolchain (needs clang, D-016)
  - `make serve`   → `scripts/serve.py` on :8787
  - `make serve-https` → same on :8443 with a self-signed localhost cert
    (`.docker-cache/certs/`, stdlib ssl only; D-020) — needed because
    https host pages block http iframes as mixed content
  - `make fake-provider` → `scripts/fake_openai.py` on :8790 (D-022):
    OpenAI-compatible canned model, keyword tool calls (`[tool]`,
    `[usage N]`, `[err]`), SSE, CORS *
  - `make dev`     → serve + rebuild-on-change loop
  - `make test`    → cargo test (native) + wasm tests when toolchain present
  - `make bookmarklet` → minify `static/bookmarklet.js` → printable
    `javascript:` URI
- `scripts/bootstrap.sh` — **check-only** script: verifies rust, wasm
  target, wasm-pack, clang/llvm-ar, python3; prints the exact commands to
  install whatever is missing and exits non-zero if anything is absent.
- `README.md` quickstart: clone → `make setup && make dev` → open
  `http://localhost:8787` → install bookmarklet from the page.

### 1.3 Build pipeline & deployment (D-014)
- `make build` → `wasm-pack build crates/agent-web-wasm --target web
  --release --outdir static/pkg` (profile: opt-level=s, lto, cg=1).
- **The artifact is committed to git** (`static/pkg/` is no longer
  gitignored): GitHub Pages serves the repo directly, so a bookmarklet
  user needs no toolchain and deployed JS == repo contents. Commit the
  artifact alongside the source change that produced it.
- `clang`/`llvm-ar` needed for transitive `zstd-sys` (until goose#12659).
- Pages layout decided at P5 (root `index.html` redirect into `static/`,
  or a `docs/` copy step); bookmarklet `HOST` points at the Pages URL.
- Future alternative (not now): Actions-built Pages deploy without
  committed artifacts.

### 1.4 Testing layers
- Native `cargo test` for pure logic (event serialization, settings
  parsing) — no wasm toolchain needed.
- `wasm-bindgen-test` for wasm-specific behavior (JS interop, timers).
- Manual E2E surface: `static/app.html` (the panel) driven from
  `static/test-host.html` (deterministic fixture host) via the
  bookmarklet, or directly from a real site.
- Automated browser smoke: `make test-browser` — `tests/browser/smoke.mjs`,
  zero npm dependencies (system chromium + chromedriver), own cross-origin
  servers and recording fake provider on ephemeral ports; covers the
  bookmarklet handshake, settings/key hygiene, Bearer-on-POST-only,
  provider errors, `web_fetch` (approval-gated credentialed cross-origin
  fetch against a suite fixture route), the static `/skills` mention in
  the system prompt (D-034), the shell VFS (`/tmp` scratch never
  reaching the persistence blob, `grep -r`, `ls /`), plus per-call
  approvals (D-019 as amended by D-034).

---

## Pillar 2 — Wasm: API surface & the opinionated core

Principle: **the JS API is tiny; the crate is opinionated.** Anything a
user could reasonably want to configure goes through the iframe UI
(Pillar 3) and lands in the iframe-origin localStorage — not through the
API. The API exists for the *page*, and pages need exactly: start, talk,
stop, answer-confirmations.

Principle (D-026): **agent_web is glue, not a reimplementation.** The
oi-kit family already contains the agent machinery — reuse it wherever
possible; this project glues it together for the browser, adding only
browser-domain tweaks (the bridge, the panel, localStorage, CSP/popup
realities). Before building feature X, check whether oi-kit already has
X (the StateMachine's middleware modules — steer, tool_approval,
subagent, max_turns… — are the pattern; see §2.6).

### 2.1 The complete API (D-010/D-013 — implemented in the stub)
```js
const agent = AgentWeb.start({
  onEvent,       // required — the one event channel
  systemPrompt,  // optional — replaces the default system prompt
  tools,         // optional — tool definitions, D-015 schema v1 (data-only)
  config,        // optional — opinionated bag (model, baseUrl, ...)
});
agent.send(text);          // Promise — resolves at turn end
agent.stop();              // cancel running turn
agent.reply(id, allow);    // answer a `confirm` event (tool approval)
```
Four members. No session ids, no per-call options, no event
un/subscription — one channel, one agent. The API key is deliberately
not a startup option (it would leak to page context); it lives in the
iframe-origin localStorage via the settings UI (D-013).

> **Amended in P3 (proposed, D-025):** `send`/`stop`/`reply` move to a
> `Conversation` object; the agent brokers Conversations
> (`agent.conversations()`, `create/openConversation`, `active`);
> every event gains a `conversation` id. See §3.7.

### 2.2 What belongs inside the opinionated crate
- Provider choice + adapter (default decided in P2; model/key via settings).
- State machine assembly + turn driving (durable-oi `turn.rs` pattern).
- Session persistence (in-memory → localStorage, keyed conversation).
- The event emitter (single typed channel, `events.rs` as the source of
  truth for D-003).
- The page-tool bridge (postMessage to parent, hello handshake).
- Page context injection (URL/title auto-prepended — D-011).
- Retry/cancellation policy.

### 2.3 What deliberately does NOT belong (and why)
- **Session management** — one opinionated conversation; "new chat" is a UI
  action, not an API call.
- **API keys via API** — page context would see them (D-013); keys live in
  iframe-origin localStorage via the settings UI.
- **Tool execution in wasm** — host tools are data (D-015); execution is
  the host's, over the bridge. The runtime dispatches and displays, it
  does not implement host tools.
- **Event filtering/subscriptions** — one channel, consumers ignore what
  they don't know (forward-compat rule already in D-003).
- **History mutation** — the conversation is the state machine's source of
  truth; the UI can clear it, nothing else.

### 2.4 Event contract v1 (extends D-003)
Adds the confirmation flow:
- `confirm` — `{type:"confirm", id, name, args, prompt}` — a tool wants
  approval; answered via `agent.reply(id, allow)`.
Everything else from v0 stands (`turn_started`, `delta`, `message`,
`tool_call`, `tool_result`, `usage`, `turn_done`, `turn_error`).

### 2.5 Crate layout (current as of D-036)
```
crates/agent-web-wasm/src/
├── lib.rs               # wasm API surface (start + Agent: send/stop/
│                        # reply/history/loadHistory/shell) + oi-kit driver
├── bridge.rs            # postMessage bridge: Approvals, Bridge, PageTools
└── glue/                # host world; cfg-gated per target (glue/mod.rs)
    ├── shell.rs         # ShellSession, task spawner, builtins, ShellTools
    ├── vfs.rs           # in-memory VFS + localStorage persistence
    ├── store.rs         # conversation store behind oi-kit's session trio
    ├── auth.rs          # provider API key → Authorization header (wasm+test)
    ├── fetch_error.rs   # fetch rejection → user-facing text (wasm+test)
    ├── openai_provider.rs # HTTP provider (wasm only)
    ├── provider.rs      # scripted fake behind oi-kit's Provider trait (host)
    └── fake.rs          # scripted model: OpenAI-shaped in, OpenAI-shaped out (host)
```

(The original sketch's `events.rs`, `settings.rs`, and `tools/` never
materialized as separate modules: events flow as JSON values over the
bridge, settings are owned by the UI (D-031), and the page tools live in
`bridge.rs` + the bookmarklet's `DEFAULT_TOOLS`.)

### 2.6 Future: oi-kit crate integration (noted, not scheduled)
- **Compaction** via `oi-kit-context-management`: `summarize` (one
  standalone summary request) / `compact` (trait API:
  `CompactionInput`/`CompactionOutput` read + write back our own
  conversation) / `CompactingProvider`. Needed once conversations grow
  past a model's context window; interacts with D-025's 200-message
  cap and the ~5 MB localStorage budget — compaction keeps stored
  history small *and* the model's window viable. Candidate for P3/P4.
- **Providers** via `oi-kit-providers` (+ `oi-kit-provider-types`):
  see P2 note — reuse vs thin adapter decided there (D-006).
- Both are wasm-host candidates already (oi-kit is the whole point of
  the pinned crate); check feature flags for wasm32 before committing
  to either (cf. D-016/D-018 toolchain constraints).

Family survey (2026-12-16, reference checkout) — what else is out there:

- **Already in use**: `oi-kit-agent` (StateMachine, inference, tool),
  `oi-kit-provider-types` (Provider trait, conversation, `maybe_send`).
- **Worth adopting later**:
  - `oi-kit-agent::tool_approval` + `provider-types::permission`
    (`Permission::{AlwaysAllow, AllowOnce, Cancel}`) — our confirm flow
    is hand-rolled in bridge.rs today; D-034 settled on per-call
    allow/deny, so re-evaluate this only if stored grants ever return.
  - `oi-kit-agent::steer` — queued user guidance between model/tool
    turns; candidate to upgrade the panel's stop button to steer.
  - `provider-types::{context_limit, retry, request_log}` — provider
    adapter utilities; context_limit pairs with compaction above.
  - `oi-kit-providers::declarative` — provider definitions as data;
    speculative fit for the settings page (user-defined providers),
    worth a look before hand-rolling provider config (D-023).
- **Not a fit (v1)**: `oi-kit-bindings` (Python/Kotlin uniffi),
  `oi-kit-download-manager` (native file downloads), `oi-kit-providers`'
  server-side adapters (anthropic/azure/databricks/google — CORS and
  keys are D-006's problem).
- **`oi-kit-local-inference`**: native local model execution
  (llamacpp/MLX) — not browser-shaped, but *local AI is the preferred
  provider direction* (see P2). In-browser local inference would need
  WebGPU (e.g. WebLLM) or a local OpenAI-compatible server (ollama,
  llama.cpp server — which the P2a fake-server adapter would already
  speak to). Revisit at P2/D-006.
- **`browser_live_transport`**: WebRTC data-channel bridge — see the
  parked voice idea in §2.7.

### 2.7 Parked ideas (pinned — recorded, not scheduled)
- **Voice live sessions** (user, 2026-12-16 — "very interesting"):
  audio in/out with the LLM able to read the page. Shape: local Whisper
  (STT) for the user's speech, local TTS for replies, page reading via
  the existing tools (`page_info`, `run_js`). Candidate transport:
  `oi-kit-providers::browser_live_transport` (browser-owned WebRTC data
  channels, protocol messages only). Pairs with the local-AI provider
  preference. Far future; pin only.
- **Shell-in-the-browser tool layer** (user, 2026-12-16 — "things to
  think about"; surveyed same day, not adopted). Idea: give the LLM a
  POSIX-flavoured surface (grep/curl/cat over a virtual FS) and let users
  upload scripts as an alternative to JSON tool definitions. Survey:
  - **brush** (reubeno/brush, MIT): bash-compatible shell in Rust;
    `brush-core` is embeddable with custom builtins. wasm32 support is
    PROVEN (CI tests wasm32-unknown-unknown every commit; play.brush.sh
    runs brush + uutils coreutils + lazily-fetched wasm commands incl.
    CPython in-browser). Blockers in browser wasm: no subprocesses
    (`spawn`/`exec` unsupported — everything must be a wasm component or
    builtin), no real FS, network host-provided. 0.x crate, API still
    moving. If ever revisited: cheap spike = embed brush-core via jco in
    the iframe, expose `page_info` as a builtin, measure friction.
  - **unkernel** (GPL-2.0, ~1 month old): real Linux kernel compiled to
    wasm + Zig arm64 interpreter, ~10 MB, embeddable via npm SDK. Only
    worth it for unmodified distro binaries — sledgehammer for tool glue.
    **Strategic note (user, 2026-12-17 — "think about", nothing adopted):**
    unkernel is the one option that could *collapse* the stack rather than
    extend it. With a real Linux in the wasm, the agent itself could be an
    off-the-shelf one (any bash-native agent CLI running unmodified inside
    the kernel), and what remains for us is purely page orchestration: the
    host bridge, event bus, conversation storage, provider/CORS plumbing,
    approval gating, and the UI. That would retire most of the custom
    glue (VFS, builtins, ShellTools, and possibly the agent loop itself).
    Open questions before this is ever more than a thought: (a) GPL-2.0
    copyleft vs. our distribution model — the current wasm is MIT-leaning
    (brush is MIT); (b) network egress — an off-the-shelf agent inside the
    kernel still needs to reach a model endpoint and the page, and
    unkernel's syscall/network story for that is unverified; (c) tool
    bridging — page tools (`run_js`, `page_info`) would have to cross the
    kernel boundary, which is exactly the orchestration surface that
    survives either way; (d) ~10 MB payload vs. the current 3.7 MB wasm.
    If ever revisited, the cheap test is: run one known agent CLI under
    unkernel in a browser and measure (1) egress, (2) page-bridge
    feasibility, (3) startup latency.
  - **Middle path if the surface ever pays off**: 2–3 uutils-style
    coreutils (grep/ripgrep/curl) compiled to wasm32-wasi over an
    OPFS-backed VFS (not localStorage — 5 MB cap too small for a real
    FS). Note `run_js` already gives the LLM JavaScript directly, so the
    marginal value is the POSIX composition surface, not basic tool use.
  - **VFS as unified store** (user, 2026-12-16): if we ever build the
    VFS, consider it for *all* storage — conversations, locks, context
    ("real files"), and user/LLM-authored scripts in one namespace.
    Notes: (a) everything runs in our iframe origin, so the VFS is
    shared across host sites automatically (same property as D-025's
    store); unkernel's ~10 MB payload likewise caches once per origin,
    subject to normal cache eviction. (b) LLM shell access to a VFS
    holding its own state needs namespaced mounts (writable scratch vs
    protected conversation/lock files) so the agent can't rm -rf its own
    memory. (c) Do NOT perturb D-025 (localStorage, accepted, P3); the
    VFS becomes worth it at the 5 MB cap or alongside a brush spike.
  - **Scripts as tools** (user, 2026-12-16): the LLM writing reusable
    scripts (and users uploading them) as an alternative to JSON tool
    definitions — "summarize PR diffs, every time, on every site"
    becomes a permanent script, sidestepping the deferred D-023 settings
    UI. Rides on the shell layer above.
  - **File-change diffs in the agent view** (user, 2026-12-28 — "not to
    do now, but a thought"): when a shell command creates/modifies/
    removes VFS files, render a coding-agent-style diff in the panel.
    Feasible precisely because we own the whole FS: `Vfs::write`/`remove`
    are the only mutation paths, so a change journal (path, kind,
    before/after) drained after each command and shipped as a tool-result
    extra gives the host everything needed to render unified diffs.
    Open questions: where in the transcript it renders (tool-result
    collapse vs. side pane), whether /tmp churn should be muted, and
    diff rendering cost for large files (cap the hunks).
  - **A `git` command?** (user, 2026-12-28 — "worth adding?"): real git
    is out (no subprocesses, no real FS, offline vendoring). But a
    minimal git-*shaped* layer over the VFS is plausible: `git init`
    (snapshot marker), `git commit -m` (content-addressed blob tree in
    the VFS or a sibling localStorage key), `git log`, `git diff` —
    which would also feed the diff view above. Honest cost: it is a new
    storage format + builtin set, not a brush feature; value is
    undo/history for agent-authored files. Decide after the diff view
    proves the journal shape.
  **Amended 2026-12-16 (D-027, ADOPTED):** the brush spike landed —
  brush-core 0.6 bundled directly into the wasm (+1.58 MB), a Rust VFS
  (`glue/vfs.rs`, localStorage `agent-web:vfs`, caps 64 files/512 KB),
  10 builtins, a toggleable terminal pane, and the built-in `shell`
  tool. The `source` builtin (reentrant run_string) is the seed for
  "scripts as tools". Still parked: VFS-as-unified-store (conversations
  stay in their own D-025 keys — structural protection), unkernel, and
  OPFS-backed coreutils. File redirection (`>`) does not work on wasm
  (brush uses std::fs directly); `write` builtin compensates.
  **Amended 2026-12-16 (D-028):** the bundle trapped at runtime —
  brush-core is now vendored (`vendor/brush-core`, patched for
  wasm-hostile std::time/env) and the tokio runtime uses `enable_io()`;
  see D-028 for the full trap chain and the node-repro method.
  **Amended 2026-12-17 (D-029):** file redirection (`>`/`>>`/`<`) now
  works over the VFS — vendored brush-core patch #5 adds an `open_file`
  hook (`OpenHint` + `VfsOpenHook`), served by `VfsStream` in
  `glue/shell.rs`; the D-027 "no redirection" limitation is superseded.

### 2.8 Phases (unchanged order, pillar-tagged)
- **P1** oi-kit integration, fake provider, wasm build pipeline.
  *(Pillar 1+2)* — **first pass done**: real StateMachine over an
  in-memory store, scripted fake provider, host-tool dispatch over the
  bridge (incl. confirm + reply), handshake in agent-web.js, 5 passing
  tests incl. two end-to-end turns. The wasm-pack build is **done**:
  `make build` runs in Docker (D-017), which supplies clang for the
  zstd-sys constraint (D-016/D-018); artifacts committed per D-014.
  **P1 complete** (2026-12-16), validated end-to-end in a real browser
  on github.com and meshllm.cloud (iframe + popup modes).
- **P2a** OpenAI-compatible provider adapter — **done** (2026-12-16):
  oi-kit `Provider` trait → fetch to `/v1/chat/completions`
  (`glue/openai_provider.rs`, wasm-only; host keeps FakeProvider for
  tests). Hardcoded default = fake server (D-022); `config {model,
  baseUrl}` override per D-013; provider settings UI landed later as
  Settings-lite (D-031), applied on reload.
  Non-streaming for now — SSE deltas are P2b.
- **P2** real provider + streaming deltas/usage. *(Pillar 2)* — before
  hand-rolling, evaluate `oi-kit-providers` (existing adapters:
  anthropic, azure_foundry, databricks, …) vs a thin fetch adapter;
  feeds the D-006 decision. **Local AI is preferred** where it works
  (user, 2026-12-16); a hosted provider is the convenient fallback —
  look at both when we get here.
- **P3** localStorage persistence + **multiple conversations** (D-025,
  proposed: Conversation objects, cross-tab locks, unload guard) +
  settings UI (D-023: in-panel gear view, provider presets, user tools
  JSON, per-conversation tool toggles). *(Pillar 2+3)* — **D-025 done**
  (2026-12-16, f55ad2d): conversations, cross-tab locks, unload guard,
  `Agent::history()`/`loadHistory()` with fix_conversation repair;
  **Settings-lite done** (2026-12-27, D-031): gear view with provider
  presets (fake/ollama/llama.cpp 9931/LM Studio/custom), iframe-only
  `agent-web:settings` + persistent API key, applied on reload; remaining
  D-023 items (user tools JSON, per-conversation toggles, about) still
  deferred.
- **P2c** brush shell + VFS + terminal + `shell` tool (D-027) —
  **done** (2026-12-16): brush-core bundled direct, Rust VFS in
  localStorage, 10 builtins, toggleable `>_` terminal pane sharing the
  agent's session, first built-in agent tool. 25/25 cargo + 15/15 node.
  **Runtime fix landed 2026-12-16 (D-028, f1698a4):** the bundled shell
  trapped at runtime ("unreachable executed") — four stacked
  std-hostility landmines (env::current_dir, env::vars, tokio time
  driver via Instant::now, brush's SystemTime::now) plus a panic-hook
  pitfall. Fixed via vendored brush-core (`vendor/`, `[patch.crates-io]`,
  four cfg-gated patches), `enable_io()` not `enable_all()`,
  `do_not_inherit_env` on wasm, panic hook at `#[wasm_bindgen(start)]`,
  and `ShellSession::new() -> Result`. Verified by a node repro
  (initSync against static/pkg) covering start + 12 shell commands + a
  full turn against the fake provider. Open risk **corrected 2026-12-27**:
  the earlier claim that oi-kit's confirm flow (`action_required_manager.rs`)
  would panic confirm-gated host tools on wasm was wrong for reachable
  paths — `ActionRequiredManager` is MCP-elicitation-only (`mcp/client.rs`,
  300 s timeout) and agent-web does not wire MCP. Host-page
  `requires_permission` gates use agent-web's own `Approvals` oneshot in
  `bridge.rs` (no tokio timer); guarded by host test
  `confirm_gated_host_tool_uses_no_timer`.
  **Redirection landed 2026-12-17 (D-029):** `>`/`>>`/`<` work over the
  VFS via vendored brush-core patch #5 (`open_file` hook + `VfsStream`);
  30/30 cargo + 21/21 node. Supersedes D-027's "no file redirection"
  bullet.
  **D-033 done** (2026-12-28): Linux-like shell — custom VFS `grep`
  builtin (brush coreutils has no grep; regex crate, GNU exit codes,
  `-r` over VFS incl. `/tmp`), ephemeral `/tmp` session memory inside
  the VFS (`serde(skip)` → never persisted, 1024 files / 256 MB caps),
  and a `SessionTaskSpawner` keeping all brush tasks on the runtime
  thread so native tests match the wasm threading model. 61/61 cargo +
  16/16 browser.
- **P4** page tools polish — **D-030 done** (2026-12-27): JS-only
  allow-always scoped to verified origin + tool + source fingerprint,
  trust dialog, site-badge revocation popover; oi-kit `tool_approval`/
  `permission` evaluated and skipped (Rust API change outside slice).
  **D-032 done** (2026-12-28): `web_fetch` bridge tool (approval-gated,
  credentialed, CORS-honest) + `/skills` playbook layer (VFS markdown
  indexed into the per-turn system prompt; amended by D-033: the
  filename stem is the canonical title, frontmatter carries only the
  description). Subagent still pending.
  **D-034 done** (2026-12-28): peeled back to basics — approvals slim
  to per-call allow/deny (D-030's grant machinery removed), the custom
  `__agentWebTools` override + `hosts` glob mechanism removed (the tool
  set is the fixed built-in trio), and the skills layer reduced to a
  static `/skills` mention in the system prompt (no seed, no index;
  `/skills` is an ordinary VFS directory). Supersedes D-030's grants and
  D-032's index/seed.
  *(Pillar 2+3)*
- **P5** packaging, bookmarklet minify, hosting. *(Pillar 1+3)*

---

## Pillar 3 — Host: what the user sees and is shown

The user's journey is three moments; design each one.

### 3.1 Install moment (first time) — DONE (index.html)
- `static/index.html` is the welcome/install page (split from the panel,
  D-021): numbered steps, a big draggable **🕷️ agent-web** chip built
  dynamically from `bookmarklet.js` with HOST rewritten to the serving
  origin, copy-to-clipboard fallback, and paste-into-bookmark
  instructions (Firefox strips `javascript:` from the bar by design).
- One-sentence explanation of what it does and the trust model: *the agent
  runs in a panel from our site; it can run JavaScript on pages where you
  click it; it asks before doing.*

### 3.2 First-run moment (inside the panel)
- DONE: the panel header always shows **which site granted page access** —
  a context badge with the host's hostname (`meshllm.cloud`,
  `github.com`, …), set from the eager handshake; `standalone` when
  opened directly, `connecting…` until the handshake lands (D-020).
- REMAINING (P2/P3): onboarding screen before any chat: provider choice →
  API key (stored in iframe-origin localStorage, shared across sites per
  D-001) → model (default sensible). Skippable to defaults if we later
  support a proxy (D-006 outcome may remove the key step entirely).
  Currently the fake model needs no onboarding at all.

### 3.3 Daily-use moment (the panel)
- DONE: floating panel, bottom-right, 380×520 → proposed **480×680**
  (D-024, proposed); resizable later if asked. Chat stream with deltas,
  tool-activity lines (`tool → run_js(...)`), **confirmation dialog**
  with per-call Allow / Deny (D-034), stop button, empty-state hint.
- DONE: status dot — grey idle / pulsing amber thinking.
- DONE (UX): app body uses `background: Canvas` and the frame is
  transparent, so dark host pages get no white flash (0ecfd6f).
- DONE (D-024): markdown rendering of assistant messages — hand-rolled,
  escape-first, no deps; user messages stay plain text; deltas
  re-render the in-flight bubble. Panel default 480×680 (bookmarklet).
- PARTIAL (D-031, Settings-lite): gear → in-panel provider settings view
  (presets, base URL, model, key with saved-key/remove UX, apply-on-reload
  notice). Remaining D-023 sections (user tools JSON, per-conversation
  tool toggles, clear conversation, about) still deferred; default
  provider remains the fake endpoint.
- `?debug=1` raw event stream — dev aid, not built.

### 3.4 What the agent is told about the page (context policy)
- **Auto-injected every turn** (no tool round-trip): page URL, title,
  current selection if any. Cheap, and makes "what's on this page" work
  without the model asking.
- **Via tools**: full DOM reads, `run_js`, clicks. Everything heavier is
  a tool call, so it's visible to the user and confirmable.

### 3.5 Built-in tools (D-015)
- `page_info` (bookmarklet default) — URL, title, selection; `mode:"full"`
  adds page text. Implemented by the bridge (iframe can't read parent DOM).
- `run_js` (bookmarklet default, `requiresPermission: true`) — the generic
  escape hatch; confirmation dialog shows the code.
- `subagent` (runtime built-in, later phase) — delegation to a child
  agent, taking cues from oi-kit's `subagent.rs` in aaif-goose/goose;
  runs inside wasm, not on the page. Study the goose implementation in P1.

### 3.6 Trust & safety presentation (non-negotiables)
- DONE (D-030, slimmed by D-034): confirm-gated tools show a trust dialog
  with tool name, verified target origin, description + args; Allow /
  Deny — **per call, nothing remembered** (D-034 removed D-030's
  always-allow grants, fingerprints and revoke popover). Badge popover
  now shows static trust-model copy (verified site, per-call approvals);
  provider settings landed separately via D-031
  (Settings-lite), with the key kept iframe-origin and injected only into
  wasm start; the rest of D-023 remains deferred.
- Every `run_js`-class tool shows its arguments + target site before execution.
- Approvals are per-call by design; if grants ever return, they re-enter
  as a new decision, not a resurrection of D-030.
- Clear-conversation is one click in settings; data never leaves the
  browser except provider API calls the user configured.

---

### 3.7 Multiple conversations & cross-tab state (proposed — D-025)
- `send()` lives on a **Conversation**, not the agent; the agent brokers
  Conversations (`conversations()`, `create/openConversation`, `active`).
  One event channel, every event carries a `conversation` id.
- Store: `agent-web:index` + `agent-web:conv:<id>` in iframe-origin
  localStorage (caps: 50 conversations / 200 messages); auto-titles.
  **Every message carries `{origin, at}`** — the view groups by origin
  and draws a divider ("continued from github.com") where it changes.
- **Running = lockfile**: `agent-web:lock:<id>`, *presence = busy*,
  ~5 s heartbeat, `storage`-event sync; all readers (other tabs *and*
  the same tab's UI/send path) derive busy state from the lockfile,
  not in-memory flags; stale after ~15 s (crash backstop).
- **Cross-page continuation is a feature**: `hostUrl` is reference
  metadata, not a binding — any tab may continue a conversation, and
  the tools offered are the *current* page's (credentials + tools
  travel with the page, history travels with the conversation).
- **Unload guard**: `beforeunload` native popup while a turn is running
  in this tab (like an unfinished form — the browser interjects);
  `pagehide` clears locks.
- JS-layer concern (store + locks + Conversation objects) with the
  storage backend **injected** and lock/cap logic pure → testable in
  plain node (no browser, no wasm); wasm keeps per-conversation
  StateMachines opened with persisted history.

---

## Known risks (details in NOTES.md)
1. Provider CORS — shapes P2 (D-006 open).
2. API keys in browser context.
3. Strict-CSP sites: `frame-src` blocks are handled (popup fallback,
   D-020), but `script-src` may still block the eval-based tool bridge
   (`new Function`) — unverified on github.com; tool errors would surface
   in the chat as `tool ← error: …`.
4. No compaction on wasm32 (oi-kit-context-management).
5. Shared-origin localStorage across sites = one conversation follows the
   user everywhere; multi-tab sync is last-writer-wins in v1.
6. The wasm build needs clang (zstd-sys, D-016); host dev does not.
7. The hello-ack is not origin-checked (tools run on the sending page
   anyway, so the exposure is a fake tool set, gated by confirm when the
   tool says `requiresPermission`). Tighten before real deployment.
8. Firefox asks "wants to access other apps and services on this
   device" (Local Network Access) when a **public** host page loads the
   agent from **localhost** — dev-only artifact; disappears in
   production. Use test-host.html (localhost→localhost) to avoid it.