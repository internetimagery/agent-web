// smoke.mjs — end-to-end browser smoke suite for agent-web (D-019).
//
// Zero npm dependencies: system Chromium + matching chromedriver, driven
// through the minimal W3C client in wd.mjs, against the suite's own
// servers in servers.mjs (cross-origin app + host fixture + recording
// fake provider). Run with `make test-browser`.
//
// What it proves, in a real browser:
//   - standalone badge + site popover copy;
//   - bookmarklet -> iframe -> handshake -> verified-site badge;
//   - settings UI: all 5 presets with verified defaults, save/persist,
//     key never rendered back into the DOM;
//   - Bearer header on POST only, and only when a key is set; key never
//     in URLs, bodies, host postMessages or host storage;
//   - base-URL change drops the saved key;
//   - provider fetch errors surface as concise assistant messages
//     (no wasm/JsValue dumps, no double period — e021482);
//   - web_fetch: approval-gated, really fetches a cross-origin fixture
//     (credentialed CORS), JSON result reaches the model;
//   - skills: the system prompt statically mentions /skills (D-034 —
//     no index, no seed; asserted on the recorded provider request);
//   - shell VFS: /tmp is writable scratch that never reaches the
//     persistence blob, `ls /` shows it, and grep searches both trees;
//   - shell tab (D-037): console sessions are independent views —
//     separate scrollback, one shared shell + VFS the agent also sees;
//   - settings tab (D-037): category sidebar switches provider/about;
//   - approvals: per-call allow/deny (D-034) — deny runs nothing, allow
//     runs end-to-end; nothing is ever persisted;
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

/// Completed tool turns in the log ("Got the tool result: ..." is the
/// fake provider's summary of every tool result, once per turn).
const toolResultCount = (client) =>
  client.exec("const t = document.getElementById('log').textContent; return (t.match(/Got the tool result/g) || []).length;");

/// Run one shell command through chat and wait for its turn to finish:
/// the UI refuses to send while a turn is running, so every command
/// needs its own completion wait before the next one.
async function runShell(client, command) {
  const before = await toolResultCount(client);
  await sendChat(client, `call shell command="${command}"`);
  await waitFor(async () => (await toolResultCount(client)) > before,
    { timeout: 30000, msg: `shell turn for: ${command}` });
}

/// Run one shell command in the shell tab's active console and wait for
/// the marker in that console's scrollback. Markers must not appear in
/// the command text itself (the echoed `$ ...` line would match early) —
/// the scenarios use arithmetic the shell computes, not literal strings.
async function sendShell(client, text) {
  await client.exec(`
    const i = document.getElementById("shellinput");
    i.value = ${JSON.stringify(text)};
    document.getElementById("shellform").requestSubmit();
    return true;
  `);
}

const shellText = (client) =>
  client.exec(
    "const v = document.querySelector('.shellview:not([hidden])'); return v ? v.textContent : '';");

async function waitShell(client, substr, timeout = 20000) {
  await waitFor(async () => (await shellText(client)).includes(substr),
    { timeout, msg: `console contains "${substr}"` });
}

const sessionNames = (client) =>
  client.exec(
    "return Array.from(document.querySelectorAll('#sesslist .item-title')).map((x) => x.textContent);");

async function openSettings(client) {
  await client.exec(`
    document.getElementById("tab-settings").click();
    return !document.getElementById("page-settings").hidden;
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

/// Click a visible button by exact text (or prefix).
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

scenario("standalone: badge + site popover", async (ctx) => {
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
    ), { timeout: 5000, msg: "site popover" });
  assert(panel.includes("No verified site"), "popover must explain standalone mode");
  assert(panel.includes("no page tools"), "popover must state there are no page tools");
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
  await client.exec(`document.getElementById("tab-agent").click(); return true;`);
});

scenario("settings: categories switch between provider form and about", async (ctx) => {
  const { client } = ctx;
  await openSettings(client);
  const aboutHidden = await client.exec("return document.getElementById('aboutpanel').hidden;");
  assert(aboutHidden === true, "about panel starts hidden");
  await client.exec(`
    document.querySelector('.cat-item[data-cat="about"]').click();
    return true;
  `);
  const onAbout = await client.exec(`
    return {
      about: !document.getElementById("aboutpanel").hidden,
      form: document.getElementById("settingsform").hidden,
    };
  `);
  assert(onAbout.about && onAbout.form, "about category shows the panel and hides the form");
  await client.exec(`
    document.querySelector('.cat-item[data-cat="provider"]').click();
    return true;
  `);
  const onProvider = await client.exec(`
    return {
      about: document.getElementById("aboutpanel").hidden,
      form: !document.getElementById("settingsform").hidden,
    };
  `);
  assert(onProvider.about && onProvider.form, "provider category restores the form");
  await client.exec(`document.getElementById("tab-agent").click(); return true;`);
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
  assert(dlg.includes("nothing is remembered"), "dialog states the choice is per-call");
  await clickButton(client, "Allow");
  await waitConfirmGone(client);
  // The tool really fetched: the fixture server saw the GET…
  await waitFor(async () =>
    fake.records.some((r) => r.method === "GET" && r.path === "/fixture/hello"),
    { timeout: 20000, msg: "fixture request" });
  // …and the JSON result reached the model (the fake summarizes it; the
  // summary carries the fixture text because the JSON stays under 240 chars).
  await waitLog(client, "hello from the fixture");
});

scenario("skills: system prompt mentions /skills, no index is injected", async (ctx) => {
  const { client, fake } = ctx;
  // D-034: no seed, no per-turn index — but the static system prompt must
  // still tell the agent that playbooks may live in /skills. Prove it via
  // the recorded request: the system prompt goes out as messages[0].
  fake.resetRecords();
  await sendChat(client, "hello");
  await waitFor(async () =>
    fake.records.some((r) => r.method === "POST" && r.path.endsWith("/chat/completions")),
    { timeout: 20000, msg: "chat POST recorded" });
  const post = fake.records.find(
    (r) => r.method === "POST" && r.path.endsWith("/chat/completions"));
  const bodyText = JSON.stringify(post.body);
  assert(bodyText.includes("/skills"), "system prompt mentions /skills");
  assert(!bodyText.includes("## Skills"), "no skills index is injected");
});

scenario("shell: /tmp is ephemeral scratch; grep searches the VFS", async (ctx) => {
  const { client } = ctx;
  // Currently in the app frame (the skills scenario left us there). The
  // shell tool needs no approval; the fake provider summarizes each tool
  // result into the log, so every assertion waits for a unique marker.

  // 1. /tmp is real scratch: write with redirection, read it back.
  await runShell(client, "echo alpha-scratch > /tmp/a.txt");
  await runShell(client, "cat /tmp/a.txt");
  await waitLog(client, "Got the tool result: alpha-scratch");

  // 2. grep -r over /tmp: two files => several inputs => every match
  //    line carries its filename prefix.
  await runShell(client, "echo beta-scratch > /tmp/b.txt");
  await runShell(client, "grep -r scratch /tmp");
  await waitLog(client, "/tmp/b.txt:beta-scratch");

  // 3. grep also searches the persistent tree: /skills is an ordinary
  //    directory (D-034 — no seed), so a user-written playbook is just
  //    a file. Redirection creates the parent dirs on the way. (One input
  //    file => grep prints no filename prefix, GNU-style.)
  await runShell(client, "echo use web_fetch for URLs > /skills/mine.md");
  await runShell(client, "grep -r web_fetch /skills");
  await waitLog(client, "Got the tool result: use web_fetch for URLs");

  // 4. `ls /` shows tmp next to skills (dirs get a trailing slash). The
  //    log renders agent messages as markdown, so the two lines arrive
  //    joined without a newline in textContent.
  await runShell(client, "ls /");
  await waitLog(client, "Got the tool result: skills/tmp/");

  // 5. /tmp never reaches persistence: the VFS blob is what survives a
  //    reload (tmp_files is #[serde(skip)]), so the blob must carry the
  //    user-written skill but no scratch content.
  const blob = await readJson(client, "agent-web:vfs");
  assert(blob && blob !== "CORRUPT", "VFS blob is persisted");
  const blobText = JSON.stringify(blob);
  assert(!blobText.includes("scratch"), "tmp content must never be persisted");
  assert(blobText.includes("mine.md"), "persistent files are still in the blob");
});

scenario("shell tab: independent consoles over one shared shell + VFS", async (ctx) => {
  const { client } = ctx;
  await client.exec(`document.getElementById("tab-shell").click(); return true;`);
  // A default console exists on a fresh profile.
  let names = await sessionNames(client);
  assert(names.length === 1, `expected one default console, got ${JSON.stringify(names)}`);
  // Run a command in it. The marker is computed by the shell ($((1+1))),
  // so it cannot match the echoed command line.
  await sendShell(client, "echo one-$((1+1))");
  await waitShell(client, "one-2");
  // Second console: created empty, independent scrollback.
  await client.exec(`document.getElementById("newsession").click(); return true;`);
  names = await sessionNames(client);
  assert(names.length === 2, `expected two consoles, got ${JSON.stringify(names)}`);
  assert(!(await shellText(client)).includes("one-2"), "a new console starts empty");
  await sendShell(client, "echo two-$((2+2)) > /tmp/two.txt; cat /tmp/two.txt");
  await waitShell(client, "two-4");
  // Switch back: console one kept its scrollback; consoles never share it.
  await client.exec(`
    document.querySelectorAll("#sesslist .item")[0].click();
    return true;
  `);
  const back = await shellText(client);
  assert(back.includes("one-2"), "console one kept its scrollback");
  assert(!back.includes("two-4"), "consoles do not share scrollback");
  // The shared part: the agent's shell sees what the console wrote (D-037).
  await client.exec(`document.getElementById("tab-agent").click(); return true;`);
  await runShell(client, "cat /tmp/two.txt");
  await waitLog(client, "Got the tool result: two-4");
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

scenario("approvals: Deny runs nothing", async (ctx) => {
  const { client } = ctx;
  await resetConfirmCounter(client);
  await sendChat(client, 'call run_js code="1+1"');
  const dlg = await waitForConfirm(client);
  assert(dlg.includes("Permission required"), "dialog title");
  assert(dlg.includes("run_js"), "dialog names the tool");
  assert(dlg.includes(ctx.hostOrigin), "dialog shows the verified origin");
  assert(dlg.includes("1+1"), "dialog shows the arguments");
  await clickButton(client, "Deny");
  await waitConfirmGone(client);
  // The runtime replies "the user denied ..." as the tool result; the
  // fake provider summarizes it — proof the turn finished.
  await waitLog(client, "Got the tool result");
});

scenario("approvals: Allow runs end-to-end and re-asks next call", async (ctx) => {
  const { client } = ctx;
  await resetConfirmCounter(client);
  await sendChat(client, `call run_js code="'once-'+(6*7)"`);
  await waitForConfirm(client);
  await clickButton(client, "Allow");
  await waitConfirmGone(client);
  // The tool really ran on the host page: eval("'once-'+(6*7)") === "once-42".
  await waitLog(client, "once-42");
  // D-034: nothing is remembered — an identical second call asks again.
  await resetConfirmCounter(client);
  await sendChat(client, `call run_js code="'again-'+(6*7)"`);
  await waitForConfirm(client);
  await clickButton(client, "Deny");
  await waitConfirmGone(client);
  await waitLog(client, "Got the tool result");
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
