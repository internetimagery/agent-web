// permissions.js — D-010/D-015/D-030: page-tool "allow always" grants.
//
// Design rules:
//   - pure, injected storage (default: localStorage), node-testable;
//   - a grant is scoped to the EXACT verified site origin from the page
//     handshake (event.origin, http/https only) plus the tool name plus a
//     deterministic fingerprint of the tool's source. If the source
//     changes the fingerprint changes and the tool asks again;
//   - standalone / opaque / non-http(s) origins are never persisted;
//   - corrupt or older storage is treated as empty, never trusted.
//
// Storage key `agent-web:permissions` (iframe-origin localStorage, shared
// across host sites per D-001) holds a versioned document:
//
//   { version: 1,
//     sites: { "https://example.com": {
//       "run_js": { fingerprint: "v1:...", allowedAt: 1700000000000 }
//     } } }
//
// The fingerprint is synchronous change detection only — NOT a security
// boundary. A page that controls the iframe origin (or localStorage) can
// already do anything; the hash exists to notice a tool definition edit.

export const PERMISSIONS_KEY = "agent-web:permissions";
export const PERMISSIONS_VERSION = 1;

const FORBIDDEN_KEYS = new Set(["__proto__", "constructor", "prototype"]);

/// Exact http(s) origin only: no paths, credentials, opaque "null", file:,
/// chrome-extension:, data:, etc. event.origin is already canonical, so a
/// value that URL() would rewrite (trailing slash / default port / case) is
/// deliberately rejected rather than silently normalized.
export function isHttpOrigin(origin) {
  if (typeof origin !== "string" || origin.length === 0) return false;
  let url;
  try {
    url = new URL(origin);
  } catch {
    return false;
  }
  if (url.protocol !== "http:" && url.protocol !== "https:") return false;
  return url.origin === origin;
}

function hasOwn(obj, key) {
  return Object.prototype.hasOwnProperty.call(obj, key);
}

function isValidToolName(name) {
  return (
    typeof name === "string" &&
    name.length > 0 &&
    name.length <= 200 &&
    !FORBIDDEN_KEYS.has(name)
  );
}

/// Deterministic, synchronous source fingerprint (change detection only,
/// not cryptographic): two 32-bit mixing lanes over UTF-16 code units plus
/// the source length. Same string → same value across engines/restarts.
export function fingerprintSource(source) {
  if (typeof source !== "string") return null;
  let a = 0x811c9dc5;
  let b = 0x9e3779b9;
  for (let i = 0; i < source.length; i++) {
    const c = source.charCodeAt(i);
    a ^= c;
    a = Math.imul(a, 0x01000193);
    b ^= (c + i) & 0xffffffff;
    b = Math.imul(b, 0x85ebca6b);
    b = (b << 7) | (b >>> 25);
  }
  const hex = (n) => (n >>> 0).toString(16).padStart(8, "0");
  return `v1:${source.length}:${hex(a)}${hex(b)}`;
}

export function emptyPermissions() {
  return { version: PERMISSIONS_VERSION, sites: {} };
}

/// Pure sanitizer for parsed storage. Returns a fresh valid document:
/// unknown versions, wrong shapes and malformed entries are dropped.
export function sanitizePermissions(raw) {
  const out = emptyPermissions();
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return out;
  if (raw.version !== PERMISSIONS_VERSION) return out;
  const sites = raw.sites;
  if (!sites || typeof sites !== "object" || Array.isArray(sites)) return out;
  for (const origin of Object.keys(sites)) {
    if (!isHttpOrigin(origin)) continue;
    const tools = sites[origin];
    if (!tools || typeof tools !== "object" || Array.isArray(tools)) continue;
    const clean = {};
    for (const name of Object.keys(tools)) {
      if (!isValidToolName(name)) continue;
      const entry = tools[name];
      if (!entry || typeof entry !== "object" || Array.isArray(entry)) continue;
      if (typeof entry.fingerprint !== "string" || entry.fingerprint.length === 0) continue;
      const allowedAt =
        typeof entry.allowedAt === "number" && Number.isFinite(entry.allowedAt)
          ? entry.allowedAt
          : 0;
      clean[name] = { fingerprint: entry.fingerprint, allowedAt };
    }
    if (Object.keys(clean).length > 0) out.sites[origin] = clean;
  }
  return out;
}

function entryFor(state, origin, toolName) {
  if (!state || typeof state !== "object") return null;
  if (state.version !== PERMISSIONS_VERSION) return null;
  if (!state.sites || typeof state.sites !== "object" || !hasOwn(state.sites, origin)) return null;
  const site = state.sites[origin];
  if (!site || typeof site !== "object" || !hasOwn(site, toolName)) return null;
  const entry = site[toolName];
  if (!entry || typeof entry !== "object" || typeof entry.fingerprint !== "string") return null;
  return entry;
}

/// Pure state check: exact origin + tool name + source fingerprint match.
export function isAllowedInState(state, origin, toolName, source) {
  if (!isHttpOrigin(origin) || !isValidToolName(toolName)) return false;
  if (typeof source !== "string" || source.length === 0) return false;
  const fingerprint = fingerprintSource(source);
  if (!fingerprint) return false;
  const entry = entryFor(state, origin, toolName);
  return !!entry && entry.fingerprint === fingerprint;
}

/// Pure auto-allow-vs-ask decision for a `confirm` event. Auto-allow only
/// when there is a verified http(s) origin, retained tool metadata with a
/// source, and the stored fingerprint matches that exact source.
export function decideConfirm({ origin, tool, state } = {}) {
  if (!isHttpOrigin(origin)) return { autoAllow: false, reason: "no-verified-origin" };
  if (!tool || typeof tool !== "object" || !isValidToolName(tool.name)) {
    return { autoAllow: false, reason: "missing-tool-metadata" };
  }
  if (typeof tool.source !== "string" || tool.source.length === 0) {
    return { autoAllow: false, reason: "missing-tool-source" };
  }
  const fingerprint = fingerprintSource(tool.source);
  const entry = entryFor(state, origin, tool.name);
  if (!entry) return { autoAllow: false, reason: "not-allowed" };
  if (entry.fingerprint !== fingerprint) return { autoAllow: false, reason: "source-changed" };
  return { autoAllow: true, reason: "matched", fingerprint };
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

export class Permissions {
  constructor({ storage, now = () => Date.now() } = {}) {
    this.storage = storageAdapter(storage) ?? defaultStorage();
    this.now = now;
  }

  #read() {
    if (!this.storage) return emptyPermissions();
    let raw;
    try {
      raw = this.storage.getItem(PERMISSIONS_KEY);
    } catch {
      return emptyPermissions();
    }
    if (raw == null) return emptyPermissions();
    let parsed;
    try {
      parsed = typeof raw === "string" ? JSON.parse(raw) : raw;
    } catch {
      return emptyPermissions();
    }
    return sanitizePermissions(parsed);
  }

  #write(state) {
    if (!this.storage) return false;
    const clean = sanitizePermissions(state);
    try {
      if (Object.keys(clean.sites).length === 0) {
        this.storage.removeItem(PERMISSIONS_KEY);
      } else {
        this.storage.setItem(PERMISSIONS_KEY, JSON.stringify(clean));
      }
      return true;
    } catch {
      return false;
    }
  }

  /// Sanitized copy of the current stored document (for pure callers).
  snapshot() {
    return this.#read();
  }

  isAllowed(origin, toolName, source) {
    return isAllowedInState(this.#read(), origin, toolName, source);
  }

  /// Persist an always-allow grant for (exact origin, tool name) with the
  /// source fingerprint. Returns the stored entry, or null when invalid,
  /// standalone/opaque, or storage cannot be written.
  allowAlways(origin, toolName, source) {
    if (!isHttpOrigin(origin) || !isValidToolName(toolName)) return null;
    if (typeof source !== "string" || source.length === 0) return null;
    const fingerprint = fingerprintSource(source);
    if (!fingerprint) return null;
    const state = this.#read();
    if (!hasOwn(state.sites, origin)) state.sites[origin] = {};
    const allowedAt = this.now();
    state.sites[origin][toolName] = { fingerprint, allowedAt };
    if (!this.#write(state)) return null;
    return { origin, name: toolName, fingerprint, allowedAt };
  }

  /// Remove one grant. Returns true when an entry was removed.
  revoke(origin, toolName) {
    if (!isHttpOrigin(origin) || !isValidToolName(toolName)) return false;
    const state = this.#read();
    if (!hasOwn(state.sites, origin)) return false;
    const site = state.sites[origin];
    if (!hasOwn(site, toolName)) return false;
    delete site[toolName];
    if (Object.keys(site).length === 0) delete state.sites[origin];
    return this.#write(state);
  }

  /// Grants for one exact origin, sorted by tool name. Invalid/standalone
  /// origins always return [].
  list(origin) {
    if (!isHttpOrigin(origin)) return [];
    const state = this.#read();
    if (!hasOwn(state.sites, origin)) return [];
    const site = state.sites[origin];
    return Object.keys(site)
      .sort()
      .map((name) => ({
        name,
        fingerprint: site[name].fingerprint,
        allowedAt: site[name].allowedAt,
      }));
  }
}
