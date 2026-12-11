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
// Backed by OPFS so it survives reloads: a data file of `slots * pageSize`
// bytes -- the budget is a real file size, not an accounting fiction -- and a
// small map file saying which page each slot holds. Reference bits are not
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
// Name the cache after the immutable object version (URL or ETag). The map
// records the object's length, and every range answer's `total` is held to
// it: an answer for an object of another length drops the cache and throws
// `SupdbCacheStale`, before a byte of the answer is kept. A resumed cache
// asks the server nothing until a page is missing, so an object replaced by
// one of the same length under a reused name is not seen. Only inside a Web
// Worker, like every sync access handle.

const PAGE = 1 << 16;

// The map file, in 32-bit words of the machine's order: the page size, the
// slot count, the object's length in two words and this magic, then for
// each slot the number of the page it holds plus one, or 0 for none. The
// magic is the head's last word and 0 is no page, so that a map cut short
// in an empty file reads as no map, or as a map with empty slots.
const META_MAGIC = 0x53504332; // "SPC2"
const META_HEAD = 5;

function miss(at, page) {
  const e = new Error(
    `supdb cache: byte ${at} (page ${page}) is not resident. ensure() the module's ` +
      `planned ranges before reading -- a silent zero-fill here would be corruption`,
  );
  e.name = "SupdbCacheMiss";
  return e;
}

/// Fetch one HTTP range and learn the object's total length from the answer.
///
/// The fetcher contract every source of ranges implements (this one and
/// `s3RangeFetcher`): `(offset, length) -> { bytes, total }`. `total` comes
/// from Content-Range, so no separate HEAD request is needed and the cache
/// can size itself from its very first fetch.
export function httpRangeFetcher(url, init = {}) {
  return async (off, len) => {
    const res = await fetch(url, {
      ...init,
      headers: { ...(init.headers ?? {}), range: `bytes=${off}-${off + len - 1}` },
    });
    if (res.status !== 206) {
      throw new Error(
        `supdb cache: ${url} answered ${res.status} to a range request` +
          (res.status === 200 ? " (a 200 is the whole object: the server ignores Range)" : ""),
      );
    }
    const m = /^bytes (\d+)-(\d+)\/(\d+)$/.exec(res.headers.get("content-range") ?? "");
    if (!m || Number(m[1]) !== off) {
      throw new Error(`supdb cache: unusable content-range for ${off}+${len}`);
    }
    return { bytes: new Uint8Array(await res.arrayBuffer()), total: Number(m[3]) };
  };
}

export class CachedBytes {
  /// Open (or resume) a cache. `fetcher` is `(off, len) -> {bytes, total}`;
  /// `budgetBytes` is rounded down to whole pages, minimum one.
  static async open({ name, fetcher, budgetBytes, pageSize = PAGE }) {
    const c = new CachedBytes();
    c.ps = pageSize;
    c.slots = Math.max(1, Math.floor(budgetBytes / pageSize));
    c.budgetBytes = c.slots * pageSize;
    c.fetcher = fetcher;
    c.name = name;
    c.stats = { fetchedBytes: 0, fetchCalls: 0, pageFetches: 0, evicted: 0, reads: 0 };

    const root = await navigator.storage.getDirectory();
    const dataFile = await root.getFileHandle(`${name}.pages`, { create: true });
    const metaFile = await root.getFileHandle(`${name}.meta`, { create: true });
    c.data = await dataFile.createSyncAccessHandle();
    c.meta = await metaFile.createSyncAccessHandle();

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
    // Whether a page was written to the data file since its last flush.
    c.unflushed = false;

    if (!c.resume()) {
      // A fresh cache. Whatever map is there goes first: it may be a whole
      // one of another geometry, and its slots are about to be written
      // over. The first fetch is page 0 -- the superblock lives there and
      // every open starts with it -- and its Content-Range answer is where
      // the object's length comes from.
      c.meta.truncate(0);
      c.meta.flush();
      c.data.truncate(c.slots * c.ps);
      for (let s = c.slots - 1; s >= 0; s--) c.free.push(s);
      const r = await c.fetch(0, c.ps); // clamped inside once total is known
      c.length = r.total;
      c.install(0, 1, r.bytes.subarray(0, Math.min(r.bytes.length, c.length)), new Set([0]));
      c.persist();
    }
    return c;
  }

  /// Try to pick up where a previous session left off. False if the map is
  /// absent, of another format or describes a different geometry.
  resume() {
    try {
      // A map file too short to fill this leaves zeroes, which are no map.
      const bytes = new Uint8Array(this.words.byteLength);
      this.meta.read(bytes, { at: 0 });
      const w = new Uint32Array(bytes.buffer);
      if (w[0] !== this.ps || w[1] !== this.slots || w[4] !== META_MAGIC) return false;
      this.words.set(w);
      this.length = w[2] + w[3] * 2 ** 32;
      for (let s = this.slots - 1; s >= 0; s--) {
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
    w[4] = META_MAGIC;
    this.meta.write(this.mapBytes, { at: 0 });
  }

  /// The map written without the pages just forgotten, and flushed, so
  /// that their slots can be written over: a map on the device that still
  /// named one would name the new bytes as the old page.
  forget() {
    // It names the pages written since the last flush too, which reach the
    // device before it.
    this.settle();
    this.write();
    this.meta.flush();
  }

  /// The data file flushed where a page was written since its last flush.
  settle() {
    if (this.unflushed) {
      this.data.flush();
      this.unflushed = false;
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
  drop(total) {
    const e = new Error(
      `supdb cache: "${this.name}" holds an object of ${this.length} bytes and its fetcher ` +
        `now answers for one of ${total}. The cache is dropped: open it again, and name ` +
        `a cache after the object's version`,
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
    const r = await this.fetcher(off, len);
    this.stats.fetchCalls += 1;
    this.stats.fetchedBytes += r.bytes.length;
    if (this.length !== undefined && r.total !== this.length) throw this.drop(r.total);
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
  /// coalesce into one request each.
  async ensure(ranges) {
    if (this.stale) throw this.stale;
    const needed = new Set();
    for (const [off, len] of ranges) {
      if (len === 0) continue;
      const last = Math.min(off + len - 1, this.length - 1);
      for (let p = Math.floor(off / this.ps); p <= Math.floor(last / this.ps); p++) {
        needed.add(p);
      }
    }
    if (needed.size > this.slots) {
      const e = new Error(
        `supdb cache: this plan needs ${needed.size} pages resident at once and the ` +
          `budget holds ${this.slots}. Raise the budget or split the query`,
      );
      e.name = "SupdbCacheBudget";
      throw e;
    }
    const missing = [...needed].filter((p) => !this.slotOf.has(p)).sort((a, b) => a - b);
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
      let i = 0;
      for (const [p0, n] of runs) {
        const off = p0 * this.ps;
        const want = Math.min(n * this.ps, this.length - off);
        const r = await this.fetch(off, want);
        if (r.bytes.length !== want) {
          throw new Error(`supdb cache: asked ${want} bytes at ${off}, got ${r.bytes.length}`);
        }
        this.fill(slots.slice(i, i + n), p0, r.bytes);
        i += n;
      }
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
        evicted += 1;
      }
      if (evicted) this.forget();
    }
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
      this.unflushed = true;
      this.data.write(out, { at: s * this.ps });
      this.slotPage[s] = p0 + i + 1;
      this.slotOf.set(p0 + i, s);
      this.ref[s] = 1;
    }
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
