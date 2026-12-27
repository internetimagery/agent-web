// agent-web.js — loader + conversation broker for the agent runtime.
// The ONLY module the harness (and, indirectly, the bookmarklet) needs to
// know about. Exposes:
//
//   AgentWeb.start({ onEvent, config? }) -> Promise<broker>
//     config is the optional D-013 bag { model, baseUrl, apiKey? } (D-031:
//     loaded from iframe-owned settings; the key goes straight to wasm
//     start(), never through the host page/bridge/events/history).
//     broker.conversations();        // Meta[] — id, title, busy, updatedAt…
//     broker.createConversation({title?});  // → Conversation (sync)
//     broker.openConversation(id);   // Promise<Conversation>
//     broker.active;                 // current Conversation | null
//     broker.shell(command);         // Promise<string> — D-027: run a
//                                    // command in the agent's shell (VFS)
//     broker.siteOrigin;             // D-030: verified http(s) site or null
//     broker.allowAlways(toolName);  // grant | null for current site
//     broker.revokePermission(toolName);
//     broker.listPermissions();      // current-site grants
//
//   Conversation (D-025: send/stop/reply live HERE, not on the broker):
//     conv.send(text);  // Promise — refuses when running or locked elsewhere
//     conv.stop(); conv.reply(id, allow);
//     conv.messages(); conv.rename(t); conv.clear(); conv.delete();
//
// Every event forwarded to onEvent gains a `conversation` id (D-003
// amended by D-025); the panel filters/renders by the active one.
//
// Persistence (D-025): conversations, messages and cross-tab locks live
// in the iframe-origin localStorage via store.js (injected backend, pure
// policy). The wasm runtime keeps the lossless conversation blob per
// conversation (`history`) and restores it on open via loadHistory().
//
// The wasm glue lives in static/pkg/ (committed build artifact, D-014)
// and is loaded lazily on first use, so nothing is fetched until the
// user actually asks for the agent.
//
// Before starting, this module performs the D-015 handshake with the host
// page: if we are the bookmarklet's iframe, the page answers `hello` with
// its URL and its tool set. D-030: the handshake is verified by expected
// source + browser event.origin (exact http/https only); that origin is
// the site identity for permissions. Standalone (opened directly, no
// bridge), the handshake times out and the agent runs with no page tools.

import init, { start as wasmStart } from "./pkg/agent_web_wasm.js";
import { Store, autoTitle, LIMITS } from "./store.js";
import { Permissions, decideConfirm, isHttpOrigin } from "./permissions.js";
import { buildWasmConfig } from "./settings.js";

const HELLO_TIMEOUT_MS = 1500;

let ready = null;
let broker = null;

// Who answers the handshake? Framed by the bookmarklet: window.parent.
// Opened as a popup (CSP-blocked iframe fallback): window.opener.
// Standalone: nobody.
function peer() {
  if (window.parent !== window) return window.parent;
  if (window.opener && window.opener !== window) return window.opener;
  return null;
}

// Ask the host page for { url, origin, tools }. Resolves null when there
// is no bridge to answer (standalone use). D-030: the site identity is the
// browser-verified event.origin from the expected peer, http/https only;
// the page-reported URL is display/context metadata and never grants a
// permission scope.
function handshake() {
  return new Promise((resolve) => {
    const target = peer();
    if (!target) {
      resolve(null);
      return;
    }
    let done = false;
    let timer = null;
    const finish = (info) => {
      if (done) return;
      done = true;
      clearTimeout(timer);
      window.removeEventListener("message", onAck);
      resolve(info);
    };
    function onAck(event) {
      if (event.source !== target) return;
      if (!isHttpOrigin(event.origin)) return;
      const msg = event.data;
      if (!msg || msg.source !== "agent-web-page" || msg.kind !== "hello-ack") return;
      finish({
        url: typeof msg.url === "string" ? msg.url : event.origin,
        origin: event.origin,
        tools: Array.isArray(msg.tools) ? msg.tools : [],
      });
    }
    timer = setTimeout(() => finish(null), HELLO_TIMEOUT_MS);
    window.addEventListener("message", onAck);
    try {
      target.postMessage({ source: "agent-web", kind: "hello" }, "*");
    } catch {
      finish(null);
    }
  });
}

// Eager, memoized handshake: runs at module load so the page-side bridge
// learns about us immediately (the bookmarklet uses the hello to detect
// CSP-blocked iframes) and the UI can show its context badge before the
// first message. start() awaits the same promise.
const connected = (() => {
  const framed = !!peer();
  const p = handshake();
  p.then((page) => {
    // Only announce when there *is* a bridge to talk to: standalone stays
    // silent so the UI keeps its "standalone" badge (null detail would
    // mean "framed but the handshake timed out" → "no host page").
    if (framed) window.dispatchEvent(new CustomEvent("agent-web:connected", { detail: page }));
  });
  return p;
})();

/// One conversation: the turn-scoped surface (D-025). The broker owns the
/// wasm runtime; the Conversation owns the lock/heartbeat lifecycle of a
/// turn and the persisted record in store.js.
export class Conversation {
  constructor(owner, meta) {
    this.owner = owner;
    this.meta = meta;
    this.heartbeat = null;
  }

  get id() {
    return this.meta.id;
  }

  /// The persisted display log: [{role, text, origin, at, kind}, …].
  messages() {
    return this.owner.store.get(this.id)?.messages ?? [];
  }

  /// Fresh metadata (busy state included) from the store.
  info() {
    return this.owner.store.list().find((m) => m.id === this.id) ?? this.meta;
  }

  /// Run one turn. Refuses when this tab is mid-turn or another tab holds
  /// the lockfile (D-025: presence means busy, derived from the store —
  /// never from in-memory flags).
  async send(text) {
    const owner = this.owner;
    owner.assertIdle();
    await owner.ensureWasm();
    const lock = owner.store.acquireLock(this.id, owner.pageUrl);
    if (!lock.ok) {
      throw new Error(`locked:${lock.lock.tab}`); // running in another tab
    }
    // Auto-title from the first user message (D-025), unless one was given.
    if (!owner.store.get(this.id)?.title) {
      owner.store.rename(this.id, autoTitle(text));
    }
    owner.store.append(this.id, { role: "user", text, origin: owner.origin, kind: "message" });
    owner.running = true;
    owner.notify();
    this.heartbeat = setInterval(() => owner.store.heartbeat(this.id), LIMITS.heartbeatMs);
    try {
      await owner.wasm.send(text);
    } finally {
      clearInterval(this.heartbeat);
      owner.running = false;
      // Persist the lossless wasm blob + release, even on turn_error or
      // stop: a partial turn stays resumable (fix_conversation repairs it
      // on the next open).
      owner.store.setHistory(this.id, owner.wasm.history());
      owner.store.releaseLock(this.id);
      owner.notify();
    }
  }

  stop() {
    this.owner.wasm?.stop();
  }

  reply(id, allow) {
    this.owner.wasm?.reply(id, allow);
  }

  rename(title) {
    this.owner.store.rename(this.id, title);
    this.owner.notify();
  }

  /// Wipe the display log and the wasm history, keep the conversation.
  clear() {
    this.owner.store.clear(this.id);
    if (this.owner.wasm && !this.owner.running) {
      try {
        this.owner.wasm.loadHistory("[]");
      } catch {
        /* busy: the next open reloads anyway */
      }
    }
    this.owner.notify();
  }

  delete() {
    this.owner.store.remove(this.id);
    if (this.owner.active === this) this.owner.active = null;
    this.owner.notify();
  }
}

/// The broker: owns the wasm runtime, the store, and the active
/// conversation. `agent` in D-025 terms.
class Broker {
  // D-031: normalized wasm config (model/baseUrl/apiKey?) captured at
  // startup; private so the key is never exposed on the broker surface.
  #wasmConfig;

  constructor(onEvent, config) {
    this.onEvent = onEvent;
    this.store = new Store();
    this.permissions = new Permissions();
    this.#wasmConfig = buildWasmConfig(config);
    this.wasm = null;
    this.active = null;
    this.running = false;
    this.pageUrl = null;
    // D-030: verified site origin from the handshake (http/https) or null.
    // `origin` is the message/log label: verified origin or "standalone".
    this.siteOrigin = null;
    this.origin = "standalone";
    this.tools = [];
    this.toolsByName = new Map();
    // Adopt handshake metadata as soon as it lands, independent of wasm
    // init, so the badge/popover helpers see the retained site + tools.
    connected.then((page) => this.adoptPage(page));
    // Cross-tab sync: any lockfile change re-renders the UI (busy dots).
    this.store.onStorage(() => this.notify());
    // Unload guard (D-025): a running turn dies with the tab — there is
    // no server to finish it — so ask before leaving, like an unfinished
    // form. pagehide drops this tab's locks (crash backstop: staleness).
    window.addEventListener("beforeunload", (e) => {
      if (this.store.hasOwnLock()) {
        e.preventDefault();
        e.returnValue = "";
      }
    });
    window.addEventListener("pagehide", () => this.store.releaseAllMine());
  }

  /// Retain the verified handshake site + tool metadata (D-030). Tool
  /// definitions stay keyed by name so confirms can show their source and
  /// always-allow can fingerprint it.
  adoptPage(page) {
    this.pageUrl = page ? page.url : null;
    this.siteOrigin = page && isHttpOrigin(page.origin) ? page.origin : null;
    this.origin = this.siteOrigin || "standalone";
    const tools = page && Array.isArray(page.tools) ? page.tools : [];
    this.tools = tools.filter(
      (t) => t && typeof t === "object" && typeof t.name === "string" && t.name,
    );
    this.toolsByName = new Map();
    for (const tool of this.tools) this.toolsByName.set(tool.name, tool);
  }

  /// Tell the UI the store changed (conversation list, busy state).
  notify() {
    window.dispatchEvent(new CustomEvent("agent-web:store"));
  }

  assertIdle() {
    if (this.running) throw new Error("a turn is already running in this tab");
  }

  // -- site permissions (D-030) ---------------------------------------------

  /// Always-allow `toolName` on the current verified site, using the
  /// retained handshake source. Null when standalone/unverified/unknown.
  allowAlways(toolName) {
    const tool = this.toolsByName.get(toolName);
    if (!this.siteOrigin || !tool) return null;
    if (typeof tool.source !== "string" || tool.source.length === 0) return null;
    return this.permissions.allowAlways(this.siteOrigin, tool.name, tool.source);
  }

  /// Revoke `toolName` on the current verified site.
  revokePermission(toolName) {
    if (!this.siteOrigin) return false;
    return this.permissions.revoke(this.siteOrigin, toolName);
  }

  /// Current verified site's stored always-allow grants.
  listPermissions() {
    return this.siteOrigin ? this.permissions.list(this.siteOrigin) : [];
  }

  /// Lazy wasm init: nothing is fetched until the first conversation use.
  async ensureWasm() {
    if (this.wasm) return;
    if (!ready) ready = init();
    await ready;
    const page = await connected;
    this.adoptPage(page);
    const options = {
      onEvent: (json) => this.handleEvent(json),
      pageUrl: page ? page.url : undefined,
      tools: page && page.tools.length ? page.tools : undefined,
    };
    // D-031: pass provider config only when configured. No config argument
    // keeps the runtime defaults untouched (fake provider, D-022).
    if (this.#wasmConfig) options.config = this.#wasmConfig;
    this.wasm = wasmStart(options);
  }

  /// Stamp events with the conversation id (D-025 amends D-003), grow the
  /// persisted display log, and auto-answer `confirm` when D-030's saved
  /// rule matches (otherwise expose tool/site metadata for the dialog).
  handleEvent(json) {
    let ev = null;
    try {
      ev = JSON.parse(json);
    } catch {
      ev = null;
    }
    if (!ev || typeof ev !== "object" || Array.isArray(ev)) {
      this.onEvent(json);
      return;
    }
    const active = this.active;
    const id = active ? active.id : null;
    if (id) ev.conversation = id;
    const origin = this.origin;

    if (ev.type === "confirm") {
      const tool = this.toolsByName.get(ev.name) || null;
      const decision = decideConfirm({
        origin: this.siteOrigin,
        tool,
        state: this.permissions.snapshot(),
      });
      if (decision.autoAllow) {
        this.wasm?.reply(ev.id, true);
        ev.autoAllowed = true;
        ev.site = this.siteOrigin;
        if (id) {
          this.store.append(id, {
            role: "system",
            text: `auto-allowed ${ev.name} on ${this.siteOrigin}`,
            origin,
            kind: "auto_allow",
          });
        }
        this.onEvent(JSON.stringify(ev));
        return;
      }
      // Not auto-allowed: give the UI the verified site + retained tool
      // source for the trust dialog (nulls disable always-allow).
      ev.site = this.siteOrigin;
      ev.tool = tool
        ? {
            name: tool.name,
            source: typeof tool.source === "string" ? tool.source : null,
            description: typeof tool.description === "string" ? tool.description : "",
            requiresPermission: !!tool.requiresPermission,
          }
        : null;
    }

    if (id) {
      switch (ev.type) {
        case "message":
          this.store.append(id, { role: ev.role, text: ev.text, origin, kind: "message" });
          break;
        case "tool_call":
          this.store.append(id, { role: "tool", text: `${ev.name}(${JSON.stringify(ev.args ?? {})})`, origin, kind: "tool_call" });
          break;
        case "tool_result":
          this.store.append(id, { role: "tool", text: String(ev.result ?? "").slice(0, 2000), origin, kind: "tool_result" });
          break;
        case "turn_error":
          this.store.append(id, { role: "error", text: String(ev.error ?? "error"), origin, kind: "error" });
          break;
        default:
          break;
      }
    }
    this.onEvent(JSON.stringify(ev));
  }

  conversations() {
    return this.store.list();
  }

  createConversation({ title } = {}) {
    this.assertIdle();
    const conv = this.store.create({ title: title || "", hostUrl: this.pageUrl });
    const conversation = new Conversation(this, conv);
    this.active = conversation;
    if (this.wasm) {
      try {
        this.wasm.loadHistory("[]");
      } catch {
        /* busy: irrelevant for a fresh conversation */
      }
    }
    this.notify();
    return conversation;
  }

  async openConversation(id) {
    this.assertIdle();
    const conv = this.store.get(id);
    if (!conv) throw new Error("unknown conversation");
    const conversation = new Conversation(this, conv);
    this.active = conversation;
    await this.ensureWasm();
    this.wasm.loadHistory(this.store.getHistory(id));
    this.notify();
    return conversation;
  }

  /// D-027: run a command in the agent's in-browser shell (brush + VFS).
  /// The terminal pane uses this; the agent's `shell` tool drives the same
  /// session, so files written by one are visible to the other.
  async shell(command) {
    await this.ensureWasm();
    return this.wasm.shell(command);
  }
}

export async function start({ onEvent, config } = {}) {
  if (!ready) ready = init();
  await ready;
  broker = new Broker(onEvent, config);
  return broker;
}

export function stop() {
  broker?.wasm?.stop();
}

window.AgentWeb = { start, stop };