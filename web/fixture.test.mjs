// The browser reader held to the stores of this release's formats checked
// in under tests/data/v4: every segment of a store of files opened two ways
// (openMemory, openCached over an in-memory cache) and read against
// segments.txt beside the store, which lists each segment's count of keys
// and every pair a scan of it hands over, as the engine's reader read them
// when the store was written (tests/data/v4/gen.rs). tests/v4.rs holds the
// engine's reader to the same lists.
//
//   node web/fixture.test.mjs WASM
//
// WASM is the module web/build.sh builds. Exit 0 when every segment reads
// as listed, 1 at a difference, 2 when the test could not run.

import { readFileSync, existsSync } from "node:fs";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";
import { openCached, openMemory } from "./supdb.mjs";

const [wasmPath] = process.argv.slice(2);
if (!wasmPath || !existsSync(wasmPath)) {
  console.error("usage: node web/fixture.test.mjs WASM");
  process.exit(2);
}
const wasm = readFileSync(wasmPath);
const root = join(dirname(fileURLToPath(import.meta.url)), "..", "tests", "data", "v4");

function memCache(bytes) {
  return {
    length: bytes.length,
    async ensure() {},
    readInto(off, dst) {
      if (off < 0 || off + dst.length > bytes.length) {
        throw new Error(`read ${off}+${dst.length} past ${bytes.length}`);
      }
      dst.set(bytes.subarray(off, off + dst.length));
    },
  };
}

const hex = (b) => Buffer.from(b).toString("hex");
const unhex = (s) => (s === "-" ? new Uint8Array(0) : Uint8Array.from(Buffer.from(s, "hex")));

// segments.txt as a list of { file, keys, values: Map<hex key, [hex value]> }.
function listed(store) {
  const out = [];
  for (const line of readFileSync(join(root, store, "segments.txt"), "utf8").split("\n")) {
    if (line === "" || line.startsWith("#")) continue;
    const w = line.split(" ");
    if (w[0] === "seg") out.push({ file: w[1], keys: Number(w[2]), values: new Map() });
    else if (w[0] === "kv") {
      const m = out[out.length - 1].values;
      if (!m.has(w[1])) m.set(w[1], []);
      m.get(w[1]).push(w[2]);
    } else if (w[0] !== "unread") throw new Error(`a line of ${w[0]}`);
  }
  return out;
}

const fails = [];
let segments = 0;
let keys = 0;
for (const store of ["files-clean", "files-crashed"]) {
  for (const seg of listed(store)) {
    const bytes = new Uint8Array(readFileSync(join(root, store, "store", seg.file)));
    for (const [how, open] of [
      ["memory", () => openMemory(wasm, bytes)],
      ["cached", () => openCached(wasm, memCache(bytes))],
    ]) {
      const name = `${store}/${seg.file} ${how}`;
      let rd;
      try {
        rd = await open();
      } catch (e) {
        fails.push(`REFUSED ${name}: ${e.message}`);
        continue;
      }
      if (rd.keys !== seg.keys) fails.push(`KEYS ${name}: ${rd.keys}, listed ${seg.keys}`);
      for (const [k, want] of seg.values) {
        const key = unhex(k === "-" ? "-" : k);
        if (rd.cache) await rd.ensure([key]);
        const got = rd.lookup(key).map((v) => (v.length === 0 ? "-" : hex(v)));
        if (got.join(" ") !== want.join(" ")) {
          fails.push(`MISREAD ${name}: ${k} read ${got.join(" ")}, listed ${want.join(" ")}`);
          break;
        }
        keys++;
      }
      rd.close();
    }
    segments++;
  }
}
// The premise: segments, and keys in them, were read.
if (segments < 10 || keys < 1000) fails.push(`PREMISE: ${segments} segments, ${keys} keys read`);
if (fails.length) {
  for (const f of fails) console.error(f);
  process.exit(1);
}
console.log(`fixture: ${segments} segments, ${keys} keys read two ways`);
