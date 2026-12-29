// D-025 store tests — plain `node --test`, no browser, no wasm.
// The storage backend is injected (Map shim) and time is injected, so
// every policy decision is exercised as a pure function of (state, now).

import test from "node:test";
import assert from "node:assert/strict";

import {
  Store,
  autoTitle,
  capMessages,
  sortIndex,
  evictIndex,
  isStale,
  busyFromLock,
  groupByOrigin,
  LIMITS,
  KEYS,
} from "../static/store.js";

function mapStorage() {
  return new Map();
}

function storeAt(start = 1_000) {
  let t = start;
  const storage = mapStorage();
  const store = new Store({ storage, now: () => t });
  return { store, storage, tick: (ms = 1) => (t += ms), at: () => t };
}

// --- pure policy -----------------------------------------------------------

test("autoTitle collapses whitespace and truncates at 40 chars", () => {
  assert.equal(autoTitle("hello world"), "hello world");
  assert.equal(autoTitle("  lots   of\n\tspace  "), "lots of space");
  const long = autoTitle("x".repeat(100));
  assert.equal(long.length, 41); // 40 chars + ellipsis
  assert.ok(long.endsWith("…"));
  assert.equal(autoTitle(""), "untitled");
  assert.equal(autoTitle(null), "untitled");
});

test("capMessages trims oldest past the cap", () => {
  const messages = Array.from({ length: LIMITS.messages + 37 }, (_, i) => ({ n: i }));
  const capped = capMessages(messages);
  assert.equal(capped.length, LIMITS.messages);
  assert.equal(capped[0].n, 37); // oldest 37 dropped
  assert.equal(capped.at(-1).n, messages.length - 1);
  assert.equal(capMessages([{ n: 1 }]).length, 1);
});

test("sortIndex orders by updatedAt desc", () => {
  const metas = {
    a: { updatedAt: 30, createdAt: 1 },
    b: { updatedAt: 10, createdAt: 2 },
    c: { updatedAt: 30, createdAt: 5 },
  };
  // a and c tie on updatedAt (30); createdAt desc breaks the tie → c first.
  assert.deepEqual(sortIndex(["a", "b", "c"], (id) => metas[id]), ["c", "a", "b"]);
});

test("evictIndex keeps busy conversations, evicts oldest idle", () => {
  const ids = Array.from({ length: LIMITS.conversations + 5 }, (_, i) => `c${i}`);
  const metaOf = (id) => ({ updatedAt: Number(id.slice(1)), createdAt: 0 });
  // c0..c54 (55 ids), cap 50 → newest c54..c5 are kept, c4..c0 are past
  // the cap. Mark c2 (past-cap, busy) → it survives; c4,c3,c1,c0 are evicted.
  const locked = new Set(["c2"]);
  const { ids: kept, evicted } = evictIndex(ids, metaOf, (id) => locked.has(id));
  assert.equal(evicted.length, 4);
  assert.deepEqual([...evicted].sort(), ["c0", "c1", "c3", "c4"]);
  assert.ok(kept.includes("c2"), "busy conversation must not be evicted");
  assert.equal(kept.length, LIMITS.conversations + 1);
});

test("isStale / busyFromLock: presence means busy, 15s is the crash backstop", () => {
  const now = 10_000;
  assert.equal(isStale(null, now), true);
  assert.equal(isStale({ tab: "t", at: now }, now), false);
  assert.equal(isStale({ tab: "t", at: now - LIMITS.lockStaleMs }, now), false); // boundary: still fresh
  assert.equal(isStale({ tab: "t", at: now - LIMITS.lockStaleMs - 1 }, now), true);
  assert.equal(busyFromLock({ tab: "t", at: now }, now), true);
  assert.equal(busyFromLock({ tab: "t", at: now - 20_000 }, now), false);
  assert.equal(busyFromLock(null, now), false);
});

test("groupByOrigin splits consecutive runs", () => {
  const messages = [
    { origin: "https://a.test", role: "user" },
    { origin: "https://a.test", role: "agent" },
    { origin: "https://b.test", role: "user" },
    { role: "agent" }, // missing origin → standalone
    { origin: "https://b.test", role: "agent" },
  ];
  const groups = groupByOrigin(messages);
  assert.deepEqual(groups.map((g) => g.origin), ["https://a.test", "https://b.test", "standalone", "https://b.test"]);
  assert.equal(groups[0].messages.length, 2);
});

// --- the store --------------------------------------------------------------

test("create + list: newest first, meta shape", () => {
  const { store, tick } = storeAt();
  const a = store.create({ title: "first", hostUrl: "https://a.test" });
  tick(10);
  const b = store.create({ title: "second" });
  const list = store.list();
  assert.deepEqual(list.map((m) => m.id), [b.id, a.id]);
  assert.equal(list[0].title, "second");
  assert.equal(list[1].hostUrl, "https://a.test");
  assert.equal(list[0].messageCount, 0);
  assert.equal(list[0].busy, false);
});

test("append stamps origin/at, trims at the cap, reorders the index", () => {
  const { store, tick } = storeAt();
  const a = store.create({});
  const b = store.create({});
  tick(1); // time moves: the append must make `a` strictly newest
  store.append(a.id, { role: "user", text: "hi", origin: "https://x.test" });
  const conv = store.get(a.id);
  assert.equal(conv.messages.length, 1);
  assert.equal(conv.messages[0].origin, "https://x.test");
  assert.equal(conv.messages[0].kind, "message");
  assert.ok(conv.messages[0].at > 0);
  // a is now newest → first in the index
  assert.equal(store.list()[0].id, a.id);
  tick(5);
  // cap: append 250 messages, expect 200 kept
  for (let i = 0; i < 250; i++) store.append(b.id, { role: "user", text: `m${i}` });
  assert.equal(store.get(b.id).messages.length, LIMITS.messages);
  assert.equal(store.get(b.id).messages[0].text, "m50");
});

test("history round-trips through set/getHistory", () => {
  const { store } = storeAt();
  const conv = store.create({});
  assert.equal(store.getHistory(conv.id), "[]");
  store.setHistory(conv.id, '[{"role":"user"}]');
  assert.equal(store.getHistory(conv.id), '[{"role":"user"}]');
  assert.equal(store.getHistory("nope"), "[]");
});

test("rename / clear / remove", () => {
  const { store } = storeAt();
  const conv = store.create({ title: "old" });
  store.append(conv.id, { role: "user", text: "hi" });
  store.rename(conv.id, "new");
  assert.equal(store.get(conv.id).title, "new");
  store.clear(conv.id);
  assert.equal(store.get(conv.id).messages.length, 0);
  assert.equal(store.getHistory(conv.id), "[]");
  store.remove(conv.id);
  assert.equal(store.get(conv.id), null);
  assert.deepEqual(store.list(), []);
});

test("locks: acquire, busy everywhere, release, heartbeat, staleness", () => {
  const { store, tick } = storeAt();
  const conv = store.create({});
  // Another tab holds a live lock.
  const other = new Store({ storage: store.storage, now: store.now, tabId: "other-tab" });
  const got = other.acquireLock(conv.id, "https://a.test");
  assert.equal(got.ok, true);
  // This tab sees it busy (same derivation path as other tabs).
  assert.equal(store.lockInfo(conv.id).tab, "other-tab");
  assert.equal(store.list()[0].busy, true);
  const mine = store.acquireLock(conv.id);
  assert.equal(mine.ok, false);
  assert.equal(mine.lock.tab, "other-tab");
  // The other tab releases; now this tab can take it.
  other.releaseLock(conv.id);
  assert.equal(store.acquireLock(conv.id).ok, true);
  // A stale lock (crashed tab) is ignored and overridable.
  store.releaseLock(conv.id);
  store.storage.setItem(KEYS.lock(conv.id), JSON.stringify({ tab: "dead", at: store.now() - 60_000 }));
  assert.equal(store.lockInfo(conv.id), null);
  assert.equal(store.list()[0].busy, false);
  assert.equal(store.acquireLock(conv.id).ok, true);
  // Heartbeat refreshes.
  tick(10_000);
  store.heartbeat(conv.id);
  assert.ok(store.now() - store.lockInfo(conv.id).at < 1000);
});

test("hasOwnLock + releaseAllMine drive the unload guard", () => {
  const { store } = storeAt();
  const conv = store.create({});
  assert.equal(store.hasOwnLock(), false);
  store.acquireLock(conv.id);
  assert.equal(store.hasOwnLock(), true);
  store.releaseAllMine();
  assert.equal(store.hasOwnLock(), false);
  assert.equal(store.lockInfo(conv.id), null);
});

test("releaseLock never releases another tab's lock", () => {
  const { store } = storeAt();
  const conv = store.create({});
  const other = new Store({ storage: store.storage, now: store.now, tabId: "other-tab" });
  other.acquireLock(conv.id);
  store.releaseLock(conv.id); // this tab does not hold it
  assert.equal(store.lockInfo(conv.id).tab, "other-tab");
});

test("index eviction at 50 conversations, busy ones survive", () => {
  const { store, tick } = storeAt();
  const ids = [];
  // 49 conversations, then lock the oldest BEFORE crossing the cap —
  // past-cap idle ones are evicted as the index grows, so a lock taken
  // afterwards would protect a conversation that is already gone.
  for (let i = 0; i < 49; i++) {
    ids.push(store.create({ title: `c${i}` }).id);
    tick(1); // ensure distinct updatedAt ordering
  }
  const oldest = ids[0];
  store.acquireLock(oldest);
  for (let i = 49; i < LIMITS.conversations + 2; i++) {
    ids.push(store.create({ title: `c${i}` }).id);
    tick(1);
  }
  // 52 conversations, cap 50 → the two oldest are past the cap: ids[1]
  // (idle) is evicted, ids[0] (locked) survives.
  assert.ok(store.get(oldest), "locked conversation survives eviction");
  assert.equal(store.get(ids[1]), null, "an idle past-cap conversation was evicted");
  assert.equal(store.list().length, LIMITS.conversations + 1);
});

test("dangling index ids are cleaned up", () => {
  const { store } = storeAt();
  const conv = store.create({});
  store.storage.setItem(KEYS.index, JSON.stringify(["ghost", conv.id]));
  assert.deepEqual(store.list().map((m) => m.id), [conv.id]);
});

// --- storage resilience (pass-3 review: M1/M2/M3) --------------------------

test("write failures are recorded, never thrown (M1)", () => {
  const backing = mapStorage();
  let full = false;
  const storage = {
    getItem: (k) => backing.get(k),
    setItem: (k, v) => {
      if (full) throw new Error("QuotaExceededError");
      backing.set(k, String(v));
    },
    removeItem: (k) => {
      if (full) throw new Error("QuotaExceededError");
      backing.delete(k);
    },
  };
  const store = new Store({ storage });
  const conv = store.create({ title: "t" });
  assert.equal(store.lastWriteError, null, "healthy storage records nothing");
  full = true; // quota goes away mid-session
  // None of these may throw; failures land in lastWriteError instead.
  store.append(conv.id, { role: "user", text: "hi" });
  assert.match(store.lastWriteError, /QuotaExceeded/);
  store.setHistory(conv.id, '[{"role":"user"}]');
  assert.match(store.lastWriteError, /QuotaExceeded/);
  const got = store.acquireLock(conv.id);
  assert.equal(got.ok, true, "lock acquisition does not throw on write failure");
  store.releaseLock(conv.id);
  store.remove(conv.id); // #delete also fails now
  assert.match(store.lastWriteError, /QuotaExceeded/);
  // Reads keep working off whatever did persist.
  assert.doesNotThrow(() => store.list());
});

test("no usable localStorage: ephemeral in-memory fallback (M2)", () => {
  const had = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
  Object.defineProperty(globalThis, "localStorage", {
    configurable: true,
    get() {
      throw new Error("storage blocked");
    },
  });
  try {
    const store = new Store(); // must not throw
    assert.equal(store.ephemeral, true);
    const conv = store.create({ title: "x" });
    store.append(conv.id, { role: "user", text: "hi" });
    assert.equal(store.list().length, 1);
    assert.equal(store.get(conv.id).messages.length, 1);
    assert.equal(store.lastWriteError, null, "in-memory writes never fail");
  } finally {
    if (had) Object.defineProperty(globalThis, "localStorage", had);
    else delete globalThis.localStorage;
  }
});

test("reindex reads each conversation blob at most once per list() (M3)", () => {
  let t = 1_000;
  const backing = mapStorage();
  let convReads = 0;
  const storage = {
    getItem: (k) => {
      if (k.startsWith("agent-web:conv:")) convReads++;
      return backing.get(k);
    },
    setItem: (k, v) => backing.set(k, String(v)),
    removeItem: (k) => backing.delete(k),
  };
  const store = new Store({ storage, now: () => t });
  const n = 8;
  for (let i = 0; i < n; i++) {
    const conv = store.create({ title: `c${i}` });
    store.setHistory(conv.id, JSON.stringify([{ role: "user", content: "x".repeat(200) }]));
    t += 1; // distinct updatedAt ordering
  }
  convReads = 0; // count only the list() call itself
  const metas = store.list();
  assert.equal(metas.length, n);
  // One read per blob inside #reindex (memoized comparator + eviction
  // pass) plus one in list()'s meta loop = 2n. Before memoization the
  // sort comparator alone re-parsed ~2·n·log n blobs.
  assert.ok(convReads <= 2 * n, `expected <= ${2 * n} conv reads, got ${convReads}`);
});