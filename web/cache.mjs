// A caching byte source over object storage.
//
// The whole-download path (`fetchIntoOpfs`) holds the object; this holds only
// the parts a query touches, under a byte budget, and fetches by HTTP range.
// It exists in the library rather than in every caller because "read a large
// immutable object over HTTP and keep some of it locally" is the part that
// gets written badly by everyone who writes it alone -- usually by silently
// zero-filling a miss, which for an index file is not an error but a wrong
// answer.
//
// The contract, which is the whole design: reads never fetch. The
// caller awaits `ensure(ranges)` with the ranges the module planned --
// `supdb_open_plan` for the open, `supdb_ranges` for a query -- and the
// synchronous read path then finds every byte resident. A read outside what
// was ensured throws `SupdbCacheMiss`, loudly, because the alternative is
// the reader decoding zeroes as data.
//
// ## Pages: 64 KiB
//
// The unit of residency is a 64 KiB page, for two reasons that meet in the
// middle. From below: supdb seals blocks at 64 KiB and the planner's ranges
// are whole stored blocks, so one page usually holds one block read and a
// page boundary rarely splits one. From above: an S3 range GET carries a
// fixed per-request cost (round trip plus per-request price) that dominates
// the transfer below a megabyte or so, so what matters is not page size but
// request count -- and `ensure` coalesces runs of missing pages into one
// request each, so a large contiguous plan costs one GET regardless of page
// size. Smaller pages would multiply bookkeeping without changing what goes
// on the wire; larger ones would round a point lookup up to more over-fetch
// than the block it wants.
//
// ## Eviction: CLOCK
//
// One reference bit per page-slot, a rotating hand, evict the first slot the
// hand finds unreferenced. Chosen over exact LRU because the touch happens on
// the synchronous read path under `supdb_host_read` -- CLOCK's touch is one
// byte store into a flat array, where LRU maintains an ordered structure per
// read -- and because for this access pattern (a query touches a handful of
// pages, once) CLOCK's approximation of LRU costs nothing measurable. Pages
// named by the in-flight `ensure` are pinned so a plan cannot evict itself.
//
// ## Persistence
//
// Backed by OPFS so it survives reloads: a data file of a page for each slot
// the object has a page for -- the budget is a real file size, not an
// accounting fiction -- and a small map file saying which page each slot holds. Reference bits are not
// persisted; they are an eviction hint, not state.
//
// A worker can be killed between any two writes, and the machine can fail
// with any write no flush covered lost, so the order of the writes and of
// the flushes is what keeps the two files in agreement: the map as kept
// never names a slot whose bytes are not that page's. Before a slot that
// holds a page is written over, the map is written without it and flushed;
// a page's slot is named only by a map written after the page's bytes are
// flushed; a map this open cannot resume is emptied, and the emptying
// flushed, before a byte of the data file changes. The map is
// words at fixed places, written over in place, so a write of it cut short
// is some slots of the new map beside the rest of the old, and both are
// true; cut short in an empty file, it is slots that hold nothing, or a
// head without its last word, which is no map.
//
// Name the cache after the immutable object version (URL or ETag; any
// string, which is escaped into the two files' names). The map
// records the object's length, and every range answer's `total` is held to
// it: an answer for an object of another length drops the cache and throws
// `SupdbCacheStale`, before a byte of the answer is kept, and so does one of
// another version than the first answer to this cache named (its `ETag`).
// The map records a hash of that version too, so a resumed cache is held to
// the version its pages are of, and one whose map says none drops them at the
// first answer that names one. Within a session a server may name it in some
// of its answers only: a page answered without is taken as of the version the
// others name. A resumed cache asks the server nothing until a page is
// missing, though: under a reused name, an object replaced since the session
// before is answered from the old one's pages until then. Only inside a Web
// Worker, like every sync access handle.
//
// A version's cache stays in the origin's storage until `CachedBytes.remove`
// is given its name. The two files are held open from the open to `close()`,
// and a handle is exclusive: a name is open once in an origin, over all its
// tabs and workers, and a second open of it throws `SupdbInUse`.

const PAGE = 1 << 16;

// The fetches one plan has in flight at once: what a browser opens to one
// host over HTTP/1.1.
const LANES = 6;

// The map file, in 32-bit words of the machine's order: the page size, the
// slot count, the object's length in two words, its version's hash in two
// (`versionHash`; 0 in either is no version known) and this magic, then for
// each slot the number of the page it holds plus one, or 0 for none. The
// magic is the head's last word and 0 is no page, so that a map cut short
// in an empty file reads as no map, or as a map with empty slots.
const META_MAGIC = 0x53504333; // "SPC3"
const META_HEAD = 7;

/// The version `v` as the two words the map keeps of it, neither of them 0:
/// a map cut short between them says no version, and never another one.
function versionHash(v) {
  let a = 0x811c9dc5;
  let b = 0x9e3779b9;
  for (let i = 0; i < v.length; i++) {
    const c = v.charCodeAt(i);
    a = Math.imul(a ^ c, 0x01000193);
    b = Math.imul(b ^ c, 0x85ebca77);
    b ^= b >>> 13;
  }
  return [a >>> 0 || 1, b >>> 0 || 1];
}

function miss(at, page) {
  const e = new Error(
    `supdb cache: byte ${at} (page ${page}) is not resident. ensure() the module's ` +
      `planned ranges before reading -- a silent zero-fill here would be corruption`,
  );
  e.name = "SupdbCacheMiss";
  return e;
}

function short(want, off, got) {
  return new Error(`supdb cache: asked ${want} bytes at ${off}, got ${got}`);
}

/// The name of the file in OPFS that holds the `kind` of what `name` names. A
/// name that is no string is refused: left out of a call, it would be one
/// file for every object opened so.
function fileOf(name, kind) {
  if (typeof name !== "string") {
    throw new TypeError(`supdb: a name for what OPFS keeps is a string, not ${name === null ? "null" : typeof name}`);
  }
  try {
    return `${encodeURIComponent(name)}.${kind}`;
  } catch (cause) {
    throw new TypeError(`supdb: the name ${JSON.stringify(name)} holds half of a character`, { cause });
  }
}

/// The one handle there may be on `file`, which `name` names. Another tab,
/// worker or open that holds it is told as `SupdbInUse`.
export async function handleOf(file, name) {
  try {
    return await file.createSyncAccessHandle();
  } catch (cause) {
    if (!["NoModificationAllowedError", "InvalidStateError"].includes(cause?.name)) throw cause;
    const e = new Error(
      `supdb: ${JSON.stringify(name)} is open already, in this worker or in another tab or worker of ` +
        `this origin: a name is open once until its close() (${cause.message})`,
      { cause },
    );
    e.name = "SupdbInUse";
    throw e;
  }
}

/// The files of the `kinds` of what `name` names taken out of OPFS, in that
/// order; whether there was one. One that is open is refused, as
/// `SupdbInUse`.
export async function removeNamed(name, kinds) {
  const files = kinds.map((kind) => fileOf(name, kind));
  const root = await navigator.storage.getDirectory();
  let any = false;
  // Every one of them free first: a cache is not taken out by half.
  for (const file of files) {
    let there;
    try {
      there = await root.getFileHandle(file);
    } catch (e) {
      if (e?.name === "NotFoundError") continue;
      throw e;
    }
    (await handleOf(there, name)).close();
  }
  for (const file of files) {
    try {
      await root.removeEntry(file);
      any = true;
    } catch (e) {
      if (e?.name !== "NotFoundError") throw e;
    }
  }
  return any;
}

// What runs `f` in a task of its own, soon: a timer's least wait is
// milliseconds once timers nest, and a message has none.
let channel = null;
const later = [];
function inALaterTask(f) {
  if (!channel) {
    channel = new MessageChannel();
    channel.port1.onmessage = () => {
      // Node alone has these: the port keeps the process for as long as
      // something waits on it.
      if (later.length === 1) channel.port1.unref?.();
      later.shift()();
    };
  }
  later.push(f);
  channel.port1.ref?.();
  channel.port2.postMessage(0);
}

/// The file in OPFS that holds the `kind` of what `name` names, made where it
/// is not there. A URL and a weak ETag hold characters no file's name may, so
/// the name is escaped. A browser may refuse a name for its length, in words
/// that do not say which: these do, under the error's own `name`.
export async function fileNamed(name, kind) {
  const file = fileOf(name, kind);
  const root = await navigator.storage.getDirectory();
  try {
    return await root.getFileHandle(file, { create: true });
  } catch (cause) {
    const e = new Error(
      `supdb: the browser made no file in OPFS of ${file.length} characters for the name ` +
        `${JSON.stringify(name)}: ${cause?.message ?? cause}`,
      { cause },
    );
    e.name = cause?.name ?? e.name;
    throw e;
  }
}

/// Every byte of `bytes` written to a sync access handle at `at`, or a
/// throw: the handle's `write` answers how many it made, which a full disk
/// can leave short.
export function writeWhole(handle, bytes, at) {
  const n = handle.write(bytes, { at });
  if (n !== bytes.length) {
    throw new Error(`supdb: a write of ${bytes.length} bytes made ${n} of them`);
  }
}

/// What a range request for `len` bytes at `off` was answered, as the
/// fetcher's `{ bytes, total, version }`; `what` names the object in an
/// error. `version` is the answer's `ETag`, a weak one's word aside, and null
/// where the server sends none, where one of another origin does not name it
/// in Access-Control-Expose-Headers, and where `versions` is false. A 416 is
/// an answer of no bytes: the object ends at `off` or before, and it is the
/// cache that knows whether it should. Its `total` is the length it says;
/// where this page can read none, as from a server of another origin that
/// does not expose the header, it is 0 for the object's first byte, which an
/// object of any other length has, and null past it: a length unknown, and
/// none that has a byte at `off`.
export async function rangeAnswer(res, off, len, what, versions = true) {
  const range = res.headers.get("content-range");
  const version = (versions && res.headers.get("etag")?.replace(/^W\//, "")) || null;
  if (res.status === 416) {
    const end = /^bytes \*\/(\d+)$/.exec(range ?? "");
    const total = end ? Number(end[1]) : off === 0 ? 0 : null;
    return { bytes: new Uint8Array(0), total, version };
  }
  if (res.status !== 206) {
    throw new Error(
      `${what} answered ${res.status} to a range request` +
        (res.status === 200 ? " (a 200 is the whole object: the server ignores Range)" : ""),
    );
  }
  if (range === null) {
    throw new Error(
      `${what} answered ${off}+${len} with no content-range this page can read: a server of ` +
        `another origin has to name it in Access-Control-Expose-Headers`,
    );
  }
  const m = /^bytes (\d+)-(\d+)\/(\d+)$/.exec(range);
  if (!m || Number(m[1]) !== off) {
    throw new Error(`${what}: unusable content-range for ${off}+${len}: ${range}`);
  }
  return { bytes: new Uint8Array(await res.arrayBuffer()), total: Number(m[3]), version };
}

/// Fetch one HTTP range and learn the object's total length from the answer.
///
/// The fetcher contract every source of ranges implements (this one and
/// `s3RangeFetcher`): `(offset, length) -> { bytes, total, version }`.
/// `total` comes from Content-Range, so no separate HEAD request is needed
/// and the cache can size itself from its very first fetch; null is an object
/// known to end at the offset or before, and not where. `version` is a
/// string that is another for another object, and may be left out: a cache
/// holds the answers that have one to one. A fetch that never settles
/// holds every later `ensure` of its cache, so a caller that wants a timeout
/// has it in the fetcher.
///
/// `versions: false` leaves the version out, for an object whose servers
/// give the same bytes several `ETag`s, as nginx does for copies written at
/// several times. One replaced by another of its length between two reads is
/// then met as damage where a checksum fails, and not told as replaced.
export function httpRangeFetcher(url, init = {}, { versions = true } = {}) {
  return async (off, len) => {
    const headers = new Headers(init.headers);
    headers.set("range", `bytes=${off}-${off + len - 1}`);
    const res = await fetch(url, { ...init, headers });
    return rangeAnswer(res, off, len, `supdb cache: ${url}`, versions);
  };
}

export class CachedBytes {
  /// Open (or resume) a cache. `fetcher` is
  /// `(off, len) -> {bytes, total, version}`, the version optional;
  /// `budgetBytes` is rounded down to whole pages, minimum one. The cache is
  /// the caller's to `close()`, as closing a reader over it does not: until
  /// then every other open of `name` in the origin throws `SupdbInUse`.
  static async open({ name, fetcher, budgetBytes, pageSize = PAGE }) {
    if (!Number.isFinite(budgetBytes)) {
      throw new TypeError(`supdb cache: a budget is a number of bytes, not ${budgetBytes}`);
    }
    const c = new CachedBytes();
    c.ps = pageSize;
    c.slots = Math.max(1, Math.floor(budgetBytes / pageSize));
    c.budgetBytes = c.slots * pageSize;
    c.fetcher = fetcher;
    c.name = name;
    c.stats = { fetchedBytes: 0, fetchCalls: 0, pageFetches: 0, evicted: 0, reads: 0 };

    // slotPage[s] = the page resident in slot s, plus one; 0 for none; -1
    // while `install` has taken the slot and not yet written it, which a
    // map written then reads back as none. A view of the map as it is
    // written. ref = CLOCK bits.
    c.words = new Uint32Array(META_HEAD + c.slots);
    c.mapBytes = new Uint8Array(c.words.buffer);
    c.slotPage = new Int32Array(c.words.buffer, META_HEAD * 4, c.slots);
    c.ref = new Uint8Array(c.slots);
    c.hand = 0;
    // The slots that hold no page, taken from the end.
    c.free = [];
    c.slotOf = new Map();
    c.stale = null;
    // Whether the pages are a session's before, and so held to the version
    // the map names for them: to none this server names, where it has none.
    c.held = false;
    // The slots written in the data file since its last flush.
    c.unflushed = [];
    // Whether a page was evicted that the map in the file may still name.
    c.owed = false;
    // Whether a plan is running, and what starts each one that waits.
    c.busy = false;
    c.waiting = [];

    const dataFile = await fileNamed(name, "pages");
    const metaFile = await fileNamed(name, "meta");
    try {
      c.data = await handleOf(dataFile, name);
      c.meta = await handleOf(metaFile, name);
      await c.start();
    } catch (e) {
      // Each handle is exclusive while it is open, and nobody else has
      // these: left open, they would refuse this worker's next try.
      c.data?.close();
      c.meta?.close();
      throw e;
    }
    return c;
  }

  /// The cache `name` names, taken out of the origin's storage: an object's
  /// next version is another name, and the one before stays until this is
  /// called with it. Whether there was one. Throws `SupdbInUse` where it is
  /// open.
  static remove(name) {
    // The map first: a map without its pages would name what is not there.
    return removeNamed(name, ["meta", "pages"]);
  }

  /// The slots that can come to hold a page: no more than the object has.
  get used() {
    return Math.min(this.slots, Math.ceil(this.length / this.ps));
  }

  /// Resume the cache its files hold, or start one with the object's first
  /// page.
  async start() {
    if (!this.resume()) {
      // A fresh cache. Whatever map is there goes first: it may be a whole
      // one of another geometry, and its slots are about to be written
      // over. The first fetch is page 0 -- the superblock lives there and
      // every open starts with it -- and its Content-Range answer is where
      // the object's length comes from.
      this.meta.truncate(0);
      this.meta.flush();
      const r = await this.fetch(0, this.ps); // clamped inside once total is known
      if (r.total === 0) throw new Error(`supdb cache: "${this.name}" names an object of no bytes`);
      const want = Math.min(this.ps, r.total);
      if (r.bytes.length < want) throw short(want, 0, r.bytes.length);
      this.length = r.total;
      this.data.truncate(this.used * this.ps);
      for (let s = this.used - 1; s >= 0; s--) this.free.push(s);
      this.install(0, 1, r.bytes.subarray(0, want), new Set([0]));
      this.persist();
    }
  }

  /// Try to pick up where a previous session left off. False if the map is
  /// absent, of another format or describes a different geometry.
  resume() {
    try {
      // A map file too short to fill this leaves zeroes, which are no map.
      const bytes = new Uint8Array(this.words.byteLength);
      this.meta.read(bytes, { at: 0 });
      const w = new Uint32Array(bytes.buffer);
      if (w[0] !== this.ps || w[1] !== this.slots || w[6] !== META_MAGIC) return false;
      this.words.set(w);
      this.length = w[2] + w[3] * 2 ** 32;
      this.held = true;
      for (let s = this.used - 1; s >= 0; s--) {
        const p = this.slotPage[s];
        if (p > 0) {
          this.slotOf.set(p - 1, s);
        } else {
          this.slotPage[s] = 0;
          this.free.push(s);
        }
      }
      return true;
    } catch {
      return false;
    }
  }

  /// Write the map as it stands, over the one in the file.
  write() {
    const w = this.words;
    w[0] = this.ps;
    w[1] = this.slots;
    w[2] = this.length >>> 0;
    w[3] = Math.floor(this.length / 2 ** 32);
    // `w[4]` and `w[5]` are as `resume` or `fetch` left them.
    w[6] = META_MAGIC;
    writeWhole(this.meta, this.mapBytes, 0);
  }

  /// The map written without the pages just forgotten, and flushed, so
  /// that their slots can be written over: a map on the device that still
  /// named one would name the new bytes as the old page. Owed until it
  /// returns, by whichever plan writes over a slot next.
  forget() {
    // It names the pages written since the last flush too, which reach the
    // device before it.
    this.settle();
    this.write();
    this.meta.flush();
    this.owed = false;
  }

  /// The data file flushed where a page was written since its last flush. A
  /// flush that fails may have lost those pages, and a later one would not
  /// say so: they are forgotten, and fetched again where they are asked for.
  settle() {
    if (this.unflushed.length === 0) return;
    const slots = this.unflushed;
    this.unflushed = [];
    try {
      this.data.flush();
    } catch (e) {
      for (const s of slots) {
        // One evicted since is free already.
        if (this.slotPage[s] <= 0) continue;
        this.slotOf.delete(this.slotPage[s] - 1);
        this.slotPage[s] = 0;
        this.free.push(s);
      }
      throw e;
    }
  }

  persist() {
    // A dropped cache stays dropped: a map written now would name the old
    // length again, and the next open would resume under it.
    if (this.stale) return;
    // The pages the map is to name reach the device before it does.
    this.settle();
    this.write();
    this.meta.flush();
  }

  /// The object under this cache's name is not the one cached: forget
  /// every page, here and in OPFS, and say so. The error is kept, and every
  /// later `ensure` throws it.
  drop(why, cause) {
    const e = new Error(
      `supdb cache: "${this.name}" holds an object of ${this.length} bytes and ${why}. ` +
        `The cache is dropped: open it again, and name a cache after the object's version`,
      cause && { cause },
    );
    e.name = "SupdbCacheStale";
    this.stale = e;
    this.slotOf.clear();
    this.meta.truncate(0);
    this.meta.flush();
    return e;
  }

  async fetch(off, len) {
    if (this.length !== undefined) len = Math.min(len, this.length - off);
    let r;
    try {
      r = await this.fetcher(off, len);
    } catch (e) {
      // A fetcher that reads the object's own header can tell first.
      if (e?.name !== "SupdbCacheStale" || this.length === undefined) throw e;
      throw this.stale ?? this.drop(`its fetcher says: ${e.message}`, e);
    }
    this.stats.fetchCalls += 1;
    this.stats.fetchedBytes += r.bytes.length;
    // An answer that arrives after the cache was dropped is the old
    // object's, or the new one's, and is no page of this cache.
    if (this.stale) throw this.stale;
    if (this.length !== undefined && r.total !== this.length) {
      throw this.drop(`its fetcher now answers for one of ${r.total ?? "another length"}`);
    }
    // One of the same length, by the server's word.
    if (r.version != null) {
      const w = this.words;
      const [a, b] = versionHash(r.version);
      // The version as this session met it, or as the map a session before
      // left says it.
      const other = this.version === undefined ? this.held && (w[4] !== a || w[5] !== b) : r.version !== this.version;
      if (other) {
        throw this.drop(
          `its fetcher now answers for version ${r.version}, not ${this.version ?? "the one its pages are of"} ` +
            `(servers that give one object several ETags need a fetcher with versions: false)`,
        );
      }
      this.version = r.version;
      w[4] = a;
      w[5] = b;
    }
    return r;
  }

  get residentBytes() {
    let n = 0;
    for (const p of this.slotOf.keys()) {
      n += Math.min(this.ps, this.length - p * this.ps);
    }
    return n;
  }

  /// Make every byte of `ranges` (an array of `[offset, length]`) resident.
  /// Asynchronous, and the only place a fetch happens. Runs of missing pages
  /// coalesce into one request each, a few of them in flight at once.
  ///
  /// One plan runs at a time, in the order asked: a second one evicting
  /// while the first fetches would take the pages the first has made
  /// resident. The next one starts in a task of its own, whether it waited
  /// or is asked for after, so that what the caller reads as its `await`
  /// returns, before it awaits anything but promises already settled, is read
  /// before a later plan evicts. One that has nothing to fetch waits for no
  /// turn, and holds the next one off in the same way.
  async ensure(ranges) {
    if (this.stale) throw this.stale;
    const needed = this.pagesOf(ranges);
    if (this.touch(needed)) {
      if (!this.busy) this.endTurn();
      return;
    }
    if (this.busy) await new Promise((go) => this.waiting.push(go));
    this.busy = true;
    try {
      await this.plan(needed);
    } finally {
      this.endTurn();
    }
  }

  /// The turn given up in a later task: to the plan that waited longest, or
  /// to whoever asks next.
  endTurn() {
    this.busy = true;
    inALaterTask(() => {
      const go = this.waiting.shift();
      if (go) go();
      else this.busy = false;
    });
  }

  /// The pages `ranges` lie in.
  pagesOf(ranges) {
    const needed = new Set();
    for (const [off, len] of ranges) {
      if (len === 0) continue;
      const last = Math.min(off + len - 1, this.length - 1);
      for (let p = Math.floor(off / this.ps); p <= Math.floor(last / this.ps); p++) {
        needed.add(p);
      }
    }
    return needed;
  }

  /// Whether every page of `needed` is resident, each that is marked as read:
  /// what a plan names is about to be, and is not what the next one evicts
  /// first.
  touch(needed) {
    let all = true;
    for (const p of needed) {
      const s = this.slotOf.get(p);
      if (s === undefined) all = false;
      else this.ref[s] = 1;
    }
    return all;
  }

  async plan(needed) {
    if (this.stale) throw this.stale;
    if (needed.size > this.slots) {
      const e = new Error(
        `supdb cache: this plan needs ${needed.size} pages resident at once and the ` +
          `budget holds ${this.slots}. Raise the budget or split the query`,
      );
      e.name = "SupdbCacheBudget";
      throw e;
    }
    const missing = [...needed].filter((p) => !this.slotOf.has(p)).sort((a, b) => a - b);
    this.touch(needed);
    if (missing.length === 0) return;

    // Coalesce consecutive missing pages into one ranged request each.
    const runs = [];
    for (const p of missing) {
      const last = runs[runs.length - 1];
      if (last && p === last[0] + last[1]) last[1] += 1;
      else runs.push([p, 1]);
    }
    // Every slot the plan writes taken first, and where a page had to go
    // for them the map without it flushed once, before any slot is
    // written over; then each run fetched into its slots. The map that
    // names them is written at the plan's end, behind the pages' flush,
    // and not flushed itself: a session that ends with no close -- a
    // reload, a killed tab or worker -- leaves it written, for the next
    // session to resume; a machine's failure may take it, which costs the
    // pages since the last one that reached the device a fetch, and a map
    // that does reach the device names no page that did not.
    const slots = this.take(missing.length, needed);
    try {
      await this.fetchRuns(runs, slots);
      if (!this.stale) {
        this.settle();
        this.write();
      }
    } finally {
      // A slot taken and not written holds nothing.
      for (const s of slots) {
        if (this.slotPage[s] === -1) {
          this.slotPage[s] = 0;
          this.free.push(s);
        }
      }
    }
  }

  /// Each run fetched and written into its slots, in order out of `slots`:
  /// `LANES` at once, and none started after one has failed. It ends once
  /// every fetch it started has, since until then a slot may yet be written,
  /// and throws the first failure.
  async fetchRuns(runs, slots) {
    let next = 0;
    let taken = 0;
    let failed = null;
    const lane = async () => {
      while (next < runs.length && !failed) {
        const [p0, n] = runs[next++];
        const into = slots.slice(taken, (taken += n));
        const off = p0 * this.ps;
        const want = Math.min(n * this.ps, this.length - off);
        try {
          const r = await this.fetch(off, want);
          if (r.bytes.length !== want) throw short(want, off, r.bytes.length);
          this.fill(into, p0, r.bytes);
        } catch (e) {
          failed ??= { e };
        }
      }
    };
    await Promise.all(Array.from({ length: Math.min(LANES, runs.length) }, lane));
    if (failed) throw this.stale ?? failed.e;
  }

  /// Put `n` pages from page `p0` on, the bytes of `bytes`, into slots,
  /// evicting by CLOCK where none is free. Pages in `pinned` are never
  /// evicted -- they belong to the plan being installed, and a plan must not
  /// evict itself.
  install(p0, n, bytes, pinned) {
    this.fill(this.take(n, pinned), p0, bytes);
  }

  /// `n` slots taken for a plan, from the free ones, evicting by CLOCK
  /// where too few are free and never a page in `pinned`. Each is marked
  /// taken (-1 in the map, which a map written then reads back as none)
  /// until `fill` writes it.
  ///
  /// An eviction frees an eighth of the slots beyond what the plan needs
  /// (none in a cache of fewer than eight), so that the map's flush it
  /// costs (`forget`) is paid once for the plans that fill them, and not
  /// at every plan.
  ///
  /// Nothing here or in `fill` awaits, and the order is the cache's whole
  /// defence against a worker killed part way and a machine that fails:
  /// the pages are evicted, the map is written without them and flushed,
  /// and only then are their slots written. It returns or throws with no
  /// page forgotten here that the map in the file still names.
  take(n, pinned) {
    if (this.free.length < n) {
      const want = Math.min(this.slots, n - this.free.length + (this.slots >> 3));
      let evicted = 0;
      for (let step = 0; step < 2 * this.slots + 1 && evicted < want; step++) {
        const cand = this.hand;
        this.hand = (this.hand + 1) % this.slots;
        const resident = this.slotPage[cand] - 1;
        if (resident < 0 || pinned.has(resident)) continue;
        if (this.ref[cand]) {
          this.ref[cand] = 0;
          continue;
        }
        this.slotOf.delete(resident);
        this.slotPage[cand] = 0;
        this.free.push(cand);
        this.stats.evicted += 1;
        this.owed = true;
        evicted += 1;
      }
    }
    // Owed by this plan's evictions, or by an earlier one's whose map did
    // not reach the file: its slots are free, and named there.
    if (this.owed) this.forget();
    if (this.free.length < n) {
      // Cannot happen while ensure() checks needed.size <= slots, and if it
      // ever does, failing is better than evicting a pinned page.
      const e = new Error("supdb cache: every slot is pinned");
      e.name = "SupdbCacheBudget";
      throw e;
    }
    const slots = new Array(n);
    for (let i = 0; i < n; i++) {
      const s = this.free.pop();
      this.slotPage[s] = -1;
      slots[i] = s;
    }
    return slots;
  }

  /// The pages from `p0` on, the bytes of `bytes`, written into `slots`,
  /// which `take` gave.
  fill(slots, p0, bytes) {
    for (let i = 0; i < slots.length; i++) {
      const s = slots[i];
      // Always a full page on disk, zero-padded at the object's tail: reads
      // are clamped to the object length, so the padding is never served.
      let out = bytes.subarray(i * this.ps, Math.min((i + 1) * this.ps, bytes.length));
      if (out.length !== this.ps) {
        const pad = new Uint8Array(this.ps);
        pad.set(out, 0);
        out = pad;
      }
      this.unflushed.push(s);
      writeWhole(this.data, out, s * this.ps);
      this.slotPage[s] = p0 + i + 1;
      this.slotOf.set(p0 + i, s);
      this.ref[s] = 1;
    }
    this.stats.pageFetches += slots.length;
  }

  /// Synchronous read into `out` (a Uint8Array sized to the read). Never
  /// fetches. Throws `SupdbCacheMiss` for any byte that is not resident.
  readInto(off, out) {
    const len = out.length;
    if (off + len > this.length) {
      throw miss(this.length, Math.floor(this.length / this.ps));
    }
    let done = 0;
    while (done < len) {
      const at = off + done;
      const page = Math.floor(at / this.ps);
      const slot = this.slotOf.get(page);
      if (slot === undefined) throw miss(at, page);
      this.ref[slot] = 1;
      const inPage = at - page * this.ps;
      const n = Math.min(len - done, this.ps - inPage);
      const got = this.data.read(out.subarray(done, done + n), { at: slot * this.ps + inPage });
      if (got !== n) {
        const e = new Error(`supdb cache: slot read returned ${got} of ${n} bytes`);
        e.name = "SupdbCacheMiss";
        throw e;
      }
      done += n;
    }
    this.stats.reads += 1;
  }

  close() {
    try {
      this.persist();
    } catch {
      /* a cache that cannot persist is still a cache */
    }
    this.data.close();
    this.meta.close();
  }
}
