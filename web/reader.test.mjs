// The browser library over the module: what `supdb.mjs` and `worker.mjs`
// make of a caller's arguments, of the module's answers and of a failure.
// The segments are the stores' of tests/data/v4.
//
//   node web/reader.test.mjs WASM
//
// WASM is the module web/build.sh builds. Exit 0 when every check holds, 1
// at one that does not, 2 when the test could not run.

import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { existsSync, readFileSync, readdirSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { Module, SupdbReader, hostImports, openCached, openMemory, openSparse, openSyncHandle } from "./supdb.mjs";

const [wasmPath] = process.argv.slice(2);
if (!wasmPath || !existsSync(wasmPath)) {
  console.error("usage: node web/reader.test.mjs WASM");
  process.exit(2);
}
const wasm = readFileSync(wasmPath);
const root = join(dirname(fileURLToPath(import.meta.url)), "..", "tests", "data", "v4");

// A segment with a key whose values lie in a block, and that key.
const store = join(root, "files-clean", "store");
const LONG = "big:1";
let segment;
for (const file of readdirSync(store).filter((f) => f.endsWith(".sup"))) {
  const bytes = new Uint8Array(readFileSync(join(store, file)));
  const r = await openMemory(wasm, bytes);
  if (r.count(LONG) > 0 && r.planRanges([LONG]).length > 0) segment = bytes;
  r.close();
}
assert.ok(segment, `no segment of ${store} holds ${LONG} in a block`);

// The module as a page may hold it: its bytes whole, a view of a part of a
// longer buffer, at its start and past it, and compiled.
{
  const big = new Uint8Array(wasm.length + 48);
  big.set(wasm, 16);
  const front = new Uint8Array(wasm.length + 48);
  front.set(wasm, 0);
  for (const [what, m] of [
    ["an ArrayBuffer", new Uint8Array(wasm).buffer],
    ["a view past the start", big.subarray(16, 16 + wasm.length)],
    ["a view at the start", front.subarray(0, wasm.length)],
    ["a compiled module", await WebAssembly.compile(wasm)],
    ["a Response", new Response(wasm, { headers: { "content-type": "application/wasm" } })],
  ]) {
    const r = await openMemory(m, segment);
    assert.ok(r.count(LONG) > 0, what);
    r.close();
  }
}

// A cache that holds what its last plan named and nothing else: what a full
// one may come to, since it evicts whatever a plan does not name.
function lastPlanOnly(bytes) {
  let held = [];
  return {
    length: bytes.length,
    ensures: 0,
    async ensure(ranges) {
      this.ensures += 1;
      held = ranges.map(([off, len]) => [off, off + len]);
    },
    readInto(off, dst) {
      // Byte by byte, since a read may lie in two ranges of the plan.
      for (let i = 0; i < dst.length; i++) {
        if (!held.some(([a, b]) => a <= off + i && off + i < b)) {
          const e = new Error(`byte ${off + i} is not resident`);
          e.name = "SupdbCacheMiss";
          throw e;
        }
      }
      dst.set(bytes.subarray(off, off + dst.length));
    },
  };
}

const memory = await openMemory(wasm, segment);
const want = memory.lookup(LONG).map((v) => Buffer.from(v).toString("hex"));

// ---- opens, plans and a miss -----------------------------------------------

{
  const r = await openCached(wasm, lastPlanOnly(segment));
  // The host's refusal is the caller's to see by its own name, with the
  // module's kind for it, and the next failure is not told in its words.
  let e;
  assert.throws(
    () => r.lookup(LONG),
    (x) => ((e = x), true),
  );
  assert.equal(e.name, "SupdbCacheMiss", String(e));
  assert.equal(e.kind, "Io");
  assert.match(e.message, /refused a read of .*byte \d+ is not resident/);
  assert.equal(e.cause.name, "SupdbCacheMiss");
  await r.ensure([LONG]);
  assert.deepEqual(r.lookup(LONG).map((v) => Buffer.from(v).toString("hex")), want);
  r.close();
  assert.throws(
    () => r.count(LONG),
    (x) => x.name === "Error" && x.kind === "Refused" && !/resident/.test(x.message),
  );
  // Closed is not "no such width".
  assert.throws(() => r.countFixed(LONG, 4), /no open reader/);
}

// The segment, and it with no extension of the superblock, whose sections a
// plan finds through the superblock alone.
const bare = segment.slice();
assert.notDeepEqual(bare.subarray(1024, 1032), new Uint8Array(8), "no extension to take out");
bare.fill(0, 1024, 1032);
for (const [bytes, opts] of [segment, bare].flatMap((b) =>
  [{}, { directory: true }, { probe: 8192 }].map((o) => [b, o]),
)) {
  const cache = lastPlanOnly(bytes);
  const r = await openSparse(wasm, cache, opts);
  assert.equal(r.keys, memory.keys);
  await r.ensureDict("", null);
  const rows = (d) => d.map(({ keyBytes, count }) => [Buffer.from(keyBytes).toString("hex"), count]);
  assert.deepEqual(rows(r.dictCounts("", null)), rows(memory.scanCounts("", Infinity)));
  await r.ensureDictValues("big:", "big;");
  const got = r.dictReadConcat(LONG);
  assert.equal(got.count, want.length);
  assert.equal(Buffer.from(got.bytes).toString("hex"), want.join(""));
  r.close();
}

// The segment `of` with its key section changed by `change(view, at)`, the section
// at `at`, and the section's row of checksums taken again over it.
function forged(change, of = bare) {
  const crc32c = (bytes) => {
    let c = ~0;
    for (const b of bytes) {
      c ^= b;
      for (let i = 0; i < 8; i++) c = (c >>> 1) ^ (c & 1 ? 0x82f63b78 : 0);
    }
    return ~c >>> 0;
  };
  const bytes = of.slice();
  const view = new DataView(bytes.buffer);
  const word = (at) => Number(view.getBigUint64(at, true));
  const slot = word(24) ? 0 : 512;
  const [at, len] = [word(slot + 24), word(slot + 32)];
  const [end, shift] = [160, 168].map((w) => word(at + w));
  // The row over the section, a word a piece of the file.
  const sums = (put) => {
    const piece = 2 ** shift;
    let n = 0;
    for (let a = at; a < at + end; a = Math.min((Math.floor(a / piece) + 1) * piece, at + end)) {
      const b = Math.min((Math.floor(a / piece) + 1) * piece, at + end);
      put(at + end + 4 * n++, crc32c(bytes.subarray(a, b)));
    }
    assert.ok(end + 4 * n <= len);
  };
  sums((p, sum) => assert.equal(view.getUint32(p, true), sum, "the row is as the test takes it"));
  change(view, at);
  sums((p, sum) => view.setUint32(p, sum, true));
  return bytes;
}

// A slot of the hash index with a bit past the thirty-second set in where it
// says its record lies, under the section's own checksums: no record is
// there, for a module whose words are 32 bits as for any reader.
{
  let slots = 0;
  const bytes = forged((view, at) => {
    const [cap, hash] = [64, 72].map((w) => Number(view.getBigUint64(at + w, true)));
    for (let i = 0; i < cap; i++) {
      const p = at + hash + 8 * i;
      if (view.getBigUint64(p, true) === 0n) continue;
      assert.equal(view.getUint8(p + 4), 0);
      view.setUint8(p + 4, 1);
      slots += 1;
    }
  });
  assert.equal(slots, memory.keys);
  const r = await openMemory(wasm, bytes);
  for (const read of [
    () => r.count(LONG),
    () => r.lookup(LONG),
    () => r.readConcat(LONG),
    () => r.planRanges([LONG]),
  ]) {
    assert.throws(read, (e) => e.kind === "Damaged" && /does not read/.test(e.message), `${read}`);
  }
  assert.equal(r.countFixed(LONG, 4), null);
  r.close();
}

// A length past 32 bits is damage and never what is left of it in 32: a
// value's, in a run of values of several lengths, whose cut length leads to
// the next value all the same.
{
  let found = 0;
  for (const file of readdirSync(store).filter((f) => f.endsWith(".sup"))) {
    const one = new Uint8Array(readFileSync(join(store, file)));
    const sound = await openMemory(wasm, one);
    for (const { keyBytes } of sound.scanCounts("long", 4)) {
      const lens = sound.lookup(keyBytes).map((v) => v.length);
      if (`${lens}` !== "6,8") continue;
      const run = Buffer.concat(sound.lookup(keyBytes).map((v) => Buffer.from([v.length, ...v])));
      const p = Buffer.from(one).indexOf(run);
      if (p < 0) continue;
      found += 1;
      // Two, and 2^32 beside it, in five bytes: the value's own next two end
      // where the value did.
      const r = await openMemory(
        wasm,
        forged((view) => [0x82, 0x80, 0x80, 0x80, 0x10].forEach((b, i) => view.setUint8(p + i, b)), one),
      );
      assert.throws(() => r.lookup(keyBytes), (e) => e.kind === "Damaged");
      r.close();
    }
    sound.close();
  }
  assert.ok(found > 0, "the premise, a key whose uneven values lie in its record");
}

// And the length of the block table's copy in the head, by the open itself,
// which a page reaches only past the plan that refuses it.
{
  const bytes = segment.slice();
  const view = new DataView(bytes.buffer);
  const open = async () => {
    const seen = {};
    const host = hostImports(
      bytes.length,
      (off, dst) => {
        assert.ok(off + dst.length <= bytes.length);
        dst.set(bytes.subarray(off, off + dst.length));
      },
      () => seen.exports.memory,
      (e) => (seen.error = e),
    );
    seen.exports = (await WebAssembly.instantiate(wasm, { env: host })).instance.exports;
    const m = new Module({ exports: seen.exports }, null);
    const h = seen.exports.supdb_open_host_sparse() >>> 0;
    return h === 0xffffffff ? m.lastErrorKind() : "opened";
  };
  // The extension names the table where the superblock does, as if that were
  // the copy, and then with a length 2^32 past it.
  const slot = view.getBigUint64(24, true) ? 0 : 512;
  const [off, len] = [48, 56].map((w) => view.getBigUint64(slot + w, true));
  const [at, end] = [1024, 1024 + 20 * 8 + 192];
  // The format's own sum (docs/layout.md), whose prime is not FNV's.
  const sum = () => {
    let h = 0xcbf29ce484222325n;
    for (const b of bytes.subarray(at, end)) h = BigInt.asUintN(64, (h ^ BigInt(b)) * 0x1000000001b3n);
    return h;
  };
  assert.equal(sum(), view.getBigUint64(end, true), "the sum is as the test takes it");
  const named = (length) => {
    view.setBigUint64(at + 80, off, true);
    view.setBigUint64(at + 88, length, true);
    view.setBigUint64(end, sum(), true);
  };
  named(len);
  assert.equal(await open(), "opened");
  named(len + 2n ** 32n);
  assert.equal(await open(), "Damaged");
}

// A file in OPFS cut under its reader: the short read is told too.
{
  let cut = false;
  const handle = {
    getSize: () => segment.length,
    read(out, { at }) {
      const n = cut ? out.length >> 1 : out.length;
      out.set(segment.subarray(at, at + n));
      return n;
    },
  };
  const r = await openSyncHandle(wasm, handle);
  assert.equal(r.count(LONG), want.length);
  cut = true;
  assert.throws(() => r.lookup(LONG), /short read at/);
}

// ---- arguments ---------------------------------------------------------------

{
  assert.ok(memory.keys > 100);
  for (const all of [Infinity, 2 ** 32, 2 ** 40, 0xffffffff]) {
    assert.equal(memory.scanCounts("", all).length, memory.keys, `a limit of ${all}`);
    assert.equal(memory.scanCountsFixed("", all, 4).length, memory.keys, `a limit of ${all}`);
  }
  assert.equal(memory.scanCounts("", 3).length, 3);
  assert.equal(memory.scanCounts("", 0).length, 0);
  for (const bad of [undefined, null, NaN, -1, "3"]) {
    assert.throws(() => memory.scanCounts("", bad), TypeError, `a limit of ${bad}`);
    assert.throws(() => memory.scanCountsFixed("", bad, 4), TypeError, `a limit of ${bad}`);
  }
  for (const bad of [undefined, NaN, -1, 1.5, 2 ** 32 + 4]) {
    assert.throws(() => memory.countFixed(LONG, bad), TypeError, `a width of ${bad}`);
    assert.throws(() => memory.scanCountsFixed("", 3, bad), TypeError, `a width of ${bad}`);
  }
  const key = new TextEncoder().encode(LONG);
  assert.equal(memory.count(key), want.length);
  assert.equal(memory.count(Buffer.from(LONG)), want.length);
  for (const bad of [key.buffer, new Uint16Array(key), [...key], undefined, null, 7]) {
    for (const f of ["lookup", "count", "readConcat", "storedBytes"]) {
      assert.throws(() => memory[f](bad), TypeError, `${f} of ${bad}`);
    }
    assert.throws(() => memory.planRanges([bad]), TypeError, `planRanges of ${bad}`);
  }
}

// ---- a wrong answer, a generation and a full module ----------------------------

// A range answered wrong once fails its read, and the read after it is
// answered right.
{
  const right = segment.slice();
  const bytes = segment.slice();
  const r = await openCached(wasm, lastPlanOnly(bytes));
  await r.ensure([LONG]);
  const [[off, len]] = r.planRanges([LONG]);
  for (let i = off; i < off + len; i++) bytes[i] ^= 0x5a;
  for (let i = 0; i < 2; i++) {
    assert.throws(
      () => r.lookup(LONG),
      (e) => e.kind === "Damaged",
    );
  }
  bytes.set(right);
  assert.deepEqual(r.lookup(LONG).map((v) => Buffer.from(v).toString("hex")), want);
  r.close();
}

// A generation is the number its writer chose, in all its bits: one that a
// number does not hold is an error that says it, and no failed call's.
{
  const forge = (generation) => forged((view, at) => view.setBigUint64(at + 8, generation, true));
  for (const g of [0, 7, 2 ** 31, 2 ** 32 - 1, 2 ** 32, 1_790_000_000_000, Number.MAX_SAFE_INTEGER]) {
    const b = forge(BigInt(g));
    for (const r of [await openMemory(wasm, b), await openSparse(wasm, lastPlanOnly(b))]) {
      assert.equal(r.generation, g);
      r.close();
      assert.throws(() => r.generation, /no open reader/);
    }
  }
  for (const g of [2n ** 53n, 2n ** 64n - 1n]) {
    const r = await openMemory(wasm, forge(g));
    assert.throws(
      () => r.generation,
      (e) => e.kind === "Unsupported" && e.message.includes(`${g}`),
    );
  }
}

// A read from inside the host's answer to another, of the same reader: both
// are answered, since the reader is in its place while it reads.
{
  let inner;
  let r;
  const cache = lastPlanOnly(segment);
  const read = cache.readInto;
  cache.readInto = function (off, dst) {
    if (r && !inner) inner = [r.count(LONG), r.scanCounts("big:", 1)[0].count];
    read.call(this, off, dst);
  };
  r = await openCached(wasm, cache);
  await r.ensure([LONG]);
  assert.deepEqual(r.lookup(LONG).map((v) => Buffer.from(v).toString("hex")), want);
  assert.deepEqual(inner, [want.length, want.length]);
  r.close();
}

// What the module has no memory for -- an answer, a block, an object's
// sections, a key -- is an error of its call that says the length, and a
// reader open in it answers on.
{
  // All the memory a module may have, taken, but for pieces shorter than
  // `least`: two of them left for certain, which the words of an error need.
  const least = 1024;
  const fill = (e) => {
    e.memory.grow(65536 - e.memory.buffer.byteLength / 65536);
    const words = [0, 1].map(() => e.supdb_alloc(least / 2) >>> 0);
    const held = [];
    for (let n = 1 << 16; n >= least; n /= 2) {
      for (let p; (p = e.supdb_alloc(n) >>> 0) !== 0; ) held.push([p, n]);
    }
    words.forEach((p) => e.supdb_free(p, least / 2));
    return () => held.forEach(([p, n]) => e.supdb_free(p, n));
  };
  const full = (f, over) =>
    assert.throws(f, (e) => {
      assert.equal(e.kind, "Io", String(e));
      assert.deepEqual([e.name, e.cause], ["Error", undefined]);
      const n = Number(/no memory for (\d+) bytes/.exec(e.message)?.[1]);
      assert.ok(n >= over, String(e));
      return true;
    });
  const total = want.reduce((n, v) => n + v.length / 2, 0);
  assert.ok(total > 2 * least);
  const cached = await openCached(wasm, lastPlanOnly(segment));
  // A read of a key that is not resident, before the module is full: what
  // failed it is no word on the failures after it, which a caller that
  // ensures and reads again would go round on.
  assert.throws(
    () => cached.lookup(LONG),
    (e) => e.name === "SupdbCacheMiss",
  );
  await cached.ensure([LONG]);
  const sparse = await openSparse(wasm, lastPlanOnly(segment));
  await sparse.ensureDict("", null);
  for (const [r, reads] of [
    // The answer, which the values are framed in; and the block.
    [await openMemory(wasm, segment), [[(r) => r.lookup(LONG), 4 + total + 4 * want.length]]],
    [cached, [[(r) => r.lookup(LONG), total]]],
    [sparse, [[(r) => r.dictCounts("", null), least]]],
  ]) {
    const e = r.exports;
    const free = fill(e);
    for (let turn = 0; turn < 2; turn++) {
      for (const [read, n] of reads) full(() => read(r), n);
      full(() => r.mod.alloc(2 * least), 2 * least);
      assert.equal(r.keys, memory.keys);
      if (r === cached) {
        assert.equal(r.count(LONG), want.length);
        const h = e.supdb_open_host() >>> 0;
        full(() => r.check(h, 0xffffffff), least);
      }
    }
    free();
    for (const [read] of reads) assert.ok(read(r).length > 0);
    r.close();
  }
}

// ---- a module past 2 GiB ------------------------------------------------------

// Every pointer the module answers at or past 2^31 arrives negative.
{
  const AT = 2 ** 31 + 8;
  const memory = { buffer: new ArrayBuffer(2 ** 31 + 4096) };
  const heap = new Uint8Array(memory.buffer);
  const view = new DataView(memory.buffer);
  const words = new TextEncoder().encode("its words");
  let key;
  const instance = {
    exports: {
      memory,
      supdb_alloc: () => AT | 0,
      supdb_free: () => {},
      supdb_out_ptr: () => (AT + 1024) | 0,
      supdb_error_len: () => words.length,
      supdb_error_ptr: () => (AT + 2048) | 0,
      supdb_error_kind_len: () => words.length,
      supdb_error_kind_ptr: () => (AT + 2048) | 0,
      supdb_lookup: (h, p, l) => {
        key = heap.slice(p >>> 0, (p >>> 0) + l);
        return 11;
      },
      supdb_count: () => -1n,
    },
  };
  heap.set(words, AT + 2048);
  // One value of three bytes.
  view.setUint32(AT + 1024, 1, true);
  view.setUint32(AT + 1028, 3, true);
  heap.set([1, 2, 3], AT + 1032);
  const r = new SupdbReader(new Module(instance, "memory"), 0);
  assert.deepEqual(r.lookup("abc"), [Uint8Array.of(1, 2, 3)]);
  assert.deepEqual(key, new TextEncoder().encode("abc"));
  assert.throws(() => r.count("abc"), /^Error: its words$/);
}

// An object the module could not hold in one allocation is refused by name.
{
  const e = await openMemory(wasm, new Uint8Array(2 ** 31)).catch((x) => x);
  assert.ok(e instanceof Error && !(e instanceof WebAssembly.RuntimeError), String(e));
  assert.match(e.message, /2147483648 bytes is too long/);
}

// A key's text keeps a byte order mark it begins with: it is another key's
// without.
assert.equal(new Module({ exports: {} }, "none").dec.decode(Uint8Array.of(0xef, 0xbb, 0xbf, 0x61)), "\ufeffa");

// ---- the worker ------------------------------------------------------------------

// Its `self`, `fetch` and OPFS stood in for, as Node has none of a worker's.
{
  const posted = new Map();
  let ids = 0;
  globalThis.self = { postMessage: (m) => posted.set(m.id, m) };
  const files = new Map();
  const locked = new Set();
  Object.defineProperty(globalThis, "navigator", {
    configurable: true,
    value: {
      storage: {
        getDirectory: async () => ({
          removeEntry: async (name) => {
            if (files.delete(name)) return;
            throw Object.assign(new Error(`no ${name}`), { name: "NotFoundError" });
          },
          getFileHandle: async (name, { create } = {}) => (create || files.has(name) || absent(name)) && ({
            createSyncAccessHandle: async () => {
              assert.match(name, /^(?!\.\.?$)[^/]+$/, "a name OPFS refuses");
              if (locked.has(name)) throw new Error(`${name} is open`);
              locked.add(name);
              const now = () => files.get(name) ?? new Uint8Array(0);
              const grown = (n) => {
                const b = new Uint8Array(n);
                b.set(now().subarray(0, n));
                files.set(name, b);
              };
              return {
                getSize: () => now().length,
                read(out, { at }) {
                  const s = now().subarray(at, at + out.length);
                  out.set(s);
                  return s.length;
                },
                write(b, { at }) {
                  if (at + b.length > now().length) grown(at + b.length);
                  now().set(b, at);
                  return b.length;
                },
                truncate: grown,
                flush() {},
                close: () => locked.delete(name),
              };
            },
          }),
        }),
      },
    },
  });
  const absent = (name) => {
    throw Object.assign(new Error(`no ${name}`), { name: "NotFoundError" });
  };
  let object = segment;
  let gate = null;
  let etag = () => null;
  let refusals = 0;
  // The module comes through the platform's own fetch, which holds it to an
  // `integrity`.
  const platform = globalThis.fetch;
  const module = `data:application/wasm;base64,${Buffer.from(wasm).toString("base64")}`;
  globalThis.fetch = async (url, init) => {
    if (url === "wasm") return platform(module, init);
    if (url === "page") refusals += 1;
    if (url === "page") return new Response("<html>no such object</html>", { status: 404 });
    if (url === "gone") {
      const e = new Error("gone");
      e.name = "SupdbCacheStale";
      e.kind = "Damaged";
      // As an engine whose stacks hold the frames alone has it.
      e.stack = "f@worker.mjs:1:1\n";
      throw e;
    }
    if (gate) await gate;
    const range = new Headers(init?.headers).get("range");
    if (range === null) return new Response(object);
    const [, a, b] = /^bytes=(\d+)-(\d+)$/.exec(range).map(Number);
    const part = object.subarray(a, b + 1);
    return new Response(part, {
      status: 206,
      headers: {
        "content-range": `bytes ${a}-${a + part.length - 1}/${object.length}`,
        ...(etag() && { etag: etag() }),
      },
    });
  };
  await import("./worker.mjs");
  const ask = async (op, args) => {
    const id = ids++;
    await self.onmessage({ data: { id, op, args } });
    return posted.get(id);
  };
  const open = (indexUrl, source, wasmUrl = "wasm") =>
    ask("open", { wasmUrl, indexUrl, source, name: "https://h/day?v=1", budgetBytes: 1 << 20 });

  // A failure crosses with its words, its name and its kind.
  const gone = await open("gone", "memory");
  assert.match(gone.error, /^SupdbCacheStale: gone\nf@worker/);
  assert.deepEqual([gone.name, gone.message, gone.kind], ["SupdbCacheStale", "gone", "Damaged"]);
  const none = await ask("count", { key: LONG });
  assert.match(none.error, /no object open/);

  // A server's refusal is that, and no damaged object or module.
  assert.match((await open("page", "memory")).message, /page answered 404/);
  assert.equal(refusals, 1, "asked again");
  assert.match((await open("object", "memory", "page")).message, /page answered 404/);

  // A module is compiled where it hashes to the `integrity` given, and not
  // where it does not.
  {
    const { instantiate } = WebAssembly;
    let compiled = 0;
    WebAssembly.instantiate = (...args) => (compiled++, instantiate(...args));
    const hash = (b) => `sha384-${createHash("sha384").update(b).digest("base64")}`;
    const held = (integrity) =>
      ask("open", { wasmUrl: "wasm", indexUrl: "object", source: "memory", integrity });
    assert.equal((await held(hash(new Uint8Array(wasm)))).ok?.keys, memory.keys);
    assert.equal(compiled, 1);
    const other = await held(hash("another module"));
    assert.equal(other.ok, undefined, "a module of another hash opened");
    assert.equal(compiled, 1, "compiled before it was refused");
    WebAssembly.instantiate = instantiate;
  }

  for (const source of ["memory", "cached", "sparse", "opfs"]) {
    const held = { memory: 0, cached: 2, sparse: 2, opfs: 1 }[source];
    // An open whose object is refused holds nothing after it.
    files.clear();
    object = new Uint8Array(segment.length);
    const bad = await open("object", source);
    assert.equal(bad.kind, "Damaged", `${source}: ${bad.error}`);
    assert.equal(locked.size, 0, `${source}: a failed open holds ${[...locked]}`);
    object = segment;
    files.clear();
    // Opened twice with no close between, then closed: one open's files.
    for (let i = 0; i < 2; i++) {
      const r = await open("object", source);
      assert.equal(r.ok?.keys, memory.keys, `${source}: ${r.error}`);
      assert.equal(locked.size, held, `${source}: ${[...locked]}`);
    }
    assert.equal((await ask("close")).ok, true);
    assert.equal(locked.size, 0, source);

    // A close that comes while an open fetches closes that open.
    files.clear();
    let go;
    gate = new Promise((r) => (go = r));
    const opening = open("object", source);
    const closing = ask("close");
    go();
    gate = null;
    assert.equal((await opening).ok?.keys, memory.keys, source);
    assert.equal((await closing).ok, true);
    assert.equal(locked.size, 0, `${source}: a close passed by an open left ${[...locked]}`);
  }

  // An object republished under its name between two sessions, met by an open
  // that asks for a page the cache does not hold: the open answers with the
  // new object. Republished at every request, it is told, and nothing is held.
  {
    const other = readdirSync(store)
      .filter((f) => f.endsWith(".sup"))
      .map((f) => new Uint8Array(readFileSync(join(store, f))))
      .find((b) => b.length !== segment.length);
    const opened = await openMemory(wasm, other);
    const { keys } = opened;
    opened.close();
    assert.notEqual(keys, memory.keys, "the premise, another object");
    const sparse = () =>
      ask("open", {
        wasmUrl: "wasm",
        indexUrl: "object",
        source: "sparse",
        name: "day",
        budgetBytes: 1 << 20,
        pageSize: 256,
      });
    for (const republished of ["between", "always"]) {
      assert.equal((await ask("close")).ok, true);
      files.clear();
      object = segment;
      etag = () => '"a"';
      assert.equal((await sparse()).ok?.keys, memory.keys);
      assert.equal((await ask("close")).ok, true);
      // The page of the superblock's second slot, as if it was evicted.
      const map = new Int32Array(files.get("day.meta").buffer).subarray(7);
      const slot = map.indexOf(2 + 1);
      assert.notEqual(slot, -1, "the premise, the page held");
      map[slot] = 0;
      object = other;
      let n = 0;
      etag = republished === "always" ? () => `"${n++}"` : () => '"b"';
      const r = await sparse();
      if (republished === "between") {
        assert.equal(r.ok?.keys, keys, r.error);
        assert.equal(locked.size, 2);
      } else {
        assert.equal(r.name, "SupdbCacheStale", r.error ?? "opened");
        assert.equal(locked.size, 0, `a refused open holds ${[...locked]}`);
        // Once the object rests, the page's next open answers.
        etag = () => '"b"';
        assert.equal((await sparse()).ok?.keys, keys);
      }
    }
    assert.equal((await ask("close")).ok, true);
    object = segment;
    etag = () => null;
  }

  // A name left out is refused, and no file made for it.
  files.clear();
  for (const source of ["cached", "sparse", "opfs"]) {
    const r = await ask("open", { wasmUrl: "wasm", indexUrl: "object", source, budgetBytes: 1 << 20 });
    assert.equal(r.name, "TypeError", `${source}: ${r.error ?? "opened"}`);
    assert.deepEqual([...files.keys()], [], source);
  }

  // The worker's listings give each key's bytes, by which it is found; its
  // text does not name one that is no text. Two askers at once over a cache
  // of a few pages, each message sent some time after the last one's answer:
  // a read plans and reads in one message, so none misses.
  {
    object = new Uint8Array(readFileSync(join(root, "seal.sup")));
    const whole = await openMemory(wasm, object);
    const rows = whole.scanCounts("", Infinity);
    const odd = rows.filter((r) => !Buffer.from(r.key).equals(Buffer.from(r.keyBytes)));
    assert.ok(odd.length > 0, "the premise, a key that is no text");
    const hex = (b) => Buffer.from(b).toString("hex");
    const flat = (rows) => rows.map((r) => [hex(r.keyBytes), r.key, r.count]);
    const inBlocks = rows.filter((r) => whole.planRanges([r.keyBytes]).length > 0);
    assert.ok(inBlocks.length >= 2, "the premise, values in blocks");
    const args = { wasmUrl: "wasm", indexUrl: "object", name: "seal", pageSize: 1024 };
    const asked = async (op, a) => {
      const r = await ask(op, a);
      assert.equal(r.error, undefined, `${op}: ${r.error}`);
      return r.ok;
    };

    await asked("open", { ...args, source: "cached", budgetBytes: 1 << 20 });
    assert.deepEqual(flat(await asked("scanCounts", { from: "", limit: Infinity })), flat(rows));
    assert.equal((await asked("scanCountsFixed", { from: "", limit: 1, width: 1 }))[0].keyBytes.length, rows[0].keyBytes.length);
    for (const { keyBytes, count } of [...odd, ...inBlocks]) {
      const want = whole.readConcat(keyBytes);
      assert.equal((await asked("lookup", { key: keyBytes })).length, count);
      const got = await asked("readConcat", { key: keyBytes });
      assert.deepEqual([got.count, hex(got.bytes)], [want.count, hex(want.bytes)]);
    }
    await asked("close");
    files.clear();

    await asked("open", { ...args, source: "sparse", budgetBytes: 48 << 10 });
    const from = Uint8Array.of(0xff);
    assert.deepEqual(flat(await asked("dictCounts", { lo: from })), flat(rows.filter((r) => r.keyBytes[0] === 0xff)));
    for (const at of [300, 900, 1500]) {
      const range = { lo: rows[at].keyBytes, hi: rows[at + 50].keyBytes };
      assert.deepEqual(flat(await asked("dictCounts", range)), flat(rows.slice(at, at + 50)));
    }
    const flow = async (mine) => {
      for (let i = 0; i < 40; i++) {
        const { keyBytes } = mine[(i * 37) % mine.length];
        const want = whole.readConcat(keyBytes);
        const got = await asked("dictReadConcat", { key: keyBytes });
        assert.deepEqual([got.count, hex(got.bytes)], [want.count, hex(want.bytes)]);
        await new Promise((r) => setTimeout(r, i % 3));
      }
    };
    await Promise.all([flow(rows.slice(0, 900)), flow(rows.slice(900))]);
    assert.ok((await asked("cacheStats")).evicted > 0, "the premise, a full cache");
    // Open, it is taken out by nobody; closed, by its name alone.
    await asked("close");
    assert.deepEqual([...files.keys()].sort(), ["seal.meta", "seal.pages"]);
    assert.equal(await asked("remove", { name: "sea" }), false);
    assert.equal(await asked("remove", { name: "seal" }), true);
    assert.deepEqual([...files.keys()], []);
    whole.close();
    object = segment;
  }

  // Any string names a file of its own, none of them a cache's.
  files.clear();
  const names = ["", ".", "..", "a", "a.object", "a.pages", "a.meta", "a/b", "a%2Fb"];
  for (const name of names) {
    const r = await ask("open", { wasmUrl: "wasm", indexUrl: "object", source: "opfs", name });
    assert.equal(r.ok?.keys, memory.keys, `${name}: ${r.error}`);
    assert.equal((await ask("close")).ok, true);
  }
  assert.equal(files.size, names.length);
  assert.deepEqual([...files.keys()].filter((f) => /\.(pages|meta)$/.test(f)), []);
}

console.log("reader: ok");
