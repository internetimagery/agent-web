// wd.mjs — minimal W3C WebDriver client for the browser smoke suite.
//
// Zero dependencies: drives chromedriver over raw HTTP (fetch), spawning
// its own chromedriver + headless Chromium. Only the handful of endpoints
// the suite needs are wrapped; everything else is available via raw().
//
// Chromedriver quirks verified against 159.0.8154.112 (see commit notes):
//   - /execute/sync treats `script` as a FUNCTION BODY: always `return x`,
//     a bare expression evaluates to null.
//   - /frame accepts {"id": <index into window.frames>} or {"id": null}
//     (back to top). Element references are rejected — locate frames by
//     index instead.

import { spawn } from "node:child_process";
import net from "node:net";
import { mkdir, writeFile } from "node:fs/promises";
import path from "node:path";

const ELEMENT_KEY = "element-6066-11e4-a52e-4f735466cecf";

export const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

/// An ephemeral free TCP port on 127.0.0.1.
export async function freePort() {
  const srv = net.createServer();
  await new Promise((r) => srv.listen(0, "127.0.0.1", r));
  const { port } = srv.address();
  await new Promise((r) => srv.close(r));
  return port;
}

/// Spawn chromedriver on an ephemeral port; wait for /status.
export async function startChromedriver({ binary, quiet = true } = {}) {
  const exe = process.env.CHROMEDRIVER || "chromedriver";
  const port = await freePort();
  const args = [`--port=${port}`];
  if (binary) args.push(`--browser-path=${binary}`);
  const proc = spawn(exe, args, { stdio: ["ignore", "pipe", "pipe"] });
  let log = "";
  proc.stderr.on("data", (d) => {
    log += d;
    if (!quiet) process.stderr.write("[chromedriver] " + d);
  });
  const base = `http://127.0.0.1:${port}`;
  const deadline = Date.now() + 15000;
  for (;;) {
    try {
      const r = await fetch(`${base}/status`);
      if (r.ok) break;
    } catch {}
    if (proc.exitCode !== null) throw new Error(`chromedriver exited: ${log}`);
    if (Date.now() > deadline) throw new Error(`chromedriver did not start: ${log}`);
    await sleep(150);
  }
  return {
    base,
    proc,
    stop() {
      try { proc.kill(); } catch {}
    },
  };
}

/// Create a headless session with a fresh throwaway profile.
export async function createSession(base, { artifactsDir } = {}) {
  const profile = path.join(
    artifactsDir || "/tmp/opencode/agent-web-browser-smoke",
    `profile-${Date.now()}`,
  );
  const caps = {
    capabilities: {
      alwaysMatch: {
        browserName: "chrome",
        "goog:chromeOptions": {
          args: [
            "--headless=new",
            "--no-sandbox",
            "--disable-gpu",
            "--disable-dev-shm-usage",
            "--disable-crash-reporter",
            "--window-size=1280,900",
            `--user-data-dir=${profile}`,
          ],
        },
      },
      firstMatch: [{}],
    },
  };
  const client = makeClient(base);
  const { sessionId } = await client.raw("POST", "/session", caps);
  client.sessionId = sessionId;
  return client;
}

/// Wrap the WebDriver HTTP API for one session.
export function makeClient(base) {
  let sessionId = null;

  async function raw(method, p, body) {
    const r = await fetch(base + p, {
      method,
      headers: { "Content-Type": "application/json" },
      body: body === undefined ? undefined : JSON.stringify(body),
    });
    const j = await r.json().catch(() => ({}));
    if (!r.ok || (j.value && j.value.error)) {
      const v = j.value || {};
      throw new Error(`${method} ${p} -> ${r.status} ${v.error || ""}: ${v.message || JSON.stringify(j)}`);
    }
    return j.value;
  }

  const sp = (p) => `/session/${sessionId}${p}`;

  const client = {
    get sessionId() { return sessionId; },
    raw,

    /// Navigate the current browsing context (top-level or frame).
    async nav(url) { await raw("POST", sp("/url"), { url }); },

    /// Execute a function BODY in the current context; `args` are the
    /// function arguments. Always `return` a value.
    async exec(script, args = []) {
      return raw("POST", sp("/execute/sync"), { script, args });
    },

    /// Switch the current context to window.frames[index].
    async frame(index) { await raw("POST", sp("/frame"), { id: index }); },

    /// Switch back to the top-level context.
    async frameTop() { await raw("POST", sp("/frame"), { id: null }); },

    /// Find one element (css selector); returns the element reference.
    async find(css) {
      const v = await raw("POST", sp("/element"), { using: "css selector", value: css });
      return v[ELEMENT_KEY] || v.ELEMENT;
    },

    /// Click an element reference.
    async click(ref) { await raw("POST", sp(`/element/${ref}/click`), {}); },

    /// Save a PNG screenshot of the current context; returns the file path.
    async screenshot(file, dir) {
      const b64 = await raw("GET", sp("/screenshot"));
      await mkdir(dir, { recursive: true });
      const out = path.join(dir, file);
      await writeFile(out, Buffer.from(b64, "base64"));
      return out;
    },

    async quit() {
      if (sessionId) await raw("DELETE", sp("")).catch(() => {});
      sessionId = null;
    },
  };

  Object.defineProperty(client, "sessionId", {
    get: () => sessionId,
    set: (v) => { sessionId = v; },
    configurable: true,
  });
  return client;
}

/// Poll `fn` until it returns a truthy value (or never) / timeout.
/// fn may be async. Returns the truthy value.
export async function waitFor(fn, { timeout = 30000, interval = 200, msg = "condition" } = {}) {
  const deadline = Date.now() + timeout;
  let lastErr;
  for (;;) {
    try {
      const v = await fn();
      if (v) return v;
      lastErr = undefined;
    } catch (e) {
      lastErr = e; // context may be mid-reload; keep polling
    }
    if (Date.now() > deadline) {
      throw new Error(`timeout waiting for ${msg}${lastErr ? ` (last error: ${lastErr.message})` : ""}`);
    }
    await sleep(interval);
  }
}
