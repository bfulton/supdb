# The browser reader

A supdb reader that runs in a browser, over an immutable index object fetched
out of object storage. Reader only: there is no writer here and there is not
meant to be.

```sh
web/build.sh           # build the module and the floor, print their sizes
```

| path | what |
|---|---|
| `supdb.mjs` | the library: three byte sources, one synchronous API |
| `cache.mjs` | the caching byte source over ranged HTTP -- budget, pages, eviction |
| `s3.mjs` | a minimal SigV4 range fetcher, the S3 adapter for `cache.mjs` |
| `crypt.mjs` | reads an encrypted object: a fetcher that decrypts, over any fetcher |
| `crypt.test.mjs` | holds `crypt.mjs` to the envelope the Rust writer is held to; runs under Node |
| `cache.test.mjs` | holds `cache.mjs` to its contract over a worker killed at every storage call, and a machine that fails there losing what no flush covered; runs under Node |
| `fixture.test.mjs` | holds the reader to the segments of the stores checked in under `tests/data/v4`, as the engine's reader lists them; runs under Node |
| `cache.time.mjs` | times a plan's fill and a reloaded session's first reads, and counts their flushes, for the module it is given; runs under Node |
| `worker.mjs` | the Web Worker the reader runs in, and why it has to |
| `build.sh` | builds the module and the floor, and prints their sizes |
| `floor/` | an empty cdylib with the same std surface -- the size control |

## The one decision everything else follows from

`flatindex::lookup` returns a borrow into the index section. A borrow cannot
survive an `await`. So either the byte source is synchronous, or the reader API
turns inside out.

A browser byte fetch is asynchronous, and there were three ways out. The one
taken is **OPFS**: JavaScript downloads the object into the Origin Private File
System once, asynchronously, and every read after that goes through
`FileSystemSyncAccessHandle.read(buf, {at})`, which is synchronous. Nothing in
the Rust API changed shape.

That is only viable if a day's index can be downloaded whole, so that was
settled first, by measuring a day index's bytes per row and fixed cost against
a download budget. Above the budget, shard: a consumer that seals one
immutable object per period turns a large index into several objects, each
under budget and each skippable by a query that can exclude it.

The cost of OPFS is that sync access handles only exist inside a Web Worker.
That is why `worker.mjs` exists and why it is not an implementation detail.

## Reading without downloading

Downloading whole was the right call for getting a reader working; it is not
the right long-run answer, because most queries touch a sliver of the object.
The third byte source keeps the object in object storage and holds only the
parts queries touch, under a byte budget -- and it changes nothing about the
synchronous-reader decision above, because of one observation: **a lookup is
already a plan.** `lookup` consults the key index and returns extents; the
block table maps extents to byte ranges; both sections are resident after
open. So the module can name every byte a query will read *before* reading
any of it, JavaScript fetches those ranges asynchronously, and the read then
runs synchronously and cannot miss. The `await` lives in JS; nothing inside
wasm suspends, so no Asyncify rewrite, no JSPI, no size cost against the
module's budget.

Three ABI calls carry the plans (framed as `u32 n`, then `n` pairs of
`u32 off, u32 len` -- absolute file offsets, always):

- `supdb_open_probe()` -- how many leading bytes the open needs first;
- `supdb_open_plan(head, len, object_len)` -- the ranges the open will read:
  the probe itself, the key index, the block table, and -- only for a store
  that was never cleanly closed and so still carries a log arena -- the redo
  log's emptiness word. Format knowledge stays in Rust; a superblock constant
  hand-copied into another module has drifted once already. `object_len`,
  like `supdb_host_len`'s answer, is the object's length as a JavaScript
  number, and an object of 4,294,967,295 bytes (4 GiB less a byte) or more
  is refused;
- `supdb_ranges(h, keys, len)` -- the data ranges a read of these keys will
  touch, deduped and merged. Input is `u32 nkeys`, then per key `u32 klen`
  plus bytes.

The granularity of a data plan is the **stored block**, not the extent: the
read path fetches whole blocks (verification and decompression want the
enclosing bytes), so an extent-granular plan would under-report. That the
plan is *exactly* what a read touches -- no more, no less -- is the property
the whole design rests on, so it is asserted with recorded reads rather than
argued: `tests/ranges.rs` wraps the byte source in a recorder and requires the
merged log of reads to equal the merged plan.

`cache.mjs` is the byte source: sparse pages in OPFS (it survives reloads,
a worker killed between any two of its writes, and a machine that fails
with what no flush covered lost: `cache.test.mjs`),
a budget in bytes that is a real file size, CLOCK eviction, and a hard rule
that the sync read path never fetches -- a read outside what `ensure()`
fetched throws `SupdbCacheMiss`, because zero-filling a miss would be the
browser quietly answering a different question, this project's least
favourite failure mode. Pages are 64 KiB: supdb seals blocks at 64 KiB so
one page usually holds one block read, and S3 range-GET economics are about
request count, not page size -- `ensure` coalesces adjacent missing pages
into one request. The fetcher is a parameter, `(offset, length) ->
{bytes, total}`; `httpRangeFetcher` covers anything that honours `Range`,
and `s3.mjs` supplies SigV4 on top for S3 itself. Credentials, the bucket
and which object to open stay with the caller, and are never persisted.

Counts stay free, for any schema since format v5: every extent carries its
record count, so `count` and `scanCounts` are sums over the resident extent
lists exactly as `countFixed` and `scanCountsFixed` are arithmetic on them,
and a browser ranks a segment's whole term dictionary over ranged HTTP with
*zero* fetches after open.

`readConcat(key)` returns a key's values back to back in one buffer with
the count, one boundary crossing and one copy per key where `lookup` frames
one view per record; a common trigram has hundreds of thousands of
postings, and fixed-width ones come back as one typed array.

Reads of small keys are free too, for a segment the engine wrote: a run
of values up to 256 bytes lives inside its index record (`Ext::INLINE`), so
`readAll` on such a key is answered from the resident index and `ranges_for`
plans nothing. Only runs longer than that reach the data by plan.

**The premise, and when it expires.** All of this splits the object into
"index and block table, fetched whole at open" and "data, fetched by plan".
That split costs approximately nothing today because key cardinality is
bounded by the schema -- a real segment is ~100 keys
and single-digit kilobytes of index over megabytes of postings, so the open
fetches a few pages and everything after is sparse (the open is under 20 KB
of a 31 MB object). It stops being cheap the day the
keys are unbounded: a trigram or free-text index has a dictionary that grows
with the data, and would need the *index* planned and fetched sparsely too.
That day has a reader now (the sparse reader, below); it arrived as a
second open and a handful of range calls, and the point-read reader above
is unchanged.

## Reading the dictionary by range

`openSparse(wasm, cache)` never fetches the key index whole. It keeps the
section's 192-byte header and its fence -- the sampled keys `seek` already
binary-searches, kilobytes for an index of any size -- and reaches the
directory and the records by plan, exactly as data is reached by plan
above. The open is three small round trips (`supdb_open_sparse_plan(1)`:
superblock probe, index header, block table; `(2)`: the fence the header
locates; then `supdb_open_host_sparse`). A range of the dictionary is two
more: `supdb_dict_plan(lo, hi, 1)` names the directory slice for the
fence-bounded ranks, `(2)` names the record bytes those entries point at
-- one contiguous span, because both writers lay records out in key order
-- and `supdb_dict_counts(lo, hi)` walks it. `SparseReader.ensureDict`
does the two awaits; `dictCounts` then runs synchronously and cannot miss.
Values follow the same shape: the walk hands out each key's extents,
`dictRanges`/`ensureDictValues` plan and fetch the blocks behind them, and
`dictReadConcat(key)` reads one key's values through them. A sparse
reader refuses the point-read calls by name; a whole reader refuses the
range calls. Neither answers empty for a question it cannot see.

The plans are exact, on the recorded reads: `tests/dict.rs` checks 135
ranges per index shape against the whole reader and holds every plan to the
reads that follow it, and over ranged HTTP a range fetches exactly the pages
its plans name that nothing before made resident. On a day index, at
realistic dictionary sizes, the page rather than the byte count is the unit
that matters: the sparse open and a field's plans are a few kilobytes that
span several 64 KiB pages each. So the sparse reader's cache opens at 16 KiB
pages (`openSparse` through the worker passes `pageSize`), and `ensure`
coalesces adjacent pages into one request, so a block read costs the same
number of requests at either page.

## An encrypted object

An object can be published as an envelope (`supdb::crypt` on the Rust side
writes it): a header in the object's first page, then the file in chunks,
each encrypted and tagged on its own. `crypt.mjs` reads one with WebCrypto's
AES-GCM, as a wrapper around the fetcher:

```js
fetcher: decryptingFetcher(httpRangeFetcher(url), await importKey(rawKey)),
```

The wrapper answers plaintext offsets and asks the fetcher under it for
the whole chunks they lie in, so the cache, the module and every plan are
as they were, and the module carries no cipher. The worker takes the key as
`key` in its `open` message, raw bytes or a `CryptoKey`, for every source,
and the object's `context` beside it where the writer bound one;
`decryptObject(bytes, key)` is the same for an object already in memory.
`key` may be a function of the parsed header instead, for a caller that
keeps several keys (`keyId`) or derives one per object (`id`).

An object the writer bound to a context (`supdb::crypt::encrypt_for`: its
path, its URL) opens only when the reader names the same one,
`decryptingFetcher(fetcher, key, { context })`, so another object's envelope
under the same key, served whole at this one's URL, is refused at its first
chunk. Without a context, any envelope under the key reads as the object.

It adds no round trip. The header rides in the first request, which starts
at the object's first byte and runs through what the open's first fetch
wanted, and every fetch after is one request for one contiguous span, as it
is for a plain object. A chunk and its tag are 4 KiB stored, so a fetched
page of plaintext is its sixteen or seventeen chunks and the request is a
few percent longer than the page. Decryption happens once, at the fetch, in
the browser's own AES; what the cache holds after is plaintext, read at the
speed any cached page is.

Every byte the wrapper hands up was verified first: a chunk that fails its
tag rejects the fetch, so an `ensure` over a changed object throws and
nothing of it reaches the cache. A wrong key fails the same way, at the
first fetch.

Decrypting at the fetch means what the browser keeps is plaintext: the
cache's pages, and an object downloaded whole, sit decrypted in the
origin's private storage. The envelope protects the object in the bucket,
at the CDN and on the wire. A client that holds the key holds the data.

The header's layout, the nonce and what a tag covers are written down
twice, in `src/crypt.rs` and in `crypt.mjs`. `tests/data/crypt-v2.bin` is
an envelope both are held to: `tests/crypt.rs` requires the Rust writer to
produce exactly its bytes and its readers to read them, and
`node web/crypt.test.mjs`, which `scripts/check.sh wasm` runs, requires
`crypt.mjs` to read them.

## What a page that embeds the reader trusts

The reader has no third-party JavaScript: its modules import only each
other (and `node:fs` in the test). Its cryptography is the browser's
WebCrypto. A page that embeds it trusts:

1. **The origin serving the `.mjs` files.** They run as the page's own
   code, in the worker, with the origin's private storage and its
   `fetch`, which sends cookies to same-origin URLs.
2. **Whoever serves `supdb.wasm`.** `worker.mjs` fetches the module from
   `wasmUrl` and instantiates it with no hash or integrity check. The
   module can run no JavaScript (its only imports are `supdb_host_len`
   and `supdb_host_read`), but every answer is the module's, so a module
   replaced on the server answers wrongly without saying so. `supdb.wasm`
   is not in git: whoever deploys the reader builds and serves it.
3. **The object's server, for a plaintext object.** Blocks carry CRC32C,
   which catches corruption and not a forger. A crafted object reaches the
   module's parsers and `lz4_flex`'s decoder. They run inside the module's
   linear memory, so the most a crafted object can do is cause wrong
   answers or a trap.
4. **The origin's storage, for an encrypted object.** Every chunk is
   checked against its tag when it is fetched. What the cache keeps after
   that is plaintext, and it is not checked again on a later load, so
   anything running in the same origin can read or rewrite it. Name a
   cache after the object's version (`s3.mjs` says so), so that a cache
   resumed under a reused name never mixes two objects' pages.
5. **The caller, with S3 credentials.** `s3RangeFetcher` keeps them in the
   worker's closure for the fetcher's life and never stores them.
   Short-lived STS credentials (`sessionToken`) are the shape to pass.
6. **The page's Content Security Policy.** It has to allow
   `'wasm-unsafe-eval'` in the worker's `script-src`, the worker script,
   and `connect-src` to the module's and the object's hosts. The reader
   needs no cross-origin isolation, since it uses no `SharedArrayBuffer`.

## What a lookup costs

A point lookup touches the key index section, one or two hash slots, one
record, and one block. The index and block table sections are read once at
open, because a source that cannot lend its bytes -- which an OPFS handle
cannot -- should pay per section rather than per lookup.

`count(key)` and `countFixed(key, width)` both answer from the extent
records with no block touched: an `Ext` carries its run's record count
(`Ext::count`), so `count` is a sum over the key's extents, and `countFixed`
is arithmetic on `Ext::len` checked against the width you name, which adds
the check that every value has that width. The same holds for `scanCounts`
and `scanCountsFixed` over a range of keys: both are O(extents), whatever the
value width. That is the answer to "does the browser need a scan, or should
the roll precompute the panels": it needs a scan, and precomputing buys
nothing.

## Round trips

`openSparse(wasm, cache, { probe, directory })`. A segment's superblock
page carries an extension -- a copy of the key header and the offsets of
the fence, directory, hash region and checksum row -- so the open's first
plan names everything it needs and the second plan is empty: two round
trips from a page-sized probe, where a store's open is three. A segment
written with a head reserve (`SegmentWriter::set_head_reserve`) keeps its
block table, checksum row, a copy of the fence and a copy of the directory
right after the superblock page; pass `probe: 4096 + reserve` and the open
is one round trip. `directory: true` fetches the directory whole in the
open wave, so every dictionary plan's first phase is empty and a lookup
after open is one round trip, the records. A data read then fetches the 4
KiB chunks a run spans, not its block. Cold, a search is open, records,
postings. Small runs -- under 256 bytes -- are inline
in a segment's index record and cost no postings round trip at all.

A segment's blocks can be compressed (`SegmentWriter::set_compress`),
chunked so a point read decompresses one chunk. It pays on a real index
when postings are stored as deltas and buys nothing when they are stored as
absolute ordinals, because LZ4 needs repeated bytes.
Runs under 256 bytes are inline in the key section and are never
compressed, so inlining and compression trade against each other.

A segment's key index carries a checksum row -- one CRC32C per 16 KiB
piece, after the hash region. The whole reader verifies every piece at
open. A piece is the section's intersection with one 16 KiB page of the
object -- the same pages `cache.mjs` fetches -- so the sparse reader, which
fetches the row in its second open plan and rounds every dictionary plan
out to pieces, verifies exactly the pages the host fetched and never asks
for more than a page-fetching host was going to fetch anyway. A piece is
verified the first time a plan's bytes are used, so a damaged directory
entry or record is an error rather than a different answer even over a
partial fetch. A walk over a piece already verified reads less than it planned;
`tests/dict.rs` holds reads within plans rather than equal to them. An
index without a row (`index_checksummed()` says which kind a reader has) is
read as before.

`countFixed` and `scanCountsFixed` answer `null` rather than guessing when a
key's values are not all the width you named. Since format v6 a run whose
values share one width is stored without length prefixes and its extent says
so, and for such a run the count is exact: the flag records the width, so the
answer is `len / width` and nothing is assumed. For a run written with mixed
widths the old two-quantity check still applies, and that is a check, not a
proof -- the contract is that you know your own schema. Reading a fixed run
is a copy of its bytes rather than a decode.

## Size

`build.sh` builds the module and an empty cdylib beside it and prints the four
sizes; nothing here decides whether a size is acceptable. There is no binding
generator: the ABI is hand-written C functions passing integers and byte
ranges, because a generator's shim and descriptor sections are
exactly what the budget is about.
The planning seam is the first thing to have moved the marginal number,
which is what the number is for.

`floor/` is why the number is legible. A wasm cdylib in Rust is not small
before any of your code is in it, so the floor is built the same way with the
same standard-library surface and none of supdb. The difference is supdb's
actual marginal cost.

## Signedness at the boundary

A wasm `u32` return arrives in JavaScript as a *signed* i32, and a `u64` as a
signed BigInt, so the failure sentinels (`u32::MAX`, `u64::MAX`) arrive as
`-1` and `-1n`. Compared unnormalized, every error check in the library is
dead: a reader over an object that failed to open answers `[]` for every key,
and a lookup whose block failed its checksum comes back empty -- an
under-return, which is the one thing this index may never do. The convention
is one rule applied everywhere: normalize to unsigned at
the boundary (`v >>> 0`, `BigInt.asUintN(64, v)`), compare unsigned, return
unsigned. The native half is pinned in `tests/blob.rs`: a corrupted block
byte fails the read rather than under-returning. The JS half is that one
rule, applied at every return, so a corrupt block byte throws on every read
rather than only the first.

A segment written with `SegmentOptions::checksums` off says so in its
superblock, and every reader, this one included, reads that file's blocks
unverified. The module does not export whether it did: a caller in the
browser cannot tell such a file from one whose blocks were checked.

## Endianness

Every scalar in the file is written little-endian, but the zero-copy read path
reinterprets an extent array as `&[Ext]`, which is native-endian. Those agree
only on a little-endian machine. `Blob::open` refuses a big-endian target
explicitly rather than misreading a valid file there. Every browser is
little-endian, so this costs nothing -- but it is checked rather than assumed.
