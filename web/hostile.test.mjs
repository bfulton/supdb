// The browser reader held to the cases `tests/hostile.rs` builds: the
// pre-tag hostile-input audit's segments, each opened three ways
// (openMemory, openCached, openSparse over an in-memory cache) and read
// to its end. A case marked `refuse` must be refused at the open by every
// way, with an Error; a case marked `hold` may open or refuse, and an
// opened reader answers every key's count as written or throws. A
// WebAssembly.RuntimeError is the module trapping (a panic under
// panic=abort), which kills the instance, and fails every case.
//
//   SUPDB_HOSTILE_DUMP=DIR cargo test --profile checked --test hostile
//   node web/hostile.test.mjs WASM DIR
//
// WASM is the module web/build.sh builds.

import { readFileSync } from "node:fs";
import { join } from "node:path";
import { hostImports, openCached, openMemory, openSparse } from "./supdb.mjs";

const [wasmPath, dir] = process.argv.slice(2);
if (!wasmPath || !dir) {
  console.error("usage: node web/hostile.test.mjs WASM DIR");
  process.exit(2);
}
const wasm = readFileSync(wasmPath);
const cases = readFileSync(join(dir, "cases.tsv"), "utf8")
  .trim()
  .split("\n")
  .map((l) => l.split("\t"));
const models = new Map();
function model(shape) {
  if (!models.has(shape)) {
    const rows = JSON.parse(readFileSync(join(dir, `shape${shape}.json`), "utf8"));
    models.set(
      shape,
      rows.map(([k, n]) => [Uint8Array.from(Buffer.from(k, "hex")), n]),
    );
  }
  return models.get(shape);
}

// A cache of the bytes the module's plans named: a read of any other is the
// plan's defect, whatever the case.
function memCache(bytes) {
  const has = new Uint8Array(bytes.length);
  return {
    length: bytes.length,
    async ensure(ranges) {
      for (const [off, len] of ranges) has.fill(1, off, Math.min(off + len, bytes.length));
    },
    readInto(off, dst) {
      if (off < 0 || off + dst.length > bytes.length) {
        throw new Error(`read ${off}+${dst.length} past ${bytes.length}`);
      }
      const hole = has.subarray(off, off + dst.length).indexOf(0);
      if (hole >= 0) {
        fails.push(`UNPLANNED byte ${off + hole} of ${bytes.length}`);
        throw new Error(`byte ${off + hole} is in no plan`);
      }
      dst.set(bytes.subarray(off, off + dst.length));
    },
  };
}

const fails = [];
let opened = 0;
let refused = 0;
let read = 0;
// The refusals' kinds, by name, and how many of each.
const kinds = new Map();

// `f`'s outcome: its value, or "error" for an Error thrown. A trap is a
// failure of the case, whatever it was marked.
async function attempt(name, what, f) {
  try {
    return { ok: await f() };
  } catch (e) {
    if (e instanceof WebAssembly.RuntimeError) {
      fails.push(`TRAP ${name} ${what}: ${e.message}`);
      return { trap: true };
    }
    if (!(e instanceof Error) || /is not a function/.test(e.message)) {
      fails.push(`DRIVER ${name} ${what}: ${e}`);
    }
    return { error: e };
  }
}

for (const [file, shape, verdict, name] of cases) {
  const bytes = new Uint8Array(readFileSync(join(dir, file)));
  const m = model(shape);
  const pristine = name.startsWith("pristine");
  for (const [how, open] of [
    ["memory", () => openMemory(wasm, bytes)],
    ["cached", () => openCached(wasm, memCache(bytes))],
    ["sparse", () => openSparse(wasm, memCache(bytes))],
  ]) {
    const r = await attempt(name, `${how} open`, open);
    if (r.trap) continue;
    if (r.error) {
      refused++;
      if (pristine) fails.push(`REFUSED ${name} ${how}: ${r.error.message}`);
      // A refusal carries the library's kind (supdb::ErrorKind), and a case
      // every reader refuses is refused for its bytes.
      const kind = r.error.kind;
      kinds.set(kind, (kinds.get(kind) || 0) + 1);
      if (verdict === "refuse" && kind !== "Damaged" && kind !== "Unsupported") {
        fails.push(`KIND ${name} ${how}: ${kind}: ${r.error.message}`);
      }
      continue;
    }
    opened++;
    if (verdict === "refuse") fails.push(`OPENED ${name} ${how}`);
    const rd = r.ok;
    const st = await attempt(name, `${how} reads`, async () => {
      if (how === "sparse") {
        await rd.ensureDict(new Uint8Array(0), null);
        rd.dictCounts(new Uint8Array(0), null);
        return;
      }
      for (const [k, want] of m) {
        if (rd.cache) await rd.ensure([k]);
        const got = await attempt(name, `${how} count`, () => rd.count(k));
        if (got.trap) return;
        // A case read as well as counted: ten bytes.
        if (name.startsWith("read whole")) {
          const v = await attempt(name, `${how} read`, () => rd.readConcat(k));
          if (v.trap) return;
          if (v.error) fails.push(`REFUSED ${name} ${how}: ${v.error.message}`);
          if (v.ok !== undefined && Buffer.from(v.ok.bytes).toString() !== "y".repeat(10)) {
            fails.push(`MISREAD ${name} ${how}: ${v.ok.bytes.length} bytes`);
          }
          read++;
        }
        if (got.ok !== undefined && Number(got.ok) !== want) {
          fails.push(
            `MISREAD ${name} ${how}: count(${Buffer.from(k).toString("hex")}) = ${got.ok}, want ${want}`,
          );
          return;
        }
      }
    });
    if (!st.trap) await attempt(name, `${how} close`, () => rd.close());
  }
}

// An object of 4 GiB or more is refused at the open, whatever its bytes:
// the host ABI addresses offsets in 32 bits. Its length crosses as the
// JavaScript number it is; taken as a u32, as it was, 2^32 + n arrived as
// n and a pristine segment behind a length past the limit opened as one
// of n bytes. Each pristine shape's bytes, under lengths at and past it.
let large = 0;
for (const [file, , , name] of cases.filter((c) => c[3].startsWith("pristine"))) {
  const bytes = new Uint8Array(readFileSync(join(dir, file)));
  for (const length of [2 ** 32 - 1, 2 ** 32, 2 ** 32 + bytes.length, 2 ** 40 + bytes.length, 2.5]) {
    const cache = { ...memCache(bytes), length };
    for (const [how, open] of [
      ["cached", () => openCached(wasm, cache)],
      ["sparse", () => openSparse(wasm, cache)],
    ]) {
      const r = await attempt(name, `${how} open of ${length} bytes`, open);
      if (r.trap) continue;
      if (!r.error) {
        fails.push(`OPENED ${name} ${how}: an object of ${length} bytes`);
        continue;
      }
      if (!/this ABI addresses objects below 4294967295 bytes/.test(r.error.message)) {
        fails.push(`REFUSED ${name} ${how} of ${length} bytes, not as too large: ${r.error.message}`);
        continue;
      }
      large++;
    }
  }
}
if (read !== 2) fails.push(`READ: ${read} of the two whole readers read the longest block`);
if (large === 0) fails.push("LARGE: no pristine case was opened past the limit");

// The host's read takes the module's u32 offset, pointer and length,
// which arrive in JavaScript signed: an offset of 2^31 or more arrived
// negative, and an object of 2 to 4 GiB opened and then refused every read
// past 2 GiB. Each is normalized at the boundary.
{
  const seen = [];
  const memory = { buffer: new ArrayBuffer(16) };
  const host = hostImports(
    3 * 2 ** 30,
    (off, dst) => {
      if (off < 0) throw new Error(`a negative offset ${off}`);
      seen.push(off);
      dst.fill(7);
    },
    () => memory,
    (e) => fails.push(`HOSTREAD ${e.message}`),
  );
  for (const off of [2 ** 31, 2 ** 32 - 16]) {
    const r = host.supdb_host_read(off | 0, 4, 8);
    if (r !== 0 || seen.at(-1) !== off) fails.push(`HOSTREAD at ${off}: ${r}, saw ${seen.at(-1)}`);
  }
  if (new Uint8Array(memory.buffer)[4] !== 7) fails.push("HOSTREAD wrote nothing");
  // A pointer at or past 2^31 into the module's memory, which a memory
  // past 2 GiB holds: it arrived negative, and the write into the memory
  // was refused. The buffer is allocated lazily; one page of it is touched.
  const big = { buffer: new ArrayBuffer(2 ** 31 + 4096) };
  const into = hostImports(
    16,
    (_off, dst) => dst.fill(9),
    () => big,
    (e) => fails.push(`HOSTREAD ptr ${e.message}`),
  );
  const ptr = 2 ** 31 + 8;
  if (into.supdb_host_read(0, ptr | 0, 4) !== 0) fails.push("HOSTREAD ptr: the read refused");
  if (new Uint8Array(big.buffer)[ptr] !== 9) fails.push("HOSTREAD ptr: nothing written at 2^31 + 8");
}

for (const f of fails.slice(0, 40)) console.log(f);
console.log(
  `hostile: ${cases.length} cases, ${opened} opened, ${refused} refused, ` +
    `${large} opens past 4 GiB refused, ${fails.length} failures; ` +
    `refused as ${[...kinds].map(([k, n]) => `${k} ${n}`).join(", ") || "nothing"}`,
);
if (refused > 0 && !kinds.has("Damaged")) {
  console.error("hostile: no refusal carried the kind Damaged");
  process.exit(1);
}
process.exit(fails.length ? 1 : 0);
