// settings.js — D-031 Settings-lite: iframe-owned provider settings.
//
// Design rules:
//   - pure, injected storage (default: localStorage), node-testable;
//   - settings live ONLY in this panel's origin localStorage under
//     `agent-web:settings` (shared across host sites per D-001);
//   - the API key persists here too, is never rendered back in plain text,
//     and is never part of summaries/status/debug output;
//   - corrupt, old-version or malformed documents sanitize to defaults;
//   - storage exceptions never break startup (reads fall back to defaults,
//     writes report failure and leave the previous document untouched).
//
// Stored document shape (version 1):
//
//   { version: 1, providerId: "fake", baseUrl: "...", model: "...",
//     apiKey?: "..." }
//
// The API key is optional and omitted when blank/absent. It is kept on a
// blank save only when the endpoint (baseUrl) is unchanged, unless the
// caller explicitly asks to remove it (`removeKey: true`). Changing the
// base URL never forwards an old key to the new endpoint.

export const SETTINGS_KEY = "agent-web:settings";
export const SETTINGS_VERSION = 1;

// Verified local presets (2026-12-27). Fake stays the dev default.
export const PRESETS = Object.freeze([
  Object.freeze({
    id: "fake",
    label: "Fake (test provider)",
    baseUrl: "http://127.0.0.1:8790/v1",
    model: "fake-model",
    note: "Dev default — local canned provider (make fake-provider). No API key required.",
  }),
  Object.freeze({
    id: "ollama",
    label: "Ollama",
    baseUrl: "http://127.0.0.1:11434/v1",
    model: "",
    note: "Local Ollama — no API key required (an optional key is allowed). Enter a model name.",
  }),
  Object.freeze({
    id: "llamacpp",
    label: "llama.cpp",
    baseUrl: "http://127.0.0.1:9931/v1",
    model: "",
    note: "llama.cpp server — current default port is 9931 (Docker images may still use 8080). Enter a model name.",
  }),
  Object.freeze({
    id: "lmstudio",
    label: "LM Studio",
    baseUrl: "http://127.0.0.1:1234/v1",
    model: "",
    note: "LM Studio — enable CORS in LM Studio; the port may be changed. Enter a model name.",
  }),
  Object.freeze({
    id: "custom",
    label: "Custom (OpenAI-compatible)",
    baseUrl: "",
    model: "",
    note: "Any OpenAI-compatible endpoint (http/https). Enter the base URL and model.",
  }),
]);

export const DEFAULT_SETTINGS = Object.freeze({
  version: SETTINGS_VERSION,
  providerId: "fake",
  baseUrl: "http://127.0.0.1:8790/v1",
  model: "fake-model",
});

const MAX_BASE_URL_LENGTH = 2048;
const MAX_MODEL_LENGTH = 500;
const MAX_API_KEY_LENGTH = 4096;
const FORBIDDEN_KEYS = new Set(["__proto__", "constructor", "prototype"]);

function hasOwn(obj, key) {
  return Object.prototype.hasOwnProperty.call(obj, key);
}

export function defaultSettings() {
  return {
    version: DEFAULT_SETTINGS.version,
    providerId: DEFAULT_SETTINGS.providerId,
    baseUrl: DEFAULT_SETTINGS.baseUrl,
    model: DEFAULT_SETTINGS.model,
  };
}

export function getPreset(id) {
  if (typeof id !== "string" || FORBIDDEN_KEYS.has(id)) return null;
  return PRESETS.find((preset) => preset.id === id) ?? null;
}

/// Valid http(s) base URL with no embedded credentials. Returns the trimmed
/// URL or null.
export function normalizeBaseUrl(value) {
  if (typeof value !== "string") return null;
  const trimmed = value.trim();
  if (trimmed.length === 0 || trimmed.length > MAX_BASE_URL_LENGTH) return null;
  let url;
  try {
    url = new URL(trimmed);
  } catch {
    return null;
  }
  if (url.protocol !== "http:" && url.protocol !== "https:") return null;
  if (!url.hostname) return null;
  if (url.username || url.password) return null;
  return trimmed;
}

/// Non-empty model id (trimmed) or null.
export function normalizeModel(value) {
  if (typeof value !== "string") return null;
  const trimmed = value.trim();
  if (trimmed.length === 0 || trimmed.length > MAX_MODEL_LENGTH) return null;
  return trimmed;
}

function endpointKey(baseUrl) {
  const normalized = normalizeBaseUrl(baseUrl);
  if (!normalized) return null;
  try {
    // Canonicalize case/default-port via URL(), then ignore trailing slash.
    return new URL(normalized).href.replace(/\/+$/, "");
  } catch {
    return null;
  }
}

/// Pure validator for a settings draft. Returns { ok, errors, config } where
/// config contains only { providerId, baseUrl, model }.
export function validateSettings(draft) {
  const errors = {};
  if (!draft || typeof draft !== "object" || Array.isArray(draft)) {
    return { ok: false, errors: { form: "Settings must be an object." }, config: null };
  }
  const providerId = hasOwn(draft, "providerId") ? draft.providerId : undefined;
  if (!getPreset(providerId)) {
    errors.providerId = "Choose a provider preset.";
  }
  const baseUrl = hasOwn(draft, "baseUrl") ? normalizeBaseUrl(draft.baseUrl) : null;
  if (!baseUrl) {
    const raw = hasOwn(draft, "baseUrl") ? draft.baseUrl : undefined;
    errors.baseUrl =
      typeof raw === "string" && raw.trim().length > 0
        ? "Base URL must be a valid http(s) URL without embedded credentials."
        : "Base URL is required.";
  }
  const model = hasOwn(draft, "model") ? normalizeModel(draft.model) : null;
  if (!model) {
    const raw = hasOwn(draft, "model") ? draft.model : undefined;
    errors.model =
      typeof raw === "string" && raw.trim().length > 0
        ? "Model name is too long."
        : "Model is required.";
  }
  if (Object.keys(errors).length > 0) return { ok: false, errors, config: null };
  return { ok: true, errors: {}, config: { providerId, baseUrl, model } };
}

/// Pure sanitizer for parsed storage. Any invalid document (wrong version,
/// wrong shape, unknown preset, bad URL/model) falls back to defaults; a
/// malformed apiKey field is simply dropped from an otherwise-valid config.
/// Fresh objects are built field-by-field (no raw spreading) so prototype
/// pollution keys cannot survive.
export function sanitizeSettings(raw) {
  const fallback = defaultSettings();
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return fallback;
  if (!hasOwn(raw, "version") || raw.version !== SETTINGS_VERSION) return fallback;
  const providerId = hasOwn(raw, "providerId") ? raw.providerId : undefined;
  if (!getPreset(providerId)) return fallback;
  const baseUrl = hasOwn(raw, "baseUrl") ? normalizeBaseUrl(raw.baseUrl) : null;
  const model = hasOwn(raw, "model") ? normalizeModel(raw.model) : null;
  if (!baseUrl || !model) return fallback;

  const out = { version: SETTINGS_VERSION, providerId, baseUrl, model };
  if (hasOwn(raw, "apiKey") && typeof raw.apiKey === "string") {
    const key = raw.apiKey.trim();
    if (key.length > 0 && key.length <= MAX_API_KEY_LENGTH) out.apiKey = key;
  }
  return out;
}

/// True when a non-empty API key is present. Only a boolean crosses this
/// helper — the key value stays out of summaries/status/debug output.
export function hasSavedKey(settings) {
  return hasOwn(settings && typeof settings === "object" ? settings : {}, "apiKey") &&
    typeof settings.apiKey === "string" &&
    settings.apiKey.trim().length > 0;
}

/// Safe summary for UI/debug: never includes the API key value. Only its
/// presence is exposed as `hasSavedKey`.
export function summarizeSettings(settings) {
  const clean = sanitizeSettings(settings);
  const preset = getPreset(clean.providerId);
  return {
    version: clean.version,
    providerId: clean.providerId,
    providerLabel: preset ? preset.label : clean.providerId,
    baseUrl: clean.baseUrl,
    model: clean.model,
    hasSavedKey: hasSavedKey(clean),
  };
}

/// Human-readable safe summary (presence only, never the key).
export function describeSettings(settings) {
  const s = summarizeSettings(settings);
  return `${s.providerLabel}: ${s.model} @ ${s.baseUrl}${s.hasSavedKey ? " (key saved)" : ""}`;
}

/// Build the minimal config bag handed directly to wasm start(). Accepts
/// either a full settings document or a D-013-style {model, baseUrl,
/// apiKey?} bag. Returns null unless model and baseUrl are valid. apiKey is
/// included only when non-empty; extra fields are never forwarded.
export function buildWasmConfig(input) {
  if (!input || typeof input !== "object" || Array.isArray(input)) return null;
  const baseUrl = hasOwn(input, "baseUrl") ? normalizeBaseUrl(input.baseUrl) : null;
  const model = hasOwn(input, "model") ? normalizeModel(input.model) : null;
  if (!baseUrl || !model) return null;
  const out = { model, baseUrl };
  if (hasOwn(input, "apiKey") && typeof input.apiKey === "string") {
    const key = input.apiKey.trim();
    if (key.length > 0 && key.length <= MAX_API_KEY_LENGTH) out.apiKey = key;
  }
  return out;
}

function storageAdapter(storage) {
  if (!storage) return null;
  if (typeof storage.getItem === "function") return storage;
  if (storage instanceof Map) {
    return {
      getItem: (k) => (storage.has(k) ? storage.get(k) : null),
      setItem: (k, v) => storage.set(k, String(v)),
      removeItem: (k) => storage.delete(k),
    };
  }
  return null;
}

function defaultStorage() {
  try {
    return globalThis.localStorage ?? null;
  } catch {
    return null;
  }
}

export class Settings {
  constructor({ storage } = {}) {
    this.storage = storageAdapter(storage) ?? defaultStorage();
  }

  #read() {
    if (!this.storage) return defaultSettings();
    let raw;
    try {
      raw = this.storage.getItem(SETTINGS_KEY);
    } catch {
      return defaultSettings();
    }
    if (raw == null) return defaultSettings();
    let parsed;
    try {
      parsed = typeof raw === "string" ? JSON.parse(raw) : raw;
    } catch {
      return defaultSettings();
    }
    return sanitizeSettings(parsed);
  }

  #write(settings) {
    if (!this.storage) return false;
    try {
      this.storage.setItem(SETTINGS_KEY, JSON.stringify(settings));
      return true;
    } catch {
      return false;
    }
  }

  /// Current sanitized settings document (may include apiKey for the broker
  /// to pass directly to wasm start; callers must not render/log it).
  get() {
    return this.#read();
  }

  /// Safe summary (no apiKey value; presence only).
  summary() {
    return summarizeSettings(this.#read());
  }

  hasSavedKey() {
    return hasSavedKey(this.#read());
  }

  /// Validate + persist a draft. Blank apiKey keeps the existing saved key
  /// only when the base URL is unchanged and removeKey is false; removeKey
  /// always clears it. Returns { ok:true, summary } (never the key) or
  /// { ok:false, errors }.
  save(draft) {
    const checked = validateSettings(draft);
    if (!checked.ok) return { ok: false, errors: checked.errors };
    const existing = this.#read();
    const removeKey = hasOwn(draft, "removeKey") && draft.removeKey === true;
    const inputKey =
      draft && hasOwn(draft, "apiKey") && typeof draft.apiKey === "string"
        ? draft.apiKey.trim()
        : "";
    if (!removeKey && inputKey.length > MAX_API_KEY_LENGTH) {
      return { ok: false, errors: { apiKey: "API key is too long." } };
    }

    let apiKey = null;
    if (!removeKey) {
      if (inputKey.length > 0) {
        apiKey = inputKey;
      } else if (
        hasOwn(existing, "apiKey") &&
        typeof existing.apiKey === "string" &&
        endpointKey(existing.baseUrl) !== null &&
        endpointKey(existing.baseUrl) === endpointKey(checked.config.baseUrl)
      ) {
        apiKey = existing.apiKey;
      }
    }

    const next = {
      version: SETTINGS_VERSION,
      providerId: checked.config.providerId,
      baseUrl: checked.config.baseUrl,
      model: checked.config.model,
    };
    if (apiKey) next.apiKey = apiKey;
    if (!this.#write(next)) {
      return {
        ok: false,
        errors: { storage: "Could not save settings — browser storage is unavailable." },
      };
    }
    return { ok: true, summary: summarizeSettings(next) };
  }

  /// Remove the stored settings document (resets to defaults, key included).
  clear() {
    if (!this.storage) return false;
    try {
      this.storage.removeItem(SETTINGS_KEY);
      return true;
    } catch {
      return false;
    }
  }
}
