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

// Everything lives inside one IIFE: a javascript: URL evaluates as a
// classic script, so top-level `const` would persist in the page's global
// lexical scope and a second click would throw "redeclaration of const
// HOST". Closure scope makes the bookmarklet safely re-clickable.
(() => {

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
  {
    name: "web_fetch",
    description:
      "Fetch a URL over the network using the host page (its cookies and CORS " +
      "policy apply). Returns a JSON string: { url, status, content_type, " +
      "truncated, text } — text is omitted for binary content types, and the " +
      "url is the final one after redirects. Only http(s) URLs. Use this for " +
      "APIs and pages the current page itself cannot read.",
    source: `
      const raw = String(args.url || "").trim();
      let target;
      try {
        target = new URL(raw);
      } catch (e) {
        return JSON.stringify({ error: "not a valid URL: " + raw.slice(0, 200) });
      }
      if (target.protocol !== "http:" && target.protocol !== "https:") {
        return JSON.stringify({ error: "only http and https URLs can be fetched" });
      }
      const cap = Math.min(Math.max(Math.floor(Number(args.max_chars)) || 100000, 1), 200000);
      let res;
      try {
        res = await fetch(target.href, { credentials: "include" });
      } catch (e) {
        return JSON.stringify({
          error: "fetch failed: " + String((e && e.message) || e),
          hint: "the destination must allow cross-origin requests from this page (CORS)",
        });
      }
      const ctype = res.headers.get("content-type") || "";
      const lower = ctype.toLowerCase();
      const textLike = lower === "" || lower.startsWith("text/") ||
        lower.includes("json") || lower.includes("xml") ||
        lower.includes("javascript") || lower.includes("yaml") ||
        lower.includes("csv") || lower.includes("svg");
      const out = { url: res.url || target.href, status: res.status, content_type: ctype };
      if (!textLike) {
        out.note = "binary content type; body not returned";
        return JSON.stringify(out);
      }
      const body = await res.text();
      out.truncated = body.length > cap;
      out.text = out.truncated ? body.slice(0, cap) : body;
      return JSON.stringify(out);
    `,
    parameters: {
      url: { type: "string", description: "http(s) URL to fetch", required: true },
      max_chars: {
        type: "number",
        description: "max characters of text to return (default 100000, cap 200000)",
      },
    },
    requiresPermission: true,
    timeout: 60,
  },
];

  // Cross-click state (survives until page navigation).
  const state = (window.__agentWeb = window.__agentWeb || {});
  const popupOpen = () => state.win && !state.win.closed;

  // Toggle off: close whatever we opened.
  const existing = document.getElementById(IFRAME_ID);
  if (existing) {
    existing.remove();
    state.mode = null;
    return;
  }
  if (popupOpen()) {
    state.win.close();
    state.win = null;
    state.mode = null;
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

  // --- CSP fallback: iframe may be blocked by the host page's CSP
  // (frame-src). A blocked iframe fires no handshake, so if no `hello`
  // arrives within FALLBACK_MS we tear it down and offer a popup window
  // instead. The popup must be opened from a real click (delayed
  // window.open trips popup blockers), hence the toast + button.
  const FALLBACK_MS = 3000;
  let timer = null;
  let toast = null;

  const removeToast = () => { toast?.remove(); toast = null; };

  const openPopup = () => {
    removeToast();
    const w = window.open(HOST + "/app.html", "agent-web-popup", "width=960,height=680");
    if (w) {
      state.win = w;
      state.mode = "popup";
    } else {
      showToast("Pop-up blocked — allow pop-ups for this site, then click the bookmark again.");
    }
  };

  const showToast = (text) => {
    removeToast();
    toast = document.createElement("div");
    toast.style.cssText =
      "position:fixed;bottom:12px;right:12px;z-index:2147483647;" +
      "max-width:320px;padding:12px 14px;border-radius:12px;" +
      "background:rgb(31,41,55);color:white;font:13px/1.5 system-ui,sans-serif;" +
      "box-shadow:0 8px 32px rgba(0,0,0,.35);";
    const p = document.createElement("div");
    p.textContent = text || "This site blocks embedded panels (CSP).";
    const btn = document.createElement("button");
    btn.textContent = "Open agent in new window";
    btn.style.cssText =
      "margin-top:8px;padding:6px 12px;border:0;border-radius:8px;" +
      "background:rgb(37,99,235);color:white;font-weight:600;cursor:pointer;";
    btn.addEventListener("click", openPopup);
    toast.append(p, btn);
    document.body.appendChild(toast);
  };

  // Watch for the app's hello (installed once per page).
  if (!state.helloWatch) {
    state.helloWatch = true;
    window.addEventListener("message", (event) => {
      if (event.origin !== new URL(HOST).origin) return;
      const msg = event.data;
      if (!msg || msg.source !== "agent-web" || msg.kind !== "hello") return;
      clearTimeout(timer);
      removeToast();
    });
  }

  // The iframe: our origin, our storage, our GUI, our keys.
  const frame = document.createElement("iframe");
  frame.id = IFRAME_ID;
  frame.src = HOST + "/app.html";
  frame.style.cssText =
    "position:fixed;bottom:12px;right:12px;width:960px;height:680px;" +
    "z-index:2147483647;border:1px solid gray;border-radius:12px;" +
    "box-shadow:0 8px 32px rgba(0,0,0,.35);background:transparent;";
  document.body.appendChild(frame);
  frame.focus();

  // Fast-path block detection (D-020): a CSP-blocked iframe stays
  // about:blank — same-origin, so contentDocument is ACCESSIBLE. A
  // successfully loaded cross-origin iframe THROWS SecurityError on the
  // same access. Inverted signal, but fires at load time instead of
  // waiting out the watchdog.
  frame.addEventListener("load", () => {
    let blocked;
    try {
      // accessible => about:blank => blocked
      blocked = frame.contentDocument != null;
    } catch {
      // SecurityError => loaded our cross-origin app => fine
      blocked = false;
    }
    if (blocked) {
      clearTimeout(timer);
      frame.remove();
      state.mode = "blocked";
      showToast();
    } else {
      // loaded; the hello will follow
      clearTimeout(timer);
    }
  });

  timer = setTimeout(() => {
    // No handshake: the iframe was almost certainly blocked (CSP
    // frame-src) — a loaded app.html always says hello on load.
    document.getElementById(IFRAME_ID)?.remove();
    state.mode = "blocked";
    showToast();
  }, FALLBACK_MS);
})();