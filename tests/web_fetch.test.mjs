// web_fetch.test.mjs — unit cover for the bookmarklet's web_fetch tool.
//
// Boots the generated bookmarklet in a stubbed sandbox (node:vm), completes
// the page handshake to extract DEFAULT_TOOLS, then runs the web_fetch tool
// source against a mocked fetch. Proves the tool contract without a browser:
// the scheme allow-list, the credentialed fetch, truncation caps, the binary
// skip, the CORS-failure shape, and the JSON-string result the bridge
// stringifies (String(result) on the page side — so the source must return
// a string, never an object).

import test from "node:test";
import assert from "node:assert/strict";
import vm from "node:vm";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import path from "node:path";

const here = path.dirname(fileURLToPath(import.meta.url));
const SRC = readFileSync(path.join(here, "..", "static", "bookmarklet.js"), "utf8");

const APP_ORIGIN = "http://app.test";

// Replicate index.html's generation: HOST rewrite, whole-line comment
// strip, single-line collapse when it compiles.
function generate(appOrigin) {
  let patched = SRC.replace(/const HOST = "[^"]*";/, `const HOST = ${JSON.stringify(appOrigin)};`);
  patched = patched.split("\n").filter((l) => !/^\s*\/\//.test(l)).join("\n");
  const collapsed = patched.split("\n").join(" ");
  try { new Function(collapsed); return collapsed; } catch { return patched; }
}

// Boot the bookmarklet in a stub sandbox and answer its `hello` the way the
// app iframe would; resolves with the tool set the page offers.
async function handshakeTools() {
  const listeners = {};
  const win = { addEventListener: (t, fn) => { (listeners[t] ||= []).push(fn); } };
  win.window = win;
  const noopEl = () => ({ style: {}, addEventListener: () => {}, focus: () => {}, remove: () => {} });
  const sandbox = {
    window: win,
    document: { getElementById: () => null, createElement: noopEl, body: { appendChild: () => {} } },
    // The bookmarklet runs on the HOST page: hello-ack reports location.href.
    location: { href: "http://host.test/some/page", hostname: "host.test" },
    // Unref'd timers: the CSP watchdog (3s) and tool timeouts must not hold
    // the test process open.
    setTimeout: (fn, ms) => { const t = setTimeout(fn, ms); t.unref?.(); return t; },
    clearTimeout: (t) => clearTimeout(t),
    URL,
    console,
  };
  vm.createContext(sandbox);
  vm.runInContext(generate(APP_ORIGIN), sandbox);
  let ack = null;
  const event = {
    origin: APP_ORIGIN,
    source: { postMessage: (payload) => { ack = payload; } },
    data: { source: "agent-web", kind: "hello" },
  };
  for (const fn of listeners.message || []) await fn(event);
  assert.ok(ack && ack.kind === "hello-ack", "the bridge must answer hello");
  return ack.tools;
}

// Run a tool source exactly like the page bridge does: async function body
// with `args` in scope; the awaited completion value is the result.
async function runTool(tool, args, fetchImpl) {
  const prev = globalThis.fetch;
  globalThis.fetch = fetchImpl;
  try {
    const fn = new Function("args", `return (async () => { ${tool.source} })()`);
    return await fn(args);
  } finally {
    globalThis.fetch = prev;
  }
}

// A fetch Response stand-in with just what the tool touches.
function mockResponse({ status = 200, contentType = "text/plain", url = "http://dest.test/x", text = "body" } = {}) {
  return {
    status,
    url,
    headers: { get: (name) => (String(name).toLowerCase() === "content-type" ? contentType : null) },
    text: async () => text,
  };
}

// --- tests -----------------------------------------------------------------

test("the default tool set exposes web_fetch as a permission-gated tool", async () => {
  const tools = await handshakeTools();
  // Array.from (not .map): the tools array lives in the vm realm and its
  // prototype would fail deepStrictEqual's realm check.
  const names = Array.from(tools, (t) => t.name);
  assert.deepEqual(names, ["page_info", "run_js", "web_fetch"], "default tool set intact");
  const wf = tools.find((t) => t.name === "web_fetch");
  assert.equal(wf.requiresPermission, true, "web_fetch must be approval-gated");
  assert.equal(wf.parameters.url.required, true, "url is required");
  assert.equal(wf.parameters.max_chars.type, "number");
  assert.equal(wf.timeout, 60, "slow fetches get a longer bridge timeout");
});

test("fetches http(s) URLs with credentials and returns a JSON string", async () => {
  const tool = (await handshakeTools()).find((t) => t.name === "web_fetch");
  const calls = [];
  const result = await runTool(tool, { url: "  http://dest.test/x  " }, async (url, init) => {
    calls.push({ url, init });
    return mockResponse({ text: "hello world" });
  });
  assert.equal(typeof result, "string", "the bridge stringifies results — the source must return a string");
  const parsed = JSON.parse(result);
  assert.equal(parsed.status, 200);
  assert.equal(parsed.content_type, "text/plain");
  assert.equal(parsed.text, "hello world");
  assert.equal(parsed.truncated, false);
  assert.equal(calls.length, 1);
  assert.equal(calls[0].url, "http://dest.test/x", "the URL is trimmed before fetching");
  assert.equal(calls[0].init.credentials, "include", "page cookies ride along");
});

test("rejects non-http schemes without touching the network", async () => {
  const tool = (await handshakeTools()).find((t) => t.name === "web_fetch");
  let fetched = 0;
  const fetchImpl = async () => { fetched++; return mockResponse(); };
  for (const url of ["javascript:alert(1)", "data:text/plain,hi", "file:///etc/passwd"]) {
    const parsed = JSON.parse(await runTool(tool, { url }, fetchImpl));
    assert.ok(parsed.error, `${url} must be rejected`);
    assert.ok(!parsed.text, `${url} must not return a body`);
  }
  assert.equal(fetched, 0, "no fetch for rejected schemes");
});

test("rejects malformed URLs", async () => {
  const tool = (await handshakeTools()).find((t) => t.name === "web_fetch");
  let fetched = 0;
  const parsed = JSON.parse(await runTool(tool, { url: "not a url" }, async () => { fetched++; }));
  assert.ok(parsed.error.includes("not a valid URL"));
  assert.equal(fetched, 0);
});

test("fetch failures surface a concise error with a CORS hint", async () => {
  const tool = (await handshakeTools()).find((t) => t.name === "web_fetch");
  const parsed = JSON.parse(await runTool(tool, { url: "http://dest.test/x" },
    async () => { throw new TypeError("Failed to fetch"); }));
  assert.ok(parsed.error.includes("fetch failed"), "error names the failure");
  assert.ok(parsed.error.includes("Failed to fetch"), "error keeps the browser message");
  assert.ok(parsed.hint.toLowerCase().includes("cors"), "hint explains the CORS limit");
});

test("truncates text at max_chars and flags it", async () => {
  const tool = (await handshakeTools()).find((t) => t.name === "web_fetch");
  const long = "x".repeat(500);
  const short = JSON.parse(await runTool(tool, { url: "http://dest.test/x", max_chars: 10 },
    async () => mockResponse({ text: long })));
  assert.equal(short.truncated, true);
  assert.equal(short.text.length, 10);
  // Default cap: 100000.
  const defaulted = JSON.parse(await runTool(tool, { url: "http://dest.test/x" },
    async () => mockResponse({ text: "y".repeat(150000) })));
  assert.equal(defaulted.truncated, true);
  assert.equal(defaulted.text.length, 100000);
  // Garbage max_chars falls back to the default, not NaN.
  const garbage = JSON.parse(await runTool(tool, { url: "http://dest.test/x", max_chars: "abc" },
    async () => mockResponse({ text: "z".repeat(150000) })));
  assert.equal(garbage.text.length, 100000);
});

test("skips the body for binary content types", async () => {
  const tool = (await handshakeTools()).find((t) => t.name === "web_fetch");
  let textRead = 0;
  const parsed = JSON.parse(await runTool(tool, { url: "http://dest.test/a.png" }, async () => ({
    status: 200,
    url: "http://dest.test/a.png",
    headers: { get: () => "image/png" },
    text: async () => { textRead++; return "binary-ish"; },
  })));
  assert.equal(textRead, 0, "the body is never read for binary types");
  assert.ok(parsed.note.includes("binary"), "result explains why there is no text");
  assert.equal(parsed.text, undefined);
  assert.equal(parsed.status, 200);
});

test("text-like detection: empty/json/xml are text, octet-stream is not", async () => {
  const tool = (await handshakeTools()).find((t) => t.name === "web_fetch");
  const isText = async (contentType) => {
    const parsed = JSON.parse(await runTool(tool, { url: "http://dest.test/x" },
      async () => mockResponse({ contentType, text: "t" })));
    return parsed.text === "t";
  };
  assert.ok(await isText(""), "empty content-type is treated as text");
  assert.ok(await isText("application/json"), "json is text");
  assert.ok(await isText("application/xml"), "xml is text");
  assert.ok(await isText("text/HTML"), "case-insensitive text/ match");
  assert.ok(!(await isText("application/octet-stream")), "octet-stream is binary");
});

test("reports the final URL after redirects", async () => {
  const tool = (await handshakeTools()).find((t) => t.name === "web_fetch");
  const parsed = JSON.parse(await runTool(tool, { url: "http://dest.test/start" },
    async () => mockResponse({ url: "http://other.test/final" })));
  assert.equal(parsed.url, "http://other.test/final", "redirect target is visible to the model");
});

test("non-2xx statuses come back with their body, not as errors", async () => {
  const tool = (await handshakeTools()).find((t) => t.name === "web_fetch");
  const parsed = JSON.parse(await runTool(tool, { url: "http://dest.test/missing" },
    async () => mockResponse({ status: 404, text: "nope" })));
  assert.equal(parsed.status, 404);
  assert.equal(parsed.text, "nope");
  assert.equal(parsed.error, undefined, "an HTTP error status is data, not a tool failure");
});