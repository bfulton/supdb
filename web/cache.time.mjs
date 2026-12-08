// A timing of the range cache's two paths a flush could slow: a plan's
// fill, and the first reads of a session reloaded after one that ended
// with no close. Over an in-memory OPFS, whose
// flush costs nothing here: what a flush costs is the device's, so each
// path's flushes are counted beside its time. The module timed is the one
// named, so that two commits' are read side by side.
//
//   node web/cache.time.mjs [path/to/cache.mjs] [reps]
//
// Prints the median of each path over the reps, in milliseconds, and the
// flushes and plans of each.

import { pathToFileURL } from "node:url";
import { resolve } from "node:path";

const mod = resolve(process.argv[2] ?? new URL("./cache.mjs", import.meta.url).pathname);
const reps = Number(process.argv[3] ?? 21);
const { CachedBytes } = await import(pathToFileURL(mod).href);

const PS = 1 << 16;
const PAGES = 256;
const LEN = PAGES * PS;
const OBJ = new Uint8Array(LEN);
for (let i = 0; i < LEN; i++) OBJ[i] = (i * 2654435761) >>> 24;

let flushes = 0;

function storage() {
  const files = new Map();
  const handle = (name) => {
    if (!files.has(name)) files.set(name, { now: new Uint8Array(0), flushed: null });
    const f = files.get(name);
    return {
      getSize: () => f.now.length,
      read(out, { at }) {
        const s = f.now.subarray(at, at + out.length);
        out.set(s);
        return s.length;
      },
      write(buf, { at }) {
        if (at + buf.length > f.now.length) {
          const b = new Uint8Array(at + buf.length);
          b.set(f.now);
          f.now = b;
        }
        f.now.set(buf, at);
        return buf.length;
      },
      truncate(n) {
        const b = new Uint8Array(n);
        b.set(f.now.subarray(0, Math.min(n, f.now.length)));
        f.now = b;
      },
      flush() {
        flushes += 1;
      },
      close() {},
    };
  };
  globalThis.navigator ??= {};
  Object.defineProperty(globalThis, "navigator", {
    value: {
      storage: {
        getDirectory: async () => ({
          getFileHandle: async (name) => ({ createSyncAccessHandle: async () => handle(name) }),
        }),
      },
    },
    configurable: true,
  });
}

const fetcher = async (off, n) => ({ bytes: OBJ.slice(off, off + n), total: LEN });

// The plans: runs of one to four pages over the object, a budget of half
// of it, so that the later plans evict.
const plans = [];
for (let p = 0, i = 0; p < PAGES; i++) {
  const n = 1 + (i % 4);
  plans.push([[p * PS, Math.min(n, PAGES - p) * PS]]);
  p += n + (i % 3);
}

const fill = [];
const first = [];
let fillFlushes = 0;
let firstFlushes = 0;
for (let r = 0; r < reps; r++) {
  storage();
  flushes = 0;
  const t0 = performance.now();
  const c = await CachedBytes.open({ name: "t", fetcher, budgetBytes: (PAGES / 2) * PS });
  for (const plan of plans) await c.ensure(plan);
  fill.push(performance.now() - t0);
  fillFlushes = flushes;
  const resident = [...c.slotOf.keys()];
  // The session ends with no close, as a tab does when it is killed: what
  // the reload finds is what the plans' ends wrote.
  const out = new Uint8Array(PS);
  flushes = 0;
  const t1 = performance.now();
  const c2 = await CachedBytes.open({ name: "t", fetcher, budgetBytes: (PAGES / 2) * PS });
  for (const p of resident) {
    await c2.ensure([[p * PS, PS]]);
    c2.readInto(p * PS, out);
  }
  first.push(performance.now() - t1);
  firstFlushes = flushes;
  if (c2.stats.fetchCalls !== 0) throw new Error("the reloaded session fetched");
  c2.close();
}
const med = (a) => a.slice().sort((x, y) => x - y)[a.length >> 1];
console.log(
  `fill ${med(fill).toFixed(2)} ms, ${fillFlushes} flushes over ${plans.length} plans; ` +
    `first reads ${med(first).toFixed(2)} ms, ${firstFlushes} flushes (${reps} reps, ${mod})`,
);
