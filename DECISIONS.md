# DECISIONS — agent_web

Decision log for future runs. Each entry is binding unless marked
superseded; when a decision changes, add a new entry that supersedes the
old one (don't rewrite history). Check this file against the code before
assuming any contract.

## D-001 — Same-origin iframe hosting (accepted)
The bookmarklet opens an iframe whose document is served from **our**
static host (`HOST/index.html`). Consequences:
- The host page's JavaScript is never modified; all runtime code (wasm,
  loader, UI) lives in the iframe.
- The iframe has a stable origin regardless of the host site, so its
  `localStorage` is **shared across every site** the bookmarklet is used
  on (sessions, API key, settings live there).
- The iframe talks to the host page only through the postMessage bridge
  (D-004). It never touches the parent DOM directly.

## D-002 — Minimal, opinionated API surface (accepted)
The wasm crate exposes as little as possible. The complete surface:
- `start({ onEvent }) -> Agent` — `onEvent` is the **only** configuration;
  everything else (provider, model, persistence, tools) is opinionated
  inside the crate.
- `Agent.send(text) -> Promise` — runs one turn; promise resolves when the
  turn ends (done, stopped, or errored).
- `Agent.stop()` — cancels the running turn.
No getters/setters, no session-id arguments, no per-call options. If a new
capability doesn't fit these three, it goes through the event channel or a
new decision entry first.

## D-003 — Event contract (accepted, v0)
All runtime → host communication is one channel: `onEvent(jsonString)`.
Event types (JSON object with `type`):
- `turn_started` — a turn began.
- `delta` — streamed text fragment (`text`).
- `message` — a complete assistant message (`text`).
- `tool_call` — agent invoked a tool (`id`, `name`, `args`).
- `tool_result` — tool finished (`id`, `ok`, `result`).
- `usage` — token usage from the provider (`input`, `output`; later phases).
- `turn_done` — turn ended normally.
- `turn_error` — turn failed (`error`).
Unknown event types must be ignored by consumers (forward compatible).
The harness (`static/index.html`) is the reference consumer.

## D-004 — Page tools run through the postMessage bridge (accepted)
The agent executes JavaScript on the host page exclusively via:
1. iframe → parent: `{ source: "agent-web", kind: "tool:exec", id, code }`
2. parent → iframe: `{ source: "agent-web-page", kind: "tool:result", id, ok, result }`
The parent-side listener is installed by the bookmarklet itself (it is the
only code that runs in the host page) and validates `event.origin` against
HOST. The iframe sends `{ kind: "hello" }` and waits for `hello-ack` before
enabling tools. `run_js`-style tools require user confirmation in the UI
before execution (P4). Known limitation: strict-CSP sites may block the
eval-based bridge; that is accepted for v1.

## D-005 — Session persistence: in-memory first, then iframe-origin storage (accepted)
P1 uses an in-memory `SessionLoader`/`EffectHandler`. P3 moves it to
localStorage/IndexedDB **in the iframe origin** (per D-001 this is shared
across host sites). Sessions are keyed by conversation id; no server-side
storage in v1.

## D-006 — Provider strategy: TBD in P2 (open)
Browser fetch means the provider must allow CORS. Candidates: Anthropic
(with `anthropic-dangerous-direct-browser-access` header), OpenRouter, or a
small proxy. Decide in P2 and record here with rationale.

## D-007 — Dev/test serving (accepted)
`scripts/serve.py` serves `static/` with `Access-Control-Allow-Origin: *`
and no-store caching. Production hosting must also send permissive CORS on
the wasm/glue files so the bookmarklet can fetch them cross-origin.
## D-008 — Toolchain & build entry points (accepted)
- `rust-toolchain.toml` pins the Rust version with
  `targets = ["wasm32-unknown-unknown"]` (rustup auto-installs the target).
- oi-kit crates and `wasm-bindgen` pinned to exact versions; bumps are
  deliberate PRs only.
- `Makefile` is the single entry point: `setup` / `build` / `serve` /
  `dev` / `test` / `bookmarklet`.
- `scripts/bootstrap.sh` is check-only: it verifies prerequisites and
  prints the exact install commands; it never installs anything itself.

## D-009 — Configuration lives in the UI, not the API (proposed; amends D-002; **amended by D-013**)
The API stays at four members: `start({onEvent})`, `send`, `stop`,
`reply(id, allow)`. Provider, model, API key, and conversation controls
are configured through the iframe UI and persisted in the iframe-origin
localStorage; the runtime reads settings at `start()`. Rationale: an
opinionated system's API is for the page, and pages need to talk, not
configure.

## D-010 — Confirmation flow: `confirm` event + `reply()` (accepted; amends D-003)
Tool approval reaches the user as event
`{type:"confirm", id, name, args, prompt}` and is answered by calling
`agent.reply(id, allow)`. "Allow always" is remembered per host site in
iframe-origin localStorage. This keeps the single-event-channel rule: the
runtime never blocks on a second channel, and the promise from `send()`
still resolves only at turn end.

## D-011 — Page context injection policy (proposed; partial)
Status: `pageUrl` is passed to `start()` and used for tool `hosts`
filtering; automatic URL/title/selection injection into the system
prompt is NOT implemented (selection/title would need the page_info
tool or a handshake extension).
Every turn auto-injects page URL, document title, and current selection
into the system prompt (no tool round-trip). Everything heavier (DOM
reads, `run_js`, clicks) goes through tools so it is visible and
confirmable in the UI.

## D-012 — index.html is the product panel (proposed; **superseded by D-021**)
`static/index.html` is not just a test harness: it IS the user-facing
panel (chat, confirmations, settings, onboarding). `?debug=1` appends a
raw event-stream view for development and E2E checks.

## D-013 — Startup config from the host (accepted; amends D-009)
`start(options)` accepts:
- `onEvent` (required) — the event channel.
- `systemPrompt` (optional) — replaces the runtime's default system
  prompt. Page-context injection (D-011) is still appended after it.
- `tools` (optional) — array of tool definitions **as data**
  (`{name, description, inputSchema}`); see D-015.
- `config` (optional) — opinionated bag of keys (e.g. `model`, `baseUrl`);
  unknown keys are ignored.
The **API key deliberately does not go here**: the bookmarklet runs in
page context, so a key passed at startup would be visible to the host
page. Keys stay in the iframe-origin localStorage via the settings UI.
D-009's "no configuration at startup" is superseded by this entry; its
core principle (tiny API, opinionated core) stands.

## D-014 — Build artifacts are committed to the repo (accepted)
`static/pkg/` (wasm-pack output) is committed, not gitignored. The
primary deployment is GitHub Pages serving the repo, so a bookmarklet
user needs no toolchain and the deployed JS is exactly what is in git.
Rules:
- `make build` regenerates `static/pkg/`; the artifact is committed
  alongside the source change that produced it.
- Repo growth is accepted for v1 (wasm is ~1 MiB gzipped; one blob per
  release-ish change).
- Future alternative (not now): GitHub Actions builds and deploys Pages,
  keeping artifacts out of git.

## D-015 — Tool schema v1: data-only tools with source, hosts, permission (accepted; supersedes the D-015 proposal draft)
Host-provided tools are pure JSON, serializable, no function handles
(functions cannot cross postMessage). The bookmarklet provides the tool
set and kicks off agentweb; agentweb owns the GUI, config, and API keys —
the host never sees any of that, only the iframe and the tools it gave.

Schema v1 (all fields JSON-serializable):

```json
{
  "name": "jira_search",
  "description": "Search Jira issues with JQL.",
  "source": "const r = await fetch(`/rest/api/2/search?jql=${encodeURIComponent(args.jql)}`); return await (await r.json()).issues.map(i => i.key + ' ' + i.summary);",
  "parameters": {
    "jql": { "type": "string", "description": "JQL query", "required": true }
  },
  "hosts": ["*.atlassian.net"],
  "requiresPermission": true,
  "timeout": 30
}
```

Field rules:
- `name` (required) — unique among all tools; `[a-zA-Z0-9_-]+`.
- `description` (required) — what the model sees.
- `source` (required) — JavaScript **async function body** that runs on
  the host page. The bridge wraps it so `args` (the validated parameter
  object) is in scope; the awaited completion value is the tool result.
  The runtime holds the source (given at startup) so it can show it in
  confirmation dialogs; invocation messages carry only
  `{id, name, args}` — the host executes its own registered source.
- `parameters` (optional) — simple typed map: name → `{type:
  "string"|"number"|"boolean"|"object", description, required}`. The
  runtime composes the model-facing JSON Schema from this and validates
  args before dispatch (host args are trusted only after runtime
  validation). Full JSON Schema is a possible later upgrade, not v1.
- `hosts` (optional) — hostname globs (`*` wildcard, e.g.
  `*.atlassian.net`); omitted/empty = all hosts. The runtime knows the
  granting page's URL from the handshake and **hides non-matching tools
  from the model entirely** (not just block at call time — saves tokens
  and avoids tempting the model). A Jira tool simply does not exist on a
  GitLab page.
- `requiresPermission` (optional, default false) — explicit user
  confirmation before each call, via the `confirm` event + `reply()`
  (D-010). "Allow always" is remembered per (site, tool name) in
  iframe-origin localStorage.
- `timeout` (optional, default 30, unit: **seconds**) — the bridge aborts
  and returns an error result; a hung tool must not hang the turn.

Built-in tools (not host-provided):
- `page_info` — implemented by the bookmarklet bridge (the iframe cannot
  read the parent DOM): mode `summary` (default: URL, title, selected
  text, surrounding text of the selection) or `full` (full page text, on
  request). Shipped as a default tool in the bookmarklet's set.
- `run_js` — the generic escape hatch, also a bookmarklet default tool.
- `subagent` — runtime built-in (delegation to a child agent, taking cues
  from oi-kit's `subagent.rs` in aaif-goose/goose); runs inside wasm, not
  on the page. Later phase; study the goose implementation first.
- Name collisions: host tools may not shadow built-in names; a collision
  is rejected at `start()` with an error event.

Bridge protocol update: the handshake becomes
`{source:"agent-web", kind:"hello", url, tools:[...]}` →
`{source:"agent-web-page", kind:"hello-ack"}`, and tool invocation
generalizes D-004's `tool:exec` to
`{kind:"tool:call", id, name, args}` → `{kind:"tool:result", id, ok,
result}`.

---

## D-016 — oi-kit pinned to 0.1.0-alpha.16 exactly (accepted)

crates.io's latest oi-kit release is 0.1.0-alpha.16 (goose repo main is
alpha.17, unreleased). durable-oi proves alpha.16 compiles to
wasm32-unknown-unknown against unforked crates.io crates, so both
oi-kit crates are pinned `=0.1.0-alpha.16` with `default-features =
false` (no rustls-tls). Bumping is a deliberate act, re-running the
wasm build probe.

Known build constraint found during P1: `zstd-sys` (transitive, via
oi-kit-provider-types) needs **clang** when targeting
wasm32-unknown-unknown — cc-rs refuses other compilers for that target.
Host-target `cargo check`/`cargo test` are unaffected. The wasm-pack
build therefore requires `clang` + `llvm-ar` on the build machine
(bootstrap.sh checks for both).

Note: wasm-pack 0.15 renamed `--outdir` to `--out-dir` (Makefile fixed).

---

## D-017 — wasm builds run in Docker by default (accepted)

`make build` builds `scripts/Dockerfile` (rust:bookworm + clang/llvm +
wasm-pack 0.15.1) and runs the build in a container mounted at /work.
Rationale: turnkey builds from a fresh clone with zero host toolchain
deps (Pillar 1); the image doubles as the CI environment in P5.

Scratch-folder policy: the container runs as the invoking uid with
`CARGO_HOME=/work/.docker-cache/cargo-home`, so everything the build
downloads at runtime (rustup toolchain per rust-toolchain.toml, cargo
registry index + crate sources) lands in the gitignored `.docker-cache/`
inside the repo, never the user's global cargo home. The base image
layers themselves live in Docker's own store and cannot be relocated
without daemon-level config; `docker rmi agent-web-wasm-build` removes
them.

`make build-native` keeps the host-toolchain path (needs clang, D-016).
bootstrap.sh now checks for docker (required) and treats clang/llvm-ar
as optional notes.

## D-018 — chrono `now` feature enabled explicitly on wasm32 (accepted)

oi-kit-provider-types 0.1.0-alpha.16 calls `chrono::Utc::now()` but does
not declare chrono's `now` feature. On host builds the feature arrives
transitively (oi-kit-agent -> rmcp/auth -> oauth2 -> chrono/clock, none
of which are wasm-only-gated in the wrong direction); on wasm32 that path
is absent and the crate fails to compile with 24× E0599.

Fix: add `chrono = { version = "0.4", default-features = false, features
= ["now"] }` under `[target.'cfg(target_arch = "wasm32")'.dependencies]`
in crates/agent-web-wasm/Cargo.toml. This is the minimal standard fix
for a feature-unification gap; the alternative is patching/forking the
dependency. If a future oi-kit release fixes this upstream, drop the dep.

Also: wasm-pack writes `static/pkg/.gitignore` containing `*`; we delete
it after each build because D-014 commits the artifacts.

## D-019 — browser test suite deferred; Docker stays build-only (accepted)

The Playwright headless-browser harness (Dockerfile.test, tests/bridge.test.mjs,
make test-browser) was built and saved (commit 955aa67) but removed from the
active tree. Reasons: (1) playwright 1.49's headless launch wants
chromium_headless_shell-1148, which `playwright install chromium` does not
fetch (needs `install chromium --with-deps` / separate shell download);
(2) the CDN download step stalled repeatedly with no timeout; (3) the host
root disk was at ~100%, making large downloads unreliable.

Decision: ship the MVP without automated host-side tests. Docker is used
only for the wasm build (D-017). The harness lives in git history at 955aa67
and can be restored with `git checkout 955aa67 -- tests scripts/Dockerfile.test`
plus the Makefile targets. static/test-host.html (deterministic fixture page)
is kept for manual bookmarklet testing.

Operational note: never run make targets with sudo — the containers run as
the invoking uid by design; under sudo they run as root and leave
root-owned files in .docker-cache/.

Amendment (2026-12-27): the browser suite is back — but not as Playwright.
`tests/browser/` holds a zero-npm-dependency smoke suite: `wd.mjs` (minimal
W3C WebDriver client over fetch, spawning its own chromedriver + headless
chromium), `servers.mjs` (cross-origin app and host-fixture static servers
plus a recording fake provider), `smoke.mjs` (13 scenarios). Run with
`make test-browser`. The original blockers do not apply: the system
chromedriver (159.0.8154.112) matches the installed chromium, and every
run uses ephemeral ports and a fresh throwaway profile. Coverage:
bookmarklet → iframe handshake and verified-site badge; settings presets
and save/persist; API-key hygiene (never in DOM, URLs, bodies, host
postMessages or host storage); Bearer-on-POST-only and only when a key is
set; base-URL change dropping the key; concise provider fetch errors; the
full approvals matrix (deny, allow-once, always-allow with fingerprint +
auto-allow log, source-change re-prompt, popover revoke); storage
isolation. The Playwright harness stays in git history at 955aa67 for
reference only; Docker stays build-only.

## D-020 — Popup-window fallback for CSP-blocked iframes (accepted; amends D-015)

Testing the bookmarklet on github.com showed the host page's CSP
(`frame-src https://viewscreen.githubusercontent.com …`) blocks any
third-party iframe — no server-side change (http/https, headers, certs)
can fix that. Decision: the bookmarklet tries the iframe first; if the
app's `hello` has not arrived within 3 s (a loaded app.html always says
hello eagerly at module load), the dead iframe is removed and a toast
offers "Open agent in new window". The popup must open from a real click
(delayed `window.open` trips popup blockers), hence the toast + button
rather than an automatic fallback.

Protocol change (D-015): the peer is `window.parent` when framed,
`window.opener` when popped up; message shapes are unchanged. Both
agent-web.js (handshake) and bridge.rs (tool:call dispatch) select the
peer the same way; standalone = neither, no tools.

Also added: `make serve-https` (self-signed localhost cert in
.docker-cache/certs/, stdlib ssl only) because https host pages block
http iframes as mixed content. This does NOT bypass CSP frame-src.

D-020 addendum: block detection has a fast path — on the iframe's `load`
event, `contentDocument` accessibility is probed (accessible ⇒ still
about:blank ⇒ CSP-blocked; SecurityError ⇒ loaded cross-origin ⇒ fine).
The 3 s hello-watchdog remains as a backstop for browsers where the
blocked frame never fires `load`. There is no way to *read* a host
page's CSP up front (response headers are not exposed to JS; only
`<meta http-equiv>` policies are), so detection is necessarily
post-hoc. Popup mode runs page tools exactly like iframe mode: the
bridge is origin-based and replies via `event.source`, and the app
reaches the page through `window.opener`.

## D-021 — Page split: index.html is the installer, app.html is the panel (accepted; supersedes D-012; amends D-001/D-003)

After MVP feedback ("the agent should be different from the bookmarklet
welcome page"), the single page was split (c791936) and then UX-polished
(19f0531, 0ecfd6f):

- `static/index.html` — welcome/install page only: numbered steps,
  draggable 🕷️ agent-web chip (bookmarklet built dynamically with HOST
  rewritten to the serving origin), copy fallback, paste instructions.
- `static/app.html` — the agent panel: this is the bookmarklet's frame
  target (D-001's iframe now loads `HOST/app.html`, not `HOST/index.html`)
  and the reference consumer for the event contract (D-003). It shows a
  context badge (host hostname from the handshake / `standalone` /
  `connecting…`), a turn status dot, and an empty-state hint.
- `static/agent-web.js` handshakes **eagerly** at module load (memoized;
  `start()` awaits the same promise) and dispatches
  `agent-web:connected` when framed — the bookmarklet uses the hello to
  detect CSP-blocked iframes (D-020) and the badge needs no first message.

D-012's "index.html is the product panel" and its `?debug=1` idea are
superseded; the debug view, if ever built, belongs to app.html.

## D-022 — Fake OpenAI-compatible server as the dev provider (accepted)

For end-to-end testing without API keys or CORS gambles, the repo ships
`scripts/fake_openai.py` (stdlib only, `make fake-provider`, port 8790 /
`FAKE_PORT`): an OpenAI-compatible `POST /v1/chat/completions` (stream
and non-stream), `GET /v1/models`, CORS `*`. Replies are canned, but
keywords in the user's text drive the interesting paths:

Shell-ish commands in the user's text (faster to type than prose):

- `list tools` / `help` / `?` → lists the tools from the request's
  OpenAI `tools` field (so P2a must forward tools; falls back to
  `page_info`, `run_js` when absent) plus a help blurb;
- `call NAME key=value ...` → `tool_calls` reply for NAME; arguments
  are shlex-parsed (`key=value` pairs, quotes work; bare tokens are
  ignored with a note). Unknown tool → canned "no such tool" listing
  what's available;
- `[tool]` / `[tool NAME]` → legacy bracket form of `call` (kept);
- a follow-up request whose last message is a `tool` result → canned
  summary of that result (exercises tool_result → next inference);
- `[usage N]` → usage numbers use N as prompt_tokens;
- `[err]` → HTTP 500 (exercises turn_error in the panel).

Canned replies suggest the next commands to try, so the test loop is
self-documenting in the panel.

Canned replies are deliberately markdown-rich (headings, bold, lists,
fenced code) to exercise the panel's D-024 rendering end-to-end.

This is the default "test provider" for development — P2a hardcodes the
wasm provider to it (baseUrl default `http://127.0.0.1:8790/v1`,
model `fake-model`; `config.baseUrl`/`config.model` override per
D-013). The real provider choice stays open (D-006). The P2a provider adapter (oi-kit Provider →
fetch to `/v1/chat/completions` using `config {model, baseUrl}` from
D-013) makes the fake server reachable, so P2 becomes "swap baseUrl".

## D-023 — Settings page scope (DEFERRED — user 2026-12-16: settings kicked down the road; provider stays hardcoded to the fake endpoint, D-022. Design below remains the proposal for when it returns.)

**Amended 2026-12-27:** the provider-settings slice has landed as D-031;
user tools JSON, per-conversation tool toggles, danger zone, and About
remain deferred.

Settings live **in-panel**: a gear in the app.html header swaps the chat
view for a settings view (same origin, no navigation, no new page).

1. **Provider**: preset list — *Fake (test provider)* selected by
   default in dev (baseUrl `http://127.0.0.1:8790/v1`, model
   `fake-model`); *OpenAI-compatible custom* (baseUrl + model + optional
   key); Anthropic later, pending D-006. Stored as
   `{providerId, baseUrl, model, apiKey?}`.
2. **User tools**: the user pastes/edits tool definitions as JSON (the
   D-015 schema, minus `source` — page-context tools can't be defined
   from the panel; these are *future* host-less or bridge-backed
   definitions, v1 scope may be display + persistence only). Stored in
   iframe-origin localStorage; merged with host tools at `start()`
   under D-015 collision rules (host wins, user tool renamed/skipped
   with a notice).
3. **Per-conversation tool toggles**: a collapsible list of all tools
   available this conversation with checkboxes; disabled tools are not
   offered to the model (filtered at start/send), re-checkable anytime.
   Not persisted across conversations (conversation-scoped by design).
4. **Danger zone**: clear conversation (wipes history, keeps settings).
5. **About**: version, links, the trust blurb from index.html.

API keys never leave the iframe origin (localStorage, per D-005/P3);
the page context never sees them.

## D-024 — Panel size + markdown rendering (accepted; implemented 2026-12-16)

- **Panel size**: default grows from 380×520 to **480×680**; explicit
  drag-resize handle on the top-left corner deferred ("later if asked"
  stays true). Bookmarklet frame/popup open sizes follow suit.
- **Markdown**: hand-rolled minimal renderer in app.html, **no
  dependencies** (keeps the bookmarklet surface small and CSP-friendly —
  no eval, no external scripts). Escape-first (all HTML escaped), then
  a small pass over: fenced code blocks, inline code, bold, italic,
  links (http/https only, `target=_blank rel=noopener`), unordered/
  ordered lists, headings. Applied to **assistant messages only** —
  user messages render as plain escaped text, tool results stay in
  monospace detail blocks. Deltas re-render the in-flight message
  (throttled) or accumulate then render on `message`.

## D-025 — Multiple conversations: Conversation objects, localStorage store, cross-tab locks, unload guard (accepted — design signed off 2026-12-16, testable against the fake endpoint; implementation lands in P3)

Amends D-002/D-010 (API) and D-003 (events); implements D-005's
per-conversation keying. P3 scope, but the API shape is decided here
because it touches everything.

### API: `send()` moves from the Agent to a Conversation

```js
const agent = AgentWeb.start({ onEvent, systemPrompt?, tools?, config?, pageUrl? });
agent.conversations();            // Promise<Meta[]> — id, title, updatedAt, status, hostUrl
agent.createConversation({title?}); // → Conversation
agent.openConversation(id);         // → Conversation (throws if unknown)
agent.active;                       // current Conversation | null

// Conversation:
conv.send(text);     // Promise — resolves at turn end; refuses if running or locked elsewhere
conv.stop();
conv.reply(id, allow);
conv.messages();     // persisted history
conv.rename(t); conv.clear(); conv.delete();
```

`agent` brokers Conversations (owns the wasm state machines, tool
registry, provider); everything turn-scoped lives on the Conversation.
Still one event channel (D-003 amended): **every event gains a
`conversation` id**; the panel filters by the active one.

### Storage (iframe-origin localStorage, per D-005)

- `agent-web:index` — ordered id list (updatedAt desc), capped at 50
  conversations; oldest *idle* one evicted past the cap.
- `agent-web:conv:<id>` — `{id, title, hostUrl, createdAt, updatedAt,
  messages[]}`, capped at 200 messages (oldest trimmed). localStorage
  is ~5 MB; these caps keep it honest.
- **Per-message origin metadata**: every message carries
  `{origin, at}` — the page origin it ran on (`https://meshllm.cloud`,
  …, or `standalone`). The conversation view groups consecutive
  messages by origin and renders a subtle divider where the origin
  changes ("— continued from github.com —"), so a chat that spans
  pages reads honestly inline instead of relying on a conversation-level
  badge. `hostUrl` stays as "opened on" reference metadata.
- **Lockfile**: `agent-web:lock:<id>` — *presence means busy*. Written
  when a turn starts (`{tab, at, hostUrl}`), heartbeated every ~5 s,
  deleted at turn end / `pagehide`. **All** readers — other tabs via
  `storage` events, and the *same* tab's own UI and send path — derive
  busy state from the lockfile, not from in-memory flags, so a reloaded
  panel or a second view stays consistent. Stale after ~15 s without a
  heartbeat = the crash backstop (a crashed tab's lockfile is ignored).
- Titles: auto-set from the first user message (~40 chars) unless given.

### Cross-tab: running = locked = visible

localStorage is shared across same-origin tabs and fires `storage`
events in the *other* tabs — that's the sync mechanism, no server.
A conversation whose lockfile is live shows as **busy** everywhere:
spinner in the list, send disabled, `conv.send()` rejects with a
`locked` error (which tab it's running in is in the lockfile). Tab
identity = random per-tab id.

### Cross-page continuation is a feature (not blocked)

A conversation records the `hostUrl` it was created on, but that is
**reference metadata, not a binding**: any tab of our origin may
continue it, and the tools offered are whatever the *current* page's
bridge provides. The point: continuing a chat while logged into another
site brings that site's credentials and tools to the conversation —
the history travels, the capabilities are local. A conversation opened
standalone gains page tools once continued from a page; a page-created
one keeps working from any page (missing tools simply aren't offered —
per-conversation toggles from D-023 intersect with the current page's
tool set). The origin dividers (above) make the page changes visible
inline; the lockfile shows where a conversation is running. The
per-conversation *lock* still applies across tabs regardless of host.

### Unload guard

While any conversation is running **in this tab**, the panel registers
a `beforeunload` handler → the browser's native "Leave site?" popup,
so a misclick doesn't kill a running turn (the wasm runtime dies with
the tab — there is no server to finish it). `pagehide` also removes
this tab's locks. Same applies in popup mode: closing the popup ends
the run, so the guard covers it.

### Where the code lives — and why the store must test without wasm

Persistence, locking, cross-tab sync and the Conversation objects are
**JS-layer** (agent-web.js + a small store module); wasm keeps the
opinionated core — per-conversation StateMachines, opened with
persisted `history` via `start()`/`openConversation()`.

Testability is a requirement, not a bonus: the store takes its storage
backend **injected** (default `localStorage`, in production), and the
interesting logic — caps, eviction, lock acquire/heartbeat/staleness,
index ordering — is pure functions of (state, now). That makes the
whole store testable in plain **node** against a Map-backed shim: no
browser, no wasm, no DOM. Wasm-side tests stay as they are (5 host
tests over the StateMachine with an in-memory store); persistence never
enters the wasm crate, so `cargo test` and `node --test` remain the two
fast loops. (Browser-level smoke tests exist per the D-019 amendment:
`make test-browser`.)

### Ordering

P2a (provider adapter) proceeds against today's single-conversation
API; the Conversation refactor lands in P3 together with the settings
view (D-023) and panel/markdown (D-024).

### Implementation (landed 2026-12-16, ahead of the P3 ordering above)

Landed early because the debugging goal (see the VFS/terminal phase)
needed conversations in place. Two deltas from the design sketch:

- **One wasm Agent, not per-conversation StateMachines.** The broker
  owns a single wasm runtime; switching conversations calls
  `Agent::loadHistory(json)` (new wasm API, paired with
  `Agent::history()`). History is the lossless `Conversation` serde
  blob (a JSON array of Messages) and is repaired on load with
  oi-kit's `fix_conversation` (D-026 reuse) — a crashed tab leaves a
  resumable record.
- **Display log vs. lossless blob.** The store keeps a capped display
  log per conversation (`{role, text, origin, at, kind}` entries,
  kind ∈ message|tool_call|tool_result|error) for the UI, stamped with
  the conversation id at the JS layer — wasm stays unaware of
  conversations. Cross-tab busy state is derived from lockfiles only
  (presence = busy, 15s staleness backstop); `beforeunload` guards a
  running turn, `pagehide` releases this tab's locks.

Tests: 7/7 cargo (incl. history round-trip + garbage rejection) and
15/15 `node --test tests/store.test.mjs`; `make test` runs both.

## D-026 — Reuse-first: agent_web is browser glue, not a reimplementation (accepted)

User direction (2026-12-16): reuse as much of the oi-kit family as
possible. This project glues oi-kit together for the browser, with a
few browser-domain tweaks (page bridge, panel UI, localStorage
persistence, CSP/popup realities). It does not reimplement agent
machinery.

Practical rule: before building feature X, check whether oi-kit already
has X — the StateMachine's middleware modules (steer, tool_approval,
subagent, max_turns, …) and the provider-types utilities (retry,
request_log, context_limit, permission) are the pattern. Survey of
what's available and what's a fit: PLAN.md §2.6. Exceptions are
browser-domain only, and each such exception should say why oi-kit
can't cover it (e.g. the page bridge, which is inherently host-side).

## D-027 — brush shell + VFS + toggleable terminal + built-in `shell` tool (accepted)

Landed 2026-12-16. The agent gets a POSIX-flavoured world: an embedded
bash-compatible shell (brush), a small virtual filesystem, a `>_`
terminal pane in the panel (toggleable, shared with the agent's own
shell session), and the first built-in agent tool — `shell`. This is
the adopted outcome of the §2.7 "shell-in-the-browser" survey and the
debugging goal ("see the world of the agent without hunting through
browser storage").

### Decisions

- **brush-core bundled directly into the wasm** (user delegated the
  bundling question). brush-core 0.6 is CI-proven on
  wasm32-unknown-unknown with empty default features; jco/wasm-component
  embedding was rejected as unnecessary indirection, and unkernel stays
  pinned as a future option for real distro binaries. Cost measured:
  wasm grew 2,190,361 → 3,769,555 bytes (+1.58 MB, +72%) — accepted for
  now; revisit with uutils-style trimming or OPFS if it bites.
- **The VFS is in Rust, not JS** (`glue/vfs.rs`, pure Rust + serde,
  host-tested). brush builtins need Rust-side access, builtin state
  bounds (Clone + Send + Sync) conflict with `js_sys` objects, and
  `Registration::of` is const — a JS VFS cannot serve the builtins.
- **Persistence: one JSON blob in localStorage under `agent-web:vfs`**,
  a separate key from the conversation/lock keys (D-025) so a corrupted
  or `rm -rf`'d VFS can never take conversations down with it — this is
  the §2.7(c) "protected files" concern resolved structurally. Caps:
  64 files, 512 KB total. Loaded at `ShellSession::new`, saved after
  every command.
- **Builtins reach the VFS via a thread_local slot** (brush's
  BuiltinStates is pub(crate) and cannot be pre-seeded; one shell per
  thread keeps this sound, and libtest's thread-per-test isolation
  makes it testable).
- **No file redirection (`>`) on wasm.** brush's interpreter calls
  `std::fs` directly for redirection; there is no hook without forking
  brush. The `write` builtin compensates (`write notes.txt hello
  world`), and the system prompt tells the agent so. Known limitation;
  unkernel/jco remain the future paths to real redirection.
- **Pipes between builtins work** because `cat` reads stdin when given
  no paths (brush delivers piped data via stdin, not args).
- **`source` runs scripts from the VFS** via a reentrant
  `shell.run_string` on a cloned `ExecutionParameters` — verified
  working, which is the seed for "scripts as tools" (§2.7).
- **The `shell` tool is always registered unless a host page tool is
  named `shell`** — the host wins, since oi-kit bails on duplicate tool
  names. No confirm gate: the tool only touches the VFS, never the page
  or the network. It mirrors PageTools' emission of `tool_call` /
  `tool_result` events so the UI log shows the agent's shell activity.
- **brush's own cwd is never touched** (`Shell::set_working_dir` uses
  `std::fs::metadata` — wasm-hostile). The VFS tracks cwd; `cd`/`pwd`
  are builtins over it.
- **One tokio current-thread runtime per ShellSession**, `block_on` per
  command (brush-shell's own entry-point precedent); `enable_all()` is
  safe on wasm (its cfg-gated internals are no-ops there). An
  AtomicBool busy guard refuses nested commands.
- **Terminal pane**: `>_` toggle button in the header; commands run
  through `broker.shell()` → the same `ShellSession` the agent's tool
  drives, so files written by one are visible to the other. History via
  Arrow-up/down. No new JS files, no new node tests — the pane is thin
  glue over an API that is covered by cargo tests.

### Implementation notes

- `glue/vfs.rs` (~370 lines): BTreeMap files + BTreeSet dirs + cwd,
  path normalization (collapses `.`/`..`), auto-mkdir parents,
  recursive remove, caps, JSON round-trip. 8 host tests.
- `glue/shell.rs` (~810 lines): CaptureStream (in-memory stdout/stderr
  implementing brush's `Stream`, incl. the unix-only fd methods as
  unsupported stubs), 10 builtins (echo, pwd, cd, ls, cat, mkdir, rm,
  write, true/false, source), ShellSession, ShellTools provider.
  8 host tests.
- Builtin errors use `brush_core::Error` as the associated type —
  `BuiltinError` has no blanket impl for `std::io::Error` (only for
  brush's own Error); io errors convert via its blanket
  `From<ErrorKind>` path.
- web-sys needs the `Storage` feature for `Window::local_storage()`;
  both `local_storage()` and `Storage::get_item()` return
  `Result<Option<T>, JsValue>` — flatten both layers.
- `Agent::shell(command)` is the new wasm API (sync; blocks on the
  session's runtime internally); output format is stdout + stderr +
  `[exit N]` when non-zero.
- Tests: 25/25 cargo (8 vfs + 8 shell + 9 lib, incl. shell-tool turn
  and host-tool-wins) and 15/15 node; `make test` runs both. Wasm
  build validated via Docker `make build` (host lacks clang; hard rule:
  no installs).

## D-028 — Making brush + tokio survive wasm32-unknown-unknown: vendored brush-core, enable_io, instantiation-time panic hook (accepted — landed 2026-12-16, f1698a4)

The D-027 shell bundled cleanly but *trapped* at runtime: every chat
send and terminal command died with Firefox's generic
"unreachable executed" (Rust panics on wasm32-unknown-unknown trap
without a message). Four stacked std-hostility landmines were found by
peeling them one at a time — each fix exposed the next. This decision
records the end state and the debugging method that found it.

### The four landmines and their fixes

1. **`std::env::current_dir()`** — brush's `Shell::new` falls back to it
   when no working dir is set; it traps on wasm. Fixed in ca706d9:
   seed `working_dir("/")` on the wasm builder chain.
2. **`std::env::vars()`** — brush's wasm env layer
   (`sys/wasm/env.rs`) calls it from `inherit_env_vars` during
   `Shell::new`; traps with "not supported on this platform". Fixed
   with `.do_not_inherit_env(true)` on the wasm builder chain — there
   is nothing to inherit in a browser anyway. (Native behaviour
   unchanged.)
3. **`std::time::Instant::now()` / `SystemTime::now()`** — two sources:
   - tokio: oi-kit unifies tokio's `time` feature into the wasm build,
     so `enable_all()` builds the time driver, whose `TimeSource::new`
     calls `Instant::now()`. Fixed: `.enable_io()` instead — IO is a
     no-op stub on wasm (cfg-gated `ParkThread`), a real driver on
     native, and we need no timers. **This amends D-027's claim that
     `enable_all()` is safe on wasm — it is not, once any dependency
     turns on tokio's `time` feature.**
   - brush: `Shell::default()` seeds a stopwatch from
     `SystemTime::now()`, and the EPOCHREALTIME/EPOCHSECONDS/SECONDS
     well-known vars call it per read. brush-core 0.6.0 is the latest
     release and upstream treats wasm32-unknown-unknown as *builds-only*
     (their wasm story is wasi). No upgrade path; `build-std`/nightly
     is blocked by the no-installs hard rule; `catch_unwind` is useless
     (the Shell never exists after the catch). **Decision: vendor
     brush-core 0.6.0 into `vendor/brush-core/` (MIT) with four
     cfg-gated patches seeded from `UNIX_EPOCH` on wasm, wired via
     `[patch.crates-io]`.** Native builds are byte-identical (all
     patches are `cfg(target_family = "wasm")`). `PATCH.md` in the
     vendor dir documents the sites, the deliberately-unpatched
     wasm-hostile sites (time builtin, prompt, history — all
     unreachable in our usage), and the refresh procedure: on any brush
     version bump, re-copy and re-apply; never `cargo update`
     brush-core without re-vendoring.
4. **The panic hook itself** — initially installed inside `start()`.
   After a wasm trap, std's panic state is *stuck* in "panicking" (the
   trap never returns to reset it), so a second `start()` on that
   thread hit `set_hook` and panicked with "cannot modify the panic
   hook from a panicking thread", masking the real message behind a
   second trap. Fixed: the hook installs via `#[wasm_bindgen(start)]`,
   which runs exactly once at module instantiation — before any of our
   code, never during a panic. The hook immediately proved its worth
   by printing the real messages for landmines 2 and 3.

Also: `ShellSession::new()` now returns `Result<Self, String>` so a
broken shell surfaces as an error message in the UI instead of a
message-less trap.

### Verification method (keep this)

**Node repro**: `static/pkg` is node-compatible (the wasm-bindgen glue
guards `typeof window === 'undefined'`). Load it with
`pkg.initSync({ module: readFileSync('.../agent_web_wasm_bg.wasm') })`
— *not* `fetch(file://…)`, which node's undici rejects — and the panic
hook prints real messages to node's console. This turned a
browser-only, message-less trap into a named panic with file:line in
seconds. `/tmp/repro_panic.mjs` exercises start() + 12 shell commands;
`/tmp/repro_turn.mjs` drives a full turn against the fake provider
(:8790). On node the provider fails with "no window" (web_sys::window()
is None) — expected; the point is that oi-kit converts the provider
error into an error message in the conversation with no panic, and the
request-construction path (chrono timestamps included) runs clean.

### Known remaining risks (not fixed here)

- **oi-kit confirm flow (corrected 2026-12-27)**: the original note
  here claimed `action_required_manager.rs` uses
  `tokio::time::timeout`/`sleep` (lines ~227/309/522/666), so a
  confirm-gated tool call would panic at *turn* time on wasm. That is
  wrong for today's reachable paths: `ActionRequiredManager` is only
  reached by MCP client elicitation (`mcp/client.rs` ~448-456, 300s
  timeout), and agent-web never wires MCP. `ToolApprovalOperation` has no
  timer and is not used yet. Host-page confirm gates (`requires_permission`
  in `bridge.rs`) use agent-web's own `Approvals` oneshot answered by
  `Approvals::reply` from the app UI — no tokio timer is involved. A node
  smoke run with a confirm-gated tool completed without panic; host test
  `confirm_gated_host_tool_uses_no_timer` guards this (driven without a
  tokio time driver). This stays a latent hazard only if a timer-using
  path such as MCP elicitation is ever wired onto wasm (keep `enable_io()`,
  do not enable tokio time). No need to disable the on-page confirm gate.
- **Pipes / command substitution** on wasm are unverified (brush
  `tokio::spawn` inside `block_on`); the node repro only exercises
  builtins. **Resolved 2026-12-27 — see the D-029 amendment:** pipes,
  here-docs, here-strings, and command substitution are verified working
  on the current wasm artifact.
- brush-on-wasm is builds-only upstream — expect more surprises; the
  node repro is the fastest way to find them.

---

## D-029 — VFS-backed file redirection: vendored `open_file` hook + `VfsStream` (accepted — landed 2026-12-17)

**Supersedes D-027's "No file redirection (`>`) on wasm" bullet** (that
history stays as written; this entry is the amendment).

The problem: after D-028, the terminal worked but redirection failed
gracefully-but-deadly — `echo hey > file.txt` → `error: failed to
redirect to /file.txt: operation not supported on this platform`. Every
brush file open funnels through `Shell::open_file`, which ends in
`std::fs::OpenOptions::open` → brush's `sys::stubs::fs` on
wasm32-unknown-unknown. D-027 had called this a known limitation with no
hook "without forking brush" — we now vendor brush-core (D-028), so the
hook exists.

**The fix, both sides:**

- **Vendored brush-core patch #5** (`vendor/brush-core/PATCH.md`): an
  `OpenHint` enum (`Read` / `Write` (default) / `Append` / `CreateNew`) —
  needed because `std::fs::OpenOptions` has no public accessors, so the
  open mode cannot be introspected — plus a `VfsOpenHook` type and a
  thread-local slot (`set_vfs_open_hook`). `open_file()` consults the
  hook after the `/dev/fd` check and **before** `options.open()`,
  receiving the **raw** (un-absolutized) path at the redirect site.
  Call sites pass a hint: interp.rs (file-redirect site — hint derived
  from `IoFileRedirectKind`; `>&file` form — absolutized path),
  execution.rs (sourcing, `Read`), history.rs (history read, `Read`).
  **Not cfg-gated**: host-testable, and with no hook registered the
  `std::fs` path runs unchanged — native behaviour is byte-identical.
- **agent-web side**: `VfsStream` (`glue/shell.rs`) — an in-memory brush
  `Stream` backed by the session's `Vfs` — registered as the hook in
  `ShellSession::new`. The closure looks the VFS up through `VFS_SLOT` at
  call time, so one registered closure is session-agnostic and always
  serves the currently-running session (multi-session-safe on one
  thread). The raw-path convention gives cwd fidelity: `Vfs::read/write`
  resolve against the VFS's *own* cwd, so `cd /tmp; echo x > f` lands in
  `/tmp/f`. History load at build time is safe: the slot is unbound then,
  the hook errors, brush swallows it.

**Deviations from real-shell semantics (all deliberate):**

- **Truncate-on-first-write, not at open** — the VFS has no truncate
  primitive, so `>` writes the whole new content (prefix dropped) on the
  first `write` call. A command that opens for writing but never writes
  (`true > f`) neither creates nor truncates. Observable behavior is the
  same for every command we run.
- **Text-only** — the VFS stores `String`; writes go through
  `String::from_utf8_lossy`. Binary redirection would corrupt.
- **`<>` (read-write) is best-effort** — mapped to the `Append` hint; the
  read side sees no data (a read stream snapshots at open, a write stream
  does not read).
- **`>&file` form is root-anchored** — that call site passes the
  absolutized path (against brush's own cwd, `/` on wasm); rare form.

**Error behavior**: a failed redirect open fails the command gracefully —
exit 1 with `error: failed to redirect to …` on stderr (brush's redirect
error reporting), no trap, no `Err` from `ShellSession::run`. Verified by
the new host test `redirect_from_missing_file_errors`.

**Out of scope**: here-docs use `sys::pipes::pipe()`, not `open_file` —
pipes/here-docs on wasm remain unverified (carried risk from D-028).
*(Superseded 2026-12-27 by the amendment below: verified working.)*

**Verification**: 5 new host tests (output redirection → VFS, append +
overwrite, `<` feeds stdin, cwd fidelity, missing-file error) — 30/30
cargo, 21/21 node. `SHELL_TOOL_DESCRIPTION` and `DEFAULT_SYSTEM_PROMPT`
updated (both previously told the agent redirection does not exist).

**Amended 2026-12-27 — pipes, here-docs, here-strings, and command
substitution verified on wasm.** A node wasm verification on the current
artifact confirmed all of these run with no traps: multi-stage pipes,
piped redirects, quoted/tab-stripped/nested here-docs, `$(...)`, backticks,
command substitution in here-docs, and exit status. This clears the carried
D-028/D-029 risks above and supersedes the "Out of scope" note. Host
regression tests in `glue/shell.rs` lock in the here-doc, here-string, and
command-substitution paths. Process substitution (`<(...)`, `>(...)`) is
unsupported or racy with our synchronous builtins and fails gracefully;
supporting it is deferred.

---

## D-030 — Page-tool approvals: verified origin + per-tool source fingerprint (accepted — landed 2026-12-27)

Concretizes D-010/D-015's "allow always" in JS only (wasm API unchanged;
oi-kit's `tool_approval`/`permission` was evaluated per D-026 and skipped
for this slice because it lives in Rust/API). The page's site identity is
the browser-verified `event.origin` from the handshake reply (only from
the expected peer and only exact http/https origins), never a page-reported
URL. Standalone/opaque/non-http(s) origins are never persisted.

- **Grant scope** = exact verified origin + tool name + deterministic
  fingerprint of the tool's source (`fingerprintSource`: sync dual-lane
  hash + length). The fingerprint is change detection, not a security
  boundary; any source edit changes it and re-prompts.
- **Storage**: versioned `agent-web:permissions` key in iframe-origin
  localStorage; corrupt/old-version/malformed data is sanitized to empty.
  Namespace/state helpers live in pure injected-storage `permissions.js`
  (node-testable). Allow-once never writes; only explicit always-allow
  does.
- **Confirm flow**: the broker retains the verified site + handshake tool
  metadata. On a `confirm` event it auto-replies `true` only when the pure
  decision matches (verified origin + retained tool name/source +
  fingerprint); otherwise it attaches site/tool metadata for the trust
  dialog (tool name, target origin, escaped `<pre>` source and args,
  Allow once / Always allow on `<origin>` / Deny). Always-allow covers any
  confirm-gated tool, not only `run_js`; it is omitted when no verified
  origin/source exists. Auto-allowed calls leave a subtle log line.
- **Revocation**: clicking the site badge opens an accessible popover
  listing current-site grants with remove buttons. Settings page remains
  deferred (D-023).
- **Reliance**: synchronous auto-reply assumes wasm registers its approval
  waiter *before* emitting `confirm` (present in `bridge.rs`; the rebuilt
  wasm static/pkg artifact must include it).

**Verification**: 12 new node tests (origin/scheme/port/subdomain
isolation, per-tool scope, source-change re-prompt, revoke, corrupt/old
storage, standalone never stored, allow-once not persisted, pure decision
helpers, write-failure state integrity) — 34/34 `node --test`.

---

## D-031 — Settings-lite: iframe-owned provider config, persistent key, apply on reload (accepted — landed 2026-12-27)

User-approved slice of the deferred D-023 settings scope: a gear button in
the `app.html` header opens an in-panel provider settings view (an overlay
in the same panel; the active conversation, log and terminal state are
untouched). No live reconfiguration: Save persists settings and shows a
clear notice (plus an optional reload button); the config is read and
passed to wasm on the next panel start/reload. User tools JSON,
per-conversation tool toggles, danger zone and About from D-023 remain
deferred.

- **Storage**: versioned `agent-web:settings` document in iframe-origin
  localStorage (`{version:1, providerId, baseUrl, model, apiKey?}`), via a
  pure injected-storage module `static/settings.js` (node-testable, same
  pattern as `permissions.js`/`store.js`). Corrupt, old-version or
  malformed docs sanitize to defaults; unknown/extra keys are dropped and
  prototype-pollution keys are ignored; storage exceptions never break
  startup (reads fall back to defaults, failed writes leave the previous
  document intact and report an error).
- **Presets** (verified 2026-12-27): Fake stays the dev default
  (`http://127.0.0.1:8790/v1`, model `fake-model`); Ollama
  (`http://127.0.0.1:11434/v1`, model blank, no key required); llama.cpp
  (`http://127.0.0.1:9931/v1`, model blank; Docker images may still use
  8080); LM Studio (`http://127.0.0.1:1234/v1`, model blank; CORS must be
  enabled in LM Studio and the port may be changed); Custom (blank
  baseUrl/model). Validation requires non-empty http/https baseUrl (no
  embedded credentials) and model before saving.
- **Key UX/semantics**: the API key persists in the same iframe-origin
  document, survives reloads, and is never rendered back into the form,
  summary, status, logs, DOM attributes, history, conversation events, or
  the host page/bridge/postMessage. A blank password input keeps the saved
  key only when the base URL (endpoint) is unchanged; changing the base URL
  never reuses the old key. An explicit “Remove saved key” option (or
  `removeKey: true`) clears it. Summaries expose presence only
  (`hasSavedKey: true/false`).
- **Persistent-key exception to D-013**: D-013 forbade the API key in
  startup options because the bookmarklet/host page historically passed
  config. In this slice the key originates only in iframe-owned settings
  and is passed directly by `agent-web.js` into wasm `start()` as
  `config.apiKey` (alongside `model`/`baseUrl`); it never travels through
  the host page, popup, bridge, tool calls, events, or history. Callers
  passing no `config` keep the previous runtime defaults. Rust contract
  (implemented in `8478011`, wasm rebuilt in `816d586`): wasm `start()`
  accepts `config: {model, baseUrl, apiKey?}`; optional apiKey,
  blank/absent = no auth, Bearer header added server-side.

**Verification**: 10 new node tests (`tests/settings.test.mjs`: presets
incl. 9931, URL/required-field validation, versioned round-trip, corrupt/
old storage, write failures, key keep/replace/remove, key-free
summaries/status, wasm config shaping, prototype pollution) — 44/44
`node --test`; syntax checks for JS and the extracted app.html module.

## D-032 — `web_fetch` bridge tool + `/skills` playbook layer (accepted — landed 2026-12-28)

Two capabilities built on existing seams, so the tool boundary stays
small and audited: no new approval surface, no runtime tool registration.

### `web_fetch` (bookmarklet `DEFAULT_TOOLS`, host-side)

- **Where it runs**: a third default page tool in `static/bookmarklet.js`,
  executed by the page bridge like `page_info`/`run_js` — NOT a shell
  builtin (brush builtins are synchronous inside the wasm shell; fetching
  is async and network-bound). The agent composes the rest via
  shell/VFS (e.g. `write notes.md < file` after a fetch).
- **Approval**: `requiresPermission: true` reuses the D-030 matrix
  verbatim — verified-origin + tool-name + source fingerprint, re-prompt
  on source change, allow-once never persists, revocation via the badge
  popover. The trust dialog shows the destination URL and the tool source
  (the args + source rendering already exists).
- **Honest CORS**: the fetch runs on the host page with
  `credentials: "include"`, so it inherits the host page's CORS policy and
  cookies. A bookmarklet cannot escape the browser sandbox: readable
  responses only where the destination allows CORS from the host origin.
  Failures return `{error, hint}` JSON naming CORS, never a stack dump.
- **Contract**: http/https only (scheme allow-list before the network);
  returns a JSON *string* (the bridge stringifies results, so the source
  must return a string, not an object): `{url, status, content_type,
  truncated, text}` where `url` is the final URL after redirects; binary
  content types return metadata only (body never read); text-like = empty
  content-type, `text/*`, or json/xml/javascript/yaml/csv/svg
  (case-insensitive); default cap 100 000 chars, hard cap 200 000,
  overridable per call via `max_chars`; non-2xx statuses are data, not
  tool errors; 60 s bridge timeout (default 30 s is tight for fetches).

### `/skills` (VFS markdown playbooks, progressive disclosure)

- **What they are**: markdown files under `/skills` in the shell VFS —
  text, not executed code, so zero new approval surface. The model reads
  a playbook with `cat skills/<file>` and writes its own with `write`.
- **Progressive disclosure**: only an index (names + one-line
  descriptions) goes into the system prompt; bodies are loaded on demand.
  `crates/agent-web-wasm/src/glue/skills.rs`: `parse_frontmatter`
  (`---` block, `name`/`description` keys only, case-insensitive, one
  quote layer stripped, malformed => absent), `index_section` (sorted,
  stem fallback for missing names, 200-char description truncation, caps
  of 24 entries / 4000 chars, an empty-state section explaining how to
  create skills), `seed_if_fresh` (writes `/skills/web-fetch.md` once,
  only when `/skills` does not exist as a directory — user deletions and
  edits are respected; idempotent).
- **Wiring**: `run_turn_inner` appends `index_section` to the (possibly
  host-replaced, D-013) system prompt every turn, rebuilt from the VFS so
  edits land on the next turn; the wasm `load_vfs` fresh path seeds
  before returning. `DEFAULT_SYSTEM_PROMPT` text is unchanged.

**Verification**: 10 new node tests (`tests/web_fetch.test.mjs`: boots
the generated bookmarklet in a stubbed `node:vm` sandbox, completes the
handshake to extract the tool set, then runs the `web_fetch` source
against a mocked fetch — scheme allow-list, credentials mode, truncation
caps incl. garbage `max_chars`, binary skip, CORS-hint shape, redirect
URL, non-2xx) — 54/54 `node --test`. 9 new Rust tests in `skills.rs`
(frontmatter parsing, index sorting/truncation/caps, seeding +
idempotence) — 55/55 `cargo test` (Docker). 2 new browser scenarios
(`web_fetch` approval-gated credentialed cross-origin fetch against a
suite fixture route that echoes Origin for credentialed CORS; skills
index asserted on the recorded provider request's system message) —
15/15 scenarios, 3 consecutive runs.

## D-033 — Linux-like shell: `grep` builtin, ephemeral `/tmp`, filename-as-skill-title (accepted — landed 2026-12-28, amends D-027/D-032)

User direction: skills should manifest like files — "the skill title is
the filename; the agent can `cat` or `grep` the files" — plus a `/tmp`
mount as session memory ("not stored, gone on reload, so the agent can
store lots of scratch data"). Three changes ride on the D-027 shell.

### `grep` — a VFS builtin, not brush coreutils

- **Why custom**: `brush-coreutils-builtins` has NO grep feature; its
  dispatch spawns `current_exe()` subprocesses (upstream admits this
  doesn't work on wasm), and uutils reads the real FS, not our VFS.
- **Implementation**: `Grep` builtin in `glue/shell.rs` over the `regex`
  crate — 1.13.2 was already in `Cargo.lock` transitively (oi-kit-agent)
  and in the offline cargo cache, so zero new vendoring. Flags
  `-i -n -c -v -r/-R`, bundleable (`-in`), stdin when no paths (pipes
  work), directories need `-r`, with several inputs every match line is
  prefixed with its filename. Exit codes follow GNU grep: 0 = match,
  1 = no match, 2 = error.
- **`/tmp` visibility**: `Vfs::files_recursive` merges the ephemeral
  tree, so `grep -r /` sees scratch files too.

### `/tmp` — ephemeral session memory inside the VFS

- **Shape**: `#[serde(skip)] tmp_files`/`tmp_dirs` maps *inside* `Vfs`
  (not a separate instance): the single cwd is preserved and
  `VfsStream`/redirection inherit the routing for free. `/tmp` is
  implicit (always exists), `ls /` always shows it, the directory itself
  is protected from `rm`, and caps bound it honestly:
  `EPHEMERAL_MAX_FILES = 1024`, `EPHEMERAL_MAX_BYTES = 256 MB`.
- **Honest bound**: "lots of scratch data" means browser/wasm RAM —
  the 256 MB cap is a guard, not a promise. Persistence is the
  `agent-web:vfs` blob; `serde(skip)` keeps `/tmp` out of it, so scratch
  is gone on reload by construction (asserted in Rust and in the
  browser suite against the live blob).
- **Routing**: `set_cwd`/`exists`/`read`/`write`/`remove`/`mkdir`/`list`
  all branch on `is_tmp`; `tmp_mkdir_parents` and `is_dir` helpers.

### Skills: the filename IS the title (amends D-032)

- `parse_frontmatter` now returns only the `description`; a legacy
  `name:` key is ignored like any other unknown key. The index title is
  always the `.md` filename stem, so a skill is found by the same name
  you `cat`/`grep` it under. The seeded `/skills/web-fetch.md` drops its
  `name:` line.

### Threading: `SessionTaskSpawner` (native test parity)

- brush's default spawner hands pipeline stages and substitutions to
  tokio's *blocking pool* on native — threads where the thread-local
  `VFS_SLOT` is unbound, so piped builtins (`cat f | grep x`) panicked
  in tests. On wasm32 brush's own sys layer keeps everything on the
  single runtime thread. A custom `TaskSpawner` (via
  `Shell::builder_with_extensions::<SessionExtensions>()`) reproduces
  the wasm behavior on every platform: native tests now exercise the
  exact threading model production uses.

**Verification**: 61/61 `cargo test` (Docker) incl. grep exit codes,
recursive multi-file labeling, `/tmp` scratch + reload-gone, and the
pipe regression. 54/54 `node --test` (bookmarklet invariants unchanged).
16/16 browser scenarios incl. the new `shell: /tmp is ephemeral scratch;
grep searches the VFS` (write→cat, `grep -r` filename prefixes, seeded
skill grep, `ls /` shows tmp, blob carries the skill but no scratch
content). `DEFAULT_SYSTEM_PROMPT` and `SHELL_TOOL_DESCRIPTION` updated
to name grep, `/tmp`, and the skills workflow.

## D-034 — Peel back to basics: per-call approvals, no custom-tool override, skills as a static mention (accepted — landed 2026-12-28, supersedes parts of D-015/D-030/D-032)

User direction after D-033: the foundation is the agent loop + the
brush shell/VFS + `/tmp`; everything layered on top of it that had not
earned its place comes off. Three cuts, one rationale — a small surface
that is fully understood beats a large surface that is mostly remembered
by nobody.

### Approvals: per-call allow/deny (slims D-030)

- **What went**: always-allow grants, the source fingerprint, the
  `agent-web:permissions` localStorage document, the revoke popover, and
  the broker's `allowAlways`/`revokePermission`/`listPermissions`.
  `static/permissions.js` shrinks to the one piece of D-030 that is
  still load-bearing: `isHttpOrigin`, the exact-origin check that makes
  the handshake's site identity verifiable (and lets the dialog name the
  site a call would run on).
- **What stayed**: the Rust `Approvals` oneshot map and the `confirm`
  event flow are untouched — they were already minimal. The dialog now
  shows tool, verified origin, description, arguments, and Allow / Deny,
  with an explicit "nothing is remembered" note. The badge popover
  became static trust-model copy.
- **Why**: grants bought convenience at the cost of a fingerprint
  scheme, a storage format, and a revoke UI — and the convenience was
  speculative: no usage data justified it. Per-call is the honest
  default; if grants return, they return as a new decision.

### Custom JS tools: off (slims D-015)

- **What went**: the `window.__agentWebTools` override in the
  bookmarklet, the `hosts` glob field on `ToolDef` (Rust + bookmarklet +
  the model-facing filter in `PageTools::tools`), `host_matches`/
  `glob_match`, and `pageUrl` from the wasm `start()` options (its only
  consumer was hosts filtering).
- **What stayed**: the bridge protocol, `requiresPermission`, timeouts,
  and the fixed built-in trio (`page_info`, `run_js`, `web_fetch`) —
  the agent's only eyes and hands on the host page. The tool set is now
  exactly `DEFAULT_TOOLS`; "custom tools" as a user-facing mechanism is
  parked, not forbidden — a future decision can re-open it.

### Skills: a static mention, not a layer (slims D-032)

- **What went**: `glue/skills.rs` (frontmatter parsing, the per-turn
  index section, the seeded `/skills/web-fetch.md`), the seed call in
  `load_vfs`, and the per-turn system-prompt composition.
- **What stayed**: one sentence in `DEFAULT_SYSTEM_PROMPT` — playbooks
  *may* live in `/skills`, read them with `cat`, search with `grep -r`,
  write with `write`. `/skills` is an ordinary VFS directory: the first
  `write` creates it (parent dirs auto-created), and everything else
  about it is plain shell. The filename-as-title idea (D-033) survives
  implicitly — there is no title machinery left to be wrong.
- **Why**: the index duplicated what `grep -r /skills` already does,
  and the seed was the only thing making `/skills` exist. A static
  mention tells the agent to look; the shell does the rest. A stretch
  goal (richer skills UX) can be re-added later on top of the same
  directory.

**Verification**: 50/50 `cargo test` (Docker; the removed skills/hosts
tests accounted for the delta from 61). 43/43 `node --test`
(permissions suite reduced to `isHttpOrigin`). 13/13 browser scenarios —
the skills scenario now asserts the static mention on the recorded
system prompt (and the absence of an index), the approvals scenarios
shrank to Deny / Allow-re-asks, and the `/tmp` scenario writes its own
`/skills/mine.md` (one-input `grep -r` prints no filename prefix,
GNU-style — the assertion follows suit).

## D-035 — Event-loop shell: async run() core, RunGuard cleanup, cfg-gated task spawner (accepted — landed 2026-12-28, b56a73d, amends D-027/D-028)

D-028's synchronous shell — `block_on` inside a wasm call — was a
pragmatic wasm-compat choice, not an intended ideal. It parks the
calling thread for the whole command, which is fine for `cat`/`ls` but
fatal the moment a command has to wait on the user: a `run_js` approval
dialog would park the thread, the browser event loop never runs, the
click never arrives, deadlock. D-036's `run_js` builtin made that moment
arrive, so the execution model changed.

### Decision

- `ShellSession::run` is `async` on both platforms. Native keeps a sync
  wrapper (`run_blocking` = `rt.block_on(run(...))`) for tests; wasm
  awaits `run` from event-loop tasks, and `Agent::shell` returns a
  `js_sys::Promise` (same pattern as `send`), so the JS broker needs no
  change.
- `SessionTaskSpawner` is cfg-gated. brush-core spawns tasks for
  pipelines, command substitution, and subshells; wasm hands them to
  `wasm_bindgen_futures::spawn_local` (the browser event loop drives
  them) and bridges results back through a tokio oneshot —
  `TaskHandle::from_future` requires `Send + Sync`, which the oneshot
  receiver satisfies. Native keeps `tokio::spawn`. brush's `TaskSpawner`
  docs explicitly endorse the host-driven-spawner pattern.
- A `RunGuard` whose `Drop` clears the busy flag, unbinds the VFS slot,
  and saves the VFS. Unlike `block_on`, an async future can be dropped
  mid-await (cancellation), so cleanup has to live in `Drop`, not after
  the call.
- `ShellSession::new` on wasm builds a short-lived current-thread tokio
  runtime solely to drive `builder.build().await` (which never spawns
  through the spawner), then drops it; native keeps the runtime for
  `run_blocking`.

### Consequences

- Approvals — and any future user-in-the-loop command — work without
  deadlock: every `.await` yields to the browser event loop.
- Canceling mid-command is safe: the guard cleans up on drop. Known edge
  (documented, accepted for MVP): tasks orphaned by a cancel can panic
  on the cleared VFS slot.
- The busy flag still rejects nesting; one shell per thread remains the
  invariant the thread-local slots rely on.

**Verification**: 57/57 `cargo test` (Docker), including the approval
flow, the help system, and cancellation cleanup.

## D-036 — `run_js` builtin: per-call approval, Unix-style args; `--help`/`help` for every builtin (accepted — landed 2026-12-28, b56a73d)

The page tools (`page_info`, `run_js`, `web_fetch`) were reachable only
as agent tools; the shell could not reach the page. The user wanted
`run_js` as a shell builtin with node/python-style semantics. The two
landed together because the builtin needs D-035's event loop (it waits
on an approval) and the help system makes its Unix-style args
discoverable.

### `run_js`: a shell builtin, not just an agent tool

- Unix-style args: `run_js -c '<code>'` for a snippet, `run_js <file>`
  reads from the VFS, `run_js` with no args reads stdin (pipe, heredoc,
  redirect); `--help`/`-h` for usage.
- Per-call approval (D-034): the builtin emits the same `confirm` event
  and waits on the same `Approvals` oneshot map as page tools — nothing
  remembered; a denied or failed call lands on stderr with a non-zero
  exit.
- Page access reaches the builtin through a thread-local `PAGE_SLOT`
  (`Bridge` + `Approvals` + the emit listener): brush builds builtins
  with const `Registration::of` and keeps `BuiltinStates` private, so a
  slot bound for the duration of a command is the only seam — the same
  pattern the VFS already uses.
- Dispatch goes through `Bridge::call_tool("run_js", ...)`, exactly like
  the agent-tool path; the result lands on stdout, failures on stderr.

### Help: one usage table, three surfaces

- A static `BUILTIN_USAGE` table feeds brush's `Registration::content`,
  the `help` builtin (list-all or one), and `--help`/`-h` (brush's
  `UsageError::help` → stdout, exit 2). The three surfaces cannot drift
  apart because they read one table.
- `help` with no args lists every builtin with its one-line usage.

**Verification**: 57/57 `cargo test` (Docker), including the approval
flow (allow / deny / usage-errors), file/stdin code gathering, help
output, and cancellation cleanup.

## D-037 — GUI rebuild: three tabs, console sessions over one shared shell (accepted — landed 2026-12-29, 5d77bbb + 7cf1e6e)

The single-column layout (header buttons + `#convpanel` dropdown +
`#settingsview` overlay + `#term` pane) had outgrown itself: three
distinct workspaces (chat, shell, settings) competing for one narrow
column. The rebuild restructures `static/app.html` around a tab bar —
`[agent] [shell] [settings]` — where every tab is a sidebar plus a main
panel. No Rust changes: the agent tab reuses the conversation APIs, the
settings tab reuses the D-031 settings model, and the shell tab reuses
the existing `Broker.shell()` path.

### Layout

- Tab bar across the top (`#tabs`, ARIA tablist with roving focus);
  each tab is a `role=tabpanel` page with a 220px sidebar and a main
  panel. Pages are only hidden on switch — no state is lost.
- Agent tab: conversation list sidebar (new/delete, busy dot, relative
  time) + chat main panel. The `#convs` dropdown is gone.
- Settings tab: category sidebar (`provider` + `about` stub — the list
  is the extension point for future groups) + the provider form.
  Settings are a tab now, not a `#settings-toggle` overlay.
- The header keeps only the site badge, status dot, and stop button.

### Shell tab: independent consoles, one shared system

A "session" in the sidebar is a console **view**, not an isolated shell:
its own scrollback and input history, over the one brush session and the
one VFS the agent also uses — Linux-style, one shell system for humans
and agents, like separate terminal windows on one machine. Consequences:

- What a console writes, the agent's shell sees (and vice versa) — the
  smoke suite pins this both ways.
- The session list persists (`agent-web:shell-sessions`, namespaced per
  the isolation contract); transcripts stay session-only, like the old
  `#term` pane. The files survive (VFS persistence); the shell's
  in-memory state (cwd, env) does not.
- Closing a console removes only its scrollback — the shell and its
  files stay.
- Independent per-session sandboxes were considered and deferred: they
  would need a Rust-side change (per-session ShellSession), and the
  shared model is what the current single-session invariant (D-027/D-035)
  supports. Revisit only if a real use case appears.

### Markdown extraction

`renderMarkdown`/`esc` move from the inline script into
`static/markdown.js` with 15 node tests pinning the escape-first
guarantee (only the renderer's own tags can appear) and each markup
pass. Hardening found while extracting: NUL bytes are stripped from
input, so a literal `\u0000B<n>\u0000` cannot impersonate a
fenced-code placeholder.

**Verification**: 58/58 node tests, 15/15 browser scenarios — including
two new ones: settings category switching, and independent consoles over
one shared shell + VFS.

## D-038 — Pass-3 fixes: storage degrades gracefully, sidebar is keyboard-operable (accepted — landed 2026-12-29, c22654d)

The pass-3 blind review (focused on the D-037 GUI) found 0 critical,
4 major. All four live in two clusters — storage error handling and
sidebar accessibility — and all four are fixed here. The review
otherwise confirmed the renderer XSS-safe, key handling careful,
settings.js exemplary, and the Rust glue clean, so the fixes stay
surgical and do not touch verified-good code.

### Storage never breaks control flow (M1/M2)

- `Store` is now always constructible: `globalThis.localStorage` is
  guarded (reading it throws when cookies are blocked or in sandboxed
  iframes without allow-same-origin), and when it is unavailable the
  store falls back to an in-memory shim with `ephemeral: true`. The UI
  announces session-only mode at boot instead of dying silently.
- `#write`/`#delete` catch failures (quota exceeded, blocked storage)
  and record them in `lastWriteError` — a leaked lock or a skipped
  `finally` is worse than a lost write. `send()` moves every
  post-lock operation inside the try and guards `setHistory` in the
  finally: the lock is always released, and a completed turn is never
  misreported as failed. The UI surfaces each write failure exactly
  once (`surfaceWriteError` after send/delete).

### #reindex reads each blob once (M3)

The sort comparator and the eviction pass each re-read every
conversation blob through the full-blob reader — ~2·n·log n parses of
the lossless `history` per reindex. A per-call memo makes it n reads
(plus n in `list()`'s meta loop): O(n), and the cache cannot go stale
across tabs because it lives and dies within one call.

### Sidebar is keyboard-operable (M4)

Conversation and console items become `role=button` + `tabindex=0`,
open on Enter/Space (the keydown is guarded to the item itself, so the
nested delete button's own Enter/Space doesn't double-fire), get a
`:focus-visible` ring, and carry aria-labels. Chat and shell inputs
get aria-labels; `#status` becomes a polite live region.

### Minor items taken along

- `Broker.stop()` cancels through the wasm runtime, not `active` —
  Stop still works when the active conversation was deleted mid-turn
  (m2).
- `tool_call` args truncate at 2000 chars like `tool_result` (m7).
- Clicking a conversation while busy explains itself instead of being
  a silent no-op (m8).

Deferred as invasive or intentional: the exit heuristic, tool-call
timeout/cancel, `tool:result` origin check, settings dirty-state,
custom confirm dialogs, and the double-start guard.

**Verification**: 3 new store tests pin the write-failure contract, the
ephemeral fallback, and the reindex read count (≤2n conv reads per
`list()`). 61/61 node tests, 15/15 browser scenarios.
