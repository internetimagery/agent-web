// bridge.test.mjs — headless-browser tests for the agent-web bookmarklet
// bridge (D-015) and the confirm flow (D-010), run via `make test-browser`.
//
// The script starts its own tiny static server for static/ (fixed port
// 8787, permissive CORS — same contract as scripts/serve.py), launches
// chromium headless with --no-sandbox (the container runs as a non-root
// uid), and drives:
//
//   1. the installer on index.html (javascript: link built for this origin)
//   2. the bookmarklet payload on the test-host fixture (iframe + bridge)
//   3. a page_info tool round-trip over the postMessage bridge
//   4. the run_js confirm flow (allow, then deny)
//
// The agent runs the scripted fake model: `[[page_info {}]]` and
// `[[run_js {"code":"1+1"}]]` are directives the model turns into tool
// calls. No network, no API keys.

import { chromium } from "playwright";
import http from "node:http";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const STATIC_DIR = path.resolve(HERE, "..", "static");
const PORT = Number(process.env.TEST_PORT || 8787);
const ORIGIN = "http://localhost:" + PORT;
const FIXTURE_URL = ORIGIN + "/test-host.html";

let failures = 0;
function check(cond, msg) {
  if (!cond) throw new Error(msg);
}

async function test(name, fn) {
  const t0 = Date.now();
  try {
    await fn();
    console.log("PASS  " + name + " (" + ((Date.now() - t0) / 1000).toFixed(1) + "s)");
  } catch (err) {
    failures++;
    console.log("FAIL  " + name + ": " + err.message);
    if (process.env.TEST_DEBUG) console.error(err);
  }
}

// ---------------------------------------------------------------------------
// Static file server (mirrors scripts/serve.py: permissive CORS, no-store).
// ---------------------------------------------------------------------------
const MIME = {
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".mjs": "text/javascript; charset=utf-8",
  ".wasm": "application/wasm",
  ".json": "application/json",
  ".css": "text/css",
  ".map": "application/json",
  ".txt": "text/plain",
  ".svg": "image/svg+xml",
  ".png": "image/png",
  ".ico": "image/x-icon",
};

function startServer() {
  const server = http.createServer((req, res) => {
    res.setHeader("Access-Control-Allow-Origin", "*");
    res.setHeader("Access-Control-Allow-Methods", "GET, OPTIONS");
    res.setHeader("Access-Control-Allow-Headers", "*");
    res.setHeader("Cache-Control", "no-store");
    if (req.method === "OPTIONS") {
      res.statusCode = 204;
      return res.end();
    }
    let pathname;
    try {
      pathname = decodeURIComponent(new URL(req.url, ORIGIN).pathname);
    } catch {
      res.statusCode = 400;
      return res.end("bad request");
    }
    const file = path.join(STATIC_DIR, path.normalize(pathname));
    if (!file.startsWith(STATIC_DIR)) {
      res.statusCode = 403;
      return res.end("forbidden");
    }
    fs.readFile(file, (err, data) => {
      if (err) {
        res.statusCode = 404;
        return res.end("not found");
      }
      res.setHeader("Content-Type", MIME[path.extname(file)] || "application/octet-stream");
      res.end(data);
    });
  });
  return new Promise((resolve, reject) => {
    server.once("error", reject);
    // No host: binds dual-stack (IPv4 + IPv6) so `localhost` always resolves.
    server.listen(PORT, () => resolve(server));
  });
}

// ---------------------------------------------------------------------------
// Helpers for driving the iframe's chat UI (same origin, so accessible).
// ---------------------------------------------------------------------------

// Wait until the iframe's #log contains text matching `re`.
function waitLogText(frameWin, re, timeout = 60000) {
  return frameWin.waitForFunction(
    (src) => new RegExp(src).test(document.getElementById("log")?.innerText || ""),
    re.source,
    { timeout, polling: 200 },
  );
}

// Wait until `count` confirm-prompt allow buttons are present in the log.
// (app.html removes the row after answering, so counts reset between prompts.)
function waitConfirmButtons(frameWin, count, timeout = 60000) {
  return frameWin.waitForFunction(
    (n) =>
      [...document.querySelectorAll("#log button")].filter(
        (b) => b.textContent === "allow",
      ).length >= n,
    count,
    { timeout, polling: 200 },
  );
}

async function sendChat(frameWin, text) {
  await frameWin.locator("#input").fill(text);
  await frameWin.locator("#chat button[type=submit]").click();
}

async function main() {
  const server = await startServer();
  console.log("static server: " + ORIGIN + "  (serving " + STATIC_DIR + ")");

  const browser = await chromium.launch({
    headless: true,
    args: ["--no-sandbox", "--disable-dev-shm-usage"],
  });

  let fixtureFrame = null; // iframe content frame, shared by tests 2-4

  try {
    // ------------------------------------------------------------------
    // Test 1: the installer builds a javascript: bookmarklet link for the
    // serving origin, with no generation errors.
    // ------------------------------------------------------------------
    await test("1: installer builds the bookmarklet link", async () => {
      const page = await browser.newPage();
      try {
        await page.goto(ORIGIN + "/index.html", { waitUntil: "load" });
        await page.waitForFunction(() => {
          const bm = document.getElementById("bm");
          return bm && bm.getAttribute("href") && bm.getAttribute("href") !== "#";
        }, null, { timeout: 20000 });
        const href = await page.getAttribute("#bm", "href");
        check(href.startsWith("javascript:"), "#bm href does not start with javascript: — " + href.slice(0, 60));
        check(href.includes(ORIGIN), "#bm href does not contain " + ORIGIN);
        const body = await page.innerText("body");
        check(!body.includes("could not find HOST"), "installer reported 'could not find HOST'");
        check(!body.includes("bookmarklet generation failed"), "installer reported a generation failure");
      } finally {
        await page.close();
      }
    });

    // Tests 2-4 share one fixture page: bookmarklet payload evaluated in it,
    // then the agent iframe driven from inside.
    const page = await browser.newPage();
    page.on("pageerror", (err) => console.log("  [pageerror] " + err.message));

    // ------------------------------------------------------------------
    // Test 2: evaluate the bookmarklet payload (HOST rewritten, whole-line
    // comments stripped — same logic as index.html's installer), assert the
    // iframe appears with src .../app.html and the chat UI comes up.
    // ------------------------------------------------------------------
    await test("2: bookmarklet opens the agent iframe; bridge is live", async () => {
      await page.goto(FIXTURE_URL, { waitUntil: "load" });
      check(await page.locator("#fixture-title").isVisible(), "fixture heading not visible");

      const res = await fetch(ORIGIN + "/bookmarklet.js");
      check(res.ok, "fetch bookmarklet.js failed: " + res.status);
      const src = await res.text();

      // Mirror index.html's installer logic exactly.
      const hostRe = /const HOST = "[^"]*";/;
      check(hostRe.test(src), "could not find HOST constant in bookmarklet.js");
      let patched = src.replace(hostRe, "const HOST = " + JSON.stringify(ORIGIN) + ";");
      patched = patched.split("\n").filter((l) => !/^\s*\/\//.test(l)).join("\n");

      // The payload is a sequence of statements; wrap it in a function so it
      // evaluates as one expression. (String-concatenated on purpose: the
      // payload itself contains template literals.)
      const wrapped = "(function(){\n" + patched + "\n})()";
      await page.evaluate(wrapped);

      check(await page.evaluate(() => window.__agentWebBridge === true), "page-side bridge not registered");

      const frame = page.locator("#agent-web-frame");
      await frame.waitFor({ state: "attached", timeout: 15000 });
      const frameSrc = await frame.getAttribute("src");
      check(frameSrc.startsWith(ORIGIN), "iframe src not on the test origin: " + frameSrc);
      check(frameSrc.endsWith("/app.html"), "iframe src does not end /app.html: " + frameSrc);

      const frameWin = await (await frame.elementHandle()).contentFrame();
      // Generous waits: wasm glue + module init happen on iframe load; the
      // D-015 handshake itself runs on the first message send (test 3).
      await frameWin.waitForSelector("#chat", { timeout: 60000 });
      await frameWin.waitForSelector("#input", { timeout: 30000 });

      // Capture hello-ack messages (the handshake answers) for test 3.
      await frameWin.evaluate(() => {
        window.__testAcks = [];
        window.addEventListener("message", (e) => {
          const d = e.data;
          if (d && d.source === "agent-web-page" && d.kind === "hello-ack") {
            window.__testAcks.push({ url: d.url, tools: (d.tools || []).map((t) => t.name) });
          }
        });
      });
      fixtureFrame = frameWin;
    });

    // ------------------------------------------------------------------
    // Test 3: page_info round-trip. The fake model turns the directive into
    // a tool_call; the iframe asks the page bridge, which answers over
    // postMessage; both show up as event lines in the log.
    // ------------------------------------------------------------------
    await test("3: page_info tool round-trip over the bridge", async () => {
      check(fixtureFrame, "fixture iframe not available (test 2 failed?)");
      const fr = fixtureFrame;

      await sendChat(fr, "[[page_info {}]]");

      await waitLogText(fr, /tool → page_info/);
      await waitLogText(fr, /tool ← ok:/);

      // The handshake delivered the fixture page context to the runtime:
      // url = the fixture page, tool set = the bookmarklet defaults.
      const acks = await fr.evaluate(() => window.__testAcks);
      check(Array.isArray(acks) && acks.length >= 1, "no hello-ack captured — handshake did not complete");
      check(acks[0].url === FIXTURE_URL, "hello-ack url mismatch: " + acks[0].url);
      check(
        acks[0].tools.includes("page_info") && acks[0].tools.includes("run_js"),
        "hello-ack tools unexpected: " + JSON.stringify(acks[0].tools),
      );

      // NOTE: bookmarklet.js answers tool results with String(result), so
      // page_info's object collapses to "[object Object]" — the URL/title do
      // not reach the tool_result line. Reported, not fixed (constraint: do
      // not modify bookmarklet.js). Log the actual content for visibility.
      const logText = await fr.locator("#log").innerText();
      const m = logText.match(/tool ← ok: (.*)/);
      console.log("  [info] tool_result content: " + (m ? m[1] : "(not found)"));
    });

    // ------------------------------------------------------------------
    // Test 4: run_js requiresPermission → confirm prompt → allow yields
    // tool_result ok: 2; deny yields an error result (surfaced via the
    // model's message — bridge.rs emits no tool_result event on denial).
    // ------------------------------------------------------------------
    await test("4: run_js confirm flow (allow, then deny)", async () => {
      check(fixtureFrame, "fixture iframe not available (test 2 failed?)");
      const fr = fixtureFrame;
      const msg = '[[run_js {"code":"1+1"}]]';

      // --- allow path ---
      await sendChat(fr, msg);
      await waitLogText(fr, /Allow `run_js`/);
      await fr.getByRole("button", { name: "allow", exact: true }).last().click();
      await waitLogText(fr, /tool ← ok: 2/);

      // --- deny path --- (the previous confirm row was removed on answer)
      await sendChat(fr, msg);
      await waitConfirmButtons(fr, 1);
      await fr.getByRole("button", { name: "deny", exact: true }).last().click();
      // On denial the runtime answers the model with an error; the fake
      // model quotes it in its final message. (bridge.rs emits no
      // tool_result event on denial — the error result surfaces here.)
      await waitLogText(fr, /the user denied `run_js`/);
    });
  } finally {
    await browser.close();
    server.close();
  }

  console.log("");
  if (failures) {
    console.log(failures + " test(s) FAILED");
    process.exit(1);
  }
  console.log("all tests passed");
}

main().catch((err) => {
  console.error("harness error:", err);
  process.exit(1);
});