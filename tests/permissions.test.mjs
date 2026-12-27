// D-030 permission tests — plain `node --test`, no browser, no wasm.
// Storage is injected (Map shim) and time is injected, so every decision
// is a pure function of (state, origin, tool metadata, source).

import test from "node:test";
import assert from "node:assert/strict";

import {
  Permissions,
  PERMISSIONS_KEY,
  PERMISSIONS_VERSION,
  fingerprintSource,
  isHttpOrigin,
  sanitizePermissions,
  isAllowedInState,
  decideConfirm,
} from "../static/permissions.js";

const ORIGIN = "https://example.com";
const SOURCE_A = "return args.code;";
const SOURCE_B = "return await (0, eval)(args.code);";

function permsAt(storage = new Map(), start = 1_000) {
  let t = start;
  const perms = new Permissions({ storage, now: () => t });
  return { perms, storage, tick: (ms = 1) => (t += ms), at: () => t };
}

// --- pure helpers ---------------------------------------------------------

test("fingerprintSource is deterministic, sync, and changes with source", () => {
  assert.equal(fingerprintSource(SOURCE_A), fingerprintSource(SOURCE_A));
  assert.match(fingerprintSource(SOURCE_A), /^v1:/);
  assert.notEqual(fingerprintSource(SOURCE_A), fingerprintSource(SOURCE_B));
  assert.notEqual(fingerprintSource("return 1;"), fingerprintSource("return 1; "));
  assert.equal(fingerprintSource("héllo"), fingerprintSource("héllo"));
  assert.equal(fingerprintSource(null), null);
  assert.equal(fingerprintSource(undefined), null);
});

test("isHttpOrigin accepts exact http(s) origins only", () => {
  assert.equal(isHttpOrigin("https://example.com"), true);
  assert.equal(isHttpOrigin("http://localhost:8787"), true);
  assert.equal(isHttpOrigin("https://sub.example.com:8443"), true);
  // Non-exact / unsafe spellings are rejected rather than normalized.
  assert.equal(isHttpOrigin("https://example.com/"), false);
  assert.equal(isHttpOrigin("https://example.com/path"), false);
  assert.equal(isHttpOrigin("https://EXAMPLE.com"), false);
  assert.equal(isHttpOrigin("https://example.com:443"), false);
  assert.equal(isHttpOrigin("https://user@example.com"), false);
  assert.equal(isHttpOrigin("http://"), false);
  // Opaque and non-web origins never get a permission scope.
  assert.equal(isHttpOrigin("null"), false);
  assert.equal(isHttpOrigin("standalone"), false);
  assert.equal(isHttpOrigin("file:///tmp/x"), false);
  assert.equal(isHttpOrigin("chrome-extension://abc"), false);
  assert.equal(isHttpOrigin("javascript:alert(1)"), false);
  assert.equal(isHttpOrigin(""), false);
  assert.equal(isHttpOrigin(null), false);
  assert.equal(isHttpOrigin(undefined), false);
});

test("decideConfirm: origin + tool metadata + source fingerprint must match", () => {
  const state = {
    version: PERMISSIONS_VERSION,
    sites: {
      [ORIGIN]: {
        run_js: { fingerprint: fingerprintSource(SOURCE_A), allowedAt: 5 },
      },
    },
  };
  const tool = { name: "run_js", source: SOURCE_A };
  const ok = decideConfirm({ origin: ORIGIN, tool, state });
  assert.equal(ok.autoAllow, true);
  assert.equal(ok.reason, "matched");
  assert.equal(ok.fingerprint, fingerprintSource(SOURCE_A));

  // Origin absent / unverified.
  assert.equal(decideConfirm({ origin: null, tool, state }).autoAllow, false);
  assert.equal(decideConfirm({ origin: null, tool, state }).reason, "no-verified-origin");
  assert.equal(decideConfirm({ origin: "standalone", tool, state }).autoAllow, false);
  assert.equal(decideConfirm({ origin: "http://example.com", tool, state }).autoAllow, false);
  // Tool metadata missing or nameless.
  assert.equal(decideConfirm({ origin: ORIGIN, tool: null, state }).reason, "missing-tool-metadata");
  assert.equal(decideConfirm({ origin: ORIGIN, tool: { source: SOURCE_A }, state }).reason, "missing-tool-metadata");
  // Source missing.
  assert.equal(decideConfirm({ origin: ORIGIN, tool: { name: "run_js" }, state }).reason, "missing-tool-source");
  assert.equal(decideConfirm({ origin: ORIGIN, tool: { name: "run_js", source: "" }, state }).reason, "missing-tool-source");
  // Unstored tool / changed source.
  assert.equal(decideConfirm({ origin: ORIGIN, tool: { name: "other", source: SOURCE_A }, state }).reason, "not-allowed");
  assert.equal(decideConfirm({ origin: ORIGIN, tool: { name: "run_js", source: SOURCE_B }, state }).reason, "source-changed");
});

// --- grants & scoping -----------------------------------------------------

test("origin isolation: scheme, port, subdomain and hostname differ", () => {
  const { perms } = permsAt();
  assert.ok(perms.allowAlways("https://example.com", "run_js", SOURCE_A));

  const allowed = [
    ["https://example.com", true],
    ["http://example.com", false],
    ["https://example.com:8443", false],
    ["https://sub.example.com", false],
    ["https://evil-example.com", false],
    ["https://example.org", false],
  ];
  for (const [origin, expected] of allowed) {
    assert.equal(perms.isAllowed(origin, "run_js", SOURCE_A), expected, origin);
    const d = decideConfirm({
      origin,
      tool: { name: "run_js", source: SOURCE_A },
      state: perms.snapshot(),
    });
    assert.equal(d.autoAllow, expected, origin);
  }
  assert.deepEqual(perms.list("https://example.com").map((e) => e.name), ["run_js"]);
  assert.deepEqual(perms.list("http://example.com"), []);
  assert.deepEqual(perms.list("https://sub.example.com"), []);
});

test("per-tool scope: same origin + source, different tool name does not match", () => {
  const { perms } = permsAt();
  assert.ok(perms.allowAlways(ORIGIN, "run_js", SOURCE_A));
  assert.equal(perms.isAllowed(ORIGIN, "run_js", SOURCE_A), true);
  assert.equal(perms.isAllowed(ORIGIN, "click_button", SOURCE_A), false);
  assert.equal(
    decideConfirm({
      origin: ORIGIN,
      tool: { name: "click_button", source: SOURCE_A },
      state: perms.snapshot(),
    }).reason,
    "not-allowed",
  );

  // Any confirm-gated tool can be allowed, not only run_js.
  assert.ok(perms.allowAlways(ORIGIN, "click_button", SOURCE_B));
  assert.equal(perms.isAllowed(ORIGIN, "click_button", SOURCE_B), true);
  assert.equal(perms.isAllowed(ORIGIN, "click_button", SOURCE_A), false);
  assert.deepEqual(perms.list(ORIGIN).map((e) => e.name), ["click_button", "run_js"]);
});

test("source change re-prompts until the new source is allowed", () => {
  const { perms, tick } = permsAt();
  perms.allowAlways(ORIGIN, "run_js", SOURCE_A);
  assert.equal(perms.isAllowed(ORIGIN, "run_js", SOURCE_A), true);
  assert.equal(perms.isAllowed(ORIGIN, "run_js", SOURCE_B), false);
  const before = perms.snapshot().sites[ORIGIN].run_js.fingerprint;

  const ask = decideConfirm({
    origin: ORIGIN,
    tool: { name: "run_js", source: SOURCE_B },
    state: perms.snapshot(),
  });
  assert.equal(ask.autoAllow, false);
  assert.equal(ask.reason, "source-changed");

  tick(25);
  perms.allowAlways(ORIGIN, "run_js", SOURCE_B);
  assert.equal(perms.isAllowed(ORIGIN, "run_js", SOURCE_A), false);
  assert.equal(perms.isAllowed(ORIGIN, "run_js", SOURCE_B), true);
  const after = perms.snapshot().sites[ORIGIN].run_js;
  assert.notEqual(after.fingerprint, before);
  assert.equal(after.allowedAt, 1_025);
  assert.equal(
    decideConfirm({
      origin: ORIGIN,
      tool: { name: "run_js", source: SOURCE_B },
      state: perms.snapshot(),
    }).autoAllow,
    true,
  );
});

test("revoke removes only the requested (origin, tool) grant", () => {
  const { perms, storage } = permsAt();
  perms.allowAlways(ORIGIN, "run_js", SOURCE_A);
  perms.allowAlways(ORIGIN, "click_button", SOURCE_B);
  perms.allowAlways("https://other.test", "run_js", SOURCE_A);

  assert.equal(perms.revoke(ORIGIN, "run_js"), true);
  assert.equal(perms.isAllowed(ORIGIN, "run_js", SOURCE_A), false);
  assert.equal(perms.isAllowed(ORIGIN, "click_button", SOURCE_B), true);
  assert.equal(perms.isAllowed("https://other.test", "run_js", SOURCE_A), true);
  assert.equal(perms.revoke(ORIGIN, "run_js"), false);

  assert.equal(perms.revoke(ORIGIN, "click_button"), true);
  assert.equal(perms.revoke("https://other.test", "run_js"), true);
  assert.deepEqual(perms.list(ORIGIN), []);
  assert.equal(storage.has(PERMISSIONS_KEY), false, "empty state removes the storage key");
  assert.equal(perms.revoke("standalone", "run_js"), false);
  assert.equal(perms.revoke(null, "run_js"), false);
});

test("revocation/allow write failures are reported and leave stored state intact", () => {
  const base = new Map([
    [
      PERMISSIONS_KEY,
      JSON.stringify({
        version: PERMISSIONS_VERSION,
        sites: { [ORIGIN]: { run_js: { fingerprint: fingerprintSource(SOURCE_A), allowedAt: 7 } } },
      }),
    ],
  ]);
  const readOnly = {
    getItem: (k) => (base.has(k) ? base.get(k) : null),
    setItem() {
      throw new Error("quota exceeded");
    },
    removeItem() {
      throw new Error("storage denied");
    },
  };
  const perms = new Permissions({ storage: readOnly, now: () => 1 });
  assert.equal(perms.isAllowed(ORIGIN, "run_js", SOURCE_A), true);
  assert.equal(perms.allowAlways(ORIGIN, "run_js", SOURCE_B), null);
  assert.equal(perms.isAllowed(ORIGIN, "run_js", SOURCE_A), true);
  assert.equal(perms.isAllowed(ORIGIN, "run_js", SOURCE_B), false);
  assert.equal(perms.revoke(ORIGIN, "run_js"), false);
  assert.equal(perms.isAllowed(ORIGIN, "run_js", SOURCE_A), true);
});

// --- persistence rules ----------------------------------------------------

test("versioned storage document shape + injected clock", () => {
  const { perms, storage } = permsAt(new Map(), 4_200);
  const entry = perms.allowAlways(ORIGIN, "run_js", SOURCE_A);
  assert.deepEqual(entry, {
    origin: ORIGIN,
    name: "run_js",
    fingerprint: fingerprintSource(SOURCE_A),
    allowedAt: 4_200,
  });
  const raw = JSON.parse(storage.get(PERMISSIONS_KEY));
  assert.equal(raw.version, PERMISSIONS_VERSION);
  assert.deepEqual(raw.sites[ORIGIN].run_js, {
    fingerprint: fingerprintSource(SOURCE_A),
    allowedAt: 4_200,
  });
  assert.deepEqual(perms.list(ORIGIN), [
    { name: "run_js", fingerprint: fingerprintSource(SOURCE_A), allowedAt: 4_200 },
  ]);
});

test("allow-once is not persisted; read-only checks never write", () => {
  const { perms, storage } = permsAt();
  const tool = { name: "run_js", source: SOURCE_A };
  // Simulate "Allow once": decide/check only, never call allowAlways.
  assert.equal(decideConfirm({ origin: ORIGIN, tool, state: perms.snapshot() }).autoAllow, false);
  assert.equal(perms.isAllowed(ORIGIN, "run_js", SOURCE_A), false);
  assert.deepEqual(perms.list(ORIGIN), []);
  assert.equal(perms.revoke(ORIGIN, "run_js"), false);
  assert.equal(storage.size, 0);
  // The next confirm still asks.
  assert.equal(decideConfirm({ origin: ORIGIN, tool, state: perms.snapshot() }).autoAllow, false);
});

test("standalone / unknown / opaque sites are never persisted", () => {
  const { perms, storage } = permsAt();
  const bad = [
    null,
    undefined,
    "",
    "standalone",
    "null",
    "file:///tmp/x",
    "chrome-extension://abc",
    "http://",
    "https://example.com/path",
    "https://user@example.com",
  ];
  for (const origin of bad) {
    assert.equal(perms.allowAlways(origin, "run_js", SOURCE_A), null, String(origin));
    assert.equal(perms.isAllowed(origin, "run_js", SOURCE_A), false, String(origin));
    assert.deepEqual(perms.list(origin), [], String(origin));
    assert.equal(perms.revoke(origin, "run_js"), false, String(origin));
  }
  assert.equal(storage.size, 0);
  // Even a hand-crafted state with a standalone "site" is dropped.
  const state = {
    version: PERMISSIONS_VERSION,
    sites: {
      standalone: { run_js: { fingerprint: fingerprintSource(SOURCE_A), allowedAt: 1 } },
      null: { run_js: { fingerprint: fingerprintSource(SOURCE_A), allowedAt: 1 } },
      [ORIGIN]: { run_js: { fingerprint: fingerprintSource(SOURCE_A), allowedAt: 1 } },
    },
  };
  const clean = sanitizePermissions(state);
  assert.deepEqual(Object.keys(clean.sites), [ORIGIN]);
  assert.equal(isAllowedInState(state, "standalone", "run_js", SOURCE_A), false);
  assert.equal(
    decideConfirm({ origin: "standalone", tool: { name: "run_js", source: SOURCE_A }, state }).autoAllow,
    false,
  );
});

test("corrupt and old-version storage is tolerated and sanitized", () => {
  // Corrupt JSON.
  {
    const storage = new Map([[PERMISSIONS_KEY, "{not json"]]);
    const { perms } = permsAt(storage);
    assert.deepEqual(perms.list(ORIGIN), []);
    assert.equal(perms.isAllowed(ORIGIN, "run_js", SOURCE_A), false);
    assert.ok(perms.allowAlways(ORIGIN, "run_js", SOURCE_A));
    assert.equal(JSON.parse(storage.get(PERMISSIONS_KEY)).version, PERMISSIONS_VERSION);
  }
  // Old version document with otherwise-valid-looking entry is ignored.
  {
    const storage = new Map([
      [
        PERMISSIONS_KEY,
        JSON.stringify({
          version: 0,
          sites: { [ORIGIN]: { run_js: { fingerprint: fingerprintSource(SOURCE_A), allowedAt: 1 } } },
        }),
      ],
    ]);
    const { perms } = permsAt(storage);
    assert.equal(perms.isAllowed(ORIGIN, "run_js", SOURCE_A), false);
    assert.deepEqual(perms.list(ORIGIN), []);
    perms.allowAlways(ORIGIN, "run_js", SOURCE_A);
    assert.equal(JSON.parse(storage.get(PERMISSIONS_KEY)).version, PERMISSIONS_VERSION);
  }
  // Wrong shapes, invalid origins, malformed entries, prototype-pollution keys.
  {
    const raw = {
      version: PERMISSIONS_VERSION,
      sites: {
        [ORIGIN]: {
          good: { fingerprint: "fp-good", allowedAt: 7 },
          bad_fp: { fingerprint: "", allowedAt: 1 },
          bad_entry: "nope",
          __proto__: { fingerprint: "polluted", allowedAt: 1 },
        },
        "not-an-origin": { x: { fingerprint: "fp", allowedAt: 1 } },
        "https://other.test": "not-an-object",
      },
    };
    // JSON.parse creates an own "__proto__" property; emulate that path.
    const parsed = JSON.parse(
      '{"version":1,"sites":{"https://example.com":{"good":{"fingerprint":"fp-good","allowedAt":7},' +
        '"bad_fp":{"fingerprint":"","allowedAt":1},"bad_entry":"nope",' +
        '"__proto__":{"fingerprint":"polluted","allowedAt":1}},' +
        '"not-an-origin":{"x":{"fingerprint":"fp","allowedAt":1}},' +
        '"https://other.test":"not-an-object"}}',
    );
    const clean = sanitizePermissions(parsed);
    assert.deepEqual(clean.sites, { [ORIGIN]: { good: { fingerprint: "fp-good", allowedAt: 7 } } });
    assert.equal(({}).fingerprint, undefined, "no prototype pollution");

    const storage = new Map([[PERMISSIONS_KEY, JSON.stringify(raw)]]);
    const { perms } = permsAt(storage);
    assert.deepEqual(perms.list(ORIGIN).map((e) => e.name), ["good"]);
    assert.equal(perms.isAllowed(ORIGIN, "good", "anything"), false);
    assert.equal(isAllowedInState(clean, ORIGIN, "good", "anything"), false);
  }
  // Storage that throws on read/write never crashes.
  {
    const throwing = {
      getItem() {
        throw new Error("denied");
      },
      setItem() {
        throw new Error("denied");
      },
      removeItem() {
        throw new Error("denied");
      },
    };
    const perms = new Permissions({ storage: throwing });
    assert.deepEqual(perms.list(ORIGIN), []);
    assert.equal(perms.isAllowed(ORIGIN, "run_js", SOURCE_A), false);
    assert.equal(perms.allowAlways(ORIGIN, "run_js", SOURCE_A), null);
    assert.equal(perms.revoke(ORIGIN, "run_js"), false);
  }
});
