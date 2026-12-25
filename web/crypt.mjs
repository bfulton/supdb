// An encrypted object, decrypted where it is fetched.
//
// `src/crypt.rs` defines the envelope: a 48-byte header and zeroes to 4096,
// then the plaintext in chunks, each encrypted on its own with a 16-byte tag
// after it, a chunk and its tag together a power of two of stored bytes. This
// file reads that envelope with WebCrypto's AES-GCM, as a wrapper around the
// fetcher every byte source here already takes:
//
//   const key = await importKey(rawKeyBytes);
//   const cache = await CachedBytes.open({
//     name,
//     fetcher: decryptingFetcher(httpRangeFetcher(url), key),
//     budgetBytes,
//   });
//
// The wrapper speaks plaintext offsets to its caller and stored offsets to
// the fetcher under it, so the cache, the module and every plan the module
// makes are unchanged: a plan's ranges are plaintext ranges, and the wrapper
// fetches the whole chunks they lie in. Nothing in the wasm module knows the
// object was encrypted, and the module carries no cipher.
//
// It costs an open no round trip. The header rides in the first request where
// that asks for the object from its first byte, as an open's does, through
// what the caller wanted (sized for the chunk the writer makes by default),
// and every request after is one request, as it was. A session that resumes a
// cache asks for no first byte: its first missing page costs a request for
// the header ahead of its own. A chunk is decrypted once,
// where it is fetched, and what the cache holds after is plaintext it reads
// at its own speed.
//
// What follows from that: the cache's pages in OPFS, and an object
// downloaded whole, are plaintext in the origin's private storage. The
// envelope protects the object in the bucket, at the CDN and on the wire; a
// client that holds the key holds the data.
//
// Every byte handed up was verified first. A chunk whose tag does not match
// rejects the fetch, so an `ensure` over a changed object throws and the
// read after it never runs: no changed byte reaches the cache.
//
// ## Which object
//
// An envelope is bound to a context the writer names it by and does not
// store (`encrypt_for`): its path, its URL. Every chunk's tag covers it, so
// a reader that names the object it expects (`{ context }`) refuses another
// object's envelope under the same key, served whole in its place.
//
// ## The layout, in two places
//
// The header's layout, the nonce and what a tag covers are written down here
// and in `src/crypt.rs`. A stored envelope, `tests/data/crypt-v2.bin`, holds
// both to one answer: the Rust tests require `encrypt_with_id` to write
// exactly its bytes and the readers to read them, and `web/crypt.test.mjs`
// requires this file to read them.

const HEADER = 48;
const DATA = 4096;
const TAG = 16;
// The version read, which is the one written: its nonce is the first eight
// bytes of the id's SHA-256 and its tag covers the header and the context.
const VERSION = 2;
const MIN_CHUNK_SHIFT = 9;
const MAX_CHUNK_SHIFT = 24;
// The chunk the writer makes unless told otherwise. Only the size of the
// first request is drawn from it: an object of larger chunks reads the same
// and costs that request's shortfall as one request more.
const USUAL_CHUNK = 4096;
const MAGIC = [0x73, 0x75, 0x70, 0x64, 0x62, 0x41, 0x45, 0x00]; // "supdbAE\0"

function refused(msg) {
  const e = new Error(`supdb: ${msg}`);
  e.name = "SupdbEncrypted";
  return e;
}

/// The header the first 48 bytes of a stored object hold:
/// `{ version, chunkShift, chunk, per, plainLen, id, keyId, chunks, storedLen,
/// bytes }`.
/// `chunk` is a chunk's stored bytes and `per` the plaintext in one, the
/// chunk less its tag. `bytes` is the header as stored, which every chunk's
/// tag covers; `keyId` is a BigInt, the caller's word for which key the
/// object is under.
export function parseHeader(u8) {
  if (u8.length < HEADER) throw refused("too short to be an encrypted object");
  // A copy, whatever `u8` is: a Node Buffer's `slice` is a view into the
  // buffer it came from, and a DataView over a view's `buffer` reads from
  // that buffer's start.
  const bytes = Uint8Array.prototype.slice.call(u8, 0, HEADER);
  if (MAGIC.some((b, i) => bytes[i] !== b)) {
    throw refused("not an encrypted object: the magic does not match");
  }
  const dv = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const version = dv.getUint32(8, true);
  if (version !== VERSION) {
    throw refused(`an encrypted object of version ${version}; this reader reads version ${VERSION}`);
  }
  const chunkShift = dv.getUint32(12, true);
  if (chunkShift < MIN_CHUNK_SHIFT || chunkShift > MAX_CHUNK_SHIFT) {
    throw refused(`an encrypted object's chunk shift is ${chunkShift}`);
  }
  // A length as a number: exact below 2^53, and the reader this feeds
  // refuses an object of 4 GiB or more on its own.
  const lenHi = dv.getUint32(20, true);
  if (lenHi >= 1 << 21) throw refused("an encrypted object too long for this reader");
  const plainLen = lenHi * 0x100000000 + dv.getUint32(16, true);
  const chunk = 2 ** chunkShift;
  const per = chunk - TAG;
  const chunks = Math.max(1, Math.ceil(plainLen / per));
  if (chunks > 0x100000000) throw refused("an encrypted object with more chunks than its nonce counts");
  return {
    version,
    chunkShift,
    chunk,
    per,
    plainLen,
    id: bytes.slice(24, 40),
    keyId: dv.getBigUint64(40, true),
    chunks,
    storedLen: DATA + plainLen + chunks * TAG,
    bytes,
  };
}

/// A raw AES key (16 or 32 bytes) as a WebCrypto key that can only decrypt
/// and cannot be read back out.
export function importKey(raw) {
  return crypto.subtle.importKey("raw", raw, { name: "AES-GCM" }, false, ["decrypt"]);
}

const storedOff = (h, i) => DATA + i * h.chunk;
const chunkPlainLen = (h, i) => Math.min(h.per, h.plainLen - i * h.per);

/// A context as bytes: a Uint8Array as it is, a string as its UTF-8.
function contextBytes(context) {
  if (context === undefined || context === null) return new Uint8Array(0);
  if (typeof context === "string") return new TextEncoder().encode(context);
  if (context instanceof Uint8Array) return context;
  throw new TypeError("an envelope's context is a string or a Uint8Array");
}

/// What every chunk of the object `h` heads shares: the nonce's first eight
/// bytes and what the tag covers beside the chunk.
async function sealing(h, context) {
  const ctx = contextBytes(context);
  const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", h.id));
  const aad = new Uint8Array(HEADER + ctx.length);
  aad.set(h.bytes);
  aad.set(ctx, HEADER);
  return { prefix: digest.subarray(0, 8), aad };
}

/// Verify and decrypt chunk `i` from its stored bytes, ciphertext then tag.
async function openChunk(s, key, i, stored) {
  const iv = new Uint8Array(12);
  iv.set(s.prefix);
  new DataView(iv.buffer).setUint32(8, i, true);
  try {
    return new Uint8Array(
      await crypto.subtle.decrypt(
        { name: "AES-GCM", iv, additionalData: s.aad, tagLength: 8 * TAG },
        key,
        stored,
      ),
    );
  } catch {
    throw refused(
      `chunk ${i} of an encrypted object failed its check: the key is wrong, the object was changed, or it is another object than the one named`,
    );
  }
}

/// A fetcher of an object's plaintext, over a fetcher of its stored bytes.
///
/// Both are `(offset, length) -> { bytes, total, version }`, as the cache
/// takes one (`httpRangeFetcher`). `key` is a CryptoKey for
/// AES-GCM, or a function from the parsed header to one (or to a promise of
/// one), for a caller that keeps several keys or derives one per object from
/// the header's `id`. `context`, a string or bytes, is the name the writer
/// bound the object to (`encrypt_for`): given, another object's envelope
/// under the same key is refused at its first chunk.
///
/// The first call's request starts at the object's first byte and runs
/// through what that call wants, so the header costs no request of its own
/// when the first call is at the plaintext's start, as an open's is; the
/// fetcher under it must clamp a request past the object's end, as a ranged
/// GET does and as the cache's own first fetch already relies on. A request
/// to this fetcher is clamped to the plaintext the same way, and answers
/// with the plaintext's length as `total` and the version `fetcher` gave the
/// object, if any. An object replaced since its header was read, by one of
/// another length or version, is `SupdbCacheStale`, which a cache over this
/// fetcher drops itself for.
export function decryptingFetcher(fetcher, key, { context } = {}) {
  let opened = null;
  const open = async (len) => {
    // The header's page and the whole chunks the first `len` plaintext
    // bytes lie in, at the usual chunk; with nothing wanted at the start,
    // the page and a tag, which is the least an object can be.
    const ask = DATA + (len > 0 ? Math.ceil(len / (USUAL_CHUNK - TAG)) * USUAL_CHUNK : TAG);
    const r = await fetcher(0, ask);
    const h = parseHeader(r.bytes);
    if (r.total !== h.storedLen) {
      throw refused(
        `an encrypted object of ${r.total} bytes whose header describes ${h.storedLen}: cut short, or grown`,
      );
    }
    // No tag covers the zeroes after the header, so they are looked at.
    if (r.bytes.length < DATA || r.bytes.subarray(HEADER, DATA).some((b) => b !== 0)) {
      throw refused("an encrypted object with something other than zeroes after its header");
    }
    const s = await sealing(h, context);
    return { h, s, k: typeof key === "function" ? await key(h) : key, head: r.bytes, version: r.version };
  };
  return async (off, len) => {
    // A failed open is not remembered: the next call asks again.
    opened ??= open(off === 0 ? len : 0).catch((e) => {
      opened = null;
      throw e;
    });
    const o = await opened;
    const { h, s, k } = o;
    const end = Math.min(off + len, h.plainLen);
    // Nothing asked, or nothing there: the first chunk is still verified,
    // since `total` is the header's word and a tag is what makes it true.
    const [first, last] = end > off ? [Math.floor(off / h.per), Math.floor((end - 1) / h.per)] : [0, 0];
    const at = storedOff(h, first);
    const want = storedOff(h, last) + chunkPlainLen(h, last) + TAG - at;
    let stored;
    if (o.head && at + want <= o.head.length) {
      stored = o.head.subarray(at, at + want);
    } else {
      const r = await fetcher(at, want);
      // Another object's answer. Its header is another too, so the next call
      // asks for one.
      const other = r.version != null && o.version != null && r.version !== o.version;
      if (r.total !== h.storedLen || other) {
        opened = null;
        const now = other
          ? `version ${r.version}, not ${o.version} (servers that give one object several ETags ` +
            `need a fetcher with versions: false)`
          : `one of ${r.total ?? "another length"}`;
        const e = new Error(
          `supdb: an encrypted object of ${h.storedLen} stored bytes now answers as ${now}`,
        );
        e.name = "SupdbCacheStale";
        throw e;
      }
      // A short answer would fail its last chunk's tag anyway; said here,
      // it is the fetcher's fault by name and not the key's.
      if (r.bytes.length < want) {
        throw refused(`asked ${want} stored bytes at ${at} of ${h.storedLen}, got ${r.bytes.length}`);
      }
      stored = r.bytes;
    }
    // The open's answer served the call that made it, and is let go.
    o.head = null;
    const parts = await Promise.all(
      Array.from({ length: last - first + 1 }, (_, n) => {
        const i = first + n;
        const lo = storedOff(h, i) - at;
        return openChunk(s, k, i, stored.subarray(lo, lo + chunkPlainLen(h, i) + TAG));
      }),
    );
    if (end <= off) return { bytes: new Uint8Array(0), total: h.plainLen, version: o.version };
    const out = new Uint8Array(end - off);
    let done = 0;
    for (let n = 0; n < parts.length; n++) {
      const base = (first + n) * h.per;
      const lo = Math.max(off, base) - base;
      const hi = Math.min(end, base + parts[n].length) - base;
      out.set(parts[n].subarray(lo, hi), done);
      done += hi - lo;
    }
    return { bytes: out, total: h.plainLen, version: o.version };
  };
}

/// A whole stored object, already in memory, as its plaintext: for
/// `openMemory`, and for an object downloaded whole into OPFS. `options` as
/// `decryptingFetcher` takes them.
export async function decryptObject(stored, key, options = {}) {
  const u8 = stored instanceof Uint8Array ? stored : new Uint8Array(stored);
  const whole = async (off, len) => ({
    bytes: u8.subarray(off, Math.min(off + len, u8.length)),
    total: u8.length,
  });
  // Asked for all of it: the header says how much that is.
  return (await decryptingFetcher(whole, key, options)(0, u8.length)).bytes;
}
