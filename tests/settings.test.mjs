// D-031 Settings-lite tests — plain `node --test`, no browser, no wasm.
// Storage is injected (Map shim), so settings validation, sanitization,
// key editing semantics and persistence are pure/testable.

import test from "node:test";
import assert from "node:assert/strict";

import {
  Settings,
  SETTINGS_KEY,
  SETTINGS_VERSION,
  PRESETS,
  DEFAULT_SETTINGS,
  defaultSettings,
  getPreset,
  validateSettings,
  sanitizeSettings,
  hasSavedKey,
  summarizeSettings,
  describeSettings,
  buildWasmConfig,
  normalizeBaseUrl,
} from "../static/settings.js";

const VALID = {
  providerId: "ollama",
  baseUrl: "http://127.0.0.1:11434/v1",
  model: "llama3",
};

test("defaults are the fake preset and presets include verified local endpoints", () => {
  assert.deepEqual(defaultSettings(), {
    version: SETTINGS_VERSION,
    providerId: "fake",
    baseUrl: "http://127.0.0.1:8790/v1",
    model: "fake-model",
  });
  assert.equal("apiKey" in defaultSettings(), false);
  assert.deepEqual(DEFAULT_SETTINGS, defaultSettings());

  assert.deepEqual(PRESETS.map((p) => p.id), ["fake", "ollama", "llamacpp", "lmstudio", "custom"]);
  assert.equal(getPreset("fake").baseUrl, "http://127.0.0.1:8790/v1");
  assert.equal(getPreset("fake").model, "fake-model");
  assert.equal(getPreset("ollama").baseUrl, "http://127.0.0.1:11434/v1");
  assert.equal(getPreset("ollama").model, "");
  // llama.cpp current default port is 9931; Docker images may still use 8080.
  assert.equal(getPreset("llamacpp").baseUrl, "http://127.0.0.1:9931/v1");
  assert.equal(getPreset("llamacpp").model, "");
  assert.match(getPreset("llamacpp").note, /9931/);
  assert.match(getPreset("llamacpp").note, /8080/);
  assert.equal(getPreset("lmstudio").baseUrl, "http://127.0.0.1:1234/v1");
  assert.equal(getPreset("lmstudio").model, "");
  assert.match(getPreset("lmstudio").note, /CORS/i);
  assert.equal(getPreset("custom").baseUrl, "");
  assert.equal(getPreset("custom").model, "");
  // Unknown / proto-ish ids never resolve to an object.
  assert.equal(getPreset("nope"), null);
  assert.equal(getPreset("__proto__"), null);
  assert.equal(getPreset("constructor"), null);
});

test("validateSettings requires non-empty valid http(s) baseUrl and model", () => {
  const ok = validateSettings({ ...VALID, baseUrl: "  https://example.com/v1/  ", model: "  m1  " });
  assert.equal(ok.ok, true);
  assert.deepEqual(ok.config, {
    providerId: "ollama",
    baseUrl: "https://example.com/v1/",
    model: "m1",
  });

  for (const badUrl of [
    "",
    "   ",
    undefined,
    null,
    "not a url",
    "ftp://127.0.0.1:11434/v1",
    "file:///tmp/x",
    "javascript:alert(1)",
    "data:text/plain,x",
    "http://",
    "//127.0.0.1:11434/v1",
    "http://user:pass@example.com/v1",
  ]) {
    const res = validateSettings({ ...VALID, baseUrl: badUrl });
    assert.equal(res.ok, false, String(badUrl));
    assert.ok(res.errors.baseUrl, String(badUrl));
    assert.equal(res.config, null);
  }

  for (const badModel of ["", "   ", undefined, null, 42]) {
    const res = validateSettings({ ...VALID, model: badModel });
    assert.equal(res.ok, false, String(badModel));
    assert.ok(res.errors.model, String(badModel));
  }
  assert.ok(validateSettings({ ...VALID, model: "x".repeat(501) }).errors.model);

  const badProvider = validateSettings({ ...VALID, providerId: "unknown" });
  assert.equal(badProvider.ok, false);
  assert.ok(badProvider.errors.providerId);
  assert.equal(validateSettings(null).ok, false);
  assert.equal(validateSettings([]).ok, false);

  assert.equal(normalizeBaseUrl("https://example.com/v1"), "https://example.com/v1");
  assert.equal(normalizeBaseUrl("javascript:alert(1)"), null);
});

test("settings round-trip through versioned storage; clear resets to defaults", () => {
  const storage = new Map();
  const settings = new Settings({ storage });
  assert.deepEqual(settings.get(), defaultSettings());

  const saved = settings.save({
    providerId: "custom",
    baseUrl: "https://api.example.com/v1",
    model: "my-model",
    apiKey: "sk-test-123",
  });
  assert.equal(saved.ok, true);
  assert.equal(Object.prototype.hasOwnProperty.call(saved, "apiKey"), false);
  assert.equal("apiKey" in saved.summary, false);

  const raw = JSON.parse(storage.get(SETTINGS_KEY));
  assert.equal(raw.version, SETTINGS_VERSION);
  assert.deepEqual(raw, {
    version: SETTINGS_VERSION,
    providerId: "custom",
    baseUrl: "https://api.example.com/v1",
    model: "my-model",
    apiKey: "sk-test-123",
  });

  // A fresh instance (reload) reads the same persisted document.
  const reloaded = new Settings({ storage });
  assert.deepEqual(reloaded.get(), raw);
  assert.deepEqual(reloaded.summary(), {
    version: SETTINGS_VERSION,
    providerId: "custom",
    providerLabel: "Custom (OpenAI-compatible)",
    baseUrl: "https://api.example.com/v1",
    model: "my-model",
    hasSavedKey: true,
  });

  assert.equal(reloaded.clear(), true);
  assert.equal(storage.has(SETTINGS_KEY), false);
  assert.deepEqual(reloaded.get(), defaultSettings());
  assert.equal(reloaded.summary().hasSavedKey, false);
});

test("corrupt, old-version, wrong-shape and invalid stored docs sanitize to defaults", () => {
  const docs = [
    "{not json",
    JSON.stringify({ version: 0, providerId: "fake", baseUrl: "http://127.0.0.1:8790/v1", model: "fake-model", apiKey: "old-key" }),
    JSON.stringify({ providerId: "fake", baseUrl: "http://127.0.0.1:8790/v1", model: "fake-model" }),
    JSON.stringify({ version: 1 }),
    JSON.stringify({ version: 1, providerId: "unknown", baseUrl: "http://127.0.0.1:8790/v1", model: "m" }),
    JSON.stringify({ version: 1, providerId: "custom", baseUrl: "ftp://host/v1", model: "m" }),
    JSON.stringify({ version: 1, providerId: "custom", baseUrl: "https://host/v1", model: "   " }),
    JSON.stringify([1, 2, 3]),
    JSON.stringify("nope"),
    JSON.stringify(null),
  ];
  for (const doc of docs) {
    const storage = new Map([[SETTINGS_KEY, doc]]);
    const settings = new Settings({ storage });
    assert.deepEqual(settings.get(), defaultSettings(), doc);
    assert.equal(settings.summary().hasSavedKey, false, doc);
    assert.equal("apiKey" in settings.get(), false, doc);
  }

  // An old-version document with a key must not leak that key into defaults.
  const oldStorage = new Map([
    [SETTINGS_KEY, JSON.stringify({ version: 0, providerId: "ollama", baseUrl: VALID.baseUrl, model: "x", apiKey: "old-key" })],
  ]);
  assert.equal(new Settings({ storage: oldStorage }).get().apiKey, undefined);

  // A malformed key field is dropped, but valid config survives.
  const badKeyStorage = new Map([
    [SETTINGS_KEY, JSON.stringify({ version: 1, providerId: "ollama", baseUrl: VALID.baseUrl, model: "x", apiKey: 12345 })],
  ]);
  assert.deepEqual(new Settings({ storage: badKeyStorage }).get(), {
    version: 1,
    providerId: "ollama",
    baseUrl: VALID.baseUrl,
    model: "x",
  });

  // Throwing storage never breaks startup.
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
  const broken = new Settings({ storage: throwing });
  assert.deepEqual(broken.get(), defaultSettings());
  assert.deepEqual(broken.summary(), summarizeSettings(defaultSettings()));
  assert.equal(broken.save({ ...VALID, apiKey: "x" }).ok, false);
  assert.equal(broken.clear(), false);
});

test("storage write failures are reported and leave stored state intact", () => {
  const base = new Map([
    [
      SETTINGS_KEY,
      JSON.stringify({
        version: 1,
        providerId: "ollama",
        baseUrl: VALID.baseUrl,
        model: "llama3",
        apiKey: "keep-me",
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
  const settings = new Settings({ storage: readOnly });
  assert.equal(settings.get().model, "llama3");
  const res = settings.save({
    providerId: "custom",
    baseUrl: "https://example.com/v1",
    model: "new-model",
    apiKey: "new-key",
  });
  assert.equal(res.ok, false);
  assert.ok(res.errors.storage);
  assert.equal(JSON.stringify(res).includes("new-key"), false);
  // Previous document is intact.
  assert.equal(settings.get().providerId, "ollama");
  assert.equal(settings.get().apiKey, "keep-me");
  assert.equal(settings.clear(), false);
  assert.equal(settings.get().providerId, "ollama");
});

test("blank key keeps saved key only for the same endpoint; removeKey clears it", () => {
  const storage = new Map();
  const settings = new Settings({ storage });

  let res = settings.save({ ...VALID, apiKey: "  sk-secret  " });
  assert.equal(res.ok, true);
  // Trimmed key persists across reload.
  assert.equal(new Settings({ storage }).get().apiKey, "sk-secret");

  // Model change on the same endpoint + blank key keeps the saved key.
  res = settings.save({ ...VALID, model: "qwen2", apiKey: "" });
  assert.equal(res.ok, true);
  assert.equal(settings.get().model, "qwen2");
  assert.equal(settings.get().apiKey, "sk-secret");
  assert.equal(res.summary.hasSavedKey, true);

  // Whitespace-only input behaves like blank; trailing slash is same endpoint.
  res = settings.save({ ...VALID, baseUrl: VALID.baseUrl + "/", model: "qwen2", apiKey: "   " });
  assert.equal(res.ok, true);
  assert.equal(settings.get().apiKey, "sk-secret");

  // Changing baseUrl without entering a new key drops the old key (never
  // forwarded to the new endpoint).
  res = settings.save({
    providerId: "custom",
    baseUrl: "https://other.example/v1",
    model: "qwen2",
    apiKey: "",
  });
  assert.equal(res.ok, true);
  assert.equal("apiKey" in settings.get(), false);
  assert.equal(JSON.parse(storage.get(SETTINGS_KEY)).apiKey, undefined);
  assert.equal(settings.summary().hasSavedKey, false);

  // A newly entered key replaces the saved key.
  res = settings.save({
    providerId: "custom",
    baseUrl: "https://other.example/v1",
    model: "qwen2",
    apiKey: "sk-new",
  });
  assert.equal(res.ok, true);
  assert.equal(settings.get().apiKey, "sk-new");

  // removeKey wins even when the input contains a value.
  res = settings.save({
    providerId: "custom",
    baseUrl: "https://other.example/v1",
    model: "qwen2",
    apiKey: "sk-ignored",
    removeKey: true,
  });
  assert.equal(res.ok, true);
  assert.equal("apiKey" in settings.get(), false);
  assert.equal(res.summary.hasSavedKey, false);
  assert.equal(settings.hasSavedKey(), false);
});

test("invalid saves and overlong keys do not write or change stored state", () => {
  let writes = 0;
  const data = new Map([
    [
      SETTINGS_KEY,
      JSON.stringify({
        version: 1,
        providerId: "fake",
        baseUrl: "http://127.0.0.1:8790/v1",
        model: "fake-model",
        apiKey: "keep",
      }),
    ],
  ]);
  const storage = {
    getItem: (k) => (data.has(k) ? data.get(k) : null),
    setItem: (k, v) => {
      writes++;
      data.set(k, v);
    },
    removeItem: (k) => data.delete(k),
  };
  const settings = new Settings({ storage });

  const badUrl = settings.save({
    providerId: "custom",
    baseUrl: "javascript:alert(1)",
    model: "m",
    apiKey: "x",
  });
  assert.equal(badUrl.ok, false);
  assert.ok(badUrl.errors.baseUrl);
  assert.equal(writes, 0);
  assert.equal(settings.get().apiKey, "keep");

  const badModel = settings.save({
    providerId: "fake",
    baseUrl: "http://127.0.0.1:8790/v1",
    model: "   ",
    apiKey: "x",
  });
  assert.equal(badModel.ok, false);
  assert.ok(badModel.errors.model);
  assert.equal(writes, 0);

  const badKey = settings.save({
    providerId: "fake",
    baseUrl: "http://127.0.0.1:8790/v1",
    model: "fake-model",
    apiKey: "k".repeat(5000),
  });
  assert.equal(badKey.ok, false);
  assert.ok(badKey.errors.apiKey);
  assert.equal(writes, 0);
  assert.equal(settings.get().apiKey, "keep");
});

test("key is omitted from summaries, descriptions and save results", () => {
  const secret = "sk-very-secret-value-123";
  const storage = new Map();
  const settings = new Settings({ storage });
  const res = settings.save({
    providerId: "custom",
    baseUrl: "https://api.example/v1",
    model: "m",
    apiKey: secret,
  });
  assert.equal(res.ok, true);
  assert.equal(hasSavedKey(settings.get()), true);

  const safeValues = [
    res,
    res.summary,
    settings.summary(),
    summarizeSettings(settings.get()),
    describeSettings(settings.get()),
  ];
  for (const value of safeValues) {
    assert.equal(JSON.stringify(value).includes(secret), false);
    if (value && typeof value === "object") {
      assert.equal(Object.prototype.hasOwnProperty.call(value, "apiKey"), false);
    }
  }
  assert.equal(settings.summary().hasSavedKey, true);
  assert.match(describeSettings(settings.get()), /key saved/);
  assert.match(describeSettings(settings.get()), /Custom/);

  const noKeySummary = summarizeSettings(defaultSettings());
  assert.equal(noKeySummary.hasSavedKey, false);
  assert.equal(hasSavedKey(defaultSettings()), false);
  assert.equal(hasSavedKey(null), false);
  assert.equal(hasSavedKey({ apiKey: "   " }), false);
});

test("buildWasmConfig forwards only model/baseUrl/apiKey and omits absent/blank key", () => {
  assert.equal(buildWasmConfig(null), null);
  assert.equal(buildWasmConfig(undefined), null);
  assert.equal(buildWasmConfig({}), null);
  assert.equal(buildWasmConfig({ model: "m", baseUrl: "ftp://host/v1" }), null);
  assert.equal(buildWasmConfig({ model: "   ", baseUrl: "https://host/v1" }), null);

  assert.deepEqual(buildWasmConfig({ model: " m ", baseUrl: " http://127.0.0.1:8790/v1 " }), {
    model: "m",
    baseUrl: "http://127.0.0.1:8790/v1",
  });

  const withKey = buildWasmConfig({
    version: 1,
    providerId: "custom",
    baseUrl: "https://api.example/v1",
    model: "m",
    apiKey: "sk-1",
  });
  assert.deepEqual(withKey, { model: "m", baseUrl: "https://api.example/v1", apiKey: "sk-1" });
  assert.deepEqual(Object.keys(withKey).sort(), ["apiKey", "baseUrl", "model"]);

  const blankKey = buildWasmConfig({
    version: 1,
    providerId: "custom",
    baseUrl: "https://api.example/v1",
    model: "m",
    apiKey: "   ",
  });
  assert.deepEqual(blankKey, { model: "m", baseUrl: "https://api.example/v1" });
  assert.equal("apiKey" in blankKey, false);

  // A safe summary only says hasSavedKey; it can never synthesize a key.
  const fromSummary = buildWasmConfig(
    summarizeSettings({
      version: 1,
      providerId: "custom",
      baseUrl: "https://api.example/v1",
      model: "m",
      apiKey: "sk-secret",
    }),
  );
  assert.deepEqual(fromSummary, { model: "m", baseUrl: "https://api.example/v1" });
  assert.equal("apiKey" in fromSummary, false);
});

test("prototype pollution keys and extra fields are ignored", () => {
  const polluted = JSON.parse(
    '{"version":1,"providerId":"custom","baseUrl":"https://api.example/v1","model":"m",' +
      '"apiKey":"sk-1","__proto__":{"polluted":true},' +
      '"constructor":{"prototype":{"polluted":true}},"extra":"ignored"}',
  );
  const clean = sanitizeSettings(polluted);
  assert.deepEqual(clean, {
    version: 1,
    providerId: "custom",
    baseUrl: "https://api.example/v1",
    model: "m",
    apiKey: "sk-1",
  });
  assert.equal({}.polluted, undefined);

  const storage = new Map([[SETTINGS_KEY, JSON.stringify(polluted)]]);
  const settings = new Settings({ storage });
  assert.equal(settings.get().providerId, "custom");
  assert.equal({}.polluted, undefined);
  assert.equal(Object.keys(settings.summary()).includes("__proto__"), false);
  assert.equal(Object.keys(settings.summary()).includes("extra"), false);

  // Saving builds a fresh fixed-shape document (no extra/proto keys).
  const res = settings.save({
    providerId: "fake",
    baseUrl: "http://127.0.0.1:8790/v1",
    model: "fake-model",
  });
  assert.equal(res.ok, true);
  const written = JSON.parse(storage.get(SETTINGS_KEY));
  assert.deepEqual(Object.keys(written).sort(), ["baseUrl", "model", "providerId", "version"]);
  assert.equal({}.polluted, undefined);

  // Draft with an own __proto__ field is not merged into the saved doc.
  const draft = JSON.parse(
    '{"providerId":"fake","baseUrl":"http://127.0.0.1:8790/v1","model":"fake-model","__proto__":{"polluted":true}}',
  );
  assert.equal(settings.save(draft).ok, true);
  assert.equal({}.polluted, undefined);
  assert.equal(JSON.parse(storage.get(SETTINGS_KEY)).polluted, undefined);

  // An inherited removeKey flag is ignored just like inherited value fields.
  assert.equal(settings.save({ providerId: "fake", baseUrl: "http://127.0.0.1:8790/v1", model: "fake-model", apiKey: "sk-keep" }).ok, true);
  const inheritedRemove = Object.assign(Object.create({ removeKey: true }), {
    providerId: "fake",
    baseUrl: "http://127.0.0.1:8790/v1",
    model: "fake-model",
    apiKey: "",
  });
  assert.equal(settings.save(inheritedRemove).ok, true);
  assert.equal(settings.get().apiKey, "sk-keep");
});
