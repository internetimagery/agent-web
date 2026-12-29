// store.js — D-025 conversation persistence: conversations, messages,
// cross-tab locks.
//
// Design rules (DECISIONS.md D-025):
//   - the storage backend is INJECTED (default: localStorage); tests pass
//     a Map-backed shim, so nothing here touches a browser at import time;
//   - every policy decision (caps, eviction, lock staleness, index
//     ordering, origin grouping) is a PURE function of (state, now), so
//     the whole module is testable with plain `node --test`;
//   - locks: presence means busy. A lockfile is {tab, at, hostUrl}; it
//     is stale after LIMITS.lockStaleMs without a heartbeat (crash
//     backstop). ALL readers — other tabs via `storage` events and this
//     tab's own send path — derive busy state from the lockfile.
//
// Keys (iframe-origin, shared across every host site):
//   agent-web:index          ordered conversation ids (updatedAt desc)
//   agent-web:conv:<id>      {id,title,hostUrl,createdAt,updatedAt,
//                             messages[],history}
//   agent-web:lock:<id>      {tab,at,hostUrl} while a turn runs

export const LIMITS = {
  conversations: 50,
  messages: 200,
  lockStaleMs: 15_000,
  heartbeatMs: 5_000,
};

export const KEYS = {
  index: "agent-web:index",
  conv: (id) => `agent-web:conv:${id}`,
  lock: (id) => `agent-web:lock:${id}`,
};

let counter = 0;

export function newId() {
  // Good enough for a browser-local id: timestamp + counter + random.
  return `${Date.now().toString(36)}-${(counter++).toString(36)}-${Math.random().toString(36).slice(2, 8)}`;
}

// --- pure policy ---------------------------------------------------------

/// Auto-title from the first user message: collapse whitespace, ~40 chars.
export function autoTitle(text) {
  const flat = String(text ?? "").replace(/\s+/g, " ").trim();
  if (!flat) return "untitled";
  return flat.length <= 40 ? flat : flat.slice(0, 40).trimEnd() + "…";
}

/// Oldest messages trimmed past the cap (D-025: 200).
export function capMessages(messages) {
  return messages.length <= LIMITS.messages ? messages : messages.slice(-LIMITS.messages);
}

/// Index order: updatedAt desc, ties broken by createdAt desc then id.
export function sortIndex(ids, metaOf) {
  return [...ids].sort((a, b) => {
    const ma = metaOf(a);
    const mb = metaOf(b);
    if (!ma || !mb) return ma ? -1 : mb ? 1 : 0;
    return (mb.updatedAt - ma.updatedAt) || (mb.createdAt - ma.createdAt) || (a < b ? 1 : a > b ? -1 : 0);
  });
}

/// Evict past the cap, oldest *idle* first (a busy conversation is never
/// evicted — it is skipped and the next-oldest idle one goes instead).
/// `isLocked(id)` says whether a live lockfile exists for the id.
export function evictIndex(ids, metaOf, isLocked) {
  const ordered = sortIndex(ids, metaOf);
  if (ordered.length <= LIMITS.conversations) return { ids: ordered, evicted: [] };
  const keep = ordered.slice(0, LIMITS.conversations);
  const rest = ordered.slice(LIMITS.conversations);
  const evicted = [];
  const retained = [];
  for (const id of rest) {
    if (isLocked(id)) retained.push(id);
    else evicted.push(id);
  }
  return { ids: [...keep, ...retained], evicted };
}

/// A lockfile is stale when missing or older than the heartbeat window.
export function isStale(lock, now) {
  return !lock || !lock.at || now - lock.at > LIMITS.lockStaleMs;
}

/// Presence means busy: a fresh lockfile (any tab, including this one)
/// marks the conversation as running.
export function busyFromLock(lock, now) {
  return !isStale(lock, now);
}

/// Group consecutive messages by origin for the view's dividers
/// (D-025: "— continued from github.com —").
export function groupByOrigin(messages) {
  const groups = [];
  for (const message of messages) {
    const origin = message.origin || "standalone";
    const last = groups[groups.length - 1];
    if (last && last.origin === origin) last.messages.push(message);
    else groups.push({ origin, messages: [message] });
  }
  return groups;
}

// --- the store ------------------------------------------------------------

/// localStorage-shaped adapter. `wrap` adapts a Map (or anything with
/// getItem/setItem/removeItem) for tests.
export function storageAdapter(storage) {
  if (!storage) return null;
  if (typeof storage.getItem === "function") return storage;
  // Map-backed shim: {get,set,delete}-style or a bare Map.
  if (storage instanceof Map) {
    return {
      getItem: (k) => (storage.has(k) ? storage.get(k) : null),
      setItem: (k, v) => storage.set(k, String(v)),
      removeItem: (k) => storage.delete(k),
    };
  }
  return null;
}

/// localStorage when usable, else null. Reading `globalThis.localStorage`
/// throws in browsers with cookies blocked and in sandboxed iframes
/// without allow-same-origin, so guard it (same pattern as settings.js).
function defaultStorage() {
  try {
    return globalThis.localStorage ?? null;
  } catch {
    return null;
  }
}

export class Store {
  constructor({ storage, now = () => Date.now(), tabId = newId() } = {}) {
    this.storage = storageAdapter(storage) ?? defaultStorage();
    // No usable localStorage: fall back to an in-memory shim so the app
    // still runs, session-only (persistence is lost on reload). The UI
    // checks `ephemeral` to announce it rather than dying silently (M2).
    this.ephemeral = !this.storage;
    if (!this.storage) this.storage = storageAdapter(new Map());
    // Set when a write/delete fails (quota, blocked storage); the UI
    // surfaces it once and clears it (M1).
    this.lastWriteError = null;
    this.now = now;
    this.tabId = tabId;
  }

  // -- low-level read/write ------------------------------------------------

  #read(key, fallback) {
    try {
      const raw = this.storage.getItem(key);
      return raw == null ? fallback : JSON.parse(raw);
    } catch {
      return fallback;
    }
  }

  /// Write, degrading gracefully: storage can throw (quota exceeded,
  /// blocked storage). Catch and record instead of letting the exception
  /// break control flow — a leaked lock or a skipped `finally` is worse
  /// than a lost write (M1). Returns false on failure; the message lands
  /// in `lastWriteError` for the UI to surface.
  #write(key, value) {
    try {
      this.storage.setItem(key, JSON.stringify(value));
      return true;
    } catch (err) {
      this.lastWriteError = err && err.message ? err.message : String(err);
      return false;
    }
  }

  #delete(key) {
    try {
      this.storage.removeItem(key);
    } catch (err) {
      this.lastWriteError = err && err.message ? err.message : String(err);
    }
  }

  #index() {
    return this.#read(KEYS.index, []);
  }

  #saveIndex(ids) {
    this.#write(KEYS.index, ids);
  }

  #conv(id) {
    return this.#read(KEYS.conv(id), null);
  }

  #saveConv(conv) {
    this.#write(KEYS.conv(conv.id), conv);
  }

  /// Re-sort the index and enforce the cap (evicting oldest idle).
  #reindex() {
    // Read each conversation blob once per call. The sort comparator and
    // the eviction pass both need the meta, and re-reading inside the
    // comparator re-parses the lossless `history` ~2·n·log n times (M3).
    // The cache is per-call, so it can never go stale across tabs.
    const cache = new Map();
    const metaOf = (id) => {
      if (!cache.has(id)) cache.set(id, this.#conv(id));
      return cache.get(id);
    };
    const ids = this.#index().filter((id) => metaOf(id) != null);
    const { ids: ordered, evicted } = evictIndex(ids, metaOf, (id) => this.lockInfo(id) != null);
    this.#saveIndex(ordered);
    for (const id of evicted) this.#delete(KEYS.conv(id));
    return ordered;
  }

  // -- conversations ---------------------------------------------------------

  /// Meta[] newest-first: {id,title,hostUrl,createdAt,updatedAt,
  /// messageCount,busy}.
  list() {
    const now = this.now();
    const metas = [];
    for (const id of this.#reindex()) {
      const conv = this.#conv(id);
      if (!conv) continue;
      metas.push({
        id: conv.id,
        title: conv.title || "untitled",
        hostUrl: conv.hostUrl ?? null,
        createdAt: conv.createdAt,
        updatedAt: conv.updatedAt,
        messageCount: conv.messages.length,
        busy: busyFromLock(this.#read(KEYS.lock(id), null), now),
      });
    }
    return metas;
  }

  create({ title, hostUrl } = {}) {
    const now = this.now();
    const conv = {
      id: newId(),
      title: title || "",
      hostUrl: hostUrl ?? null,
      createdAt: now,
      updatedAt: now,
      messages: [],
      history: "[]",
    };
    this.#saveConv(conv);
    this.#saveIndex([...this.#index(), conv.id]);
    this.#reindex();
    return conv;
  }

  get(id) {
    return this.#conv(id);
  }

  /// Append one display-log entry {role, text, origin, at, kind}.
  /// `kind` is "message" | "tool_call" | "tool_result" | "error".
  append(id, entry) {
    const conv = this.#conv(id);
    if (!conv) return null;
    const now = this.now();
    conv.messages = capMessages([
      ...conv.messages,
      {
        role: entry.role,
        text: entry.text,
        origin: entry.origin || "standalone",
        at: entry.at ?? now,
        kind: entry.kind || "message",
      },
    ]);
    conv.updatedAt = now;
    this.#saveConv(conv);
    this.#reindex();
    return conv;
  }

  /// The lossless wasm conversation blob (D-025: `history`).
  setHistory(id, json) {
    const conv = this.#conv(id);
    if (!conv) return null;
    conv.history = json;
    conv.updatedAt = this.now();
    this.#saveConv(conv);
    return conv;
  }

  getHistory(id) {
    return this.#conv(id)?.history ?? "[]";
  }

  rename(id, title) {
    const conv = this.#conv(id);
    if (!conv) return null;
    conv.title = title;
    conv.updatedAt = this.now();
    this.#saveConv(conv);
    return conv;
  }

  /// Wipe messages + history, keep the conversation itself.
  clear(id) {
    const conv = this.#conv(id);
    if (!conv) return null;
    conv.messages = [];
    conv.history = "[]";
    conv.updatedAt = this.now();
    this.#saveConv(conv);
    return conv;
  }

  remove(id) {
    this.#delete(KEYS.conv(id));
    this.#delete(KEYS.lock(id));
    this.#saveIndex(this.#index().filter((other) => other !== id));
  }

  // -- locks (presence means busy) ------------------------------------------

  lockInfo(id) {
    const lock = this.#read(KEYS.lock(id), null);
    return busyFromLock(lock, this.now()) ? lock : null;
  }

  /// Acquire (or refresh) this tab's lock. Fails when another tab holds a
  /// live one: {ok:false, lock}.
  acquireLock(id, hostUrl) {
    const now = this.now();
    const existing = this.#read(KEYS.lock(id), null);
    if (existing && !isStale(existing, now)) return { ok: false, lock: existing };
    const lock = { tab: this.tabId, at: now, hostUrl: hostUrl ?? null };
    this.#write(KEYS.lock(id), lock);
    return { ok: true, lock };
  }

  /// Release — only ever this tab's own lock.
  releaseLock(id) {
    const lock = this.#read(KEYS.lock(id), null);
    if (lock && lock.tab === this.tabId) this.#delete(KEYS.lock(id));
  }

  heartbeat(id) {
    const lock = this.#read(KEYS.lock(id), null);
    if (lock && lock.tab === this.tabId) {
      lock.at = this.now();
      this.#write(KEYS.lock(id), lock);
    }
  }

  /// True when this tab holds any live lock (drives the unload guard).
  hasOwnLock() {
    const now = this.now();
    return this.#index().some((id) => {
      const lock = this.#read(KEYS.lock(id), null);
      return lock && lock.tab === this.tabId && !isStale(lock, now);
    });
  }

  /// pagehide: drop every lock this tab holds.
  releaseAllMine() {
    for (const id of this.#index()) {
      const lock = this.#read(KEYS.lock(id), null);
      if (lock && lock.tab === this.tabId) this.#delete(KEYS.lock(id));
    }
  }

  /// Cross-tab sync: subscribe to `storage` events (browser only; the
  /// node shim has none). Callback receives the changed key.
  onStorage(callback) {
    if (typeof globalThis.addEventListener !== "function") return () => {};
    const listener = (event) => callback(event.key);
    globalThis.addEventListener("storage", listener);
    return () => globalThis.removeEventListener("storage", listener);
  }
}