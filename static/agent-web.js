// agent-web.js — loader for the agent runtime. The ONLY module the harness
// (and, indirectly, the bookmarklet) needs to know about. Exposes:
//
//   AgentWeb.start({ onEvent }) -> Promise<agent>
//     agent.send(text): Promise  — run one turn
//     agent.stop()               — cancel the running turn
//     agent.reply(id, allow)     — answer a `confirm` event
//
// The wasm glue lives in static/pkg/ (committed build artifact, D-014)
// and is loaded lazily on first start(), so nothing is fetched until the
// user actually asks for the agent.
//
// Before starting, this module performs the D-015 handshake with the host
// page: if we are the bookmarklet's iframe, the page answers `hello` with
// its URL and its tool set. Standalone (opened directly, no bridge), the
// handshake times out and the agent runs with no page tools.

import init, { start as wasmStart } from "./pkg/agent_web_wasm.js";

const HELLO_TIMEOUT_MS = 1500;

let ready = null;
let agent = null;

// Ask the host page for { url, tools }. Resolves null when there is no
// bridge to answer (standalone use).
function handshake() {
  return new Promise((resolve) => {
    let done = false;
    const finish = (info) => {
      if (!done) {
        done = true;
        resolve(info);
      }
    };
    // Standalone: window.parent is ourselves; nobody will answer.
    if (window.parent === window) {
      finish(null);
      return;
    }
    const timer = setTimeout(() => finish(null), HELLO_TIMEOUT_MS);
    window.addEventListener("message", function onAck(event) {
      const msg = event.data;
      if (!msg || msg.source !== "agent-web-page" || msg.kind !== "hello-ack") return;
      clearTimeout(timer);
      window.removeEventListener("message", onAck);
      finish({ url: msg.url, tools: msg.tools || [] });
    });
    try {
      window.parent.postMessage({ source: "agent-web", kind: "hello" }, "*");
    } catch {
      clearTimeout(timer);
      finish(null);
    }
  });
}

export async function start({ onEvent }) {
  if (!ready) ready = init();
  await ready;
  if (agent) agent.stop();
  const page = await handshake();
  // Let the UI show where the agent is running (host page or standalone)
  // without widening the wasm API: detail = { url, tools } | null.
  window.dispatchEvent(new CustomEvent("agent-web:connected", { detail: page }));
  agent = wasmStart({
    onEvent,
    pageUrl: page ? page.url : undefined,
    tools: page && page.tools.length ? page.tools : undefined,
  });
  return agent;
}

export function stop() {
  agent?.stop();
  agent = null;
}

window.AgentWeb = { start, stop };