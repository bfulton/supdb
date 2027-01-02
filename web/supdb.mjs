// The browser library: a supdb reader over a byte source, in JavaScript.
//
// There is no binding generator here. The wasm module exports C functions
// that pass integers and byte ranges, and this file is the whole glue for
// them, without the descriptor sections, shims and reflection a generator
// would add to something the size budget is explicitly about. `web/build.sh`
// measures what ships.
//
// Three byte sources, one API:
//
//   openMemory(bytes)   the object is already an ArrayBuffer in this realm
//   openSyncHandle(h)   the object is a file in OPFS and `h` is a
//                       FileSystemSyncAccessHandle over it
//   openCached(cache)   the object stays in object storage and `cache` is a
//                       CachedBytes (cache.mjs) holding only the parts
//                       queries touch, under a byte budget
//
// The second and third are the reason nothing here is
// async past `load`/`ensure`. `FileSystemSyncAccessHandle.read(buf, {at})` is
// a synchronous random read, so the Rust side never has to await, and
// `flatindex` can go on handing back borrows into the index. Both are only
// available inside a Web Worker, which is where `worker.mjs` runs them.
//
// The third source works because a lookup is already a plan: the
// module names the byte ranges a query will touch *before* reading any of
// them (`supdb_open_plan` for the open, `supdb_ranges` for a set of keys),
// JavaScript awaits fetching those ranges into the cache, and the read then
// runs synchronously and cannot miss. The await lives out here; nothing
// inside the module ever suspends, so no Asyncify, no JSPI, no size cost.

import { fileNamed, handleOf, removeNamed, writeWhole } from "./cache.mjs";

const NO_HANDLE = -1;

/// A key as bytes: a Uint8Array as it is, a string as its UTF-8. Anything
/// else has no `length` in bytes and would cross as another key.
function keyBytes(enc, key) {
  if (typeof key === "string") return enc.encode(key);
  if (key instanceof Uint8Array) return key;
  throw new TypeError("supdb: a key is a string or a Uint8Array");
}

/// A scan's limit as the u32 the module takes: any count past one is every
/// key there can be, `Infinity` with them, where a wasm call would have
/// taken it for 0.
function limitU32(limit) {
  if (typeof limit !== "number" || !(limit >= 0)) {
    throw new TypeError(`supdb: a limit is a number of keys, not ${limit}`);
  }
  return Math.min(limit, 0xffffffff);
}

/// A value's width as the u32 the module takes.
function widthU32(width) {
  if (!Number.isInteger(width) || width < 0 || width > 0xffffffff) {
    throw new TypeError(`supdb: a width is a number of bytes, not ${width}`);
  }
  return width;
}

/// One instantiated module, bound to one byte source.
///
/// Bound, because the host import is fixed when the module is instantiated;
/// an index is one instance. They are small -- see the size record -- and a
/// browser holds one per open day index.
export class Module {
  constructor(instance, source) {
    this.instance = instance;
    this.source = source;
    this.enc = new TextEncoder();
    // A key that begins with a byte order mark is another than the one without.
    this.dec = new TextDecoder("utf-8", { ignoreBOM: true });
    // What the host's last refused read threw.
    this.readError = null;
  }

  // Never cache this. Growing the wasm memory detaches the old ArrayBuffer,
  // and a stale view reads zeroes or throws.
  get mem() {
    return new Uint8Array(this.instance.exports.memory.buffer);
  }

  get view() {
    return new DataView(this.instance.exports.memory.buffer);
  }

  lastError() {
    const e = this.instance.exports;
    const len = e.supdb_error_len() >>> 0;
    if (len === 0) return "supdb: unspecified failure";
    const ptr = e.supdb_error_ptr() >>> 0;
    return this.dec.decode(this.mem.subarray(ptr, ptr + len));
  }

  // The last failure's kind as the library names it (supdb::ErrorKind):
  // "Damaged", "Refused", ... -- the name the module hands over, so this
  // side keeps no list of the kinds.
  lastErrorKind() {
    const e = this.instance.exports;
    const len = e.supdb_error_kind_len() >>> 0;
    if (len === 0) return "Internal";
    const ptr = e.supdb_error_kind_ptr() >>> 0;
    return this.dec.decode(this.mem.subarray(ptr, ptr + len));
  }

  // The last failure as an Error to throw: its words, and its kind as
  // `kind`. The module knows only that the host refused a read, so where it
  // failed for that, the Error is named as the host's own and carries it as
  // `cause`, its words after the module's: a `SupdbCacheMiss` out of a
  // cached reader is what tells its caller to `ensure` and read again.
  failure() {
    const err = new Error(this.lastError());
    err.kind = this.lastErrorKind();
    // Its own failure's and no later one's.
    const host = this.readError;
    this.readError = null;
    if (host && err.kind === "Io") {
      err.message += ` (${host})`;
      err.name = host.name;
      err.cause = host;
    }
    return err;
  }

  // Where the module put the answer of the last call that has one. A
  // pointer is a wasm u32 as a length is, and arrives signed.
  outPtr() {
    return this.instance.exports.supdb_out_ptr() >>> 0;
  }

  // `n` bytes of the module's memory, for `supdb_free` to take back.
  alloc(n) {
    const ptr = this.instance.exports.supdb_alloc(n) >>> 0;
    if (ptr === 0) {
      const err = new Error(`supdb: no memory for ${n} bytes at once`);
      err.kind = "Io";
      throw err;
    }
    return ptr;
  }

  // The generation of an open reader's object, a u64 its writer chose, as a
  // number: one a number does not hold exactly is an error, and not a
  // generation near it.
  generation(handle) {
    const e = this.instance.exports;
    const v = BigInt.asUintN(64, e.supdb_generation(handle));
    if (v <= BigInt(Number.MAX_SAFE_INTEGER)) return Number(v);
    if (e.supdb_error_len() >>> 0 !== 0) throw this.failure();
    const err = new Error(`supdb: the object's generation, ${v}, is past what a number holds`);
    err.kind = "Unsupported";
    throw err;
  }

  // Copy a key into wasm memory. Keys are short and there are a handful per
  // query, so a scratch allocation per call is not what this costs.
  withKey(key, f) {
    const bytes = keyBytes(this.enc, key);
    const e = this.instance.exports;
    const ptr = this.alloc(bytes.length);
    try {
      this.mem.set(bytes, ptr);
      return f(ptr, bytes.length);
    } finally {
      e.supdb_free(ptr, bytes.length);
    }
  }

  // Decode a range frame from the out buffer: u32 n, then n pairs of
  // (u32 off, u32 len). Absolute file offsets -- nothing here assumes the
  // caller holds any other part of the file.
  ranges() {
    const base = this.outPtr();
    const dv = this.view;
    const n = dv.getUint32(base, true);
    const out = new Array(n);
    for (let i = 0; i < n; i++) {
      out[i] = [dv.getUint32(base + 4 + i * 8, true), dv.getUint32(base + 8 + i * 8, true)];
    }
    return out;
  }
}

/// The browser reader.
export class SupdbReader {
  constructor(mod, handle) {
    this.mod = mod;
    this.handle = handle;
  }

  get exports() {
    return this.mod.instance.exports;
  }

  // Every wasm return crosses this. A wasm u32 arrives in JavaScript as a
  // *signed* i32 and a u64 as a signed BigInt, so a failure sentinel of
  // u32::MAX arrives as -1 and a comparison against 4294967295 can never
  // match -- which meant every error check in this file was dead and a
  // failed call was indistinguishable from an empty answer. The convention
  // is: normalize to unsigned at the boundary, compare unsigned, return the
  // unsigned value, so a reader over an object that failed to open throws
  // rather than answering `[]`.
  check(v, sentinel) {
    const u = typeof v === "bigint" ? BigInt.asUintN(64, v) : v >>> 0;
    if (u === sentinel) throw this.mod.failure();
    return u;
  }

  get keys() {
    return this.check(this.exports.supdb_keys(this.handle), 0xffffffff);
  }

  get indexBytes() {
    return this.check(this.exports.supdb_index_bytes(this.handle), 0xffffffff);
  }

  get generation() {
    return this.mod.generation(this.handle);
  }

  /// Every value of a key, in append order.
  lookup(key) {
    const m = this.mod;
    const n = m.withKey(key, (p, l) =>
      this.check(this.exports.supdb_lookup(this.handle, p, l), 0xffffffff),
    );
    if (n === 0) return [];
    const base = this.mod.outPtr();
    const dv = m.view;
    const count = dv.getUint32(base, true);
    const out = new Array(count);
    let at = base + 4;
    for (let i = 0; i < count; i++) {
      const len = dv.getUint32(at, true);
      at += 4;
      // Sliced, not subarrayed: a view into wasm memory is invalidated by the
      // next call that grows it, and handing one out is a bug that only shows
      // up under load.
      out[i] = m.mem.slice(at, at + len);
      at += len;
    }
    return out;
  }

  /// Every value of a key concatenated into one buffer, with the count.
  ///
  /// `lookup` frames one view per record, which for a common trigram is
  /// hundreds of thousands of allocations; this crosses the boundary once
  /// and copies once. Fixed-width values are then one typed array:
  /// `new Uint32Array(readConcat(key).bytes.buffer)` for four-byte postings.
  readConcat(key) {
    const m = this.mod;
    const n = m.withKey(key, (p, l) =>
      this.check(this.exports.supdb_read_concat(this.handle, p, l), 0xffffffff),
    );
    if (n === 0) return { count: 0, bytes: new Uint8Array(0) };
    const base = this.mod.outPtr();
    const count = m.view.getUint32(base, true);
    // Sliced, not subarrayed, for the same reason as `lookup`.
    return { count, bytes: m.mem.slice(base + 4, base + n) };
  }

  /// How many values, without decoding any of them.
  ///
  /// O(extents): each says how many values its run holds, so no block is
  /// touched and nothing crosses the wasm boundary per value.
  count(key) {
    const v = this.mod.withKey(key, (p, l) =>
      this.check(this.exports.supdb_count(this.handle, p, l), 0xffffffffffffffffn),
    );
    return Number(v);
  }

  /// `count` where every value is `width` bytes, which it checks against the
  /// extents with no block touched.
  ///
  /// `null` when the key's values are not all `width` bytes, in which case
  /// fall back to `count`. A posting list of four-byte ordinals is the case
  /// this exists for.
  countFixed(key, width) {
    width = widthU32(width);
    const v = this.mod.withKey(key, (p, l) =>
      this.exports.supdb_count_fixed(this.handle, p, l, width),
    );
    // Signed on arrival, like every i64 return -- normalize before comparing.
    if (BigInt.asUintN(64, v) === 0xffffffffffffffffn) {
      // The one sentinel for no such width and for a failure, which has its
      // words beside it.
      if (this.exports.supdb_error_len() >>> 0) throw this.mod.failure();
      return null;
    }
    return Number(v);
  }

  /// Stored bytes under a key: payload plus one length prefix per value.
  /// O(extents). This is the input to "is the index cheaper than a scan".
  storedBytes(key) {
    const v = this.mod.withKey(key, (p, l) =>
      this.check(this.exports.supdb_stored_bytes(this.handle, p, l), 0xffffffffffffffffn),
    );
    return Number(v);
  }

  /// The dictionary in key order from `from`, with each key's count.
  /// What a "top paths" or "countries" panel is made of.
  ///
  /// A sum over each key's extents, as `count` is, with no block touched.
  /// `limit` is a number of keys, `Infinity` for all of them.
  scanCounts(from, limit) {
    limit = limitU32(limit);
    return this.scanFrame((p, l) =>
      this.exports.supdb_scan_counts(this.handle, p, l, limit),
      from,
    );
  }

  /// The same, counted in O(extents) for a fixed-width posting list.
  ///
  /// Bounded by the dictionary rather than by the traffic, and no block is
  /// touched. A key whose values are not all `width` bytes comes back with
  /// `count: null`; fall back to `count(key)` for that one key.
  scanCountsFixed(from, limit, width) {
    limit = limitU32(limit);
    width = widthU32(width);
    return this.scanFrame(
      (p, l) => this.exports.supdb_scan_counts_fixed(this.handle, p, l, limit, width),
      from,
    );
  }

  /// The byte ranges a read of these keys will touch, before any of
  /// them is read. Sorted, merged, absolute file offsets. What `ensure`
  /// hands to the cache; exposed for callers that batch their own fetching.
  ///
  /// Covers data reads only: the superblock, key index and block table are
  /// fetched whole at open (planned by `supdb_open_plan`) and are resident
  /// after. That split costs ~nothing while key cardinality is bounded --
  /// a term index over enumerable fields is ~100 keys of index over
  /// megabytes of postings --
  /// and it is the premise that expires if keys become unbounded, e.g. a
  /// trigram or free-text index. Do not index free text over this source
  /// without revisiting it; the ranges stay absolute so that day changes
  /// this file, not the ABI.
  planRanges(keys) {
    const m = this.mod;
    const packed = keys.map((k) => keyBytes(m.enc, k));
    let total = 4;
    for (const k of packed) total += 4 + k.length;
    const buf = new Uint8Array(total);
    const dv = new DataView(buf.buffer);
    dv.setUint32(0, packed.length, true);
    let at = 4;
    for (const k of packed) {
      dv.setUint32(at, k.length, true);
      at += 4;
      buf.set(k, at);
      at += k.length;
    }
    m.withKey(buf, (p, l) =>
      this.check(this.exports.supdb_ranges(this.handle, p, l), 0xffffffff),
    );
    return m.ranges();
  }

  /// Plan-then-fetch for a reader opened over a cache: after this resolves,
  /// `lookup`/`count` for these keys run synchronously with no miss. The
  /// only awaits in a cached reader's life are `openCached` and this. A
  /// no-op on whole-object sources, which hold everything already.
  async ensure(keys) {
    if (this.cache) await this.cache.ensure(this.planRanges(keys));
  }

  scanFrame(call, from) {
    const m = this.mod;
    m.withKey(from, (p, l) => this.check(call(p, l), 0xffffffff));
    const base = this.mod.outPtr();
    const dv = m.view;
    const count = dv.getUint32(base, true);
    const out = new Array(count);
    let at = base + 4;
    for (let i = 0; i < count; i++) {
      const klen = dv.getUint32(at, true);
      const lo = dv.getUint32(at + 4, true);
      const hi = dv.getUint32(at + 8, true);
      at += 12;
      // Both halves set is the sentinel for "this key's values are not all
      // the width you asked about", which only `scanCountsFixed` produces.
      // `getUint32` already answers unsigned, so no `>>> 0` is needed here --
      // this is the one sentinel in the file that never had the i32 problem,
      // because it is read out of the frame rather than returned by a call.
      const missing = lo === 0xffffffff && hi === 0xffffffff;
      // `keyBytes` is the key. `key` is a rendering of it for display:
      // supdb keys are byte strings, and a key that is not valid UTF-8 --
      // a trigram cut through a multibyte character is the common case --
      // decodes with U+FFFD in it, so the text cannot be looked up. Found
      // by round-tripping every key of a dictionary; pass
      // `keyBytes` to `lookup`, `count` and the rest, never `key`.
      // Sliced, not subarrayed: the wasm memory can grow under a view.
      const keyBytes = m.mem.slice(at, at + klen);
      out[i] = {
        key: m.dec.decode(keyBytes),
        keyBytes,
        count: missing ? null : hi * 0x100000000 + lo,
      };
      at += klen;
    }
    return out;
  }

  close() {
    if (this.handle !== NO_HANDLE) {
      this.exports.supdb_close(this.handle);
      this.handle = NO_HANDLE;
    }
  }
}

/// The host's imports over a byte source read synchronously: the object's
/// length, and a read of `len` bytes at `off` into the module's memory at
/// `ptr`, by `readInto(off, dst)`, which throws for a byte it cannot give
/// (`onError` is told which: `Module.failure` names it). A wasm `u32` arrives in JavaScript signed, so
/// each is normalized to unsigned here, at the boundary: an offset at or
/// past 2^31 arrived negative, and every read there was refused. The read
/// goes into a detached buffer first: a view of wasm memory is invalidated
/// whenever the memory grows, which it does, during open, between this
/// call being set up and being made.
export function hostImports(length, readInto, memory, onError) {
  return {
    supdb_host_len: () => length,
    supdb_host_read: (off, ptr, len) => {
      off >>>= 0;
      ptr >>>= 0;
      len >>>= 0;
      try {
        const tmp = new Uint8Array(len);
        readInto(off, tmp);
        new Uint8Array(memory().buffer).set(tmp, ptr);
        return 0;
      } catch (e) {
        onError(e);
        return 1;
      }
    },
  };
}

/// `wasm` is the module's bytes, as an `ArrayBuffer` or a `Uint8Array`, a
/// compiled `WebAssembly.Module`, or the `Response` that carries it.
async function instantiate(wasm, host) {
  const imports = { env: host };
  const got =
    wasm instanceof Response
      ? await WebAssembly.instantiateStreaming(wasm, imports)
      : await WebAssembly.instantiate(wasm, imports);
  // Of a compiled module the platform answers the instance itself.
  return got instanceof WebAssembly.Instance ? got : got.instance;
}

/// Open over an object already in this realm's memory.
///
/// The bytes are copied into the module's linear memory, so the caller's
/// buffer is theirs again afterwards. Fine up to the download budget this
/// library is designed for; `openSyncHandle` is the one that does not hold a
/// second copy.
export async function openMemory(wasm, bytes) {
  const u8 = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes);
  // One allocation of the module's is below 2^31 bytes, and it traps on a
  // longer one.
  if (u8.length >= 2 ** 31) {
    throw new Error(
      `supdb: an object of ${u8.length} bytes is too long to hold in the module's memory: ` +
        `open it over OPFS or a cache`,
    );
  }
  // The host imports must exist even on this path -- the module declares
  // them unconditionally -- and must never be called on it.
  const unreachable = () => {
    throw new Error("supdb: this reader was opened over memory, not a host");
  };
  const instance = await instantiate(wasm, {
    supdb_host_len: unreachable,
    supdb_host_read: unreachable,
  });
  const mod = new Module(instance, "memory");
  const ptr = mod.alloc(u8.length);
  new Uint8Array(instance.exports.memory.buffer).set(u8, ptr);
  // `>>> 0`, because the u32 handle arrives as a signed i32 and u32::MAX as
  // -1. This exact comparison was dead for as long as it compared raw, and a
  // reader over an object that failed to open answered [] for every key.
  const h = instance.exports.supdb_open_mem(ptr, u8.length) >>> 0;
  if (h === 0xffffffff) throw mod.failure();
  return new SupdbReader(mod, h);
}

/// Open over an OPFS file, read synchronously.
///
/// `handle` is a `FileSystemSyncAccessHandle`, which only exists inside a
/// Web Worker. This is the path the library is designed around: the object is
/// downloaded once, asynchronously, and every read after that is synchronous,
/// so the reader API needs no async shape and the index borrow survives.
export async function openSyncHandle(wasm, handle) {
  const size = handle.getSize();
  let mem = null;
  let mod = null;
  const host = hostImports(
    size,
    (off, tmp) => {
      const got = handle.read(tmp, { at: off });
      if (got !== tmp.length) throw new Error(`short read at ${off}`);
    },
    () => mem,
    (e) => (mod.readError = e),
  );
  const instance = await instantiate(wasm, host);
  mem = instance.exports.memory;
  mod = new Module(instance, "opfs");
  const h = instance.exports.supdb_open_host() >>> 0;
  if (h === 0xffffffff) throw mod.failure();
  return new SupdbReader(mod, h);
}

/// Open over a `CachedBytes` (cache.mjs): the object stays in object
/// storage, and only the parts queries touch become resident.
///
/// The open itself is planned, not faulted: fetch the superblock probe, ask
/// the module (`supdb_open_plan`) which ranges the open will read -- the key
/// index, the block table, and the redo log's emptiness word -- fetch those,
/// then open. No format knowledge lives in JavaScript; a hand-copied
/// superblock constant has drifted out from under this library once already,
/// and the plan call is how it does not happen again.
///
/// After open the index and block table are resident inside the module, so
/// planning is free and `countFixed`/`scanCountsFixed` answer with no fetch
/// at all. Point reads want `await reader.ensure([...keys])` first; the
/// cache throws `SupdbCacheMiss` rather than serve a byte it does not hold.
export async function openCached(wasm, cache) {
  let mem = null;
  let mod = null;
  const host = hostImports(
    cache.length,
    (off, tmp) => cache.readInto(off, tmp),
    () => mem,
    (e) => (mod.readError = e),
  );
  const instance = await instantiate(wasm, host);
  mem = instance.exports.memory;
  mod = new Module(instance, "cached");
  const e = instance.exports;

  const probe = e.supdb_open_probe();
  await cache.ensure([[0, probe]]);
  const head = new Uint8Array(Math.min(probe, cache.length));
  cache.readInto(0, head);
  const framed = mod.withKey(head, (p, l) => e.supdb_open_plan(p, l, cache.length)) >>> 0;
  if (framed === 0xffffffff) throw mod.failure();
  await cache.ensure(mod.ranges());

  const h = e.supdb_open_host() >>> 0;
  if (h === 0xffffffff) throw mod.failure();
  const reader = new SupdbReader(mod, h);
  reader.cache = cache;
  return reader;
}

/// Download an object into OPFS once and hand back a synchronous handle.
///
/// This is the asynchronous half, and the only asynchronous half. It is a
/// worker-only call: `createSyncAccessHandle` does not exist on the main
/// thread.
///
/// `name` is any string, escaped into the file's name as a cache's is, with
/// `.object` after it: "", "." and ".." name no file of themselves, and
/// `day.pages` is the file of a cache named `day`.
///
/// `decrypt`, for an encrypted object, is what turns the downloaded bytes
/// into the file's: `(bytes) => decryptObject(bytes, key)` from `crypt.mjs`.
/// The file in OPFS is then the plaintext.
///
/// The handle is the caller's to `close()`, as closing a reader over it does
/// not: until then every other open of `name` in the origin throws
/// `SupdbInUse`, before it downloads anything. The file stays until
/// `removeFromOpfs(name)`.
export async function fetchIntoOpfs(url, name, { decrypt } = {}) {
  const file = await fileNamed(name, "object");
  const handle = await handleOf(file, name);
  try {
    const res = await fetch(url);
    if (!res.ok) throw new Error(`supdb: ${url} answered ${res.status}`);
    let bytes = new Uint8Array(await res.arrayBuffer());
    if (decrypt) bytes = await decrypt(bytes);
    handle.truncate(0);
    writeWhole(handle, bytes, 0);
    handle.flush();
  } catch (e) {
    // Exclusive while it is open: left so, it would refuse the next try.
    handle.close();
    throw e;
  }
  return handle;
}

/// The object `fetchIntoOpfs` downloaded under `name`, taken out of the
/// origin's storage. Whether there was one. Throws `SupdbInUse` where it is
/// open.
export function removeFromOpfs(name) {
  return removeNamed(name, ["object"]);
}

/// The dictionary read by range, for an index too large to fetch
/// whole. The reader holds the key section's header and fence (kilobytes)
/// and reaches the directory and the records by plan; nothing else changes
/// about the synchronous shape. Point reads are not on it: they would need
/// the hash slots planned too, and nothing needs that yet.
export class SparseReader {
  constructor(mod, handle, cache) {
    this.mod = mod;
    this.handle = handle;
    this.cache = cache;
  }

  get exports() {
    return this.mod.instance.exports;
  }

  check(v, sentinel) {
    const u = typeof v === "bigint" ? BigInt.asUintN(64, v) : v >>> 0;
    if (u === sentinel) throw this.mod.failure();
    return u;
  }

  get keys() {
    return this.check(this.exports.supdb_keys(this.handle), 0xffffffff);
  }

  get indexBytes() {
    return this.check(this.exports.supdb_index_bytes(this.handle), 0xffffffff);
  }

  get generation() {
    return this.mod.generation(this.handle);
  }

  // Two keys in wasm memory at once. `hi === null` is "no upper bound",
  // carried as a length of 0xffffffff.
  withRange(lo, hi, f) {
    const m = this.mod;
    return m.withKey(lo, (lp, ll) => {
      if (hi === null || hi === undefined) return f(lp, ll, 0, 0xffffffff);
      return m.withKey(hi, (hp, hl) => f(lp, ll, hp, hl));
    });
  }

  /// The plan for a range of the dictionary: phase 1 the directory slice,
  /// phase 2 the records it names (phase 1 must be resident first).
  /// Absolute, merged file ranges.
  dictPlan(lo, hi, phase) {
    this.withRange(lo, hi, (lp, ll, hp, hl) =>
      this.check(this.exports.supdb_dict_plan(this.handle, lp, ll, hp, hl, phase), 0xffffffff),
    );
    return this.mod.ranges();
  }

  /// Fetch what a range needs, in its two phases. After this resolves,
  /// `dictCounts` for the range runs synchronously with no miss. The second
  /// phase's plan names the first's ranges too, since the read walks the
  /// directory again and a cache may evict what a plan does not name; what
  /// cannot all be resident at once is refused here (`SupdbCacheBudget`).
  /// Answers the ranges it made resident.
  async ensureDict(lo, hi) {
    const ranges = this.dictPlan(lo, hi, 1);
    await this.cache.ensure(ranges);
    ranges.push(...this.dictPlan(lo, hi, 2));
    await this.cache.ensure(ranges);
    return ranges;
  }

  /// Every key in `[lo, hi)` with its count, in key order. `hi === null`
  /// runs to the end of the dictionary.
  dictCounts(lo, hi) {
    const m = this.mod;
    this.withRange(lo, hi, (lp, ll, hp, hl) =>
      this.check(this.exports.supdb_dict_counts(this.handle, lp, ll, hp, hl), 0xffffffff),
    );
    const base = this.mod.outPtr();
    const dv = m.view;
    const count = dv.getUint32(base, true);
    const out = new Array(count);
    let at = base + 4;
    for (let i = 0; i < count; i++) {
      const klen = dv.getUint32(at, true);
      const lo32 = dv.getUint32(at + 4, true);
      const hi32 = dv.getUint32(at + 8, true);
      at += 12;
      // As in `scanFrame`: `keyBytes` is the key, `key` is for display.
      const keyBytes = m.mem.slice(at, at + klen);
      out[i] = {
        key: m.dec.decode(keyBytes),
        keyBytes,
        count: hi32 * 0x100000000 + lo32,
      };
      at += klen;
    }
    return out;
  }

  /// The data ranges the values of every key in the range reach.
  dictRanges(lo, hi) {
    this.withRange(lo, hi, (lp, ll, hp, hl) =>
      this.check(this.exports.supdb_dict_ranges(this.handle, lp, ll, hp, hl), 0xffffffff),
    );
    return this.mod.ranges();
  }

  /// `ensureDict`, then the blocks behind the range's values, so
  /// `dictReadConcat` on any key in it cannot miss.
  async ensureDictValues(lo, hi) {
    const ranges = await this.ensureDict(lo, hi);
    await this.cache.ensure([...ranges, ...this.dictRanges(lo, hi)]);
  }

  /// One key's values back to back with the count, as `readConcat`.
  dictReadConcat(key) {
    const m = this.mod;
    const n = m.withKey(key, (p, l) =>
      this.check(this.exports.supdb_dict_read_concat(this.handle, p, l), 0xffffffff),
    );
    if (n === 0) return { count: 0, bytes: new Uint8Array(0) };
    const base = this.mod.outPtr();
    const count = m.view.getUint32(base, true);
    return { count, bytes: m.mem.slice(base + 4, base + n) };
  }

  close() {
    if (this.handle !== NO_HANDLE) {
      this.exports.supdb_close(this.handle);
      this.handle = NO_HANDLE;
    }
  }
}

/// Open a reader that never fetches the key index whole: the superblock
/// probe, then the index header and block table, then the fence the header
/// names -- three small round trips -- and every dictionary range after
/// that is planned and fetched on demand.
/// `opts.probe`: bytes to fetch before the first plan, at least the
/// superblock page; a segment written with a head reserve holding its
/// block table and fence opens in one round trip when the probe covers
/// it and the cache's page is no shorter than the probe. `opts.directory`:
/// fetch the directory whole at open, so a range of the dictionary after open
/// is one round trip -- the records -- instead of two.
export async function openSparse(wasm, cache, opts = {}) {
  let mem = null;
  let mod = null;
  const host = hostImports(
    cache.length,
    (off, tmp) => cache.readInto(off, tmp),
    () => mem,
    (e) => (mod.readError = e),
  );
  const instance = await instantiate(wasm, host);
  mem = instance.exports.memory;
  mod = new Module(instance, "sparse");
  const e = instance.exports;

  const flags = opts.directory ? 1 : 0;
  const probe = Math.max(e.supdb_open_probe(), opts.probe | 0);
  await cache.ensure([[0, probe]]);
  // What the open reads, each phase's ranges beside those before it: the
  // module reads the superblock again in each, and a cache may evict what a
  // plan does not name. A probe longer than the module's is not all read.
  const needs = [[0, e.supdb_open_probe()]];
  for (const phase of [1, 2]) {
    const framed = e.supdb_open_sparse_plan_opts(phase, flags) >>> 0;
    if (framed === 0xffffffff) throw mod.failure();
    // An empty plan costs no round trip; the cache skips it.
    needs.push(...mod.ranges());
    await cache.ensure(needs);
  }
  const h = e.supdb_open_host_sparse_opts(flags) >>> 0;
  if (h === 0xffffffff) throw mod.failure();
  return new SparseReader(mod, h, cache);
}
