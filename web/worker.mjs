// The worker the browser reader runs in.
//
// It exists because `FileSystemSyncAccessHandle` does not exist on the main
// thread, and that handle is the whole of the requirement that the read
// path stay synchronous: it is what makes a browser byte fetch synchronous,
// which is what lets `flatindex::lookup` go on returning a borrow instead
// of a promise.
//
// The shape is: one asynchronous step at startup (download the object into
// OPFS -- or, for the cached source, fetch only what the open plans), then
// every query after that is synchronous inside the worker, except that the
// cached source's point reads want an `ensure` first: the module plans the
// ranges, the ensure awaits fetching them, and the read itself is
// synchronous as ever. The await lives here, never inside wasm.

import { openSyncHandle, openMemory, openCached, openSparse, fetchIntoOpfs } from "./supdb.mjs";
import { CachedBytes, httpRangeFetcher } from "./cache.mjs";
import { decryptingFetcher, decryptObject, importKey } from "./crypt.mjs";

let reader = null;
let handle = null;
let cache = null;

// The body of `url`, whole. An answer that is no success is the server's
// words about the request, and never the object's bytes. `init` is `fetch`'s.
async function fetchWhole(url, init) {
  const res = await fetch(url, init);
  if (!res.ok) throw new Error(`supdb: ${url} answered ${res.status}`);
  return res.arrayBuffer();
}

// What an open holds, given back: its files in OPFS are its alone until
// then.
function close() {
  if (reader) reader.close();
  if (handle) handle.close();
  if (cache) cache.close();
  reader = null;
  handle = null;
  cache = null;
  return true;
}

// An open and a close run one at a time, in the order they came: a close
// that came while an open was fetching closes what that open made. An open
// closes what stands first, and closes what it made where it fails.
let turn = Promise.resolve();
function inTurn(f) {
  const done = turn.then(f);
  turn = done.catch(() => {});
  return done;
}

// `key`, for an encrypted object (`crypt.mjs`): its AES key, as raw bytes or
// as a CryptoKey, which crosses a `postMessage` whole. Every source then
// reads the object's plaintext, decrypted where it is fetched. `context`, a
// string or bytes, is the name the writer bound the object to, where it
// bound one (`encrypt_for`). `versions` is `httpRangeFetcher`'s.
// `integrity`, a Subresource Integrity string ("sha384-..."), is what the
// module at `wasmUrl` must hash to: the platform refuses another's bytes
// before any of them is compiled.
async function open({ wasmUrl, indexUrl, name, source, budgetBytes, pageSize, probeBytes, directory, key, context, versions, integrity }) {
  const wasmBytes = await fetchWhole(wasmUrl, integrity == null ? undefined : { integrity });
  const k = key == null ? null : key instanceof CryptoKey ? key : await importKey(key);
  const sealed = { context };
  const ranged = () => {
    const stored = httpRangeFetcher(indexUrl, {}, { versions });
    return k ? decryptingFetcher(stored, k, sealed) : stored;
  };
  if (source === "memory") {
    let bytes = new Uint8Array(await fetchWhole(indexUrl));
    if (k) bytes = await decryptObject(bytes, k, sealed);
    reader = await openMemory(wasmBytes, bytes);
    return { source: "memory", keys: reader.keys };
  }
  if (source === "cached") {
    cache = await CachedBytes.open({
      name,
      fetcher: ranged(),
      budgetBytes,
    });
    reader = await openCached(wasmBytes, cache);
    return {
      source: "cached",
      keys: reader.keys,
      length: cache.length,
      openFetchedBytes: cache.stats.fetchedBytes,
    };
  }
  if (source === "sparse") {
    // The index itself by range. Same cache, a different open.
    // A smaller page than the point-read cache's: the index is where the
    // sparse reader's bytes go, and on a day index the 64 KiB page rather
    // than the bytes turned out to be its cost at realistic dictionary sizes.
    cache = await CachedBytes.open({
      name,
      fetcher: ranged(),
      budgetBytes,
      ...(pageSize ? { pageSize } : {}),
    });
    reader = await openSparse(wasmBytes, cache, {
      ...(probeBytes ? { probe: probeBytes } : {}),
      ...(directory ? { directory: true } : {}),
    });
    return {
      source: "sparse",
      keys: reader.keys,
      length: cache.length,
      openFetchedBytes: cache.stats.fetchedBytes,
    };
  }
  handle = await fetchIntoOpfs(indexUrl, name, k ? { decrypt: (b) => decryptObject(b, k, sealed) } : {});
  reader = await openSyncHandle(wasmBytes, handle);
  return { source: "opfs", keys: reader.keys, size: handle.getSize() };
}

// FNV-1a 32, the same hash the fixture generator records, so a multi-kilobyte
// lookup is checked byte-for-byte without shipping the bytes in the fixture.
function fnv32(values) {
  let h = 0x811c9dc5 >>> 0;
  let n = 0;
  for (const v of values) {
    n += 1;
    for (const b of v) {
      h = (h ^ b) >>> 0;
      h = Math.imul(h, 0x01000193) >>> 0;
    }
  }
  return { count: n, hash: h >>> 0 };
}

const plain = (rows) => rows.map(({ key, count }) => ({ key, count }));

// `open`, with nothing held where it fails.
async function openWhole(args) {
  close();
  try {
    return await open(args);
  } catch (e) {
    close();
    throw e;
  }
}

const ops = {
  // An open over a cache of an object replaced since drops it, and opens the
  // new one: nothing of the old was answered yet. One replaced again
  // meanwhile is the page's to hear of.
  open: (args) =>
    inTurn(() =>
      openWhole(args).catch((e) => {
        if (e?.name !== "SupdbCacheStale") throw e;
        return openWhole(args);
      }),
    ),
  close: () => inTurn(close),
  keys: () => reader.keys,
  indexBytes: () => reader.indexBytes,
  generation: () => reader.generation,
  lookup: ({ key }) =>
    reader.lookup(key).map((v) => Array.from(v)),
  lookupHash: ({ key }) => fnv32(reader.lookup(key)),
  count: ({ key }) => reader.count(key),
  countFixed: ({ key, width }) => reader.countFixed(key, width),
  storedBytes: ({ key }) => reader.storedBytes(key),
  // Rows cross the worker boundary as text and count: `keyBytes` is the
  // key and is what a caller passes back to a lookup -- the text form of a
  // byte key does not survive the round trip -- and the text is what a
  // caller compares against a fixture's text rows.
  scanCounts: ({ from, limit }) => plain(reader.scanCounts(from, limit)),
  scanCountsFixed: ({ from, limit, width }) =>
    plain(reader.scanCountsFixed(from, limit, width)),
  // The plan, and the plan-then-fetch that makes reads miss-proof.
  planRanges: ({ keys }) => reader.planRanges(keys),
  ensure: async ({ keys }) => {
    await reader.ensure(keys);
    return true;
  },
  // The dictionary by range, for the sparse source.
  dictCounts: ({ lo, hi }) => plain(reader.dictCounts(lo, hi ?? null)),
  ensureDict: async ({ lo, hi }) => {
    await reader.ensureDict(lo, hi ?? null);
    return true;
  },
  ensureDictValues: async ({ lo, hi }) => {
    await reader.ensureDictValues(lo, hi ?? null);
    return true;
  },
  dictReadHash: ({ key }) => {
    const r = reader.dictReadConcat(key);
    return { count: r.count, hash: fnv32([r.bytes]).hash };
  },
  cacheStats: () =>
    cache && {
      ...cache.stats,
      length: cache.length,
      budgetBytes: cache.budgetBytes,
      residentBytes: cache.residentBytes,
    },
};

// A failure as an answer: `error`, a string of its words and its stack,
// and its `name`, `message` and `kind` ("Damaged", "Refused", ...), by which
// a page tells a stale cache from a small budget from a damaged object. An
// engine's `stack` may hold the frames alone, so the words are put before it
// where it does not begin with them.
function failed(id, err) {
  const { name, message, kind, stack = "" } = err instanceof Error ? err : new Error(String(err));
  const words = `${name}: ${message}`;
  return { id, error: stack.startsWith(words) ? stack : `${words}\n${stack}`, name, message, kind };
}

self.onmessage = async (e) => {
  const { id, op, args } = e.data;
  try {
    const fn = ops[op];
    if (!fn) throw new Error(`supdb worker: no operation ${op}`);
    if (!reader && !["open", "close", "cacheStats"].includes(op)) {
      throw new Error(`supdb worker: ${op} with no object open`);
    }
    self.postMessage({ id, ok: await fn(args ?? {}) });
  } catch (err) {
    self.postMessage(failed(id, err));
  }
};
