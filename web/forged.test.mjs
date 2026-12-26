// The browser reader over files whose bytes were changed and whose checksums
// match: no trap, no read past the object, and one answer whether the object
// is lent whole (openMemory) or read by its ranges (openCached).
//
//   node web/forged.test.mjs WASM DIR [FIRST [COUNT]]
//
// WASM is the module built so that every checksum matches
// (the cfg `supdb_guided`, scripts/check.sh wasm), and DIR the
// segments of such a build (fuzz/corpus/segment). A case is its number: it
// picks the segment, the edits and the reads, so that the case a failure
// names is run alone as `FIRST 1`. The coverage-guided fuzzers of the native
// readers are scripts/guided.sh's.

import { readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";
import { openCached, openMemory, openSparse } from "./supdb.mjs";

const [wasmPath, dir, first = "0", count = "4000"] = process.argv.slice(2);
if (!wasmPath || !dir) {
  console.error("usage: node web/forged.test.mjs WASM DIR [FIRST [COUNT]]");
  process.exit(2);
}
const wasm = readFileSync(wasmPath);
const names = readdirSync(dir).sort();
const objects = names.map((f) => new Uint8Array(readFileSync(join(dir, f))));
// The segments among them that open and hold a record that no walk hands out.
const DAMAGED = ["no-bytes", "runs-on"];
const sound = objects.filter((_, i) => !DAMAGED.includes(names[i]));
if (sound.length !== objects.length - DAMAGED.length) throw new Error("a damaged segment is not there");

// Splitmix64, from the case's number.
let state = 0n;
const M = (1n << 64n) - 1n;
function draw64() {
  state = (state + 0x9e3779b97f4a7c15n) & M;
  let z = state;
  z = ((z ^ (z >> 30n)) * 0xbf58476d1ce4e5b9n) & M;
  z = ((z ^ (z >> 27n)) * 0x94d049bb133111ebn) & M;
  return z ^ (z >> 31n);
}
const draw = () => Number(draw64() & 0xffffffffn);
const under = (n) => (n ? draw() % n : 0);

const fails = new Map();
function fail(what, n) {
  const f = fails.get(what) || [0, n];
  f[0]++;
  fails.set(what, f);
}

function cacheOf(bytes, n) {
  return {
    length: bytes.length,
    async ensure() {},
    readInto(off, dst) {
      if (off < 0 || off + dst.length > bytes.length) {
        fail("a read past the object", n);
        throw new Error(`read ${off}+${dst.length} past ${bytes.length}`);
      }
      dst.set(bytes.subarray(off, off + dst.length));
    },
  };
}

// One to six edits: a bit, a byte, a word drawn or put beside what it was
// (one more, one less, none, the most, twice), a cut, a copy, a longer tail.
// Half fall in the superblocks and the index's end.
function edited(src) {
  let b = src.slice();
  for (let e = 1 + under(6); e > 0; e--) {
    const v = new DataView(b.buffer);
    const where = under(4);
    let at = under(b.length);
    if (where === 0) at = under(Math.min(2048, b.length));
    if (where === 1) at = b.length - 1 - under(Math.min(4096, b.length));
    const four = at & ~3;
    const eight = at & ~7;
    switch (under(9)) {
      case 0:
        b[at] ^= 1 << under(8);
        break;
      case 1:
        b[at] = under(256);
        break;
      case 2:
        if (four + 4 <= b.length) v.setUint32(four, draw() >>> under(32), true);
        break;
      case 3:
        if (eight + 8 <= b.length) v.setBigUint64(eight, draw64(), true);
        break;
      case 4:
        if (eight + 8 <= b.length) {
          const w = v.getBigUint64(eight, true);
          const to = [w + 1n, w - 1n, 0n, M, w << 32n, w * 2n, 1n << 63n, (1n << 32n) - 1n];
          v.setBigUint64(eight, BigInt.asUintN(64, to[under(8)]), true);
        }
        break;
      case 5:
        if (four + 4 <= b.length) {
          const w = v.getUint32(four, true);
          const to = [w + 1, w - 1, 0, 0xffffffff, w * 2, 0x80000000, w >>> 1, b.length];
          v.setUint32(four, to[under(8)] >>> 0, true);
        }
        break;
      case 6:
        b = b.slice(0, 1 + under(b.length));
        break;
      case 7: {
        const from = under(b.length);
        const c = b.slice(from, from + under(512));
        b.set(c.subarray(0, b.length - at), at);
        break;
      }
      default: {
        const longer = new Uint8Array(b.length + under(9000));
        longer.set(b);
        b = longer;
      }
    }
  }
  return b;
}

const said = (x) =>
  JSON.stringify(x, (_, v) => {
    if (typeof v === "bigint") return `${v}`;
    return v instanceof Uint8Array ? Buffer.from(v).toString("hex") : v;
  }) ?? "undefined";

// `f`'s outcome: its value, its error, or a trap, after which the instance
// is not called again.
async function attempt(what, n, f) {
  try {
    return { ok: await f() };
  } catch (e) {
    if (e instanceof WebAssembly.RuntimeError) {
      fail(`${what}: the module trapped: ${e.message}`, n);
      return { trap: true };
    }
    if (!(e instanceof Error) || e instanceof TypeError || e instanceof RangeError) {
      fail(`${what}: ${e}`, n);
    }
    return { error: e };
  }
}

const NONE = new Uint8Array(0);
let opened = 0;
let refused = 0;
let alike = 0;

// What every checksum is in the module's build.
const SUM = 0x5afec0den;

// Whether a head reserve's copy differs from the bytes of the section it
// stands for, by the extension's words for where those lie, how many they are
// and where the copy lies (docs/layout.md, 6.2); null without one.
function copyDiffers(b, [place, len, copy]) {
  const [from, n, at] = [place, len, copy].map((w) => extWord(b, w));
  if (!at) return null;
  const bytes = (a) => Buffer.from(b.subarray(Number(a), Number(a + n)));
  return !bytes(from).equals(bytes(at));
}
const extWord = (b, w) => {
  const at = 1024 + w * 8;
  return at + 8 > b.length ? 0n : new DataView(b.buffer, b.byteOffset).getBigUint64(at, true);
};
const FENCE = [2, 3, 12];
const DIRECTORY = [4, 5, 16];
const ROW = [8, 9, 15];

const FENCE_COPY = "supdb: the fence copy in the head reserve does not match its checksum";
const DIRECTORY_COPY = "supdb: the directory copy in the head reserve does not match its checksum";
const PIECE = /^supdb: key index checksum mismatch in piece \d+$/;

// What docs/layout.md has one reader refuse where another goes on (6.6, 6.8,
// 6.13), by the reader that refuses and in its words. Every other file is
// refused by both or by neither, and so is every call.
function mayDiffer(what, refuses, words, b) {
  if (what === "open" && refuses === "sparse") {
    if (words === FENCE_COPY) return copyDiffers(b, FENCE) !== null && (extWord(b, 14) & 0xffffffffn) !== SUM;
    return words === "supdb: the key index names a fence outside its section";
  }
  if (what === "dict" && refuses === "sparse") {
    return (
      words === "supdb: the dictionary is out of key order" ||
      words === "supdb: the fence names a key its rank does not hold"
    );
  }
  if (what === "dict" && refuses === "memory") {
    if (PIECE.test(words)) return copyDiffers(b, ROW) === true;
    return (
      words === "supdb: the superblock extension's copies are not the key index's own" &&
      [FENCE, DIRECTORY, ROW].some((c) => copyDiffers(b, c) === true)
    );
  }
  return false;
}

// One outcome of `x` under `what`, held to the memory reader's, `first`.
function held(what, how, first, x, n, bytes) {
  if (first === undefined || x === undefined || first.trap || x.trap) return;
  alike++;
  if ("ok" in first && "ok" in x) {
    if (said(first.ok) !== said(x.ok)) fail(`${what}: memory and ${how} differ`, n);
    return;
  }
  const error = first.error ?? x.error;
  const refuses = "ok" in x ? "memory" : how;
  if (("ok" in first || "ok" in x) && !mayDiffer(what, refuses, error.message, bytes)) {
    fail(`${what}: ${refuses} alone says: ${error.message}`, n);
  }
}

async function readAll(bytes, keys, n) {
  const some = Array.from({ length: 12 }, () => keys[under(keys.length)]);
  some.push(NONE, new Uint8Array(20).fill(255));
  const width = 1 + under(130);
  const limit = under(2) ? 1e6 : under(40);
  // The memory reader's outcomes: its open, its calls in their order and its
  // walk of every key.
  const first = [];
  let open0;
  let walk0;
  for (const [how, open] of [
    ["memory", () => openMemory(wasm, bytes)],
    ["cached", () => openCached(wasm, cacheOf(bytes, n))],
    ["sparse", () => openSparse(wasm, cacheOf(bytes, n))],
  ]) {
    const r = await attempt(`${how} open`, n, open);
    const opens = r.ok ? { ok: true } : r;
    if (how === "memory") open0 = opens;
    // The sparse reader opens a file by a part of it, and says of the rest at
    // its reads (`dict`).
    else if (how === "cached" || r.error) held("open", how, open0, opens, n, bytes);
    if (!r.ok) {
      refused++;
      continue;
    }
    opened++;
    const rd = r.ok;
    let dead = false;
    const go = async (what, f) => {
      if (dead) return undefined;
      const x = await attempt(`${how} ${what}`, n, f);
      dead = x.trap === true;
      return x;
    };
    if (how === "sparse") {
      const from = some[0];
      const walk = await go("dict", async () => {
        await rd.ensureDict(NONE, null);
        return rd.dictCounts(NONE, null);
      });
      held("dict", how, open0.error ? open0 : walk0, walk, n, bytes);
      await go("dict range", async () => {
        await rd.ensureDict(from, null);
        return rd.dictCounts(from, null);
      });
      await go("dict ranges", () => rd.dictRanges(from, null));
      await go("dict values", async () => {
        await rd.ensureDictValues(from, null);
        return rd.dictReadConcat(from);
      });
    } else {
      let step = 0;
      const same = async (what, f) => {
        const x = await go(what, f);
        const at = step++;
        if (how === "memory") first[at] = x;
        else held(what, how, first[at], x, n, bytes);
        return x;
      };
      for (const k of some) {
        const plan = rd.cache && (await go("ensure", () => rd.ensure([k])));
        await same("count", () => rd.count(k));
        await same("lookup", () => rd.lookup(k));
        const read = await same("readConcat", () => rd.readConcat(k));
        if (plan?.error && read && "ok" in read) {
          fail(`a key is read and its plan says: ${plan.error.message}`, n);
        }
        await same("countFixed", () => rd.countFixed(k, width));
        await same("storedBytes", () => rd.storedBytes(k));
      }
      await same("planRanges", () => rd.planRanges(some));
      await same("scanCounts", () => [...rd.scanCounts(some[0], limit)]);
      await same("scanCountsFixed", () => [...rd.scanCountsFixed(some[1], 1e6, width)]);
      const walk = await same("scanCounts whole", () => [...rd.scanCounts(NONE, 1e6)]);
      if (how === "memory") walk0 = walk;
    }
    if (!dead) await go("close", () => rd.close());
  }
}

// Each segment as it is opens every way and has its keys, but for the damaged
// ones, whose walk says so: a module whose checksums are its own refuses them
// all, and would pass over every case.
const keysOf = [];
for (const [i, bytes] of objects.entries()) {
  const r = await openMemory(wasm, bytes);
  let keys = [];
  try {
    keys = [...r.scanCounts(NONE, 1e6)].map((row) => row.keyBytes);
    if (!sound.includes(bytes)) fail(`${names[i]} is damaged and is walked whole`, -1);
  } catch (e) {
    if (sound.includes(bytes) || e.kind !== "Damaged") throw e;
  }
  r.close();
  for (const open of [openCached, openSparse]) (await open(wasm, cacheOf(bytes, -1))).close();
  keysOf.push(keys.length ? keys : [NONE]);
  console.log(`forged: ${names[i]}: ${bytes.length} bytes, ${keys.length} keys`);
}
if (!keysOf.some((k) => k.length > 100)) fail("no segment holds a hundred keys", -1);

// A record whose inline run is said to start so far past it that 32 bits wrap
// to the bytes before it: a walk from its key says so, and hands out no other
// bytes as the key's. Walked from every key, since a walk's loop for such
// records is left at the first of another kind.
let wrapped = 0;
for (const bytes of sound) {
  const v = new DataView(bytes.buffer);
  for (let at = 4096; at + 20 <= bytes.length && wrapped < 100; at += 4) {
    // One inline extent of values of one width: its block, its offset past
    // the extents, its length, a word, and a count under the width's bit.
    const fixed = v.getUint32(at + 16, true) >>> 30 === 1;
    if (v.getUint32(at, true) !== 0xffffffff || v.getUint32(at + 4, true) !== 0 || !fixed) continue;
    const b = bytes.slice();
    new DataView(b.buffer).setUint32(at + 4, 0xffffffff - 20 - 7, true);
    const r = await openMemory(wasm, b);
    let said = 0;
    for (let k = 0; k < r.keys; k++) said += r.exports.supdb_guided_scan(r.handle, k) >>> 0 === 0xffffffff;
    if (said !== 1) fail(`a run that wraps is refused at ${said} keys and not at its own`, -1);
    r.close();
    wrapped++;
  }
}
if (!wrapped) fail("no record to wrap", -1);

// The header's word that every reader passes over (docs/layout.md, `bump`)
// at a number no 32 bits hold: read as any other, by the module as natively.
for (const bytes of sound) {
  const i = objects.indexOf(bytes);
  const b = bytes.slice();
  const v = new DataView(b.buffer);
  const at = Number(v.getBigUint64(24, true));
  for (const header of [at, 1024 + 160]) v.setBigUint64(header + 112, M, true);
  const want = said([...(await openMemory(wasm, bytes)).scanCounts(NONE, 1e6)]);
  for (const open of [openMemory, openCached]) {
    const source = open === openMemory ? b : cacheOf(b, -1);
    const r = await attempt(`${open.name} past 32 bits in a word not read`, -1, () => open(wasm, source));
    if (r.error) fail(`${open.name} refuses ${names[i]} by a word it does not read: ${r.error.message}`, -1);
    else if (r.ok && said([...r.ok.scanCounts(NONE, 1e6)]) !== want) fail(`${names[i]} reads otherwise`, -1);
  }
}

// A head reserve with one word changed that one reader alone reads: that one
// refuses the file, in those words, and the others answer as of the sound one.
let reserved = 0;
for (const bytes of sound) {
  if (copyDiffers(bytes, ROW) === null) continue;
  const i = objects.indexOf(bytes);
  const want = said([...(await openMemory(wasm, bytes)).scanCounts(NONE, 1e6)]);
  const whole = (open, source) => async (b) => [...(await open(wasm, source(b))).scanCounts(NONE, 1e6)];
  const ranged = (opts) => async (b) => {
    const r = await openSparse(wasm, cacheOf(b, -1), opts);
    await r.ensureDict(NONE, null);
    return r.dictCounts(NONE, null);
  };
  const readers = {
    memory: whole(openMemory, (b) => b),
    cached: whole(openCached, (b) => cacheOf(b, -1)),
    sparse: ranged({}),
    directory: ranged({ directory: true }),
  };
  const row = Number(extWord(bytes, 8));
  for (const [at, words, refusing] of [
    [-1, null, []],
    [1024 + 14 * 8, FENCE_COPY, ["sparse", "directory"]],
    [1024 + 17 * 8, DIRECTORY_COPY, ["directory"]],
    [row, PIECE, ["memory", "cached"]],
  ]) {
    const b = bytes.slice();
    if (at >= 0) b[at] ^= 1;
    for (const [how, read] of Object.entries(readers)) {
      const what = `${names[i]} with byte ${at} changed, ${how}`;
      const x = await attempt(what, -1, () => read(b));
      const refused = x.error && (words === x.error.message || (words === PIECE && PIECE.test(x.error.message)));
      if (refusing.includes(how) ? !refused : said(x.ok) !== want) {
        fail(`${what}: ${x.error ? x.error.message : "answers otherwise"}`, -1);
      }
    }
  }
  reserved++;
}
if (!reserved) fail("no segment has a head reserve", -1);

for (let n = Number(first); n < Number(first) + Number(count); n++) {
  state = BigInt(n) << 20n;
  const i = under(objects.length);
  await readAll(edited(objects[i]), keysOf[i], n);
}
if (Number(count) >= 1000) {
  for (const [what, got] of [["opens", opened], ["refusals", refused], ["answers compared", alike]]) {
    if (got < Number(count) / 10) fail(`only ${got} ${what}`, -1);
  }
}
for (const [what, [times, n]] of fails) console.log(`${what} (${times}, first at case ${n})`);
console.log(
  `forged: ${count} cases, ${opened} opened, ${refused} refused, ` +
    `${alike} answers compared, ${fails.size} kinds of failure`,
);
process.exit(fails.size ? 1 : 0);
