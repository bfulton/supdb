// `cache.mjs` held to what it says of itself, over an OPFS whose worker can
// be killed.
//
// The origin's storage here is a byte array per file. A session is killed
// at any one of its storage calls: the call does not happen, or, for a
// write, a part of it does (any whole words of a small one, the quarters
// of a large one). The next session opens over what the dead one left, and
// the rule held at every such state is the cache's whole contract: a read
// answers with the object's bytes or throws, and after `ensure` it answers.
//
// The machine can fail too: each file keeps what its last `flush` covered
// beside what stands, and a session after a power cut finds each file as
// flushed, with none of the changes since (dropped) or some of them, in
// order, each whole or a part (torn), by a seed.
//
//   node web/cache.test.mjs

import assert from "node:assert/strict";
import { createHash, createHmac } from "node:crypto";
import { readFileSync } from "node:fs";
import { createServer } from "node:http";
import { CachedBytes, httpRangeFetcher } from "./cache.mjs";
import { decryptingFetcher, importKey } from "./crypt.mjs";
import { s3RangeFetcher } from "./s3.mjs";
import { SparseReader, fetchIntoOpfs, removeFromOpfs } from "./supdb.mjs";

const nodeFetch = globalThis.fetch;

// ---- the storage ---------------------------------------------------------

class Killed extends Error {}

class Storage {
  constructor() {
    this.files = new Map();
    this.calls = 0;
    // The bytes each call so far asked to write: 0 for a call that is none.
    this.lens = [];
    this.killAt = Infinity;
    // Of a write the kill lands in: the bytes of it that are made.
    this.cut = 0;
    this.dead = false;
    // The files' names with a handle open, each of which is exclusive.
    this.locked = new Set();
    // Once each, for the file named: no handle is made; a write makes half
    // of its bytes and answers how many, as a full disk leaves it.
    this.refuse = null;
    this.short = null;
    // Once, for the file named: a flush fails, and what was written since the
    // last one never reaches the device, which no later flush says.
    this.failFlush = null;
  }
  // The ways call `k` (from 1) of a session like this one can be cut short.
  cuts(k) {
    const n = this.lens[k - 1];
    const cuts = [0];
    if (n <= 64) for (let c = 4; c < n; c += 4) cuts.push(c);
    else for (const q of [1, 2, 3]) cuts.push(((n * q) >>> 2) & ~3);
    return cuts;
  }
  file(name) {
    if (!this.files.has(name)) {
      this.files.set(name, { now: new Uint8Array(0), flushed: new Uint8Array(0), since: [] });
    }
    return this.files.get(name);
  }
  // One storage call that changes a file: the bytes of `n` it may make.
  // Throws once dead, and at the kill unless a part of a write is to land.
  step(n = 0) {
    if (this.dead) throw new Killed("dead");
    this.calls += 1;
    this.lens.push(n);
    if (this.calls < this.killAt) return n;
    this.dead = true;
    if (this.cut === 0) throw new Killed("killed");
    return this.cut;
  }
  directory() {
    return {
      removeEntry: async (name) => {
        if (!this.files.has(name)) throw named(new Error(`no ${name}`), "NotFoundError");
        if (this.locked.has(name)) throw named(new Error(`${name} is open`), "NoModificationAllowedError");
        this.step();
        this.files.delete(name);
      },
      getFileHandle: async (name, { create = false } = {}) => {
        if (name.length > 255) throw named(new Error("no"), "UnknownError");
        if (/[/\\]/.test(name) || name === "." || name === "..") throw new TypeError(`Name is not allowed: ${name}`);
        if (create) this.file(name);
        if (!this.files.has(name)) throw named(new Error(`no ${name}`), "NotFoundError");
        return {
          createSyncAccessHandle: async () => {
            if (this.refuse === name || this.locked.has(name)) {
              if (this.refuse === name) this.refuse = null;
              throw named(new Error(`${name} is open`), "NoModificationAllowedError");
            }
            this.locked.add(name);
            return new Handle(this, name);
          },
        };
      },
    };
  }
  // What the next session finds: every file as the dead worker left it.
  after() {
    const s = new Storage();
    for (const [name, f] of this.files) {
      s.files.set(name, { now: f.now.slice(), flushed: f.flushed.slice(), since: f.since.slice() });
    }
    return s;
  }
  // What the next session finds after the machine failed: every file as
  // its last flush left it, and under a seed some of the changes since, in
  // their order, each whole or cut at a quarter. Seed 0 keeps none of them.
  afterPower(seed) {
    let x = seed;
    const draw = (n) => {
      x = (Math.imul(x ^ (x >>> 15), 0x2c1b3c6d) + 0x297a2d39) >>> 0;
      return x % n;
    };
    const s = new Storage();
    for (const [name, f] of this.files) {
      let b = f.flushed.slice();
      for (const op of f.since) {
        if (seed === 0 || draw(2) === 0) continue;
        if (op.truncate !== undefined) {
          const t = new Uint8Array(op.truncate);
          t.set(b.subarray(0, Math.min(op.truncate, b.length)));
          b = t;
          continue;
        }
        const keep = draw(3) === 0 ? ((op.bytes.length * (1 + draw(3))) >>> 2) & ~3 : op.bytes.length;
        if (op.at + keep > b.length) {
          const t = new Uint8Array(op.at + keep);
          t.set(b);
          b = t;
        }
        b.set(op.bytes.subarray(0, keep), op.at);
      }
      s.files.set(name, { now: b, flushed: b.slice(), since: [] });
    }
    return s;
  }
}

function named(e, name) {
  e.name = name;
  return e;
}

class Handle {
  constructor(st, name) {
    this.st = st;
    this.name = name;
    this.f = st.file(name);
  }
  getSize() {
    if (this.st.dead) throw new Killed("dead");
    return this.f.now.length;
  }
  read(out, { at }) {
    if (this.st.dead) throw new Killed("dead");
    const s = this.f.now.subarray(at, at + out.length);
    out.set(s);
    return s.length;
  }
  truncate(n) {
    this.st.step();
    const b = new Uint8Array(n);
    b.set(this.f.now.subarray(0, Math.min(n, this.f.now.length)));
    this.f.now = b;
    this.f.since.push({ truncate: n });
  }
  write(buf, { at }) {
    const short = this.st.short === this.name;
    if (short) {
      this.st.short = null;
      buf = buf.subarray(0, buf.length >>> 1);
    }
    const n = this.st.step(buf.length);
    if (at + n > this.f.now.length) {
      const b = new Uint8Array(at + n);
      b.set(this.f.now);
      this.f.now = b;
    }
    this.f.now.set(buf.subarray(0, n), at);
    this.f.since.push({ at, bytes: buf.slice(0, n) });
    if (n !== buf.length) throw new Killed("killed in a write");
    return n;
  }
  flush() {
    this.st.step();
    const ops = this.f.since;
    this.f.since = [];
    if (this.st.failFlush === this.name) {
      this.st.failFlush = null;
      throw named(new Error("the device refused it"), "UnknownError");
    }
    // The changes since the last flush and no others: what one that failed
    // lost is not on the device, though a read answers it.
    let b = this.f.flushed.slice();
    for (const { truncate, at, bytes } of ops) {
      const n = truncate ?? Math.max(b.length, at + bytes.length);
      const t = new Uint8Array(n);
      t.set(b.subarray(0, Math.min(n, b.length)));
      if (bytes) t.set(bytes, at);
      b = t;
    }
    this.f.flushed = b;
  }
  close() {
    this.st.locked.delete(this.name);
  }
}

function mount(st) {
  Object.defineProperty(globalThis, "navigator", {
    value: { storage: { getDirectory: async () => st.directory() } },
    configurable: true,
  });
}

// ---- the object ----------------------------------------------------------

// Version `v` of an object of `len` bytes: every byte a function of its
// offset and the version, so no two pages and no two versions share one.
class Obj {
  constructor(v, len, ps) {
    this.v = v;
    this.len = len;
    this.ps = ps;
  }
  bytes(off, n) {
    const b = new Uint8Array(n);
    const k = Math.imul(this.v + 1, 0x9e3779b1);
    for (let i = 0; i < n; i++) b[i] = Math.imul((off + i + 1) ^ k, 0x85ebca6b) >>> 24;
    return b;
  }
  page(p) {
    return this.bytes(p * this.ps, Math.min(this.ps, this.len - p * this.ps));
  }
  // A fetcher of this object, which dies with its storage.
  fetcher(st, log = []) {
    return async (off, n) => {
      if (st.dead) throw new Killed("dead");
      log.push([off, n]);
      return { bytes: this.bytes(off, n), total: this.len };
    };
  }
  async open(st, log, budgetPages = 3, pageSize = this.ps) {
    mount(st);
    return CachedBytes.open({
      name: "obj",
      fetcher: this.fetcher(st, log),
      budgetBytes: budgetPages * pageSize,
      pageSize,
    });
  }
}

async function rejects(p, name) {
  try {
    await p;
  } catch (e) {
    assert.equal(e.name, name, `${e.name}: ${e.message}`);
    return e;
  }
  assert.fail(`resolved; ${name} expected`);
}
function throwsNamed(f, name) {
  try {
    f();
  } catch (e) {
    assert.equal(e.name, name, `${e.name}: ${e.message}`);
    return;
  }
  assert.fail(`returned; ${name} expected`);
}

// Two byte arrays the same, said in a line: `assert.deepEqual` diffs two
// pages that differ element by element, in more memory than the test has.
function same(got, want, what) {
  if (got.length === want.length && Buffer.from(got.buffer, got.byteOffset, got.length).equals(want)) return;
  let i = 0;
  while (i < want.length && got[i] === want[i]) i += 1;
  assert.fail(`${what}: ${got.length} bytes for ${want.length}, the first other byte at ${i}`);
}

// Every page the cache will serve without being asked for it: each read
// answers with the object's bytes or misses. The count that answered.
function unasked(c, o, what) {
  let served = 0;
  for (let p = 0; p * o.ps < o.len; p++) {
    const want = o.page(p);
    const out = new Uint8Array(want.length);
    try {
      c.readInto(p * o.ps, out);
    } catch (e) {
      assert.equal(e.name, "SupdbCacheMiss", `${what}: page ${p}: ${e}`);
      continue;
    }
    served += 1;
    same(out, want, `${what}: page ${p} served unasked with other bytes`);
  }
  return served;
}

// ---- a session killed anywhere -------------------------------------------

// Three slots over nine pages and a tail: evictions, a plan of two runs, a
// run of two pages, the tail page, pages fetched again after eviction.
const SCRIPT = [[[1, 1]], [[3, 1], [5, 1]], [[6, 2]], [[8, 1]], [[9, 1]], [[1, 1], [3, 1]], [[6, 1]], [[0, 1]]];

async function session(st, o, log, slots = 3, script = SCRIPT) {
  const c = await o.open(st, log, slots);
  for (const plan of script) {
    await c.ensure(plan.map(([p, n]) => [p * o.ps, Math.min(n * o.ps, o.len - p * o.ps)]));
  }
  return c;
}

// The next session, over what the last one left: every page read before
// any `ensure`, then each ensured and read (the object's bytes, always),
// then every page read once more, since a slot taken for one page must
// stop answering for the page it held.
async function reread(st, o, what, slots = 3) {
  const log = [];
  const c = await o.open(st, log, slots);
  assert.equal(c.length, o.len, what);
  // A session that resumed asked the server nothing at its open.
  const resumed = log.length === 0;
  const served = unasked(c, o, what);
  for (let p = 0; p * o.ps < o.len; p++) {
    const want = o.page(p);
    await c.ensure([[p * o.ps, want.length]]);
    const out = new Uint8Array(want.length);
    c.readInto(p * o.ps, out);
    same(out, want, `${what}: page ${p} after ensure`);
  }
  unasked(c, o, `${what}, at the end`);
  c.close();
  return { resumed, served };
}

async function killedAnywhere(ps, len) {
  const o = new Obj(0, len, ps);
  const whole = new Storage();
  (await session(whole, o, [])).close();
  const calls = whole.calls;
  assert.ok(calls > 20, `the script made ${calls} storage calls`);
  let states = 0;
  let resumed = 0;
  let served = 0;
  for (let k = 1; k <= calls; k++) {
    for (const cut of whole.cuts(k)) {
      const st = new Storage();
      st.killAt = k;
      st.cut = cut;
      // `close` keeps a failed persist to itself, so the kill is read off
      // the storage and not off the session's end.
      try {
        (await session(st, o, [])).close();
      } catch (e) {
        assert.ok(e instanceof Killed, `kill ${k}: ${e.stack}`);
      }
      assert.ok(st.dead, `kill ${k} never came`);
      const r = await reread(st.after(), o, `ps ${ps}, killed at call ${k}, ${cut} bytes of it made`);
      states += 1;
      if (r.resumed) {
        resumed += 1;
        served += r.served;
      }
    }
  }
  // The sweep's premise: most sessions did resume, and served pages the
  // dead one left. Without it the sweep tested a fresh cache each time.
  assert.ok(resumed * 2 > states && served > resumed, `${served} pages served by ${resumed} resumed sessions of ${states}`);

  // The same cache opened under another geometry (a page of half the size,
  // or one more slot), that session killed anywhere, and then each geometry
  // opened over what it left: the first one's map must not outlive the
  // bytes it names.
  let crossed = 0;
  for (const [o2, slots2] of [[new Obj(0, len, ps >>> 1), 3], [o, 4]]) {
    const dry = whole.after();
    (await session(dry, o2, [], slots2)).close();
    assert.ok(dry.calls > 20);
    for (let k = 1; k <= dry.calls; k++) {
      for (const cut of dry.cuts(k)) {
        const st = whole.after();
        st.killAt = k;
        st.cut = cut;
        try {
          (await session(st, o2, [], slots2)).close();
        } catch (e) {
          assert.ok(e instanceof Killed, `kill ${k}: ${e.stack}`);
        }
        assert.ok(st.dead, `kill ${k} never came`);
        const what = `ps ${ps}, then ${slots2} slots of ${o2.ps} killed at call ${k}, ${cut} bytes of it made`;
        const first = await reread(st.after(), o, `${what}, then the first geometry`);
        await reread(st.after(), o2, `${what}, then the second again`, slots2);
        // Only a kill before the second session's first call leaves the
        // first one's cache to resume.
        assert.equal(first.resumed, k === 1, what);
        crossed += 1;
      }
    }
  }
  return { ps, calls, states, resumed, served, crossed };
}

const sweeps = [];
sweeps.push(await killedAnywhere(4096, 9 * 4096 + 1234));
// A page size no word divides, and a tail of one byte.
sweeps.push(await killedAnywhere(1001, 9 * 1001 + 1));

// ---- the machine failed anywhere ---------------------------------------

// The session killed at each of its calls, or not at all, and the machine
// failing then: the next session over what the flushes covered, with none
// of the rest and with some of it under several seeds.
async function poweredAnywhere(ps, len, seeds, slots = 3, script = SCRIPT) {
  const o = new Obj(0, len, ps);
  const whole = new Storage();
  (await session(whole, o, [], slots, script)).close();
  const calls = whole.calls;
  let states = 0;
  let resumed = 0;
  let served = 0;
  for (let k = 1; k <= calls + 1; k++) {
    const st = new Storage();
    st.killAt = k;
    try {
      (await session(st, o, [], slots, script)).close();
    } catch (e) {
      assert.ok(e instanceof Killed, `kill ${k}: ${e.stack}`);
    }
    for (let seed = 0; seed < seeds; seed++) {
      const r = await reread(
        st.afterPower(seed * 7919 + k),
        o,
        `ps ${ps}, ${slots} slots, the machine failed at call ${k}, seed ${seed}`,
        slots,
      );
      states += 1;
      if (r.resumed) {
        resumed += 1;
        served += r.served;
      }
    }
  }
  // The premise: sessions after the failure resumed and served pages, so
  // that a map naming a slot its page never reached had a read to fail.
  assert.ok(resumed * 2 > states && served > resumed, `${served} pages served by ${resumed} resumed sessions of ${states}`);

  // A session under another geometry over the whole cache, killed at each
  // call and the machine failing then: the first geometry's map, which
  // the second empties, must not come back beside the second's pages.
  let crossed = 0;
  for (const [o2, slots2] of [[new Obj(0, len, ps >>> 1), 3], [o, 4]]) {
    const dry = whole.after();
    (await session(dry, o2, [], slots2)).close();
    for (let k = 1; k <= dry.calls + 1; k++) {
      const st = whole.after();
      st.killAt = k;
      try {
        (await session(st, o2, [], slots2)).close();
      } catch (e) {
        assert.ok(e instanceof Killed, `kill ${k}: ${e.stack}`);
      }
      for (let seed = 0; seed < seeds; seed++) {
        const what = `ps ${ps}, then ${slots2} slots of ${o2.ps}, the machine failed at call ${k}, seed ${seed}`;
        await reread(st.afterPower(seed * 7919 + k), o, `${what}, then the first geometry`);
        await reread(st.afterPower(seed * 7919 + k), o2, `${what}, then the second again`, slots2);
        crossed += 1;
      }
    }
  }
  return { ps, calls, states, resumed, served, crossed };
}

const powered = [];
powered.push(await poweredAnywhere(4096, 9 * 4096 + 1234, 16));
powered.push(await poweredAnywhere(1001, 9 * 1001 + 1, 16));
// Sixteen slots over forty pages: an eviction frees two beyond what its
// plan needs (`take`), so later plans fill slots no flush of the map
// freed for them, and a map on the device must still name none of them.
{
  const script = [];
  for (let i = 0; i < 24; i++) {
    script.push([[(i * 7) % 40, 1 + (i % 3)], [(i * 11 + 3) % 40, 1]]);
  }
  const big = new Storage();
  const o = new Obj(0, 40 * 1001 + 5, 1001);
  const c = await session(big, o, [], 16, script);
  // The premise: evictions freed slots ahead of the plans that took them.
  assert.ok(c.stats.evicted > 16 && c.free.length > 0, `evicted ${c.stats.evicted}, ${c.free.length} free`);
  c.close();
  powered.push(await poweredAnywhere(1001, 40 * 1001 + 5, 4, 16, script));
}

// ---- a session that ended with no close -----------------------------------

// A reload, a killed tab or worker: no close runs. Thirty-three one-page
// plans under a budget of the whole object, the session left open, and the
// next one resumes every page and asks the server nothing for them.
{
  const ps = 4096;
  const n = 33;
  const o = new Obj(0, n * ps, ps);
  const st = new Storage();
  const c = await o.open(st, [], n);
  for (let p = 0; p < n; p++) await c.ensure([[p * ps, ps]]);
  const log = [];
  const c2 = await o.open(st.after(), log, n);
  assert.equal(unasked(c2, o, "no close"), n, "every page resumed with no close");
  for (let p = 0; p < n; p++) await c2.ensure([[p * ps, ps]]);
  assert.equal(c2.stats.fetchCalls, 0, "the session after no close fetched");
  assert.equal(log.length, 0);
  c2.close();
}

// And killed just after each plan's end: the next session resumes exactly
// the pages that plan left resident, the map its end wrote.
{
  const ps = 1024;
  const o = new Obj(0, 9 * ps + 77, ps);
  const whole = new Storage();
  const ends = [];
  const c = await o.open(whole, [], 3);
  for (const plan of SCRIPT) {
    await c.ensure(plan.map(([p, n]) => [p * o.ps, Math.min(n * o.ps, o.len - p * o.ps)]));
    ends.push({ calls: whole.calls, resident: [...c.slotOf.keys()].sort((a, b) => a - b) });
  }
  c.close();
  for (const [j, end] of ends.entries()) {
    const st = new Storage();
    st.killAt = end.calls + 1;
    try {
      (await session(st, o, [])).close();
    } catch (e) {
      assert.ok(e instanceof Killed, `plan ${j}: ${e.stack}`);
    }
    assert.ok(st.dead, `plan ${j}: the kill never came`);
    const c2 = await o.open(st.after(), [], 3);
    const served = [];
    for (let p = 0; p * o.ps < o.len; p++) {
      const want = o.page(p);
      const out = new Uint8Array(want.length);
      try {
        c2.readInto(p * o.ps, out);
      } catch (e) {
        assert.equal(e.name, "SupdbCacheMiss", `plan ${j}: page ${p}: ${e}`);
        continue;
      }
      same(out, want, `plan ${j}: page ${p}`);
      served.push(p);
    }
    assert.deepEqual(served, end.resident, `killed after plan ${j}: resumed what its end named`);
    c2.close();
  }
}

// ---- a plan that failed part way ------------------------------------------

// Every slot full, then a plan of two runs whose second fetch fails after
// the first filled its slot: the page is written and not flushed, the
// plan's end did not come. The next plan evicts, and the map that forgets
// the evicted page names that one, so it is written behind the data's
// flush; the machine failing at every call after, under seeds, leaves no
// map that names a slot its page never reached.
{
  const ps = 1024;
  const o = new Obj(0, 9 * ps, ps);
  const run = async (st) => {
    mount(st);
    let fail = false;
    const c = await CachedBytes.open({
      name: "obj",
      fetcher: async (off, n) => {
        if (st.dead) throw new Killed("dead");
        if (fail && off === 5 * ps) {
          fail = false;
          throw new Error("the server failed");
        }
        return { bytes: o.bytes(off, n), total: o.len };
      },
      budgetBytes: 3 * ps,
      pageSize: ps,
    });
    for (const p of [0, 1, 2]) await c.ensure([[p * ps, ps]]);
    fail = true;
    try {
      await c.ensure([[3 * ps, ps], [5 * ps, ps]]);
      assert.fail("the plan's second fetch did not fail");
    } catch (e) {
      if (e instanceof Killed) throw e;
      assert.match(String(e), /the server failed/);
    }
    // Two slots wanted, one free: an eviction, whose map names page 3.
    await c.ensure([[6 * ps, ps], [7 * ps, ps]]);
    return c;
  };
  const whole = new Storage();
  (await run(whole)).close();
  let states = 0;
  for (let k = 1; k <= whole.calls + 1; k++) {
    const st = new Storage();
    st.killAt = k;
    try {
      (await run(st)).close();
    } catch (e) {
      assert.ok(e instanceof Killed, `kill ${k}: ${e.stack}`);
    }
    for (let seed = 0; seed < 8; seed++) {
      await reread(st.afterPower(seed * 7919 + k), o, `a failed plan, the machine failed at call ${k}, seed ${seed}`);
      states += 1;
    }
  }
  assert.ok(states > 8, `${states} states`);
}

// ---- a flush that failed ----------------------------------------------------

// The pages a failed flush of the data file may have lost are held no more:
// asked for again they are fetched again, and no map names them over the
// bytes the device has in their place. The flush of the plan's end, and the
// one before an eviction's map, where the page is evicted itself and where
// another is.
for (const at of ["the end", "an eviction", "its own eviction"]) {
  const ps = 256;
  const o = new Obj(0, 40 * ps, ps);
  const st = new Storage();
  (await (async () => {
    const c = await o.open(st, [], 4);
    await c.ensure([[0, 4 * ps]]);
    return c;
  })()).close();
  const log = [];
  const c = await o.open(st, log, 4);
  assert.equal(unasked(c, o, "resumed"), 4);
  const asked = [[10 * ps, ps]];
  if (at !== "the end") {
    // A plan whose second fetch fails leaves its first page written and not
    // flushed; the next one evicts.
    const fetcher = c.fetcher;
    c.fetcher = async (off, n) => {
      if (off === 20 * ps) throw new Error("offline");
      return fetcher(off, n);
    };
    await assert.rejects(c.ensure([asked[0], [20 * ps, ps]]), /offline/);
    c.fetcher = fetcher;
    assert.equal(c.unflushed.length, 1, "the premise, a page not flushed");
    st.failFlush = "obj.pages";
    await rejects(c.ensure([[30 * ps, (at === "an eviction" ? 1 : 4) * ps]]), "UnknownError");
  } else {
    st.failFlush = "obj.pages";
    await rejects(c.ensure(asked), "UnknownError");
  }
  assert.equal(st.failFlush, null, "the premise, the flush that failed");
  throwsNamed(() => c.readInto(10 * ps, new Uint8Array(1)), "SupdbCacheMiss");
  assert.equal(new Set(c.free).size, c.free.length, `${at}: a slot free twice`);
  assert.equal(c.free.length + c.slotOf.size, 4, `${at}: every slot free or held`);
  log.length = 0;
  await c.ensure(asked);
  assert.deepEqual(log, asked, `${at}: the page fetched again`);
  unasked(c, o, at);
  c.close();
  for (let seed = 0; seed < 8; seed++) {
    const next = await o.open(st.afterPower(seed), [], 4);
    unasked(next, o, `${at}, the machine failed`);
    next.close();
  }
}

// ---- a session that ended whole -------------------------------------------

{
  const ps = 1 << 16;
  const len = 9 * ps + 77;
  const o = new Obj(0, len, ps);
  const st = new Storage();
  const c = await session(st, o, []);
  // Three slots: the last plans' pages are resident and nothing else is.
  assert.equal(c.residentBytes, 3 * ps);
  throwsNamed(() => c.readInto(9 * ps, new Uint8Array(77)), "SupdbCacheMiss");
  // A read across a page boundary, and one past the object's end.
  await c.ensure([[ps - 8, 16]]);
  const span = new Uint8Array(16);
  c.readInto(ps - 8, span);
  same(span, o.bytes(ps - 8, 16), "a read across two pages");
  throwsNamed(() => c.readInto(len - 1, new Uint8Array(2)), "SupdbCacheMiss");
  await rejects(c.ensure([[0, 4 * ps]]), "SupdbCacheBudget");
  const before = [...c.slotOf.keys()].sort((a, b) => a - b);
  assert.deepEqual(before, [0, 1, 6]);
  const absent = 4;
  c.close();

  // The next session asks the server nothing: not at the open, and not for
  // a page the last one left.
  {
    const log = [];
    const c2 = await o.open(st.after(), log);
    assert.equal(c2.length, len);
    assert.equal(c2.residentBytes, 3 * ps);
    await c2.ensure(before.map((p) => [p * ps, 1]));
    assert.equal(unasked(c2, o, "resumed"), 3);
    assert.equal(log.length, 0, `a resumed session fetched ${JSON.stringify(log)}`);
    c2.close();
  }

  // A plan of three pages into three full slots: every slot is taken once,
  // and each page is in its own.
  {
    const log = [];
    const c2 = await o.open(st.after(), log);
    await c2.ensure([[2 * ps, 3 * ps]]);
    assert.deepEqual(log, [[2 * ps, 3 * ps]]);
    assert.equal(c2.stats.evicted, 3);
    assert.deepEqual([...c2.slotOf.keys()].sort(), [2, 3, 4]);
    assert.deepEqual([...c2.slotOf.values()].sort(), [0, 1, 2]);
    assert.equal(unasked(c2, o, "three slots taken at once"), 3);
    c2.close();
  }

  // `install` handed a plan it cannot place, which `ensure` never hands it:
  // two pages, with one of the three residents pinned beside them, so the
  // second page finds every slot pinned or taken. It refuses, and the two
  // pages it had already forgotten are out of the map in the file too, so
  // that their slots, free now, can be written over.
  {
    const st2 = st.after();
    const c2 = await o.open(st2, []);
    const kept = before[0];
    const pinned = new Set([kept, 2, 3, 4]);
    throwsNamed(() => c2.install(2, 3, o.bytes(2 * ps, 3 * ps), pinned), "SupdbCacheBudget");
    assert.deepEqual([...c2.slotOf.keys()], [kept]);
    const named = [...new Int32Array(st2.file("obj.meta").now.buffer).subarray(7)].filter((p) => p > 0);
    assert.deepEqual(named, [kept + 1], "the map in the file names a page the cache forgot");
    assert.equal(unasked(c2, o, "after a plan refused"), 1);
    await c2.ensure([[2 * ps, 2 * ps]]);
    assert.equal(c2.stats.evicted, 2);
    assert.equal(unasked(c2, o, "after a plan refused, and one that fits"), 3);
    c2.close();
  }

  // Another budget or another page size is another cache, the same count
  // of slots or not; and so is a map of the format before this one.
  for (const [pages, pageSize] of [[4, ps], [6, ps >>> 1], [3, ps >>> 1]]) {
    const log = [];
    const c3 = await o.open(st.after(), log, pages, pageSize);
    assert.deepEqual(log, [[0, pageSize]], "a cache of another geometry starts from page 0");
    assert.equal(c3.residentBytes, pageSize);
    c3.close();
  }
  {
    const st3 = st.after();
    st3.file("obj.meta").now = new TextEncoder().encode(
      JSON.stringify({ v: 1, pageSize: ps, slots: 3, length: len, slotPage: [0, 1, 6] }),
    );
    const log = [];
    const c3 = await o.open(st3, log);
    assert.deepEqual(log, [[0, ps]], "a map of the old format was resumed");
    assert.equal(unasked(c3, o, "after a map of the old format"), 1);
    c3.close();
    // The map written over the old one is the one the next open reads.
    const log4 = [];
    const c4 = await o.open(st3.after(), log4);
    assert.equal(log4.length, 0);
    assert.equal(c4.residentBytes, ps);
    assert.equal(unasked(c4, o, "the open after that"), 1);
    c4.close();
  }

  // The object replaced under the cache's name by one of another length,
  // longer or shorter. The open asks nothing and resumes; the first answer
  // drops the cache, and nothing of the old object is served after it.
  for (const len2 of [len + ps, len - ps]) {
    const o2 = new Obj(1, len2, ps);
    const st6 = st.after();
    const log = [];
    const c6 = await o2.open(st6, log);
    assert.equal(log.length, 0);
    assert.equal(c6.slotOf.size, 3);
    const e = await rejects(c6.ensure([[absent * ps, 1]]), "SupdbCacheStale");
    assert.match(e.message, new RegExp(`${len} bytes.*${len2}`));
    assert.equal(log.length, 1);
    for (const p of before) {
      throwsNamed(() => c6.readInto(p * ps, new Uint8Array(1)), "SupdbCacheMiss");
    }
    assert.equal(c6.residentBytes, 0);
    assert.equal(await rejects(c6.ensure([[before[0] * ps, 1]]), "SupdbCacheStale"), e);
    assert.equal(log.length, 1, "a dropped cache fetched again");
    c6.close();

    // And the open after it is a fresh cache of the new object.
    const log7 = [];
    const c7 = await o2.open(st6.after(), log7);
    assert.deepEqual(log7, [[0, ps]]);
    assert.equal(c7.length, len2);
    assert.equal(unasked(c7, o2, "after a drop"), 1);
    c7.close();
  }
}

// ---- plans that overlap -----------------------------------------------------

const tick = (ms = 5) => new Promise((go) => setTimeout(go, ms));

// Two callers over a full cache of four slots, the first held in its second
// fetch while the second asks: each caller's pages are resident when its
// `ensure` resolves, and a page read later is itself and never another that
// was given its slot.
{
  const ps = 512;
  const o = new Obj(0, 64 * ps, ps);
  const P = (p) => [p * ps, ps];
  mount(new Storage());
  let auto = true;
  const held = new Map();
  const c = await CachedBytes.open({
    name: "obj",
    fetcher: (off, n) => {
      const r = { bytes: o.bytes(off, n), total: o.len };
      if (auto || off === 10 * ps) return Promise.resolve(r);
      return new Promise((go) => held.set(off / ps, () => go(r)));
    },
    budgetBytes: 4 * ps,
    pageSize: ps,
  });
  await c.ensure([[0, 4 * ps]]);
  assert.equal(c.free.length, 0, "every slot holds a page");
  auto = false;
  const reads = (pages, what) => () => {
    for (const p of pages) {
      const out = new Uint8Array(ps);
      c.readInto(p * ps, out);
      same(out, o.page(p), `${what}: page ${p}`);
    }
  };
  const a = c.ensure([P(10), P(20)]).then(reads([10, 20], "the first plan"));
  await tick();
  const b = c.ensure([P(30), P(32), P(34)]).then(reads([30, 32, 34], "the second plan"));
  await tick();
  assert.deepEqual([...held.keys()], [20], "the second plan waits for the first");
  held.get(20)();
  await a;
  auto = true;
  await tick();
  for (const go of held.values()) go();
  await b;
  await c.ensure([P(40)]);
  await c.ensure([P(30)]);
  reads([30], "after both")();
  unasked(c, o, "after overlapping plans");
}

// The same by chance: four callers over 32 slots, eight pages a plan, each
// answer up to two milliseconds late.
{
  const ps = 256;
  const o = new Obj(0, 400 * ps, ps);
  mount(new Storage());
  let x = 7;
  const draw = (n) => (x = (Math.imul(x, 1103515245) + 12345) >>> 0) % n;
  const c = await CachedBytes.open({
    name: "obj",
    fetcher: async (off, n) => {
      const late = draw(3);
      if (late) await tick(late);
      return { bytes: o.bytes(off, n), total: o.len };
    },
    budgetBytes: 32 * ps,
    pageSize: ps,
  });
  const caller = async (who) => {
    for (let i = 0; i < 40; i++) {
      const pages = Array.from({ length: 8 }, () => draw(400));
      await c.ensure(pages.map((p) => [p * ps, ps]));
      for (const p of pages) {
        const out = new Uint8Array(ps);
        c.readInto(p * ps, out);
        same(out, o.page(p), `caller ${who}, plan ${i}, page ${p}`);
      }
    }
  };
  await Promise.all([0, 1, 2, 3].map(caller));
  assert.ok(c.stats.evicted > 100, `${c.stats.evicted} evicted`);
}

// Two callers over a full cache of two slots, the first over a page that is
// resident and the second some microtasks later over one that is not: each
// reads what it ensured. The first's own await may take a few more.
{
  const ps = 256;
  const o = new Obj(0, 8 * ps, ps);
  mount(new Storage());
  const c = await CachedBytes.open({
    name: "obj",
    fetcher: async (off, n) => ({ bytes: o.bytes(off, n), total: o.len }),
    budgetBytes: 2 * ps,
    pageSize: ps,
  });
  for (let round = 0; round < 8; round++) {
    for (const kept of [0, 1]) {
      for (let late = 0; late <= 6; late++) {
        for (let more = 0; more <= 2; more++) {
          await c.ensure([[0, 2 * ps]]);
          await tick(0);
          assert.equal(c.busy, false, "the premise, nobody's turn");
          assert.ok(c.slotOf.has(kept));
          const show = async (p, wait, on) => {
            for (let i = 0; i < wait; i++) await null;
            await c.ensure([[p * ps, ps]]);
            for (let i = 0; i < on; i++) await null;
            const out = new Uint8Array(ps);
            c.readInto(p * ps, out);
            same(out, o.page(p), `page ${p}`);
          };
          await Promise.all([show(kept, 0, more), show(2 + (round % 6), late, more), show(3, late, more)]);
        }
      }
    }
  }
  assert.ok(c.stats.evicted > 100, `${c.stats.evicted} evicted`);
}

// A plan whose pages are resident waits for no turn, and leaves them the last
// to be evicted; each page fetched is counted.
{
  const ps = 256;
  const o = new Obj(0, 64 * ps, ps);
  mount(new Storage());
  let go = null;
  const c = await CachedBytes.open({
    name: "obj",
    fetcher: async (off, n) => {
      if (off === 40 * ps) await new Promise((r) => (go = r));
      return { bytes: o.bytes(off, n), total: o.len };
    },
    budgetBytes: 4 * ps,
    pageSize: ps,
  });
  await c.ensure([[0, 4 * ps]]);
  assert.equal(c.stats.pageFetches, 4);
  await c.ensure([[8 * ps, ps]]);
  // Every bit was cleared as the hand passed, but the new page's.
  assert.equal(c.ref.reduce((a, b) => a + b), 1, "the premise, bits cleared");
  const left = [...c.slotOf.keys()].filter((p) => p !== 8);
  await c.ensure([[left[0] * ps, ps]]);
  const held = c.ensure([[40 * ps, ps]]);
  await tick();
  assert.equal(c.slotOf.has(left[0]), true, "evicted, as if nobody had named it");
  assert.notEqual(go, null, "the premise, a plan is fetching");
  await c.ensure([[left[0] * ps, ps]]);
  go();
  await held;
  assert.equal(c.stats.pageFetches, 6);
}

// ---- a plan's fetches together ----------------------------------------------

// Forty scattered pages are fetched several at once and never more than a
// host's connections. One that fails, or one that answers for another
// object, ends the plan only once every fetch it started has: no slot is
// free and resident, or free twice. Of a failure and then an answer for
// another object, the caller is told the second, which says to open again.
for (const how of ["whole", "fails", "stale", "both"]) {
  const ps = 256;
  const o = new Obj(0, 300 * ps, ps);
  mount(new Storage());
  let live = 0;
  let most = 0;
  let calls = 0;
  let armed = false;
  const c = await CachedBytes.open({
    name: "obj",
    fetcher: async (off, n) => {
      calls += 1;
      const bad = armed && off === 11 * ps;
      const other = how === "stale" ? bad : how === "both" && armed && off === 15 * ps;
      live += 1;
      most = Math.max(most, live);
      // The bad answer first, with the others of its lanes in flight.
      await tick(bad ? 2 : other ? 6 : 15);
      live -= 1;
      if (bad && how !== "stale") throw new Error("the server failed");
      return { bytes: o.bytes(off, n), total: other ? o.len + 1 : o.len };
    },
    budgetBytes: 200 * ps,
    pageSize: ps,
  });
  armed = how !== "whole";
  const before = calls;
  const plan = Array.from({ length: 40 }, (_, i) => [(3 + 4 * i) * ps, ps]);
  if (how === "whole") {
    await c.ensure(plan);
    assert.equal(calls - before, 40);
    assert.equal(unasked(c, o, "forty pages at once"), 41);
  } else {
    const e = await rejects(c.ensure(plan), how === "fails" ? "Error" : "SupdbCacheStale");
    if (how === "fails") assert.match(e.message, /the server failed/);
    assert.equal(live, 0, `${how}: the plan ended with fetches in flight`);
    assert.ok(calls - before < 40, `${how}: ${calls - before} fetches after one failed`);
    const slots = [...c.free, ...c.slotOf.values()];
    if (how !== "fails") {
      await tick(30);
      assert.equal(c.slotOf.size, 0, "a page of the old object after the drop");
      assert.equal(unasked(c, o, "after a drop"), 0);
      continue;
    }
    assert.equal(new Set(slots).size, 200, "a slot is free and resident, or free twice");
    assert.equal(slots.length, 200);
    armed = false;
    await c.ensure(plan);
    unasked(c, o, "the plan again");
  }
  assert.ok(most > 1 && most <= 6, `${how}: ${most} fetches at once`);
}

// ---- an open that fails -----------------------------------------------------

// The first answer short of the page asked for, no answer at all, or no
// second handle: the open throws that, leaves no map and no handle open, and
// the next open over the same files succeeds.
for (const how of ["short", "offline", "refused", "full"]) {
  const ps = 4096;
  const o = new Obj(0, 8 * ps, ps);
  const st = new Storage();
  mount(st);
  let first = true;
  const log = [];
  const open = () =>
    CachedBytes.open({
      name: "obj",
      fetcher: async (off, n) => {
        const f = first;
        first = false;
        log.push(off);
        if (f && how === "offline") throw new TypeError("Failed to fetch");
        return { bytes: o.bytes(off, f && how === "short" ? n >> 2 : n), total: o.len };
      },
      budgetBytes: 4 * ps,
      pageSize: ps,
    });
  if (how === "refused") st.refuse = "obj.meta";
  if (how === "full") st.short = "obj.pages";
  const e = await rejects(
    open(),
    { offline: "TypeError", refused: "SupdbInUse" }[how] ?? "Error",
  );
  if (how === "short") assert.match(e.message, /asked 4096 bytes at 0, got 1024/);
  if (how === "full") assert.match(e.message, /made 2048 of them/);
  assert.equal(st.file("obj.meta").now.length, 0, `${how}: a map was left`);
  assert.equal(st.locked.size, 0, `${how}: a handle was left open`);
  log.length = 0;
  const c = await open();
  assert.deepEqual(log, [0], `${how}: page 0 asked for again`);
  assert.equal(unasked(c, o, `${how}, then an open`), 1);
  c.close();
  assert.equal(st.locked.size, 0);
}

// An object shorter than a page opens, one of no bytes does not, and a cache
// is named by a URL or an ETag as it is.
{
  const o = new Obj(0, 100, 4096);
  const st = new Storage();
  mount(st);
  const name = 'https://h/a/day.sup?v=1#W/"etag"';
  const c = await CachedBytes.open({ name, fetcher: o.fetcher(st), budgetBytes: 4096, pageSize: 4096 });
  assert.equal(unasked(c, o, "a short object"), 1);
  c.close();
  const none = async () => ({ bytes: new Uint8Array(0), total: 0 });
  const e = await rejects(CachedBytes.open({ name: "none", fetcher: none, budgetBytes: 4096, pageSize: 4096 }), "Error");
  assert.match(e.message, /no bytes/);
}

// A budget is the whole pages it holds, never one more, and one at the least.
for (const [budgetBytes, slots] of [[1, 1], [4095, 1], [4096, 1], [8191, 1], [8192, 2], [3 * 4096 - 1, 2]]) {
  const o = new Obj(0, 100, 4096);
  const st = new Storage();
  mount(st);
  const c = await CachedBytes.open({ name: "b", fetcher: o.fetcher(st), budgetBytes, pageSize: 4096 });
  assert.deepEqual([c.slots, c.budgetBytes], [slots, slots * 4096], `a budget of ${budgetBytes}`);
  c.close();
}

// A name left out, or no string, is refused before a file is made, and so is
// a budget that is no number.
for (const name of [undefined, null, 7, "half \ud800"]) {
  const o = new Obj(0, 100, 4096);
  const st = new Storage();
  mount(st);
  await rejects(CachedBytes.open({ name, fetcher: o.fetcher(st), budgetBytes: 4096 }), "TypeError");
  await rejects(fetchIntoOpfs("data:,x", name), "TypeError");
  await rejects(CachedBytes.remove(name), "TypeError");
  await rejects(CachedBytes.open({ name: "a", fetcher: o.fetcher(st) }), "TypeError");
  assert.deepEqual([...st.files.keys()], []);
}

// ---- a name open twice, and one taken out ------------------------------------

// A name is open once: another open of it, or its removal, is refused by the
// library's own name and says which, and the one that stands reads on. The
// same of an object downloaded whole, which is asked for from no server then.
{
  const o = new Obj(0, 5 * 512, 512);
  const st = new Storage();
  const c = await o.open(st, []);
  for (const again of [() => o.open(st, []), () => CachedBytes.remove("obj")]) {
    const e = await rejects(again(), "SupdbInUse");
    assert.match(e.message, /"obj" is open already/);
    assert.equal(e.cause.name, "NoModificationAllowedError");
  }
  assert.equal(unasked(c, o, "beside a second open"), 1);
  c.close();
  (await o.open(st, [])).close();

  const url = "data:,the%20object";
  const h = await fetchIntoOpfs(url, "obj");
  const platform = globalThis.fetch;
  let asked = 0;
  globalThis.fetch = (...a) => (asked++, platform(...a));
  await rejects(fetchIntoOpfs(url, "obj"), "SupdbInUse");
  await rejects(removeFromOpfs("obj"), "SupdbInUse");
  assert.equal(asked, 0, "downloaded before it was refused");
  globalThis.fetch = platform;
  h.close();
  await rejects(fetchIntoOpfs("no url", "obj"), "TypeError");
  assert.equal(st.locked.size, 0, "a download that failed holds its handle");
  assert.equal(st.file("obj.object").now.length, 10, "a download that failed took the one that stood");
  assert.equal(await removeFromOpfs("obj"), true);
  assert.equal(await removeFromOpfs("obj"), false);
  assert.deepEqual([...st.files.keys()].sort(), ["obj.meta", "obj.pages"]);
}

// A version gone by is taken out by its name, and no other's files with it.
// Killed between the two files, it leaves no map without its pages.
{
  const o = new Obj(0, 100, 4096);
  const open = (name, st) =>
    CachedBytes.open({ name, fetcher: o.fetcher(st), budgetBytes: 512 * 4096, pageSize: 4096 });
  const st = new Storage();
  mount(st);
  for (const v of ["a?v=1", "a?v=2"]) (await open(v, st)).close();
  // A page for each the object has, whatever the budget holds.
  assert.equal(st.file("a%3Fv%3D1.pages").now.length, 4096);
  const cut = st.after();
  mount(cut);
  cut.killAt = 2;
  await rejects(CachedBytes.remove("a?v=1"), "Error");
  assert.equal(cut.files.has("a%3Fv%3D1.meta"), false);
  assert.equal(cut.files.has("a%3Fv%3D1.pages"), true, "the premise, killed between");
  mount(st);
  assert.equal(await CachedBytes.remove("a?v=1"), true);
  assert.deepEqual([...st.files.keys()].sort(), ["a%3Fv%3D2.meta", "a%3Fv%3D2.pages"]);
  assert.equal(await CachedBytes.remove("a?v=1"), false);
}

// ---- a full disk --------------------------------------------------------------

// A page's write that makes half of it: the plan throws, the page is not
// resident, and asked for again it is the object's.
{
  const ps = 1024;
  const o = new Obj(0, 9 * ps, ps);
  const st = new Storage();
  const c = await o.open(st, [], 3);
  st.short = "obj.pages";
  const e = await rejects(c.ensure([[ps, ps]]), "Error");
  assert.match(e.message, /a write of 1024 bytes made 512 of them/);
  throwsNamed(() => c.readInto(ps, new Uint8Array(ps)), "SupdbCacheMiss");
  await c.ensure([[ps, ps]]);
  assert.equal(unasked(c, o, "after a short write"), 2);
  c.close();
}

// The map's write that makes half of it, in a plan that evicts: the plan
// throws with its evictions made and the old map still in the file, naming
// them. The next plan writes the map before it writes over their slots, so a
// session that dies with that plan's second fetch in flight leaves nothing
// that names a slot for a page it does not hold.
{
  const ps = 1024;
  const o = new Obj(0, 64 * ps, ps);
  const st = new Storage();
  mount(st);
  const c = await CachedBytes.open({
    name: "obj",
    fetcher: (off, n) =>
      off === 50 * ps ? new Promise(() => {}) : Promise.resolve({ bytes: o.bytes(off, n), total: o.len }),
    budgetBytes: 4 * ps,
    pageSize: ps,
  });
  await c.ensure([[0, 4 * ps]]);
  st.short = "obj.meta";
  await rejects(c.ensure([[10 * ps, ps], [12 * ps, ps]]), "Error");
  assert.equal(st.short, null, "the map's write was the one cut");
  assert.ok(c.free.length >= 2, "the evicted slots are free");
  c.ensure([[40 * ps, ps], [50 * ps, ps]]);
  await tick();
  assert.ok(c.slotOf.has(40), "the plan wrote over a slot");
  const log = [];
  const c2 = await o.open(st.after(), log, 4);
  assert.equal(log.length, 0, "the next session resumed");
  assert.ok(unasked(c2, o, "after a map cut short") > 0);
}

// An object downloaded whole: a write that makes half of it is an error, and
// the handle is closed for the next try.
{
  const o = new Obj(0, 5000, 5000);
  const st = new Storage();
  mount(st);
  globalThis.fetch = async () => new Response(o.bytes(0, o.len));
  st.short = "day.object";
  const e = await rejects(fetchIntoOpfs("https://h/day", "day"), "Error");
  assert.match(e.message, /made 2500 of them/);
  const h = await fetchIntoOpfs("https://h/day", "day");
  assert.equal(h.getSize(), o.len);
  h.close();
}

// ---- the fetchers ---------------------------------------------------------------

// The caller's headers go out however they are given; an answer whose range
// this page may not read says what the server has to send; and an object
// replaced by a shorter one, which answers 416 past its new end, drops the
// cache as one of any other length does, whether the page may read the length
// the 416 says or not.
{
  const ps = 1024;
  const o = new Obj(0, 8 * ps, ps);
  const o2 = new Obj(1, 5 * ps, ps);
  let sent;
  let now = o;
  let bare = false;
  globalThis.fetch = async (url, init) => {
    sent = new Headers(init.headers);
    const [, a, b] = /^bytes=(\d+)-(\d+)$/.exec(sent.get("range")).map(Number);
    if (a >= now.len) {
      return new Response("", { status: 416, headers: bare ? {} : { "content-range": `bytes */${now.len}` } });
    }
    const n = Math.min(b + 1, now.len) - a;
    const headers = bare ? {} : { "content-range": `bytes ${a}-${a + n - 1}/${now.len}` };
    return new Response(now.bytes(a, n), { status: 206, headers });
  };
  for (const headers of [new Headers({ authorization: "t" }), [["authorization", "t"]], { authorization: "t" }]) {
    const r = await httpRangeFetcher("https://h/o", { headers })(10, 20);
    same(r.bytes, o.bytes(10, 20), "a range");
    assert.equal(sent.get("authorization"), "t", "the caller's header was not sent");
    assert.equal(sent.get("range"), "bytes=10-29");
  }
  const s3 = { region: "r", bucket: "b", key: "k", accessKeyId: "i", secretAccessKey: "s" };
  for (const [what, fetcher] of [
    ["http", httpRangeFetcher("https://h/o")],
    ["s3", s3RangeFetcher(s3)],
  ]) {
    now = o;
    bare = true;
    await assert.rejects(fetcher(0, 10), /Access-Control-Expose-Headers/, what);
    bare = false;
    for (const [unread, words] of [
      [false, /answers for one of 5120\./],
      [true, /answers for one of another length\./],
    ]) {
      now = o;
      const st = new Storage();
      mount(st);
      const open = () => CachedBytes.open({ name: "obj", fetcher, budgetBytes: 4 * ps, pageSize: ps });
      const c = await open();
      now = o2;
      bare = unread;
      const e = await rejects(c.ensure([[6 * ps, ps]]), "SupdbCacheStale");
      assert.match(e.message, words, what);
      assert.equal(st.file("obj.meta").now.length, 0, `${what}: the old object's map stands`);
      c.close();
      bare = false;
      const next = await open();
      assert.equal(next.length, o2.len, `${what}: the next session is of the new object`);
      next.close();
    }
    // An object of no bytes has none at its start either.
    now = new Obj(2, 0, ps);
    for (bare of [false, true]) {
      assert.deepEqual(await fetcher(0, 10), { bytes: new Uint8Array(0), total: 0, version: null }, what);
      mount(new Storage());
      const open = CachedBytes.open({ name: "obj", fetcher, budgetBytes: 4 * ps, pageSize: ps });
      assert.match((await rejects(open, "Error")).message, /an object of no bytes/, what);
    }
    bare = false;
  }
}

// An answer that is not of the bytes asked for is kept nowhere: one of a
// range that starts elsewhere, and one short of the range asked, at a cache's
// first request and at a later one.
{
  const ps = 1024;
  const o = new Obj(0, 8 * ps, ps);
  let shift = 0;
  let cut = 0;
  globalThis.fetch = async (url, init) => {
    const [, a, b] = /^bytes=(\d+)-(\d+)$/.exec(new Headers(init.headers).get("range")).map(Number);
    const at = a + shift;
    const n = Math.min(b + 1, o.len) - a - cut;
    return new Response(o.bytes(at, n), {
      status: 206,
      headers: { "content-range": `bytes ${at}-${at + n - 1}/${o.len}` },
    });
  };
  const st = new Storage();
  mount(st);
  const c = await CachedBytes.open({ name: "obj", fetcher: httpRangeFetcher("h"), budgetBytes: 8 * ps, pageSize: ps });
  for (const [how, words] of [
    [() => (shift = ps), /unusable content-range for 5120\+2048: bytes 6144-/],
    [() => (cut = 1), /asked 2048 bytes at 5120, got 2047/],
  ]) {
    how();
    assert.match((await rejects(c.ensure([[5 * ps, 2 * ps]]), "Error")).message, words);
    assert.ok(!c.slotOf.has(5) && !c.slotOf.has(6), `kept after ${words}`);
    await assert.rejects(httpRangeFetcher("h")(0, 10).then((r) => assert.equal(r.bytes.length, 10)));
    shift = cut = 0;
  }
  await c.ensure([[5 * ps, 2 * ps]]);
  const got = new Uint8Array(2 * ps);
  c.readInto(5 * ps, got);
  same(got, o.bytes(5 * ps, 2 * ps), "the pages asked for again");
}

// An object replaced by another of its length is seen where its server names
// a version, and by a fetcher that decrypts it too; a server that names none
// changes nothing.
{
  const stored = new Uint8Array(readFileSync(new URL("../tests/data/crypt-v2.bin", import.meta.url)));
  const key = await importKey(Uint8Array.from({ length: 32 }, (_, i) => i));
  let etag;
  globalThis.fetch = async (url, init) => {
    const [, a, b] = /^bytes=(\d+)-(\d+)$/.exec(new Headers(init.headers).get("range")).map(Number);
    const part = stored.subarray(a, b + 1);
    const headers = { "content-range": `bytes ${a}-${a + part.length - 1}/${stored.length}` };
    if (etag) headers.etag = etag;
    return new Response(part, { status: 206, headers });
  };
  const decrypting = () => decryptingFetcher(httpRangeFetcher("h"), key, { context: "supdb record v2" });
  for (const [what, make] of [
    ["plain", () => httpRangeFetcher("h")],
    ["encrypted", decrypting],
  ]) {
    for (const [first, then, stale] of [
      ['"a"', '"b"', true],
      ['"a"', 'W/"b"', true],
      ['"a"', 'W/"a"', false],
      ['W/"a"', '"a"', false],
      ['"a"', '"a"', false],
      ['"a"', undefined, false],
      [undefined, '"b"', false],
      [undefined, undefined, false],
    ]) {
      const st = new Storage();
      mount(st);
      etag = first;
      const c = await CachedBytes.open({ name: "obj", fetcher: make(), budgetBytes: 1024, pageSize: 256 });
      etag = then;
      if (stale) {
        const e = await rejects(c.ensure([[1000, 100]]), "SupdbCacheStale");
        assert.match(e.message, /version "b", not "a" \(servers .*versions: false/, what);
        assert.equal(st.file("obj.meta").now.length, 0, `${what}: the old object's map stands`);
      } else {
        await c.ensure([[1000, 100]]);
      }
    }
  }
  // The object replaced between two sessions by one of its length: the
  // resumed cache answers what it holds with no request, and the first page
  // it fetches tells. The map kept is torn at each of its words too: a
  // version cut short is none, and never another object's.
  for (const [what, make] of [
    ["plain", () => httpRangeFetcher("h")],
    ["encrypted", decrypting],
  ]) {
    const open = (st) => {
      mount(st);
      return CachedBytes.open({ name: "obj", fetcher: make(), budgetBytes: 1024, pageSize: 256 });
    };
    const st = new Storage();
    etag = '"a"';
    (await open(st)).close();
    for (const [then, stale] of [['W/"a"', false], [undefined, false], ['"b"', true]]) {
      const st2 = st.after();
      etag = then;
      const c = await open(st2);
      await c.ensure([[0, 256]]);
      assert.equal(c.stats.fetchCalls, 0, `${what}: the resumed page was asked for`);
      if (!stale) {
        await c.ensure([[1000, 100]]);
        c.close();
        // And what it was held to stays for the session after.
        etag = '"b"';
        const c3 = await open(st2.after());
        await rejects(c3.ensure([[600, 1]]), "SupdbCacheStale");
        continue;
      }
      const e = await rejects(c.ensure([[1000, 100]]), "SupdbCacheStale");
      assert.match(e.message, /version "b", not the one its pages are of/, what);
      assert.equal(st2.file("obj.meta").now.length, 0, `${what}: the old object's map stands`);
      // Opened again, it is the new object's.
      c.close();
      const c2 = await open(st2.after());
      await c2.ensure([[1000, 100]]);
      c2.close();
    }
    for (const word of [4, 5]) {
      const st2 = st.after();
      const map = new Int32Array(st2.file("obj.meta").now.buffer);
      assert.notEqual(map[word], 0, "the premise, a version kept");
      const was = map[word];
      map[word] = 0;
      etag = '"a"';
      const c = await open(st2);
      await rejects(c.ensure([[1000, 100]]), "SupdbCacheStale");
      c.close();
      // A hash that differs in the one word is another version's.
      const st3 = st.after();
      new Int32Array(st3.file("obj.meta").now.buffer)[word] = was ^ 2;
      await rejects((await open(st3)).ensure([[1000, 100]]), "SupdbCacheStale");
    }
  }
  // A name whose file the browser refuses for its length is told as that, and
  // the longest it takes opens.
  {
    const o = new Obj(0, 1000, 256);
    const open = (name) => {
      const st = new Storage();
      mount(st);
      return CachedBytes.open({ name, fetcher: o.fetcher(st), budgetBytes: 512, pageSize: 256 });
    };
    (await open("/".repeat(83))).close();
    const e = await open("/".repeat(84)).then(() => assert.fail("opened"), (x) => x);
    assert.equal(e.name, "UnknownError");
    assert.match(e.message, /no file in OPFS of 258 characters for the name "\/{84}": no$/);
    assert.equal(e.cause.message, "no");
  }

  // And by the bytes: an object republished under its name, of its length or
  // another. The session that resumed over the old one and read from it is
  // told once; the next open refuses nothing, fetches the first page again
  // and every page asked for, and no byte it answers is the old object's.
  for (const len of [9 * 256 + 7, 12 * 256]) {
    const [was, now] = [new Obj(0, 9 * 256 + 7, 256), new Obj(1, len, 256)];
    const open = (st, o, version, log) => {
      mount(st);
      const get = o.fetcher(st, log);
      const fetcher = async (off, n) => ({ ...(await get(off, n)), version });
      return CachedBytes.open({ name: "obj", fetcher, budgetBytes: 4 * 256, pageSize: 256 });
    };
    const st = new Storage();
    const c = await open(st, was, "a", []);
    await c.ensure([[0, 3 * 256]]);
    c.close();
    const c2 = await open(st, now, "b", []);
    assert.equal(unasked(c2, was, "resumed"), 3);
    await rejects(c2.ensure([[4 * 256, 1]]), "SupdbCacheStale");
    c2.close();
    const log = [];
    const c3 = await open(st, now, "b", log);
    assert.deepEqual(log, [[0, 256]]);
    assert.equal(c3.length, len);
    await c3.ensure([[0, 4 * 256]]);
    assert.equal(unasked(c3, now, "opened again"), 4);
    c3.close();
  }
  // A resumed cache whose pages were answered with no version named does not
  // take the first one an answer names for theirs.
  {
    const [was, now] = [new Obj(0, 9 * 256, 256), new Obj(1, 9 * 256, 256)];
    let [from, version] = [was, undefined];
    const open = (st) => {
      mount(st);
      const fetcher = async (off, n) => ({ ...(await from.fetcher(st)(off, n)), version });
      return CachedBytes.open({ name: "obj", fetcher, budgetBytes: 6 * 256, pageSize: 256 });
    };
    const st = new Storage();
    let c = await open(st);
    await c.ensure([[0, 3 * 256]]);
    c.close();
    c = await open(st);
    [from, version] = [now, "b"];
    assert.equal(unasked(c, was, "resumed"), 3);
    await rejects(c.ensure([[4 * 256, 1]]), "SupdbCacheStale");
    c.close();
    c = await open(st);
    await c.ensure([[0, 5 * 256]]);
    assert.equal(unasked(c, now, "opened again"), 5);
    c.close();
  }

  // Two servers of the same bytes, each with a tag of its own.
  const s3 = { region: "r", bucket: "b", key: "k", accessKeyId: "i", secretAccessKey: "s", versions: false };
  for (const stored of [httpRangeFetcher("h", {}, { versions: false }), s3RangeFetcher(s3)]) {
    for (const fetcher of [stored, decryptingFetcher(stored, key, { context: "supdb record v2" })]) {
      mount(new Storage());
      etag = '"a"';
      const c = await CachedBytes.open({ name: "obj", fetcher, budgetBytes: 1024, pageSize: 256 });
      etag = '"b"';
      await c.ensure([[1000, 100]]);
    }
  }
  // The fetcher then opens the new object, and says its version.
  etag = '"a"';
  const fetcher = decrypting();
  assert.equal((await fetcher(0, 10)).version, '"a"');
  etag = '"b"';
  await rejects(fetcher(1000, 10), "SupdbCacheStale");
  const r = await fetcher(1000, 10);
  // One that ends before what is asked, by a 416 whose length is unread.
  const answers = globalThis.fetch;
  globalThis.fetch = async () => new Response("", { status: 416 });
  const e = await rejects(fetcher(1000, 10), "SupdbCacheStale");
  assert.match(e.message, /now answers as one of another length$/);
  globalThis.fetch = answers;
  assert.deepEqual([r.version, r.bytes.length], ['"b"', 10]);
}

// An object of S3's by any name reaches the server as that name, under a
// signature of the path the server received: against a server that decodes
// the path, and makes the signature again from what came.
{
  const plain = /^[A-Za-z0-9._~-]$/;
  const encoded = (name) =>
    [...Buffer.from(name)]
      .map((b) => String.fromCharCode(b))
      .map((c) => (c === "/" || plain.test(c) ? c : `%${Buffer.from(c, "latin1").toString("hex").toUpperCase()}`))
      .join("");
  const mac = (k, m) => createHmac("sha256", k).update(m).digest();
  let got;
  const server = createServer((req, res) => {
    const name = decodeURIComponent(req.url);
    const h = req.headers;
    const [, id, day, region, signed, signature] =
      /^AWS4-HMAC-SHA256 Credential=([^/]+)\/(\d+)\/([^/]+)\/s3\/aws4_request, SignedHeaders=(\S+), Signature=(\w+)$/.exec(
        h.authorization,
      );
    const canonical = [
      "GET",
      encoded(name),
      "",
      ...signed.split(";").map((k) => `${k}:${h[k]}`),
      "",
      signed,
      h["x-amz-content-sha256"],
    ].join("\n");
    const digest = createHash("sha256").update(canonical).digest("hex");
    const scope = `${day}/${region}/s3/aws4_request`;
    const k = ["s3", "aws4_request"].reduce(mac, mac(mac("AWS4secret", day), region));
    const right = mac(k, ["AWS4-HMAC-SHA256", h["x-amz-date"], scope, digest].join("\n")).toString("hex");
    got = { name, id, signed: right === signature };
    // A session's token is sent, and is one of the headers signed.
    const token = "x-amz-security-token";
    if (h[token] || signed.includes(token)) got.token = [h[token], signed.split(";").includes(token)];
    res.writeHead(206, { "content-range": "bytes 0-2/3", "content-length": 3 });
    res.end("abc");
  });
  await new Promise((go) => server.listen(0, "127.0.0.1", go));
  const at = `http://127.0.0.1:${server.address().port}`;
  const s3 = { region: "r", bucket: "b", accessKeyId: "id", secretAccessKey: "secret" };
  globalThis.fetch = nodeFetch;
  for (const [endpoint, under] of [
    [at, ""],
    [`${at}/`, ""],
    [`${at}/store/v1`, "/store/v1"],
    [`${at}/a%20st(o)re/`, "/a st(o)re"],
  ]) {
    for (const key of [..."?#%+!'()* /é", "a/b", "day=1/a b+c?x#y%20z", "a//b", "%2F", "日本", "-._~"].map((c) => `k${c}k`)) {
      got = null;
      const r = await s3RangeFetcher({ ...s3, endpoint, key })(0, 3);
      assert.equal(r.total, 3);
      assert.deepEqual(got, { name: `${under}/b/${key}`, id: "id", signed: true }, `${endpoint} ${key}`);
    }
  }
  await s3RangeFetcher({ ...s3, endpoint: at, key: "k", sessionToken: "a+b/c==" })(0, 3);
  assert.deepEqual(got, { name: "/b/k", id: "id", signed: true, token: ["a+b/c==", true] });
  for (const key of ["a/../b", "./a", "a/.."]) {
    assert.throws(() => s3RangeFetcher({ ...s3, endpoint: at, key }), /a URL cannot name b\//, key);
  }
  await new Promise((go) => server.close(go));
  // Where the bucket is in the host's name.
  globalThis.fetch = async (url) => {
    got = url;
    return new Response("abc", { status: 206, headers: { "content-range": "bytes 0-2/3" } });
  };
  await s3RangeFetcher({ ...s3, key: "a b/c?" })(0, 3);
  assert.equal(got, "https://b.s3.r.amazonaws.com/a%20b/c%3F");
}

// An encrypted object under an open cache, replaced by one a chunk shorter
// or longer: the fetcher that decrypts it is the one that can tell, and the
// cache is dropped for it. The fetcher then reads the new object's header.
for (const by of [-1, 1]) {
  const stored = new Uint8Array(readFileSync(new URL("../tests/data/crypt-v2.bin", import.meta.url)));
  const key = await importKey(Uint8Array.from({ length: 32 }, (_, i) => i));
  const other = new Uint8Array(stored.length + by * 512);
  other.set(stored.subarray(0, other.length));
  let now = stored;
  let from = [];
  const fetcher = decryptingFetcher(
    async (off, len) => {
      from.push(off);
      return { bytes: now.subarray(off, off + len), total: now.length };
    },
    key,
    { context: "supdb record v2" },
  );
  const st = new Storage();
  mount(st);
  const c = await CachedBytes.open({ name: "obj", fetcher, budgetBytes: 1024, pageSize: 256 });
  assert.equal(c.length, 1200);
  assert.notEqual(st.file("obj.meta").now.length, 0);
  now = other;
  const e = await rejects(c.ensure([[1000, 100]]), "SupdbCacheStale");
  assert.match(e.message, new RegExp(`"obj".*${stored.length} stored bytes now answers as one of ${other.length}`));
  assert.equal(await rejects(c.ensure([[0, 1]]), "SupdbCacheStale"), e);
  assert.equal(c.slotOf.size, 0);
  assert.equal(st.file("obj.meta").now.length, 0, "the old object's map stands");
  c.close();
  now = stored;
  from = [];
  assert.equal((await fetcher(1000, 10)).bytes.length, 10);
  assert.equal(from[0], 0, "the header read before the object was replaced is still held");
}

// ---- a range of a dictionary ------------------------------------------------------

// The sparse reader's plans run in phases, each named by what the one before
// made resident, and the read after them walks every phase's bytes again: all
// are resident when the last ends, however full the cache, and a range whose
// phases cannot all be is refused by the budget's name. The module's plans
// stood in for: a directory page, the records it names, the values behind.
{
  const ps = 256;
  const o = new Obj(0, 2040 * ps, ps);
  const c = await o.open(new Storage(), [], 64);
  let x = 11;
  const draw = (n) => (x = (Math.imul(x, 1103515245) + 12345) >>> 0) % n;
  const r = new SparseReader(null, 0, c);
  let d, q, v, records;
  r.dictPlan = (lo, hi, phase) => {
    if (phase === 1) return [[d * ps, ps]];
    c.readInto(d * ps, new Uint8Array(ps));
    return [[q * ps, records * ps]];
  };
  r.dictRanges = () => {
    c.readInto(d * ps, new Uint8Array(ps));
    c.readInto(q * ps, new Uint8Array(records * ps));
    return [[v * ps, 32 * ps]];
  };
  const pages = (p, n, what) => {
    const out = new Uint8Array(n * ps);
    c.readInto(p * ps, out);
    same(out, o.bytes(p * ps, n * ps), what);
  };
  for (let i = 0; i < 200; i++) {
    [d, q, v] = [draw(40), 40 + draw(900), 1000 + draw(1000)];
    records = 32;
    await r.ensureDict("a", null);
    pages(d, 1, `round ${i}: the directory`);
    pages(q, 32, `round ${i}: the records`);
    records = 3;
    await r.ensureDictValues("a", null);
    pages(d, 1, `round ${i}: the directory, with values`);
    pages(q, 3, `round ${i}: the records, with values`);
    pages(v, 32, `round ${i}: the values`);
  }
  records = 64;
  await rejects(r.ensureDict("a", null), "SupdbCacheBudget");
}

for (const s of sweeps) {
  console.log(
    `cache: page ${s.ps}: ${s.calls} storage calls, ${s.states} kills, ${s.resumed} resumed: ` +
      `${s.served} pages served from the session before; ${s.crossed} kills under another geometry`,
  );
}
for (const s of powered) {
  console.log(
    `cache: page ${s.ps}: ${s.calls} storage calls, ${s.states} machine failures, ${s.resumed} resumed: ` +
      `${s.served} pages served from the session before; ${s.crossed} failures under another geometry`,
  );
}
console.log("cache: ok");
