// bookmarklet.js — source for the agent-web bookmarklet.
//
// To install: open the deployed site (e.g. http://localhost:8787) — its
// index.html builds the javascript: link for you, with HOST rewritten to
// whatever origin it was served from. Manual alternative: minify this file,
// wrap it as javascript:(function(){ ...body... })(); edit HOST, and save
// that as a bookmark. (Must be served with permissive CORS, see serve.py.)
//
// What it does (contract: DECISIONS.md D-001/D-004/D-015):
//   1. Toggles an iframe pointing at HOST/app.html. The iframe runs on
//      OUR origin: the agent runtime, its wasm, its GUI, config, and API
//      keys all live there. The host page never sees any of that.
//   2. Provides the tool set (DEFAULT_TOOLS below, or override with
//      window.__agentWebTools before clicking) as pure JSON data.
//   3. Runs a page-side bridge: the only code that executes in the page.
//      The iframe asks to invoke tools; the bridge runs their `source`
//      (async function body, `args` in scope) on the page.
//
// postMessage protocol (D-015):
//   iframe -> parent : { source: "agent-web", kind: "hello" }
//   parent -> iframe : { source: "agent-web-page", kind: "hello-ack",
//                        url, tools }
//   iframe -> parent : { source: "agent-web", kind: "tool:call", id, name, args }
//   parent -> iframe : { source: "agent-web-page", kind: "tool:result",
//                        id, ok, result }

const HOST = "http://localhost:8787";
const IFRAME_ID = "agent-web-frame";

// Default tool set (D-015). `source` is an async function body with
// `args` in scope; its awaited completion value is the result.
const DEFAULT_TOOLS = [
  {
    name: "page_info",
    description:
      "Get data about the current page: URL, title, and selected text. " +
      "mode 'full' also returns the page's visible text.",
    source: `
      const info = { url: location.href, title: document.title };
      const sel = window.getSelection ? String(window.getSelection()) : "";
      if (sel) info.selection = sel;
      if (args.mode === "full") {
        info.text = document.body ? document.body.innerText.slice(0, 200000) : "";
      }
      return info;
    `,
    parameters: {
      mode: { type: "string", description: "'summary' (default) or 'full'" },
    },
  },
  {
    name: "run_js",
    description: "Run arbitrary JavaScript on the page and return its result.",
    source: "return await (0, eval)(args.code);",
    parameters: {
      code: { type: "string", description: "JavaScript source to run", required: true },
    },
    requiresPermission: true,
  },
];

(() => {
  // Toggle: remove the iframe if it's already open.
  const existing = document.getElementById(IFRAME_ID);
  if (existing) {
    existing.remove();
    return;
  }

  // Hostname glob match for tool `hosts` (defense in depth; the runtime
  // also hides non-matching tools from the model).
  const hostMatches = (patterns, hostname) =>
    !patterns || patterns.length === 0 ||
    patterns.some((p) => {
      const re = new RegExp(
        "^" + p.split("*").map((s) => s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")).join(".*") + "$",
      );
      return re.test(hostname);
    });

  // Page-side bridge (idempotent — safe across repeated clicks).
  if (!window.__agentWebBridge) {
    window.__agentWebBridge = true;
    window.addEventListener("message", async (event) => {
      if (event.origin !== new URL(HOST).origin) return;
      const msg = event.data;
      if (!msg || msg.source !== "agent-web") return;
      const reply = (payload) => event.source?.postMessage(
        Object.assign({ source: "agent-web-page" }, payload), event.origin);

      if (msg.kind === "hello") {
        reply({
          kind: "hello-ack",
          url: location.href,
          tools: window.__agentWebTools || DEFAULT_TOOLS,
        });
        return;
      }

      if (msg.kind === "tool:call") {
        const tools = window.__agentWebTools || DEFAULT_TOOLS;
        const tool = tools.find((t) => t.name === msg.name);
        if (!tool) {
          reply({ kind: "tool:result", id: msg.id, ok: false, result: `unknown tool: ${msg.name}` });
          return;
        }
        if (!hostMatches(tool.hosts, location.hostname)) {
          reply({ kind: "tool:result", id: msg.id, ok: false, result: `tool not available on ${location.hostname}` });
          return;
        }
        let ok = true;
        let result;
        try {
          // NOTE: strict-CSP sites may block eval/new Function here;
          // known limitation (NOTES.md, risk 3).
          const fn = new Function("args", `return (async () => { ${tool.source} })()`);
          const timeout = (tool.timeout || 30) * 1000;
          result = await Promise.race([
            fn(msg.args || {}),
            new Promise((_, reject) => setTimeout(() => reject(new Error("tool timeout")), timeout)),
          ]);
        } catch (err) {
          ok = false;
          result = String(err);
        }
        reply({ kind: "tool:result", id: msg.id, ok, result: String(result) });
      }
    });
  }

  // The iframe: our origin, our storage, our GUI, our keys.
  const frame = document.createElement("iframe");
  frame.id = IFRAME_ID;
  frame.src = HOST + "/app.html";
  frame.style.cssText =
    "position:fixed;bottom:12px;right:12px;width:380px;height:520px;" +
    "z-index:2147483647;border:1px solid #888;border-radius:12px;" +
    "box-shadow:0 8px 32px rgba(0,0,0,.35);background:#fff;";
  document.body.appendChild(frame);
  frame.focus();
})();