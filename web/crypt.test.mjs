// `crypt.mjs` against the envelope on record.
//
//   node web/crypt.test.mjs
//
// `tests/data/crypt-v2.bin` is an envelope the Rust writer made, and
// `tests/crypt.rs` requires the writer to make exactly those bytes still.
// This requires the browser's reader to read it, checked here whole: the
// layout is written down twice, once in each language, and the file is what
// both are held to. It runs under Node because the reader is WebCrypto and
// plain modules, and Node has both; `scripts/check.sh wasm` runs it.
//
// It ends in one line, `crypt.mjs: N checks passed`, and exits non-zero on
// the first check that fails.

import { readFileSync } from "node:fs";
import { decryptingFetcher, decryptObject, importKey, parseHeader } from "./crypt.mjs";

let checks = 0;
function check(ok, what) {
  if (!ok) {
    console.error(`crypt.mjs: FAILED: ${what}`);
    process.exit(1);
  }
  checks += 1;
}
const same = (a, b) => a.length === b.length && a.every((x, i) => x === b[i]);
async function rejects(promise, what, saying = /./) {
  let threw = null;
  try {
    await promise;
  } catch (e) {
    threw = e;
  }
  check(
    threw !== null && threw.name === "SupdbEncrypted" && saying.test(threw.message),
    `${what}: ${threw ?? "no error"}`,
  );
}
function throws(f, what, saying) {
  return rejects(new Promise((resolve) => resolve(f())), what, saying);
}

// A fetcher over bytes in memory that remembers what it was asked for. It
// clamps a request past its end, as a ranged GET does.
function memory(bytes) {
  const log = [];
  const fetcher = async (off, len) => {
    log.push([off, len]);
    return { bytes: bytes.subarray(off, Math.min(off + len, bytes.length)), total: bytes.length };
  };
  return { fetcher, log };
}

// What the record holds, as `tests/crypt.rs` has it.
const record = () => new Uint8Array(readFileSync(new URL("../tests/data/crypt-v2.bin", import.meta.url)));
const plain = Uint8Array.from({ length: 1200 }, (_, i) => (i * 7 + Math.floor(i / 251)) & 0xff);
const rawKey = Uint8Array.from({ length: 32 }, (_, i) => i);
const key = await importKey(rawKey);
// The record's geometry: a stored chunk, the plaintext in one, a tag, the
// header, and where the chunks start.
const [S, T, H, D] = [512, 16, 48, 4096];
const C = S - T;
// What the record is bound to.
const CONTEXT = "supdb record v2";

// The checks the record is held to, `o` the options its reader takes.
async function suite(stored, o) {

  // The header.
  const h = parseHeader(stored);
  check(h.version === 2, "the record's version");
  check(h.chunkShift === 9 && h.chunk === S && h.per === C && h.plainLen === 1200, "header geometry");
  check(h.chunks === 3 && h.storedLen === stored.length, "three chunks, and the stored length");
  check(stored.length === D + 1200 + 3 * T, "the header's page, the plaintext and three tags");
  check(h.keyId === 0x0102030405060708n, "key id");
  check(same(h.id, Uint8Array.from({ length: 16 }, (_, i) => 0xa0 + i)), "object id");

  // A header this reader does not read is refused by name, before any tag is
  // asked: each field on its own, in a header otherwise the record's.
  {
    const with_ = (at, v) => {
      const b = stored.slice(0, H);
      new DataView(b.buffer).setUint32(at, v, true);
      return b;
    };
    await throws(() => parseHeader(with_(0, 0x64707574)), "another magic", /magic/);
    await throws(() => parseHeader(with_(8, 3)), "a later version", /of version 3; this reader reads version 2/);
    await throws(() => parseHeader(with_(8, 1)), "the version before", /of version 1; this reader reads version 2/);
    await throws(() => parseHeader(with_(8, 0)), "version 0", /of version 0; this reader reads version 2/);
    await throws(() => parseHeader(with_(12, 8)), "a chunk too small", /chunk shift is 8/);
    await throws(() => parseHeader(with_(12, 25)), "a chunk too large", /chunk shift is 25/);
    await throws(() => parseHeader(with_(20, 1 << 21)), "a length past a number", /too long/);
    await throws(() => parseHeader(stored.subarray(0, H - 1)), "a byte short of a header", /too short/);
    const largest = parseHeader(with_(12, 24));
    check(largest.chunk === 1 << 24 && largest.per === (1 << 24) - T, "the largest chunk parses");
  }

  // The whole object.
  check(same(await decryptObject(stored, key, o), plain), "the record decrypts to its plaintext");
  check(same(await decryptObject(stored.buffer, key, o), plain), "from an ArrayBuffer too");

  // Ranges: the plaintext asked for, and the stored bytes fetched for it.
  {
    const { fetcher, log } = memory(stored);
    const f = decryptingFetcher(fetcher, key, o);
    // The first call carries the header: one request, from the object's first
    // byte through the chunks the call wants, and none for the header alone.
    const first = await f(0, 600);
    check(same(first.bytes, plain.subarray(0, 600)) && first.total === 1200, "the first call's plaintext");
    check(log.length === 1 && log[0][0] === 0, `the open in the first call's request: ${log}`);
    check(log[0][1] === D + 4096, `the header's page and a chunk of the usual size: ${log[0][1]}`);
    const cases = [
      // plaintext off, len, then the stored range the whole chunks lie in
      [0, C, D, S],
      [C - 1, 2, D, 2 * S],
      [600, 10, D + S, S],
      [2 * C, 208, D + 2 * S, 208 + T],
      [0, 1200, D, 1200 + 3 * T],
      [1199, 1, D + 2 * S, 208 + T],
    ];
    for (const [off, len, at, want] of cases) {
      const r = await f(off, len);
      check(same(r.bytes, plain.subarray(off, off + len)), `plaintext ${off}+${len}`);
      check(r.total === 1200, `total is the plaintext's length at ${off}+${len}`);
      const asked = log.at(-1);
      check(asked[0] === at && asked[1] === want, `stored range for ${off}+${len}: ${asked}`);
    }
    check(log.length === cases.length + 1, `one request a call: ${log.length}`);

    // A request past the end is clamped, as a ranged GET is: the cache's
    // first fetch is a whole page of an object it has not sized yet.
    const over = await f(1000, 65536);
    check(same(over.bytes, plain.subarray(1000)) && over.total === 1200, "clamped to the plaintext");
    const none = await f(1200, 10);
    check(none.bytes.length === 0 && none.total === 1200, "nothing past the end");
  }

  // A first call that is the cache's, a whole page of an object smaller than
  // one: still one request, and the whole plaintext.
  {
    const { fetcher, log } = memory(stored);
    const r = await decryptingFetcher(fetcher, key, o)(0, 65536);
    check(same(r.bytes, plain) && r.total === 1200 && log.length === 1, `a page asked of a small object: ${log}`);
  }

  // A first call that is not at the start asks for the header's page, then
  // for what it wants.
  {
    const { fetcher, log } = memory(stored);
    const f = decryptingFetcher(fetcher, key, o);
    check(same((await f(600, 10)).bytes, plain.subarray(600, 610)), "a first call past the start");
    check(log.length === 2 && log[0][0] === 0 && log[0][1] === D + T, `the header's page first: ${log}`);
    check(log[1][0] === D + S && log[1][1] === S, `then the chunk: ${log}`);
  }

  // A key chosen from the header.
  {
    let seen = null;
    const f = decryptingFetcher(
      memory(stored).fetcher,
      async (hdr) => {
        seen = hdr;
        return key;
      },
      o,
    );
    check(same((await f(3, 5)).bytes, plain.subarray(3, 8)), "a key from a function");
    check(seen.keyId === 0x0102030405060708n, "the function sees the header");
  }

  // Every byte of the stored object, changed, is refused: by the header's
  // checks, by the zeroes after it or by a tag, and never read as something
  // else.
  for (let at = 0; at < stored.length; at++) {
    const bad = stored.slice();
    bad[at] ^= 0x01;
    await rejects(decryptObject(bad, key, o), `byte ${at} changed and read`);
  }
  {
    const bad = stored.slice();
    bad[H + 100] = 1;
    await rejects(decryptObject(bad, key, o), "a byte after the header", /other than zeroes/);
  }

  // A changed byte in one chunk fails a read of that chunk and of no other.
  {
    const bad = stored.slice();
    bad[D + S + 5] ^= 0x80;
    const f = decryptingFetcher(memory(bad).fetcher, key, o);
    check(same((await f(0, C)).bytes, plain.subarray(0, C)), "the chunk before is untouched");
    await rejects(f(600, 4), "the changed chunk", /chunk 1 /);
    await rejects(f(0, 1200), "a range over the changed chunk");
    check(same((await f(2 * C, 100)).bytes, plain.subarray(2 * C, 2 * C + 100)), "the chunk after is untouched");
  }

  // Two chunks in each other's place.
  {
    const bad = stored.slice();
    bad.set(stored.subarray(D + S, D + 2 * S), D);
    bad.set(stored.subarray(D, D + S), D + S);
    const f = decryptingFetcher(memory(bad).fetcher, key, o);
    await rejects(f(0, 10), "a chunk in the first's place");
    await rejects(f(600, 10), "a chunk in the second's place");
  }

  // Cut short, grown, the wrong key, not an envelope.
  await rejects(decryptObject(stored.subarray(0, stored.length - 1), key, o), "a byte short", /cut short/);
  await rejects(decryptObject(stored.subarray(0, D + S), key, o), "two chunks short", /cut short/);
  await rejects(decryptObject(stored.subarray(0, 40), key, o), "less than a header", /too short/);
  await rejects(decryptObject(Uint8Array.from([...stored, 0]), key, o), "a byte long", /grown/);
  {
    const other = rawKey.slice();
    other[31] ^= 1;
    await rejects(decryptObject(stored, await importKey(other), o), "the wrong key", /failed its check/);
    await rejects(decryptObject(new Uint8Array(8192), key, o), "zeroes", /magic/);
    // A chunk short with the header's length rewritten to agree.
    const cut = stored.slice(0, D + 2 * S);
    new DataView(cut.buffer).setUint32(16, 2 * C, true);
    check(parseHeader(cut).storedLen === cut.length, "the rewritten header agrees with the length");
    await rejects(decryptObject(cut, key, o), "a chunk short under a rewritten header", /failed its check/);
  }

  // A fetcher that answers short, or about another object, is refused.
  {
    const { fetcher } = memory(stored);
    const short = async (off, len) => {
      const r = await fetcher(off, len);
      return off === 0 ? r : { bytes: r.bytes.subarray(0, r.bytes.length - 1), total: r.total };
    };
    const f = decryptingFetcher(short, key, o);
    await f(0, 10);
    await rejects(f(600, 10), "a short answer", /asked 512 stored bytes at 4608/);
    const lying = async (off, len) => ({ ...(await fetcher(off, len)), total: stored.length + S });
    await rejects(decryptingFetcher(lying, key, o)(0, 10), "a total that is not the header's", /cut short, or grown/);
    // An open answered with less than the header's page.
    const stub = async (off, len) => ({ bytes: stored.subarray(off, Math.min(off + len, 100)), total: stored.length });
    await rejects(decryptingFetcher(stub, key, o)(0, 10), "a header's page cut short", /other than zeroes/);
  }

  // An object of no bytes is a header's page and one tag, and the tag is asked
  // for: a header alone cannot say "empty". Made here, since the record is not
  // one.
  {
    const writing = await crypto.subtle.importKey("raw", rawKey, { name: "AES-GCM" }, false, ["encrypt"]);
    const header = stored.slice(0, H);
    new DataView(header.buffer).setUint32(16, 0, true); // plaintext length: none
    // The nonce and what the tag covers, stated here a second time.
    const id = header.subarray(24, 40);
    const iv = new Uint8Array(12);
    iv.set(new Uint8Array(await crypto.subtle.digest("SHA-256", id)).subarray(0, 8));
    const ctx = new TextEncoder().encode(o.context ?? "");
    const additionalData = new Uint8Array(H + ctx.length);
    additionalData.set(header);
    additionalData.set(ctx, H);
    const tag = new Uint8Array(
      await crypto.subtle.encrypt({ name: "AES-GCM", iv, additionalData }, writing, new Uint8Array(0)),
    );
    const empty = new Uint8Array(D + T);
    empty.set(header);
    empty.set(tag, D);
    check(tag.length === T && parseHeader(empty).storedLen === empty.length, "an empty envelope's shape");
    check((await decryptObject(empty, key, o)).length === 0, "an empty envelope reads as no bytes");
    const { fetcher, log } = memory(empty);
    const none = await decryptingFetcher(fetcher, key, o)(0, 4096);
    check(none.bytes.length === 0 && none.total === 0, "and fetches as none");
    check(log.length === 1, "in the one request");
    const forged = empty.slice();
    forged[D + 3] ^= 1;
    await rejects(decryptObject(forged, key, o), "an empty envelope nobody with the key made", /failed its check/);
    await rejects(decryptingFetcher(memory(forged).fetcher, key, o)(0, 0), "asked for nothing", /failed its check/);
  }

  // A failed open is asked again, not remembered.
  {
    let fail = true;
    const { fetcher } = memory(stored);
    const flaky = async (off, len) => {
      if (fail) throw new Error("network");
      return fetcher(off, len);
    };
    const f = decryptingFetcher(flaky, key, o);
    let threw = false;
    await f(0, 10).catch(() => (threw = true));
    fail = false;
    check(threw && same((await f(0, 10)).bytes, plain.subarray(0, 10)), "the open is retried");
  }
}

await suite(record(), { context: CONTEXT });

// A header handed as a view into a larger buffer -- a Node Buffer's slice,
// a subarray -- reads as the bytes it shows, not as the buffer's start.
{
  const v2 = record();
  const big = new Uint8Array(v2.length + 100);
  big.set(v2, 100);
  const view = Buffer.from(big.buffer, 100, v2.length);
  const h = parseHeader(view);
  check(h.version === 2 && h.plainLen === 1200 && h.chunkShift === 9, `a header in a view at an offset: ${h.version} ${h.plainLen}`);
  check(same(h.bytes, v2.subarray(0, 48)), "its bytes, the header's");
  check(same(await decryptObject(view, key, { context: CONTEXT }), plain), "and the object through the view");
}

// The record is read under its context and no other, given as a string or
// as bytes; under the number of the version before, which nothing reads, it
// is refused by the version, whatever the context, by each reader.
{
  const v2 = record();
  const bytes = new TextEncoder().encode(CONTEXT);
  check(same(await decryptObject(v2, key, { context: bytes }), plain), "a context given as bytes");
  for (const other of [undefined, "", "supdb record v1", `${CONTEXT}\0`, "supdb record v"]) {
    await rejects(decryptObject(v2, key, { context: other }), `version 2 under ${JSON.stringify(other)}`, /failed its check/);
  }
  const v1 = record();
  new DataView(v1.buffer).setUint32(8, 1, true);
  for (const context of [undefined, CONTEXT]) {
    const what = `version 1 under ${JSON.stringify(context)}`;
    await rejects(decryptObject(v1, key, { context }), what, /of version 1; this reader reads version 2/);
    await rejects(decryptingFetcher(memory(v1).fetcher, key, { context })(0, 10), `${what}, fetched`, /of version 1; this reader reads version 2/);
  }
}

// The worker takes the context in its open, and hands it to the decrypter:
// the record under its context decrypts, and what the module then makes of
// bytes that are no segment is its own refusal; under none, the decrypter's.
// Its `self` and `fetch` stood in for, as Node has neither of a worker's.
{
  const posted = [];
  globalThis.self = { postMessage: (m) => posted.push(m) };
  const served = {
    wasm: readFileSync(new URL("./supdb.wasm", import.meta.url)),
    object: record(),
  };
  globalThis.fetch = async (url) => {
    const b = served[url];
    return { ok: true, arrayBuffer: async () => b.buffer.slice(b.byteOffset, b.byteOffset + b.length) };
  };
  await import("./worker.mjs");
  const opened = async (context) => {
    const args = { wasmUrl: "wasm", indexUrl: "object", source: "memory", key: rawKey, context };
    await self.onmessage({ data: { id: posted.length, op: "open", args } });
    return posted.at(-1).error ?? "opened";
  };
  const none = await opened(undefined);
  check(/failed its check/.test(none), `the worker without the record's context: ${none}`);
  const named = await opened(CONTEXT);
  check(!/failed its check|SupdbEncrypted/.test(named), `the worker under the record's context: ${named}`);
}

console.log(`crypt.mjs: ${checks} checks passed`);
