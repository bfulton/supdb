# The browser reader

A supdb reader that runs in a browser, over an immutable segment fetched
from object storage. It reads and never writes.

```sh
sh web/build.sh        # build the module and the floor, print their sizes
```

| path | what |
|---|---|
| `supdb.mjs` | the library: three byte sources, one synchronous API |
| `cache.mjs` | the caching byte source over ranged HTTP: budget, pages, eviction |
| `s3.mjs` | a minimal SigV4 range fetcher, the S3 adapter for `cache.mjs` |
| `crypt.mjs` | reads an encrypted object: a fetcher that decrypts, over any fetcher |
| `worker.mjs` | the Web Worker the reader runs in |
| `crypt.test.mjs` | holds `crypt.mjs` to the envelope the Rust writer is held to; runs under Node |
| `cache.test.mjs` | holds `cache.mjs` to its contract over a worker killed at every storage call, and a machine that fails there losing what no flush covered; runs under Node |
| `fixture.test.mjs` | holds the reader to the segments of the stores under `tests/data/v4`, as the engine's reader lists them; runs under Node |
| `reader.test.mjs` | holds `supdb.mjs` and `worker.mjs` to what they make of a caller's arguments, a full cache and a failure; runs under Node |
| `hostile.test.mjs` | holds every open to the damaged segments `tests/hostile.rs` builds: refused, read as written, or an error thrown, never a trap; runs under Node |
| `forged.test.mjs` | holds every open to segments whose bytes were changed and whose checksums match, over a module built for it: no trap, no read past the object, one answer whole and by range; runs under Node |
| `cache.time.mjs` | times a plan's fill and a reloaded session's first reads, and counts their flushes; runs under Node |
| `build.sh` | builds the module and the floor, and prints their sizes |
| `build-red.sh` | holds `build.sh` to failing where a build left no module |
| `floor/` | an empty cdylib with the same std surface: the size control |

## From a store to a page

The reader opens one segment, and a store is several files. Publish a store,
or a range of it, as a segment written from a cursor, whose every record is
of one state of the store:

```rust,no_run
use supdb::{Db, SegmentOptions, SegmentWriter};

fn publish(db: &Db, path: &std::path::Path) -> supdb::Result<()> {
    let mut w = SegmentWriter::create(path, &SegmentOptions::default())?;
    w.set_inline_max(256); // short values lie in the index and cost no fetch
    let mut last: Option<Vec<u8>> = None;
    let mut records = db.cursor(b"", usize::MAX);
    while let Some((key, value)) = records.next_value()? {
        if last.as_deref() != Some(key) {
            if last.is_some() {
                w.end()?;
            }
            w.begin(key)?;
            last = Some(key.to_vec());
        }
        w.value(value);
    }
    if last.is_some() {
        w.end()?;
    }
    w.finish(1)
}
```

Serve the file and `web/supdb.wasm`. In a module of the page's, or of a
worker, an object small enough to hold in memory is then:

```js
import { openMemory } from "./supdb.mjs";

const bytes = async (url) => {
  const res = await fetch(url);
  if (!res.ok) throw new Error(`${url} answered ${res.status}`);
  return res.arrayBuffer();
};
const reader = await openMemory(await bytes("supdb.wasm"), await bytes("day.sup"));
reader.count("term");                   // how many values
reader.lookup("term");                  // the values, each a Uint8Array
reader.scanCounts("te", 100);           // up to 100 keys from "te" on, with counts
reader.close();
```

## The calls

A key is a string, taken as UTF-8, or a `Uint8Array`.

| open | the object is |
|---|---|
| `openMemory(wasm, bytes)` | held in memory |
| `openSyncHandle(wasm, handle)` | a file in OPFS, as `fetchIntoOpfs(url, name)` downloads one; in a worker |
| `openCached(wasm, cache)` | read by range through a `CachedBytes`; in a worker |
| `openSparse(wasm, cache, { probe, directory })` | the same, its key index by range too |

`wasm` is the module's bytes, as an `ArrayBuffer` or a `Uint8Array`, a
compiled `WebAssembly.Module`, or the `Response` that carries the module.

| `SupdbReader`, of the first three | answers |
|---|---|
| `lookup(key)` | the key's values in append order, each a `Uint8Array`; `[]` for a key not there |
| `readConcat(key)` | `{ count, bytes }`, the values back to back |
| `count(key)` | the number of values |
| `countFixed(key, width)` | the same where every value is `width` bytes, else `null` |
| `storedBytes(key)` | the bytes the key's values take in the segment |
| `scanCounts(from, limit)` | `[{ key, keyBytes, count }]` in key order, `limit` of them or `Infinity` |
| `scanCountsFixed(from, limit, width)` | the same by `countFixed` |
| `ensure(keys)` | a promise: once it resolves, reads of these keys fetch nothing |
| `planRanges(keys)` | `[[offset, length]]`, what `ensure` fetches |

| `SparseReader`, of `openSparse` | answers |
|---|---|
| `ensureDict(lo, hi)` | a promise: the keys from `lo` up to `hi`, `null` for no end, can be walked |
| `dictCounts(lo, hi)` | `[{ key, keyBytes, count }]` of them |
| `ensureDictValues(lo, hi)` | a promise: their values can be read |
| `dictReadConcat(key)` | `{ count, bytes }` for a key in an ensured range |

Both have `keys`, `indexBytes`, `generation` and `close()`. A generation past
2^53, which a number does not hold, is an error.

A failure throws an `Error`. One of the module's has a `kind`, the library's
(`supdb::ErrorKind`): `Damaged` for bytes that fail a check, `Unsupported` for
a segment of a format this module does not read, as a newer release writes
one, `Refused` for a wrong call, `Io` for a read the source refused or an answer longer than the
module has memory for, after which the reader answers on. The rest tell themselves
apart by `name`: `SupdbCacheMiss` is a read `ensure` did not cover,
`SupdbCacheBudget` a plan larger than the cache, `SupdbCacheStale` an object
replaced under it, `SupdbInUse` a name open already, and `SupdbEncrypted` an encrypted object that does not
open or check.

## The one decision everything else follows from

`flatindex::lookup` returns a borrow into the index section, and a borrow
cannot live across an `await`. So the byte source under the reader is
synchronous, and the `await` lives in JavaScript.

A browser fetch is asynchronous. The simplest reader downloads the object
once into the Origin Private File System (OPFS), and every read after goes
through `FileSystemSyncAccessHandle.read(buf, {at})`, which is synchronous.
Sync access handles exist only inside a Web Worker, so the reader runs in
`worker.mjs`.

A message to it is `{ id, op, args }` and its answer `{ id, ok }`, or
`{ id, error, name, message, kind }` for a failure. The fields of `open`:

| field | is |
|---|---|
| `wasmUrl`, `indexUrl` | the module and the object |
| `source` | `"memory"`, `"cached"`, `"sparse"`, or a download into OPFS where it is another |
| `name` | what OPFS keeps the object under: a string, asked for by every source but `"memory"` |
| `budgetBytes` | the cache's budget, for `"cached"` and `"sparse"` |
| `pageSize` | the cache's page, 65536 where it is left out |
| `probeBytes`, `directory` | `openSparse`'s `probe` and `directory` |
| `key`, `context` | of an encrypted object (below) |
| `versions` | `httpRangeFetcher`'s |
| `integrity` | the module's hash |

The calls above are operations by their names, with their arguments by name;
`lookup` answers each value as an array of numbers. `remove` takes a `name` out
of the origin's storage. A row of a listing has its key's bytes as `keyBytes`:
look a key up by those, since `key` is its text, which for a key that is not
UTF-8 is not the key.

The worker's `open` message takes an `integrity`, a Subresource Integrity
string such as `sha384-…`, and the platform then refuses a module at
`wasmUrl` that does not hash to it, before any of it is compiled. On a page
of your own, give `fetch` the same option.

Downloading whole holds while an object fits a download budget. Above it,
shard: a writer that seals one immutable object per period turns a large
index into several objects, each under budget, and a query skips any it
can exclude.

## Reading without downloading

Most queries touch a sliver of the object, so the third byte source,
`cache.mjs`, keeps the object in object storage and holds only the parts
queries touch, under a byte budget. The reader stays synchronous because
**a lookup is already a plan**: `lookup` consults the key index and returns
extents, the block table maps extents to byte ranges, and both sections are
resident after open. The module names every byte a query will read before
it reads any, JavaScript fetches those ranges, and the read then runs
synchronously and cannot miss. Nothing inside the module suspends, so it
needs no Asyncify and no JSPI.

Three ABI calls carry the plans. The first answers a number; the answer of the
other two is framed as `u32 n`, then `n` pairs of `u32 off, u32 len`, absolute
file offsets:

- `supdb_open_probe()`: how many leading bytes the open needs first.
- `supdb_open_plan(head, len, object_len)`: the ranges the open will read,
  the probe, the key index and the block table among them. Format knowledge
  stays in Rust, so JavaScript copies no constant of the layout.
  `object_len`, like `supdb_host_len`'s answer, is the object's length as a
  JavaScript number; an object of 4,294,967,295 bytes or more is refused.
- `supdb_ranges(h, keys, len)`: the data ranges a read of these keys will
  touch, deduped and merged. Input is `u32 nkeys`, then per key `u32 klen`
  and the key's bytes.

A data plan names what the read path fetches. For a plain block with
per-chunk checksums, that is the 4 KiB chunks a run spans. For any other
block it is the whole stored block, since verification and decompression
want the enclosing bytes. The design rests on the plan being exactly what a
read touches, so it is asserted, not argued: `tests/ranges.rs` wraps the
byte source in a recorder and requires the merged log of reads to equal the
merged plan.

`cache.mjs` is the byte source. It keeps sparse pages in OPFS, which survive
a reload, a worker killed between any two of its writes, and a machine that
fails losing what no flush covered (`cache.test.mjs`). Its budget is bytes
of a real file, and it evicts by CLOCK. The synchronous read path never
fetches: a read outside what `ensure()` fetched throws `SupdbCacheMiss`,
because a zero-filled miss would answer a different question. Pages are 64
KiB by default, the engine's default block size, so one page usually holds
one block. A range request costs by count, not by size, and `ensure` joins
adjacent missing pages into one request and has up to six in flight. One
`ensure` runs at a time, in the order asked, and what it fetched stays until
the next one starts, in a later task: read what a caller ensured before
awaiting anything else, since a later `ensure` may evict it. A page on the
other side of a `postMessage` cannot, so each read of `worker.mjs` ensures and
reads in one message. A plan that needs more pages at
once than the budget holds throws `SupdbCacheBudget`.

The fetcher is a parameter, `(offset, length) -> {bytes, total, version}`, the
version left out where the source has none. `httpRangeFetcher` covers any server
that honours `Range`, and `s3.mjs` adds SigV4 for S3. Credentials, the bucket
and the object stay with the caller and are never stored. A fetch that never
settles holds every later `ensure` of its cache, so a timeout belongs in the
fetcher.

An object on another origin than the page's needs its server to allow the
request by CORS: `Access-Control-Allow-Origin` for the page,
`Access-Control-Allow-Headers` for `range` and, with `s3.mjs`,
`authorization` and the `x-amz-*` headers, and
`Access-Control-Expose-Headers: Content-Range`, without which the page cannot
read the object's length and the first fetch throws. With `ETag` exposed too,
a cache sees an object replaced by one of the same length at its next fetch,
and throws `SupdbCacheStale`. It fetches only what it does not hold: one
resumed under a reused name answers from the old object's pages until then, so
name a cache after the object's own address and version, kept short, since the
name escaped is a file's name and a browser may limit its length. A presigned
URL is no such name: its signature is another at every signing, so nothing is
resumed and the caches before it stay. An object republished under its name
is met by that error once, in a session that is reading it, and by none at the
next open; the worker's `open` that meets it opens again by itself. Servers that
give the same bytes several `ETag`s, as nginx does for copies written at
several times, need the fetcher's `versions: false`
(`httpRangeFetcher(url, init, { versions: false })`): the bytes are then held
to the object's own checksums alone, and one whole object replaced by another
of its length between two reads is not told as replaced. For a bucket these are
its CORS rule's `AllowedOrigins`, `AllowedHeaders` and `ExposeHeaders`.

A cache holds its two files open until `cache.close()`, which closing the
reader over it does not call, and the platform gives a file's handle once. So a
name is open once in an origin at a time, over all its tabs and workers:
another open of it throws `SupdbInUse`. A page that may stand in two tabs gives
each a name of its own, or reads in one of them. `fetchIntoOpfs` is the same,
until the `close()` of the handle it answers.

What a name keeps stays in the visitor's storage, up to the budget for a cache
and the whole object for a download, until the page takes it out. A page whose
objects have versions removes the one before:

```js
await CachedBytes.remove("https://bucket.example/day-0411.sup"); // whether there was one
await removeFromOpfs(name);             // the same of `fetchIntoOpfs`, from supdb.mjs
```

A segment read over ranged HTTP, from a Web Worker:

```js
import { openCached } from "./supdb.mjs";
import { CachedBytes, httpRangeFetcher } from "./cache.mjs";

const wasm = await (await fetch("supdb.wasm")).arrayBuffer();
const url = "https://bucket.example/day-0412.sup";
const cache = await CachedBytes.open({
  name: url,                            // sparse pages persist in OPFS under this name
  fetcher: httpRangeFetcher(url),
  budgetBytes: 32 << 20,
});
const reader = await openCached(wasm, cache);
const key = new TextEncoder().encode("term");
await reader.ensure([key]);             // fetch the ranges the read will touch
const values = reader.lookup(key);      // then read synchronously, with no miss
reader.close();
cache.close();                          // the name may be opened again
```

Some reads need no data at all. Every extent carries its record count, so
`count` and `scanCounts` are sums over the resident extents, and a browser
ranks a segment's whole term dictionary over ranged HTTP with no fetch after
open. A run of values short enough lives inside its index record
(`Ext::INLINE`), so a `lookup` of such a key is answered from the resident
index and its plan is empty. How short is the publisher's to say: a
`SegmentWriter` keeps every run in a block until `set_inline_max` is called,
and a store's segments inline runs up to `Options::inline_bytes`.

`readConcat(key)` returns a key's values back to back in one buffer, with the
count: one boundary crossing and one copy per key, where `lookup` frames one
view per record. Four-byte postings then read as one `Uint32Array` over the
buffer.

**The premise.** This reader fetches the key index and the block table whole
at open and the data by plan. That is cheap while key cardinality is bounded
by the schema. A trigram or free-text index has a dictionary that grows with
the data, and the sparse reader below plans the index too.

## Reading the dictionary by range

`openSparse(wasm, cache)` never fetches the key index whole. It keeps the
section's 192-byte header and its fence, the sampled keys `seek`
binary-searches, and reaches the directory and the records by plan, as data
is reached by plan above.

A range of the dictionary costs two round trips. `supdb_dict_plan(lo, hi, 1)`
names the directory slice for the fence-bounded ranks, and `(2)` names the
record bytes those entries point at, one contiguous span because writers lay
records out in key order. `SparseReader.ensureDict` does the two awaits, and
`dictCounts` then runs synchronously and cannot miss. Values take the same
shape: the walk hands out each key's extents, `dictRanges` and
`ensureDictValues` plan and fetch what lies behind them, and
`dictReadConcat(key)` reads one key's values. The module refuses the
point-read calls on a sparse reader and the range calls on a whole one, so
neither answers empty for a question it cannot see.

The plans are exact on recorded reads: `tests/dict.rs` checks 135 ranges per
index shape against the whole reader and holds every read to the plans
before it. Over ranged HTTP a range fetches exactly the pages its plans name
that nothing before made resident.

A segment's key index carries a checksum row: one CRC32C per piece, a piece
being the section's intersection with one 16 KiB page of the file. The whole
reader verifies every piece at open. The sparse reader fetches the row at
open, rounds every plan out to pieces, and verifies a piece each time a plan's
bytes are used, so a damaged directory entry or record is an error, not a
different answer, even over a partial fetch. `tests/dict.rs` holds a walk's
reads equal to its plans. A section that names no row is refused as damaged.

A sparse reader's plans are a few kilobytes and its pages are where its
bytes go, so the worker's `open` takes a `pageSize`. At 16 KiB a
cache page is a checksum piece, and the host fetches exactly the pieces it
verifies. `ensure` joins adjacent pages into one request, so a block read
costs the same number of requests at either page size.

## An encrypted object

An object can be published as an envelope, written by `supdb::crypt` on the
Rust side: a header in the object's first page, then the file in chunks,
each encrypted and tagged on its own. `crypt.mjs` reads one with WebCrypto's
AES-GCM, as a wrapper around the fetcher:

```js
import { decryptingFetcher, importKey } from "./crypt.mjs";

const cache = await CachedBytes.open({
  name: url,
  fetcher: decryptingFetcher(httpRangeFetcher(url), await importKey(rawAesKey)),
  budgetBytes: 32 << 20,
});
```

The wrapper answers plaintext offsets and asks the fetcher under it for the
whole chunks they lie in, so the cache, the module and every plan stay as
they are, and the module carries no cipher. The worker takes the key as
`key` in its `open` message, raw bytes or a `CryptoKey`, for every source,
and the object's `context` beside it where the writer bound one.
`decryptObject(bytes, key)` does the same for an object already in memory.
`key` may instead be a function of the parsed header, for a caller that
keeps several keys (`keyId`) or derives one per object (`id`).

An object the writer bound to a context (`supdb::crypt::encrypt_for`: its
path, its URL) opens only when the reader names the same one,
`decryptingFetcher(fetcher, key, { context })`. Another object's envelope
under the same key, served at this one's URL, is refused at its first chunk.
Without a context, any envelope under the key reads as the object.

At the default 4 KiB chunk it adds no round trip to an open. The header rides
in the first request, which starts at the object's first byte and runs through
what the open's first fetch wanted, and every later fetch is one request for one
contiguous span. A session that resumes a cache opens without a request, and
its first missing page costs one for the header before its own. A chunk holds 4,080 bytes of plaintext, so a fetched 64
KiB page lies in seventeen or eighteen chunks, 68 or 72 KiB stored. An
object of larger chunks costs one more request at open.

Every byte the wrapper hands up was verified first. A chunk that fails its
tag rejects the fetch, so an `ensure` over a changed object throws and
nothing of it reaches the cache. A wrong key fails the same way, at the first
fetch.

Decryption happens once, at the fetch, in the browser's own AES, so what the
browser keeps is plaintext: the cache's pages and an object downloaded whole
sit decrypted in the origin's private storage. The envelope protects the
object in the bucket, at the CDN and on the wire. A client that holds the key
holds the data.

The header's layout, the nonce and what a tag covers are written twice, in
`src/crypt.rs` and in `crypt.mjs`. `tests/data/crypt-v2.bin` is an envelope
both are held to: `tests/crypt.rs` requires the Rust writer to produce
exactly its bytes and its readers to read them, and `node
web/crypt.test.mjs`, which `scripts/check.sh wasm` runs, requires `crypt.mjs`
to read them.

## What a page that embeds the reader trusts

The reader has no third-party JavaScript: its modules import only each other,
and the tests Node's own modules. Its cryptography is the browser's
WebCrypto. A page that embeds it trusts:

1. **The origin serving the `.mjs` files.** They run as the page's own code,
   in the worker, with the origin's private storage and its `fetch`, which
   sends cookies to same-origin URLs.
2. **Whoever serves `supdb.wasm`.** `worker.mjs` fetches the module from
   `wasmUrl`, and checks it against nothing unless its `open` message gives
   an `integrity`. The module can run
   no JavaScript (its only imports are `supdb_host_len` and
   `supdb_host_read`), but every answer is the module's, so a module replaced
   on the server answers wrongly without saying so. `supdb.wasm` is not in
   git: whoever deploys the reader builds and serves it.
3. **The object's server, for a plaintext object.** Blocks and the key index
   carry CRC32C, which catches corruption and not a forger. A crafted object
   reaches the module's parsers and [`lz4_flex`](https://github.com/PSeitz/lz4_flex)'s decoder. They run inside the
   module's linear memory, so the most a crafted object can do is cause wrong
   answers or a trap.
4. **The origin's storage, for an encrypted object.** Every chunk is checked
   against its tag when it is fetched. What the cache keeps after is
   plaintext, under the object's checksums alone on a later load, so anything
   running in the same origin can read or rewrite it. Name a cache after the
   object's version (`s3.mjs` says so), so that a cache resumed under a reused
   name never mixes two objects' pages.
5. **The caller, with S3 credentials.** `s3RangeFetcher` keeps them in the
   worker's closure for the fetcher's life and never stores them. Pass
   short-lived STS credentials (`sessionToken`).
6. **The page's Content Security Policy.** It has to allow
   `'wasm-unsafe-eval'` in the worker's `script-src`, the worker script, and
   `connect-src` to the module's and the object's hosts. The reader needs no
   cross-origin isolation, since it uses no `SharedArrayBuffer`.

## What a lookup costs

A point lookup touches the key index section, a run of hash slots that is
usually one, one record, and the blocks or chunks its runs lie in. The key
index and the block table are read once at open, because a source that
cannot lend its bytes, as an OPFS handle cannot, should pay per section
rather than per lookup.

`count(key)` and `countFixed(key, width)` answer from the extents with no
block touched: an extent carries its run's record count (`Ext::count`), so
`count` is a sum over the key's extents. `scanCounts` and `scanCountsFixed`
do the same over a range of keys, in time linear in the extents, whatever the
value width.

`countFixed` and `scanCountsFixed` answer `null`, not a guess, when a key's
values are not all the width named. A run whose values share one width is
stored without length prefixes and its extent says so (`Ext::FIXED`); the
width is `len / records`, so its count is exact and reading it is a copy of
its bytes, not a decode. For any other run a count is answered only where it
is the run's own (`count_fixed`). That every value has the width named is a
check there and not a proof, so the caller knows its own schema.

A segment's blocks can be compressed (`SegmentWriter::set_compress`), chunked
so a point read decompresses one chunk. [LZ4](https://github.com/lz4/lz4) needs repeated bytes, so it pays
on postings stored as deltas and not on absolute ordinals. Inline runs are
never compressed, so inlining and compression trade against each other.

## Round trips

A segment's superblock page carries an extension: a copy of the key header
and the offsets of the fence, directory, hash region and checksum row. The
first open plan names everything the open needs, and the sparse open is two
round trips from a page-sized probe:
`openSparse(wasm, cache, { probe, directory })`.

- A segment written with a head reserve (`SegmentWriter::set_head_reserve`)
  keeps its block table, checksum row, a copy of the fence and a copy of the
  directory right after the superblock page. Pass `probe: 4096 + reserve`, over
  a cache whose `pageSize` is no shorter, and the open is one round trip where
  they fit the reserve.
- `directory: true` fetches the directory whole at open, so every dictionary
  plan's first phase is empty and a range of the dictionary after open is one
  round trip, the records.

Cold, a search is open, records, postings. A run the publisher inlined
(`SegmentWriter::set_inline_max`) is in its index record and costs no
postings round trip.

## Size

`build.sh` builds the module and an empty cdylib beside it and prints four
sizes, raw and gzipped; nothing here decides whether a size is acceptable.
There is no binding generator: the ABI is hand-written C functions passing
integers and byte ranges, since a generator's shim and descriptor sections
are what the size is about.

`floor/` makes the number legible. A Rust wasm cdylib is not small before any
of its own code is in it, so the floor is built the same way with the same
standard-library surface and none of supdb. The difference is supdb's
marginal cost.

## Signedness at the boundary

A wasm `u32` return arrives in JavaScript as a signed i32, and a `u64` as a
signed BigInt, so the failure sentinels `u32::MAX` and `u64::MAX` arrive as
`-1` and `-1n`. Compared unnormalized, every error check is dead: a reader
over an object that failed to open answers `[]` for every key, and a lookup
whose block failed its checksum comes back empty, an under-return, which this
index may never do. So one rule applies at every return: normalize to
unsigned at the boundary (`v >>> 0`, `BigInt.asUintN(64, v)`), compare
unsigned, return unsigned. `tests/blob.rs` holds the native side: a corrupted
block byte fails the read rather than under-returning.

A segment written with `SegmentOptions::checksums` off says so in its
superblock, and every reader, this one included, reads its blocks unverified.
The module does not export which kind it read, so a caller in the browser
cannot tell such a file from one whose blocks were checked.

## Endianness

Every scalar in the file is little-endian, but the zero-copy read path
reinterprets an extent array as `&[Ext]`, which is native-endian. The two
agree only on a little-endian machine, so the open refuses a big-endian
target rather than misread a valid file there. Every browser is
little-endian, so this costs nothing.
