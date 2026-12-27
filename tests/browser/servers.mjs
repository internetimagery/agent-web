// servers.mjs — the suite's own servers: two cross-origin static servers
// (app + host fixture) and a recording fake OpenAI-compatible provider.
//
// Cross-origin is mandatory: the bookmarklet flow only exercises the real
// iframe bridge when app origin ≠ host origin (same-origin would trip the
// D-020 CSP-blocked fallback heuristics). Ephemeral ports everywhere — the
// suite never depends on anything already listening.
//
// The fake provider mirrors scripts/fake_openai.py (D-022) closely enough
// for the smoke scenarios, and RECORDS every request (method, path,
// Authorization header, body) so the suite can assert Bearer-on-POST-only
// and that the API key never appears in URLs or bodies.

import http from "node:http";
import { readFile } from "node:fs/promises";
import path from "node:path";
import { freePort } from "./wd.mjs";

const MIME = {
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".mjs": "text/javascript; charset=utf-8",
  ".json": "application/json",
  ".wasm": "application/wasm",
  ".css": "text/css; charset=utf-8",
  ".png": "image/png",
  ".svg": "image/svg+xml",
  ".ico": "image/x-icon",
  ".txt": "text/plain; charset=utf-8",
};

/// Static file server rooted at `root` on an ephemeral port.
export async function startStaticServer(root) {
  const port = await freePort();
  const srv = http.createServer(async (req, res) => {
    try {
      const url = new URL(req.url, "http://localhost");
      let rel = decodeURIComponent(url.pathname);
      if (rel.endsWith("/")) rel += "index.html";
      const file = path.normalize(path.join(root, rel));
      if (!file.startsWith(root)) { res.statusCode = 403; return res.end("forbidden"); }
      const body = await readFile(file);
      res.statusCode = 200;
      res.setHeader("Content-Type", MIME[path.extname(file)] || "application/octet-stream");
      res.setHeader("Cache-Control", "no-store");
      res.end(body);
    } catch {
      res.statusCode = 404;
      res.end("not found");
    }
  });
  await new Promise((r) => srv.listen(port, "127.0.0.1", r));
  return {
    port,
    origin: `http://127.0.0.1:${port}`,
    close() { srv.close(); },
  };
}

// --- fake provider ---------------------------------------------------------

const CANNED =
  "# Hello!\n\nI'm the **fake agent** — a canned model for testing.\n\n" +
  "Try `list tools` or `call run_js code=\"document.title\"`.\n";

function cors(res) {
  res.setHeader("Access-Control-Allow-Origin", "*");
  res.setHeader("Access-Control-Allow-Methods", "GET, POST, OPTIONS");
  res.setHeader("Access-Control-Allow-Headers", "*");
}

function json(res, code, obj) {
  const body = JSON.stringify(obj);
  res.statusCode = code;
  cors(res);
  res.setHeader("Content-Type", "application/json");
  res.setHeader("Content-Length", Buffer.byteLength(body));
  res.end(body);
}

/// Parse `key=value ...` the way shlex would for the suite's inputs:
/// quoted values keep their inner content verbatim.
function parseCallArgs(rest) {
  const args = {};
  const tokens = rest.match(/(?:[^\s"']+|"[^"]*"|'[^']*')+/g) || [];
  for (const tok of tokens) {
    const eq = tok.indexOf("=");
    if (eq < 0) continue;
    const k = tok.slice(0, eq);
    let v = tok.slice(eq + 1);
    if ((v.startsWith('"') && v.endsWith('"')) || (v.startsWith("'") && v.endsWith("'"))) {
      v = v.slice(1, -1);
    }
    args[k] = v;
  }
  return args;
}

function lastUserText(messages) {
  for (let i = messages.length - 1; i >= 0; i--) {
    const m = messages[i];
    if (m && m.role === "user") {
      const c = m.content;
      if (Array.isArray(c)) return c.map((p) => (p && p.text) || "").join(" ");
      return typeof c === "string" ? c : "";
    }
  }
  return "";
}

/// Decide the assistant reply, mirroring scripts/fake_openai.py.
function decide(req) {
  const msgs = Array.isArray(req.messages) ? req.messages : [];
  const last = msgs[msgs.length - 1] || {};
  if (last.role === "tool") {
    let raw = last.content;
    if (typeof raw !== "string") raw = JSON.stringify(raw);
    const short = raw.length <= 240 ? raw : raw.slice(0, 237) + "...";
    return { message: { role: "assistant", content: `Got the tool result: ${short}` }, finish: "stop" };
  }
  const text = lastUserText(msgs);
  const low = text.toLowerCase().trim();
  const names = (Array.isArray(req.tools) ? req.tools : [])
    .map((t) => t && t.function && t.function.name)
    .filter(Boolean);
  const toolNames = names.length ? names : ["page_info", "run_js"];

  if (low.includes("[err]")) {
    return { error: "fake provider: [err] keyword — pretending to fail" };
  }
  const m = text.match(/(?:call|run)\s+([A-Za-z0-9_-]+)\s*(.*)$/is);
  if (m) {
    const name = m[1];
    if (!toolNames.includes(name)) {
      return { message: { role: "assistant", content: `No tool named \`${name}\`.` }, finish: "stop" };
    }
    const args = parseCallArgs(m[2]);
    return {
      message: {
        role: "assistant",
        content: null,
        tool_calls: [{
          id: `call_fake_${Math.random().toString(16).slice(2, 10)}`,
          type: "function",
          function: { name, arguments: JSON.stringify(args) },
        }],
      },
      finish: "tool_calls",
    };
  }
  return { message: { role: "assistant", content: CANNED }, finish: "stop" };
}

/// Recording fake provider on an ephemeral port.
export async function startFakeProvider() {
  const port = await freePort();
  /** @type {{method:string,path:string,authorization:string|null,body:any}[]} */
  const records = [];
  const srv = http.createServer((req, res) => {
    const chunks = [];
    req.on("data", (c) => chunks.push(c));
    req.on("end", () => {
      const url = new URL(req.url, "http://localhost");
      const route = url.pathname.replace(/\/+$/, "");
      let body = null;
      try { body = JSON.parse(Buffer.concat(chunks).toString("utf8") || "{}"); } catch { body = {}; }
      records.push({
        method: req.method,
        path: url.pathname,
        authorization: req.headers.authorization || null,
        body,
      });

      if (req.method === "OPTIONS") {
        res.statusCode = 204;
        cors(res);
        res.setHeader("Content-Length", "0");
        return res.end();
      }
      if (req.method === "GET" && (route === "/v1/models" || route === "/models")) {
        return json(res, 200, { object: "list", data: [{ id: "fake-model", object: "model" }] });
      }
      // web_fetch fixture: a cross-origin text endpoint. With
      // `credentials: "include"` the browser rejects `Access-Control-Allow-Origin: *`,
      // so echo the request Origin and allow credentials (the real CORS rule).
      if (req.method === "GET" && route === "/fixture/hello") {
        const origin = req.headers.origin;
        if (origin) {
          res.setHeader("Access-Control-Allow-Origin", origin);
          res.setHeader("Access-Control-Allow-Credentials", "true");
          res.setHeader("Vary", "Origin");
        } else {
          cors(res);
        }
        res.statusCode = 200;
        res.setHeader("Content-Type", "text/plain; charset=utf-8");
        res.setHeader("Cache-Control", "no-store");
        return res.end("hello from the fixture");
      }
      if (req.method === "POST" && (route === "/v1/chat/completions" || route === "/chat/completions")) {
        let out;
        try { out = decide(body); } catch (e) {
          return json(res, 500, { error: { message: String(e), type: "server_error" } });
        }
        if (out.error) {
          return json(res, 500, { error: { message: out.error, type: "server_error" } });
        }
        const message = out.message;
        const finish = out.finish;
        const content = message.content || "";
        if (!body.stream) {
          return json(res, 200, {
            id: "chatcmpl-fake", object: "chat.completion", created: Math.floor(Date.now() / 1000),
            model: body.model || "fake-model",
            choices: [{ index: 0, message, finish_reason: finish }],
            usage: { prompt_tokens: 10, completion_tokens: 10, total_tokens: 20 },
          });
        }
        // SSE, mirroring the python fake: word-chunked content, then
        // tool_calls (if any), then the finish chunk, then [DONE].
        res.statusCode = 200;
        cors(res);
        res.setHeader("Content-Type", "text/event-stream");
        res.setHeader("Cache-Control", "no-store");
        res.flushHeaders();
        const cid = `chatcmpl-fake-${Math.random().toString(16).slice(2, 14)}`;
        const created = Math.floor(Date.now() / 1000);
        const send = (delta, fin) => {
          res.write(`data: ${JSON.stringify({
            id: cid, object: "chat.completion.chunk", created,
            model: body.model || "fake-model",
            choices: [{ index: 0, delta, finish_reason: fin ?? null }],
          })}\n\n`);
        };
        const words = content.split(" ");
        for (let i = 0; i < words.length; i += 3) {
          const piece = words.slice(i, i + 3).join(" ") + (i + 3 < words.length ? " " : "");
          send(i === 0 ? { role: "assistant", content: piece } : { content: piece });
        }
        if (message.tool_calls) send({ tool_calls: message.tool_calls });
        send({}, finish);
        res.write("data: [DONE]\n\n");
        return res.end();
      }
      // Unknown route: still recorded (the suite uses a wrong base path to
      // prove "no Authorization without a key" against a live endpoint).
      json(res, 404, { error: { message: `no route ${route}`, type: "invalid_request_error" } });
    });
  });
  await new Promise((r) => srv.listen(port, "127.0.0.1", r));
  return {
    port,
    origin: `http://127.0.0.1:${port}`,
    baseUrl: `http://127.0.0.1:${port}/v1`,
    records,
    /// Drop recorded requests (keeps the array identity).
    resetRecords() { records.length = 0; },
    close() { srv.close(); },
  };
}
