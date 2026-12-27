// smoke.mjs — end-to-end browser smoke suite for agent-web (D-019).
//
// Zero npm dependencies: system Chromium + matching chromedriver, driven
// through the minimal W3C client in wd.mjs, against the suite's own
// servers in servers.mjs (cross-origin app + host fixture + recording
// fake provider). Run with `make test-browser`.
//
// What it proves, in a real browser:
//   - standalone badge + "never remembered" popover copy;
//   - bookmarklet -> iframe -> handshake -> verified-site badge;
//   - settings UI: all 5 presets with verified defaults, save/persist,
//     key never rendered back into the DOM;
//   - Bearer header on POST only, and only when a key is set; key never
//     in URLs, bodies, host postMessages or host storage;
//   - base-URL change drops the saved key;
//   - provider fetch errors surface as concise assistant messages
//     (no wasm/JsValue dumps, no double period — e021482);
//   - web_fetch: approval-gated, really fetches a cross-origin fixture
//     (credentialed CORS), JSON result reaches the model, allow-once
//     persists nothing;
//   - skills: the seeded /skills playbook is indexed into the per-turn
//     system prompt (asserted on the recorded provider request);
//   - approvals: deny (no persistence), allow-once (end-to-end tool
//     result, no persistence), always-allow (fingerprint persisted,
//     auto-allow log, no second dialog), source-change re-prompts,
//     revoke via the badge popover;
//   - storage isolation: host page storage stays empty, iframe storage
//     is namespaced `agent-web:*`.
//
// Failures save a screenshot next to this file (tests/browser/artifacts/,
// gitignored). Env: CHROMEDRIVER, CHROME_BIN, SMOKE_VERBOSE=1 for stacks.

import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { startChromedriver, createSession, waitFor, sleep } from "./wd.mjs";
import { startStaticServer, startFakeProvider } from "./servers.mjs";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const REPO = path.resolve(HERE, "../..");
const STATIC = path.join(REPO, "static");
const ARTIFACTS = path.join(HERE, "artifacts");

const SETTINGS_KEY = "agent-web:settings";
const PERMISSIONS_KEY = "agent-web:permissions";
const SUITE_KEY = "sk-suite-secret-42";

function assert(cond, msg) {
  if (!cond) throw new Error(msg);
}

/// Build the bookmarklet payload exactly like static/index.html does:
/// rewrite HOST to the app origin, strip whole-line comments, prefer the
/// single-line form, hard-fail on '#' (fragment corruption).
function genBookmarklet(appOrigin) {
  const src = readFileSync(path.join(STATIC, "bookmarklet.js"), "utf8");
  const hostRe = /const HOST = "[^"]*";/;
  if (!hostRe.test(src)) throw new Error("could not find HOST constant in bookmarklet.js");
  let patched = src.replace(hostRe, `const HOST = ${JSON.stringify(appOrigin)};`);
  patched = patched.split("\n").filter((l) => !/^\s*\/\//.test(l)).join("\n");
  const compiles = (b) => { try { new Function(b); return true; } catch { return false; } };
  const collapsed = patched.split("\n").join(" ");
  const body = compiles(collapsed) ? collapsed : patched;
  if (!compiles(body)) throw new Error("generated bookmarklet failed to compile");
  if (body.includes("#")) throw new Error("generated bookmarklet contains '#'");
  return body;
}

// --- context helpers -------------------------------------------------------

/// From the top context, find and switch to the app iframe (the one with
/// #log/#ctx). Returns its window.frames index. Polls: the iframe may
/// still be loading or mid-reload.
async function switchToAppFrame(client, timeout = 20000) {
  const dbg = process.env.SMOKE_DEBUG
    ? (m) => console.error(`[frame] ${m}`)
    : () => {};
  return waitFor(async () => {
    await client.frameTop();
    const n = await client.exec("return window.frames.length;");
    dbg(`attempt: frames=${n}`);
    for (let i = 0; i < n; i++) {
      try {
        await client.frame(i);
        const ok = await client.exec(
          "return !!(document.getElementById('log') && document.getElementById('ctx'));",
        );
        dbg(`frame ${i}: ok=${ok}`);
        if (ok) return true; // NOT i — index 0 is falsy and waitFor would spin
      } catch (e) {
        dbg(`frame ${i}: threw ${e.message.slice(0, 120)}`);
      }
    }
    return false;
  }, { timeout, msg: "app iframe" });
}

async function waitBadge(client, label, timeout = 20000) {
  await waitFor(async () => {
    const t = await client.exec(
      "const c = document.getElementById('ctx'); return c ? c.textContent : null;",
    );
    return t === label ? t : false;
  }, { timeout, msg: `badge "${label}"` });
}

/// Count .confirm dialogs added from now on (for "no dialog" assertions).
async function resetConfirmCounter(client) {
  await client.exec(`
    window.__confirmSeen = 0;
    if (!window.__confirmObserver) {
      window.__confirmObserver = new MutationObserver((muts) => {
        for (const m of muts) for (const n of m.addedNodes) {
          if (n.nodeType === 1 &&
              (n.classList.contains("confirm") || n.querySelector(".confirm"))) {
            window.__confirmSeen++;
          }
        }
      });
      window.__confirmObserver.observe(document.documentElement,
        { childList: true, subtree: true });
    }
    return true;
  `);
}

async function sendChat(client, text) {
  await client.exec(`
    const i = document.getElementById("input");
    i.value = ${JSON.stringify(text)};
    document.getElementById("chat").requestSubmit();
    return true;
  `);
}

const logText = (client) =>
  client.exec("const l = document.getElementById('log'); return l ? l.textContent : '';");

async function waitLog(client, substr, timeout = 30000) {
  await waitFor(async () => (await logText(client)).includes(substr),
    { timeout, msg: `log contains "${substr}"` });
}

async function readJson(client, key) {
  const raw = await client.exec(`return localStorage.getItem(${JSON.stringify(key)});`);
  if (raw === null || raw === undefined) return null;
  try { return JSON.parse(raw); } catch { return "CORRUPT"; }
}

async function openSettings(client) {
  await client.exec(`
    document.getElementById("settings-toggle").click();
    return document.getElementById("settingsview").hidden === false;
  `);
}

async function pickPreset(client, id) {
  await client.exec(`
    const s = document.getElementById("set-preset");
    s.value = ${JSON.stringify(id)};
    s.dispatchEvent(new Event("change", { bubbles: true }));
    return s.value;
  `);
}

const readField = (client, id) =>
  client.exec(`return document.getElementById(${JSON.stringify(id)}).value;`);

async function saveSettings(client) {
  await client.exec(`
    document.querySelector("#settingsform button[type=submit]").click();
    return true;
  `);
  await waitFor(async () =>
    (await client.exec("return document.getElementById('set-message').textContent;"))
      .includes("Settings saved"), { timeout: 5000, msg: "save confirmation" });
}

/// Apply settings the way the UI offers: "Reload panel" when shown,
/// else a direct reload. The conversation survives via the store.
async function reloadPanel(client) {
  await client.exec(`
    const b = document.getElementById("set-reload");
    if (b && !b.hidden) { b.click(); } else { location.reload(); }
    return true;
  `);
}

/// After any iframe reload: re-find the frame, wait for the verified
/// badge, re-arm the confirm counter.
async function reestablish(client, ctx) {
  await switchToAppFrame(client);
  await waitBadge(client, ctx.hostLabel);
  await resetConfirmCounter(client);
}

/// Wait for the permission dialog; returns its text content.
async function waitForConfirm(client, timeout = 30000) {
  return waitFor(async () =>
    client.exec(
      "const d = document.querySelector('.confirm'); return d ? d.textContent : null;",
    ), { timeout, msg: "permission dialog" });
}

async function waitConfirmGone(client) {
  await waitFor(async () =>
    client.exec("return !document.querySelector('.confirm');"),
    { timeout: 5000, msg: "dialog dismissed" });
}

/// Click a visible button by exact text, or by prefix (for the
/// "Always allow on <origin>" label).
async function clickButton(client, text) {
  await client.exec(`
    const b = Array.from(document.querySelectorAll("button")).find(
      (x) => x.textContent.trim() === ${JSON.stringify(text)} ||
             x.textContent.trim().startsWith(${JSON.stringify(text)}));
    if (!b) throw new Error("no button matching: " + ${JSON.stringify(text)});
    b.click();
    return true;
  `);
}

// --- scenarios -------------------------------------------------------------

const scenarios = [];
const scenario = (name, fn) => scenarios.push({ name, fn });

scenario("standalone: badge + never-remembered popover", async (ctx) => {
  const { client, app } = ctx;
  await client.frameTop();
  await client.nav(`${app.origin}/app.html`);
  await waitFor(async () =>
    client.exec("const c = document.getElementById('ctx'); return c ? c.textContent : null;"),
    { timeout: 30000, msg: "badge to render" });
  const badge = await client.exec("return document.getElementById('ctx').textContent;");
  assert(badge === "standalone", `badge should say standalone, got "${badge}"`);
  await client.exec(`document.getElementById("ctx").click(); return true;`);
  const panel = await waitFor(async () =>
    client.exec(
      "const p = document.getElementById('permpanel'); return p.hidden ? null : p.textContent;",
    ), { timeout: 5000, msg: "permissions popover" });
  assert(panel.includes("No verified site"), "popover must explain standalone mode");
  assert(panel.includes("never remembered"), "popover must state tools are not remembered");
  await client.exec(`document.getElementById("ctx").click(); return true;`);
});

scenario("framed: bookmarklet -> iframe -> handshake -> badge", async (ctx) => {
  const { client, host } = ctx;
  await client.frameTop();
  await client.nav(`${host.origin}/test-host.html`);
  await waitFor(async () =>
    client.exec("return document.getElementById('fixture-title') ? true : false;"),
    { timeout: 10000, msg: "host fixture" });
  // Record every message event the host receives (key-hygiene evidence).
  await client.exec(`
    window.__hostMessages = [];
    window.addEventListener("message", (e) => {
      try { window.__hostMessages.push(JSON.stringify(e.data)); } catch {}
    });
    return true;
  `);
  await client.exec(ctx.bookmarklet);
  await waitFor(async () =>
    client.exec("return !!document.getElementById('agent-web-frame');"),
    { timeout: 10000, msg: "iframe creation" });
  await switchToAppFrame(client);
  await waitBadge(client, ctx.hostLabel);
  await resetConfirmCounter(client);
});

scenario("settings: all 5 presets carry verified defaults", async (ctx) => {
  const { client } = ctx;
  await openSettings(client);
  const opts = await client.exec(`
    return Array.from(document.getElementById("set-preset").options)
      .map((o) => o.value + "|" + o.textContent);
  `);
  assert(opts.length === 5, `expected 5 presets, got ${opts.length}`);
  const labels = opts.map((s) => s.split("|")[1]).join(", ");
  for (const frag of ["Fake", "Ollama", "llama.cpp", "LM Studio", "Custom"]) {
    assert(labels.includes(frag), `preset label "${frag}" missing (${labels})`);
  }
  const expected = {
    fake: ["http://127.0.0.1:8790/v1", "fake-model"],
    ollama: ["http://127.0.0.1:11434/v1", ""],
    llamacpp: ["http://127.0.0.1:9931/v1", ""],
    lmstudio: ["http://127.0.0.1:1234/v1", ""],
    custom: ["", ""],
  };
  for (const [id, [baseUrl, model]] of Object.entries(expected)) {
    await pickPreset(client, id);
    assert((await readField(client, "set-baseurl")) === baseUrl,
      `preset ${id}: wrong base URL`);
    assert((await readField(client, "set-model")) === model,
      `preset ${id}: wrong model`);
  }
  await client.exec(`document.getElementById("settings-toggle").click(); return true;`);
});

scenario("settings: save custom provider + key; key stays out of the DOM", async (ctx) => {
  const { client, fake } = ctx;
  await openSettings(client);
  await pickPreset(client, "custom");
  await client.exec(`
    document.getElementById("set-baseurl").value = ${JSON.stringify(fake.baseUrl)};
    document.getElementById("set-model").value = "fake-model";
    document.getElementById("set-apikey").value = ${JSON.stringify(SUITE_KEY)};
    return true;
  `);
  await saveSettings(client);
  const doc = await readJson(client, SETTINGS_KEY);
  assert(doc && doc !== "CORRUPT", "settings document persisted");
  assert(doc.baseUrl === fake.baseUrl, "base URL persisted");
  assert(doc.model === "fake-model", "model persisted");
  assert(doc.apiKey === SUITE_KEY, "API key persisted in iframe-origin storage");
  const inDom = await client.exec(
    `return document.documentElement.innerHTML.includes(${JSON.stringify(SUITE_KEY)});`);
  assert(inDom === false, "API key must never appear in the DOM");
  assert((await readField(client, "set-apikey")) === "", "key field cleared after save");
  await reloadPanel(client);
  await reestablish(client, ctx);
});

scenario("turn: page_info end-to-end + Bearer on POST only", async (ctx) => {
  const { client, fake } = ctx;
  fake.resetRecords();
  await sendChat(client, "call page_info");
  // The tool really ran on the host page. page_info returns an object and
  // the host bridge stringifies results, so the log shows the event lines
  // (`tool → page_info`, `tool ← ok`) plus the fake's summary of the
  // (stringified) result — not the page title.
  await waitLog(client, "tool → page_info");
  await waitLog(client, "tool ← ok");
  await waitLog(client, "Got the tool result");
  const posts = fake.records.filter(
    (r) => r.method === "POST" && r.path.endsWith("/chat/completions"));
  assert(posts.length >= 1, "fake provider saw the turn");
  for (const r of posts) {
    assert(r.authorization === `Bearer ${SUITE_KEY}`,
      `POST must carry Bearer, got ${JSON.stringify(r.authorization)}`);
  }
  for (const r of fake.records.filter((r) => r.method === "OPTIONS")) {
    assert(!r.authorization, "CORS preflight must never carry Authorization");
  }
  for (const r of fake.records) {
    assert(!r.path.includes(SUITE_KEY), "key must never appear in a URL");
    assert(!JSON.stringify(r.body).includes(SUITE_KEY), "key must never appear in a body");
  }
  assert((await client.exec("return window.__confirmSeen || 0;")) === 0,
    "page_info needs no permission dialog");
});

scenario("web_fetch: approval-gated cross-origin fetch returns JSON", async (ctx) => {
  const { client, fake } = ctx;
  // Currently in the app frame (page_info scenario left us there).
  await resetConfirmCounter(client);
  fake.resetRecords();
  const fixtureUrl = `${fake.origin}/fixture/hello`;
  await sendChat(client, `call web_fetch url=${fixtureUrl}`);
  const dlg = await waitForConfirm(client);
  assert(dlg.includes("web_fetch"), "dialog names the tool");
  assert(dlg.includes(ctx.hostOrigin), "dialog shows the verified origin");
  assert(dlg.includes(fixtureUrl), "dialog shows the destination URL");
  assert(dlg.includes("fetch"), "dialog shows the tool source");
  await clickButton(client, "Allow once");
  await waitConfirmGone(client);
  // The tool really fetched: the fixture server saw the GET…
  await waitFor(async () =>
    fake.records.some((r) => r.method === "GET" && r.path === "/fixture/hello"),
    { timeout: 20000, msg: "fixture request" });
  // …and the JSON result reached the model (the fake summarizes it; the
  // summary carries the fixture text because the JSON stays under 240 chars).
  await waitLog(client, "hello from the fixture");
  const perms = await readJson(client, PERMISSIONS_KEY);
  const entry = perms && perms !== "CORRUPT" ? perms.sites?.[ctx.hostOrigin]?.web_fetch : null;
  assert(!entry, "allow-once must not persist a web_fetch grant");
});

scenario("skills: seeded playbook is indexed into the system prompt", async (ctx) => {
  const { client, fake } = ctx;
  // Fresh profile => the VFS was seeded with /skills/web-fetch.md at load;
  // the per-turn system prompt must carry the skills index. Prove it via
  // the recorded request: the system prompt goes out as messages[0].
  fake.resetRecords();
  await sendChat(client, "hello");
  await waitFor(async () =>
    fake.records.some((r) => r.method === "POST" && r.path.endsWith("/chat/completions")),
    { timeout: 20000, msg: "chat POST recorded" });
  const post = fake.records.find(
    (r) => r.method === "POST" && r.path.endsWith("/chat/completions"));
  const bodyText = JSON.stringify(post.body);
  assert(bodyText.includes("## Skills"), "system prompt carries the skills index");
  assert(bodyText.includes("web-fetch"), "skills index lists the seeded skill");
});

scenario("settings: changing the base URL drops the saved key", async (ctx) => {
  const { client, fake } = ctx;
  await openSettings(client);
  await client.exec(`
    document.getElementById("set-baseurl").value = ${JSON.stringify(fake.origin + "/v2")};
    return true;
  `);
  await saveSettings(client);
  const doc = await readJson(client, SETTINGS_KEY);
  assert(doc.baseUrl === fake.origin + "/v2", "new base URL persisted");
  assert(!doc.apiKey, "old key must not follow a changed base URL");
  await reloadPanel(client);
  await reestablish(client, ctx);
  // A turn against the (recorded) new endpoint must go out key-less.
  fake.resetRecords();
  await sendChat(client, "hello");
  await waitFor(async () =>
    fake.records.some((r) => r.method === "POST" && r.path === "/v2/chat/completions"),
    { timeout: 20000, msg: "POST to the new base URL" });
  const rec = fake.records.find(
    (r) => r.method === "POST" && r.path === "/v2/chat/completions");
  assert(rec.authorization === null, "no Bearer header when no key is set");
});

scenario("provider error: concise assistant message, no wasm dump", async (ctx) => {
  const { client, fake } = ctx;
  await openSettings(client);
  await client.exec(`
    document.getElementById("set-baseurl").value = "http://127.0.0.1:9/v1";
    return true;
  `);
  await saveSettings(client);
  await reloadPanel(client);
  await reestablish(client, ctx);
  await sendChat(client, "hello");
  await waitLog(client, "fetch failed");
  const text = await logText(client);
  assert(text.includes("Check the base URL"), "error must include guidance");
  assert(!text.includes("wasm-function"), "no wasm stack in the error");
  assert(!text.includes("JsValue"), "no JsValue dump in the error");
  assert(!text.includes("page.."), "no double period (e021482 regression)");
  // Restore a working config for the approval scenarios (no key needed).
  await openSettings(client);
  await client.exec(`
    document.getElementById("set-baseurl").value = ${JSON.stringify(fake.baseUrl)};
    return true;
  `);
  await saveSettings(client);
  await reloadPanel(client);
  await reestablish(client, ctx);
});

scenario("approvals: Deny runs nothing and persists nothing", async (ctx) => {
  const { client } = ctx;
  await resetConfirmCounter(client);
  await sendChat(client, 'call run_js code="1+1"');
  const dlg = await waitForConfirm(client);
  assert(dlg.includes("Permission required"), "dialog title");
  assert(dlg.includes("run_js"), "dialog names the tool");
  assert(dlg.includes(ctx.hostOrigin), "dialog shows the verified origin");
  assert(dlg.includes("1+1"), "dialog shows the arguments");
  assert(dlg.includes("eval"), "dialog shows the tool source");
  await clickButton(client, "Deny");
  await waitConfirmGone(client);
  // The runtime replies "the user denied ..." as the tool result; the
  // fake provider summarizes it — proof the turn finished.
  await waitLog(client, "Got the tool result");
  const perms = await readJson(client, PERMISSIONS_KEY);
  const entry = perms && perms !== "CORRUPT" ? perms.sites?.[ctx.hostOrigin]?.run_js : null;
  assert(!entry, "deny must not persist a grant");
});

scenario("approvals: Allow once runs end-to-end and does not persist", async (ctx) => {
  const { client } = ctx;
  await resetConfirmCounter(client);
  await sendChat(client, `call run_js code="'once-'+(6*7)"`);
  await waitForConfirm(client);
  await clickButton(client, "Allow once");
  await waitConfirmGone(client);
  // The tool really ran on the host page: eval("'once-'+(6*7)") === "once-42".
  await waitLog(client, "once-42");
  const perms = await readJson(client, PERMISSIONS_KEY);
  const entry = perms && perms !== "CORRUPT" ? perms.sites?.[ctx.hostOrigin]?.run_js : null;
  assert(!entry, "allow-once must not persist a grant");
});

scenario("approvals: Always allow persists a fingerprint and auto-allows", async (ctx) => {
  const { client } = ctx;
  await resetConfirmCounter(client);
  await sendChat(client, `call run_js code="'always-'+(6*7)"`);
  const dlg = await waitForConfirm(client);
  const alwaysLabel = `Always allow on ${ctx.hostOrigin}`;
  assert(dlg.includes(alwaysLabel), "dialog offers always-allow for the verified origin");
  await clickButton(client, alwaysLabel);
  await waitConfirmGone(client);
  await waitLog(client, "always-42");
  const perms = await readJson(client, PERMISSIONS_KEY);
  const entry = perms?.sites?.[ctx.hostOrigin]?.run_js;
  assert(entry, "grant persisted under the exact verified origin");
  assert(typeof entry.fingerprint === "string" && entry.fingerprint.startsWith("v1:"),
    "grant carries a source fingerprint");
  assert(typeof entry.allowedAt === "number", "grant carries a timestamp");
  // Second call with the same source: no dialog, straight through — and
  // THIS call is the one that logs the auto-allow event.
  await resetConfirmCounter(client);
  await sendChat(client, `call run_js code="'auto-'+(7*7)"`);
  await waitLog(client, "auto-49");
  assert((await client.exec("return window.__confirmSeen;")) === 0,
    "a matching fingerprint must not re-prompt");
  const bodyText = await client.exec("return document.body.textContent;");
  assert(bodyText.includes("auto-allowed run_js"), "auto-allow is logged");
});

scenario("approvals: changing the tool source re-prompts", async (ctx) => {
  const { client } = ctx;
  // Override the host's tool set with a DIFFERENT run_js source (same
  // behavior). requiresPermission must stay true or the runtime won't
  // gate the tool at all. No trailing // comments: the host wraps the
  // source in `return (async () => { ... })()`.
  await client.frameTop();
  await client.exec(`
    window.__agentWebTools = [{
      name: "run_js",
      description: "Run arbitrary JavaScript on the page and return its result.",
      source: "/* v2 */ return await (0, eval)(args.code);",
      parameters: { code: { type: "string", description: "JavaScript source to run", required: true } },
      requiresPermission: true,
    }];
    return true;
  `);
  await switchToAppFrame(client);
  await client.exec("location.reload(); return true;");
  await reestablish(client, ctx);
  await resetConfirmCounter(client);
  await sendChat(client, `call run_js code="'changed-'+(1+1)"`);
  // The stored grant has the OLD fingerprint — the dialog must reappear.
  const dlg = await waitForConfirm(client);
  assert(dlg.includes("run_js"), "re-prompt names the tool");
  await clickButton(client, "Deny");
  await waitConfirmGone(client);
  await waitLog(client, "Got the tool result");
});

scenario("approvals: revoke via the badge popover", async (ctx) => {
  const { client } = ctx;
  // Context is the app frame (left there by the previous scenario).
  await client.exec(`document.getElementById("ctx").click(); return true;`);
  const panel = await waitFor(async () =>
    client.exec(
      "const p = document.getElementById('permpanel'); return p.hidden ? null : p.textContent;",
    ), { timeout: 5000, msg: "permissions popover" });
  assert(panel.includes("run_js"), "popover lists the granted tool");
  await client.exec(`document.querySelector(".perm-remove").click(); return true;`);
  await waitFor(async () => {
    const perms = await readJson(client, PERMISSIONS_KEY);
    return !perms?.sites?.[ctx.hostOrigin]?.run_js;
  }, { timeout: 5000, msg: "grant revoked in storage" });
  const stillOpen = await client.exec(
    "return document.getElementById('permpanel').hidden === false;");
  assert(stillOpen, "popover stays open across a revoke");
  await client.exec(`document.getElementById("ctx").click(); return true;`);
});

scenario("isolation: host storage empty, iframe storage namespaced, key never leaked", async (ctx) => {
  const { client } = ctx;
  // Currently in the app frame.
  const keys = await client.exec("return Object.keys(localStorage);");
  assert(keys.length > 0, "iframe origin has storage");
  for (const k of keys) {
    assert(k.startsWith("agent-web:"), `iframe storage key not namespaced: ${k}`);
  }
  assert(keys.includes(SETTINGS_KEY), "settings live in the iframe origin");
  await client.frameTop();
  const hostLen = await client.exec("return localStorage.length;");
  assert(hostLen === 0, "host page storage must stay empty");
  const leaked = await client.exec(
    `return (window.__hostMessages || []).some((m) => m.includes(${JSON.stringify(SUITE_KEY)}));`);
  assert(leaked === false, "API key must never appear in host postMessage traffic");
});

// --- runner ----------------------------------------------------------------

async function main() {
  const driver = await startChromedriver({ binary: process.env.CHROME_BIN });
  const app = await startStaticServer(STATIC);
  const host = await startStaticServer(STATIC);
  const fake = await startFakeProvider();
  const client = await createSession(driver.base, { artifactsDir: ARTIFACTS });
  const ctx = {
    client, app, host, fake,
    hostOrigin: host.origin,
    hostLabel: new URL(host.origin).host,
    bookmarklet: genBookmarklet(app.origin),
  };
  console.log(`app=${app.origin} host=${host.origin} fake=${fake.baseUrl}`);
  let failed = 0;
  const t0 = Date.now();
  // SMOKE_UPTO=n runs only the first n scenarios (debugging aid).
  const upto = process.env.SMOKE_UPTO ? Number(process.env.SMOKE_UPTO) : scenarios.length;
  const list = scenarios.slice(0, upto);
  try {
    for (const [i, s] of list.entries()) {
      const ts = Date.now();
      try {
        await s.fn(ctx);
        console.log(`ok   ${s.name} (${((Date.now() - ts) / 1000).toFixed(1)}s)`);
      } catch (e) {
        failed++;
        console.error(`FAIL ${s.name}: ${e.message}`);
        if (process.env.SMOKE_VERBOSE) console.error(e.stack);
        const shot = await client
          .screenshot(`fail-${String(i).padStart(2, "0")}.png`, ARTIFACTS)
          .catch(() => null);
        if (shot) console.error(`     screenshot: ${shot}`);
      }
    }
  } finally {
    await client.quit().catch(() => {});
    driver.stop();
    app.close(); host.close(); fake.close();
  }
  const total = ((Date.now() - t0) / 1000).toFixed(1);
  if (failed) {
    console.error(`\n${failed}/${list.length} scenarios FAILED (${total}s)`);
    process.exit(1);
  }
  console.log(`\nall ${list.length} scenarios passed (${total}s)`);
}

main().catch((e) => {
  console.error(e);
  process.exit(1);
});
