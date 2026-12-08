<!--
DRAFT, to be removed before the pull request. Written from the base
(076aa7e4) and the wave-1 branches' own documentation changes; it describes
the tree as it stands once they are merged. Waiting on:
- kept seal failures (claude/review-kept-1cc5a1a4): "Writing" and "Crashes";
- the crash file layer (#88): "Crashes";
- the cipher's changes (#85): "Under a key";
- storage forms (#92): "Forms";
- threads and waits: "Threads and publishing";
- the benchmark claims (#89): "What the store is", "How it is held";
- the formats settled (stage B): "A store on disk", "Formats and versions",
  and the link to the layout document.
-->

# The design

What supdb is and why it is shaped as it is, at a length to be read in one
sitting. The words it uses are defined in [`docs/glossary.md`](glossary.md).
The measurements behind each decision are in [`docs/engine.md`](engine.md),
which records them in the order they were taken, and each section here ends
by naming where its own are. How a quantity is measured is in
[`bench/DESIGN.md`](../bench/DESIGN.md); what is still open is in
[`ROADMAP.md`](../ROADMAP.md).

## What the store is

Supdb is an embedded store in which a key holds an ordered run of values.
A program opens a directory, appends values to keys, commits, and reads a
key's values back, counts them, or scans keys in order. There is one
writer, and any number of readers on other threads that take no lock.

The design buys reads. A point read and an ordered scan are what it is
built to answer fast, from a file mapped on a server and from a browser
fetching byte ranges of the same file out of object storage. It pays for
them in bytes on disk, since nothing a reader touches is compressed by
default, and it does not lead on a durable ordered load. Each quantity it
is willing to lose is stated as one in `bench/DESIGN.md`, with what the
loss buys.

Three decisions carry most of the rest:

- **The index is read where it lies.** A segment's key index is a hash
  table over records in the file, laid out so that a lookup is arithmetic
  on mapped bytes. Nothing is decoded at open and nothing is rebuilt in
  memory, so an open does not grow with the number of keys and readers in
  different processes share one copy.
- **Only the log is written in place.** Everything else a store names is an
  immutable file written once under a temporary name and renamed. A commit
  is an append to the log and one sync; making the data readable in its
  final shape happens off the commit path.
- **Routing is done by compaction.** A read should probe one segment.
  Compaction partitions segments by key range, so two comparisons against
  the partitions' fences pick the one a key can be in, and only the few
  segments not yet merged need a filter.

*Measurements:* `docs/engine.md`, [Why start over](engine.md#why-start-over) and
[The promises, and what the build measured](engine.md#the-promises-and-what-the-build-measured).

## The data model and the API

A key is a byte string; so is a value. `append` adds a value to a key's
run, `put` replaces the run with one value, and `delete` removes it. Writes
are staged until `commit`, which commits them as one batch: after a crash
the batch is there whole or not at all. `rollback` drops what is staged. A
`Txn` builds a batch apart and commits it the same way. `put_if` writes only
where the key's newest value is the one named.

A commit that returns `Err` has committed none of its batch and left none
of it staged. The exception is a failed sync, after which it is not known
whether the device holds the batch: the failure is kept, and the store
refuses every later commit, `sync`, `flush` and `settle` in the failure's
own words until it is reopened. Reads go on.

`read_all` hands a key's values to a callback in the order they were
written; `count` says how many there are without reading them; `scan`
hands over keys from a starting key in key order. A deleted key is no key
of a scan's.

The `Db` is the writer and reads its own staged writes. `Db::reader` makes
a handle for another thread. A handle reads every commit made before each
read (`Isolation::Latest`), or the store as it stood when it asked for a
snapshot, or the writer's staged batch as well (`Dirty`).

When a commit is durable is the sync policy's: at every commit, at every
n-th, or only when the caller calls `sync` (`SyncPolicy`). `sync` makes
everything committed durable and leaves it in memory; `flush` also seals
it into segments; `close` flushes and waits for the background work.

Beside the store there is a second way to write the same format:
`SegmentWriter` takes sorted input and writes one segment, for data that is
written once and published.

## A store on disk

A store is a manifest and a log. Every other file is a segment the
manifest names, or is made from one and can be made again. That keeps an
open to reading two small files and replaying a tail, and it means no
file but the log is ever written twice.

A store in the clear is a directory:

| file | what it is |
|---|---|
| `LOCK` | held under `flock` while the store is open |
| `manifest`, `manifest.alt` | the two slots the manifest is written to in turn |
| `wal-<n>` | the log's files |
| `pcs-*.sup`, `seg-*.sup` | level-0 pieces: segments a seal wrote |
| `par-*.sup` | partitions: segments a merge wrote, their fences in the name |
| `ord-*.oidx` | a segment's ordered index |
| `zpg-*.zpg` | a partition's form file |
| `*.tmp` | a file being written, or a run of ordered ingest not yet named |

The manifest names the live
segments and the log sequence they cover; the log holds every commit past
that sequence. A segment the manifest does not name is left over from an
interrupted seal or merge, and the open removes it. An ordered index and a
form file are each a function of their segment: no manifest names them,
each is checked against its segment where it is opened, and each is made
again where it is missing or fails its check.

A file the store has named never changes. New bytes go to a new file. That
is what lets a checkpoint share the store's segments by hard link, and what
lets a reader map a segment with no lock.

A store may instead keep its segments, ordered indexes and form files as
extents of one data file, `store.one`, with the manifest saying where each
lies (`Options::one_file`). The engine names its files as before, and a
rename or a removal is a change to a table in memory.

## The segment

A segment's index is stored in the shape a lookup uses, so a reader maps
the file and decodes nothing. That buys an open whose cost does not grow
with the number of keys, an index that processes share through the page
cache, and one format for a server and a browser. It spends bytes: the
index is not compressed, and by default neither are the values.

A segment has four parts:

- the **superblock**, the first 4,096 bytes: a header, and an extension
  that says where every other region lies;
- the **blocks**, which hold values. A block packs the runs of many keys,
  so that a compressor, where one is set, has more than one key's bytes to
  work on. Each chunk of a block is checksummed;
- the **key section**, which is the index: one record a key, in key order,
  holding the key and its extents; a directory of the records' offsets; a
  fence of every n-th key; a hash table from a key's hash to its record;
  and a checksum row over the whole section;
- optionally a **head reserve** after the superblock, holding copies of the
  small regions a reader needs first.

A point read hashes the key, probes the table, compares the key in the
record it lands on, and follows the record's extents to the values. A run
small enough is stored in the record itself, so reading it touches no
block; a run whose values all have one length is stored without length
prefixes and read as one copy. The hash is keyed by a seed the segment
carries, so keys cannot be chosen in advance to share a slot.

The key section is stored uncompressed and in the machine's byte order,
because a reader addresses it in the mapping with no decode step. The
price is file size, and that the format is little-endian only, which the
open checks.

The key section's checksums are verified once, at open; a block's are
verified by the read that reaches it. Damage fails the open or the read. It
never answers as an absent key.

One reader reads this format over any byte source (`Bytes`). Over a
mapping it borrows every byte and copies nothing. Over a source that can
only copy, it reads whole sections once. A third reader, `SparseBlob`,
fetches only the ranges a read plans, for a segment behind a network: the
superblock's extension and the head reserve let it open in one round trip.
The three are tested against each other.

*Measurements:* `docs/engine.md`, [What is inherited unchanged](engine.md#what-is-inherited-unchanged)
and, under [The shape](engine.md#the-shape), the points from "A run of one
width" to "A segment's key index is checksummed";
[`docs/index-theory.md`](index-theory.md) for the index layout.

## Writing

A commit does the least a durable commit can, an append and one sync, and
everything that makes the data fast to read is done afterwards on other
threads. That puts a commit's cost near the device's own. It spends read
work on recent data, which is found in memory tables and overlapping
pieces until a merge has placed it.

A commit appends its batch to the log as frames, ends it with a commit
frame, and, where the policy syncs, makes one `fdatasync`. The same writes
go into the live table, a hash table in memory, where reads find them.

The log is laid in 4,096-byte pages. Each page begins with a header that
names the sequence a sync had made durable when the page was begun. At
open that lets damage be told from a torn tail: a commit a header names
was durable, so losing it is damage and the open refuses; the last commit,
which no header names yet, may have been torn by the crash, and the log
ends before it.

When the live table reaches the seal threshold, the commit freezes it,
starts a new one, and hands the frozen table to a seal thread, which
writes it out as a segment. The log is not touched by a seal: it rotates
by size, and a log file is retired once a durable manifest covers every
record in it. Commits continue while seals run; a bounded number of frozen
tables may be in flight, and the writer waits only when that bound is
reached.

Keys that arrive above the store's greatest key take a shorter path, a run
of ordered ingest. They are already in their final order above every
partition, so each commit appends them to a segment open for append and
syncs that file; the log is not written. When the run closes, its file
joins as a piece. The store detects such a run itself, since it knows its
greatest key.

Under `SyncPolicy::Explicit` a commit's frames are held in the process
until a `sync`, a rotation or a size cap writes them; a held batch that a
durable manifest comes to cover is never written.

*Measurements:* `docs/engine.md`, under [The shape](engine.md#the-shape), the
points "Commit", "Ordered ingest", "Seal" and "Commit is a batch";
[The seal wait](engine.md#the-seal-wait);
[A seal lands in two phases](engine.md#a-seal-lands-in-two-phases);
[Seals that keep the log](engine.md#seals-that-keep-the-log-and-a-first-seal-at-the-floor);
and [A log held in the process](engine.md#a-log-held-in-the-process).

## Compaction and routing

Compaction is what routes a read. It rewrites what seals leave into
partitions that do not overlap, so a read goes to one of them by comparing
its key with boundaries it already holds. That buys a point read of one
segment with no filter in front of it. It spends write work: data is
written once by its seal and again by each merge that moves it.

A seal's segment is a level-0 piece. Pieces may overlap each other in key
range, so a read must consider each one over its key, newest first; each
carries a Bloom filter so that a piece without the key costs one cache
line.

A merge rewrites pieces, and the partitions under them, into new
partitions cut by key range to a target size (`Options::partition_bytes`).
Partitions do not overlap. Each one's boundary is a fence, a short prefix
of the first key above it, and the state keeps the fences so that picking
a key's partition is a search of a small array already in cache. A merge
rewrites the ranges that have gathered enough pieces, not the store.

The reason routing is done this way was measured: probing a segment that
does not hold the key costs a cache miss, a filter in front of every
segment costs one too, and any structure consulted on every lookup that
grows with the number of keys pays a miss of its own. A fence is
information the reader already holds.

Where pieces lie wholly above their partition's last key, as an ordered
load's do, they become partitions by rename and nothing is rewritten. This
is promotion.

A delete is a tombstone. A read starts at the newest source that holds a
tombstone for its key. Every merge writes the bottom level, so a tombstone
never outlives a merge: values under it are dropped, and a key with nothing
left is left out.

Both writers of segments, the seal and the merge, go through
`SegmentWriter` and emit the same shape.

*Measurements:* `docs/engine.md`, under [The shape](engine.md#the-shape), the
points "Read", "Compact" and "Delete", and under
[Open, and deliberately so](engine.md#open-and-deliberately-so), "The
incremental merge" and "Partitioned compaction policy".

## Reading

A read touches one partition and whatever has not yet been merged into
it, and takes no lock to do so.

A read takes the published state once and works from it. A key's values
can be in the one partition whose fences take the key, in the level-0
pieces over it, in the frozen tables and in the live table, oldest to
newest in that order, and a read hands them over in the order they were
written. Where the store holds tombstones, the read first finds the newest
source with a tombstone for the key and starts there.

`count` answers without handing over a value. Where a caller knows every
value has one width, `count_fixed` answers from the extents' arithmetic,
and claims a count only when two independent quantities agree.

A scan seeks to its first key in each source and merges them. Two
structures make that cheap:

- The **ordered index** holds eight bytes a key, the bytes after the
  segment's common prefix, so the seek in a partition is a binary search
  over words, and reads a record only where two keys tie on those bytes.
- The **block cache** holds, for the partition blocks a scan reads over
  unsealed keys, a merged and sorted copy, so the scan walks one structure
  where it would merge a partition with the writes above it. The copies are
  kept current with each commit's writes, and that work is the writer's
  upkeep.

*Measurements:* `docs/engine.md`, [Where a scan's time goes](engine.md#where-a-scans-time-goes),
and under [Open, and deliberately so](engine.md#open-and-deliberately-so),
"The block cache"; the header of `src/ordindex.rs` for what was tried in
place of the ordered index.

## Forms

A partition's records may be kept in more than one representation, but
only one of them serves a workload at a time. A second form can make a
kind of read cheaper; reading two forms of the same records makes the
memory they need the sum of both. So forms are derived, disposable, and
chosen by what the store measures of itself.

The segment is a partition's raw form. What may stand beside it, each
built from it and each able to be dropped and built again:

- the ordered index, above;
- the block cache's built blocks, above;
- the **compact form**: the partition's records in groups that each
  compress into one 4,096-byte page, in a form file. A read of it costs a
  decompression and saves page faults, so it pays when the raw form does
  not fit in memory and loses when it does;
- the **stride form**: where a partition's keys are an exact run of numbers
  and every value has one width, a form file holding the values alone,
  value `r` at `r * width`, read with no search.

The rule was learned by measurement: a second form may accompany the
records only if the other paths never touch it, and which form serves is
chosen for the workload and never for the operation. A store that fits in
memory with either of two forms alone stops fitting when both are read.

So one store-level word, the gate, says which form reads are served from,
and a controller sets it (`ZPages::Auto`). The controller is a state
machine that reads no clock and names no engine type: it is given a model
of whether the raw form fits the memory the store has, and a census of the
major faults the handles took, and it decides to build the compact form,
to serve it, or to try the raw form again. It can be fed a trace in a test.

A form file is checked against its segment before it serves, and every
page is checked before it is decoded. A page that fails takes the form
file out of service and the read goes to the raw form; damage in a form is
never an absent key.

*Measurements:* `docs/engine.md`,
[Out of core: the second form](engine.md#out-of-core-the-second-form);
[`docs/zpages-design.md`](zpages-design.md) for the compact form's design and
[`docs/runs-form-design.md`](runs-form-design.md) for the stride form's.

## Threads and publishing

Readers never take a lock and nobody waits for a reader. A reader follows
one pointer to an immutable state and keeps what it found until its
operation ends. That buys reads that scale with threads beside a writer
at full speed. It spends memory: what a publish replaces stays until the
readers that could hold it have moved on.

Readers follow one pointer to the state: the live segments, the live table
and the frozen tables as of one publish. Two parties publish, the writer
and the segment work, each by building a new state and swapping the
pointer with one compare-and-swap. Nothing a reader has reached through a
state changes under it.

A reader pins before each operation by recording the current epoch in its
slot of a reader table. A publisher that replaces something bumps the
epoch and frees what it replaced only once no reader is pinned before the
bump. Neither side takes a lock and neither waits for the other: a reader
that holds a pin holds memory, nothing else. The one place something waits
for readers is under a cipher, where the cache must not free plaintext a
reader was lent.

The threads of a store:

- the **writer**, the caller's own thread, which holds the `Db`;
- **seal threads**, one a seal in flight;
- the **segment work**, which lands seals in the order they were handed,
  runs merges, and writes manifests;
- the **upkeep thread**, which keeps the block cache current. The upkeep
  is the writer's, lent: one atomic word says who holds it, every
  hand-over is one operation on that word, and the writer never takes a
  lock the upkeep thread holds;
- builders of form files;
- under a cipher, the cache's evictor.

`Db::settle` waits for the seals and merges in flight, joining the upkeep
first. A store is open in one place at a time: the `LOCK` is taken before
the open reads the directory and given up last.

*Measurements:* `docs/engine.md`,
[The segment work on a thread of its own](engine.md#the-segment-work-on-a-thread-of-its-own),
[The writer's upkeep on a thread of its own](engine.md#the-writers-upkeep-on-a-thread-of-its-own),
[The pin's fence](engine.md#the-pins-fence-priced-against-a-sweep-that-fences-for-it)
and [Point gets and puts beside FASTER](engine.md#point-gets-and-puts-beside-faster).

## Crashes

Crash safety is an order of steps, chosen so that a crash between any two
leaves a state the open understands. No step repairs another: a file is
complete before anything names it, and what names it is written last.

- **A commit** is a log append and one sync. The batch is durable whole,
  or its frames fail their check and replay stops before it.
- **A seal** writes its segment under a temporary name, renames it,
  publishes it to readers, syncs it, and only then is a manifest written
  that names it. A reader waits for no sync. A crash before the manifest
  leaves a segment no manifest names beside a log that still holds its
  writes: the open removes the one and replays the other.
- **A manifest** is written into whichever of the two slots does not hold
  the newest manifest known durable, and synced. A crash during the write
  tears at most that slot, and the open takes the other.
- **A merge** starts only over inputs a manifest on the device names, and
  its inputs are retired at its landing, once a manifest names its
  outputs.

An open takes the lock, reads both slots, takes the newest valid one, and
checks the store's format version before anything else. It syncs both
slots as it found them and holds the slot it takes to the directory before
it removes or writes anything; where the slot cannot be the store, it
refuses and leaves every file as found. Then it removes what the manifest
does not name and replays the log past the manifest's sequence. What it
replayed is readable at once and is made durable by the next `sync`.

A failed sync is not retried. Linux reports a writeback error once and
marks the pages clean, so a second sync would answer `Ok` over bytes the
device never took. The failure is kept and answered until the store is
reopened, and the reopen reads what the device holds.

<!-- STUB: what the store is held to and what the design prices, written
when wave 1 is merged: the power-cut layer and the log's recycling (#88),
and the kept failure. Stated by the rule for a loss: a price paid for
something, in bench/DESIGN.md, never a standing limitation. -->

*Measurements:* `docs/engine.md`, [Crash injection](engine.md#crash-injection),
[The manifest in two slots](engine.md#the-manifest-in-two-slots), and
"P-E, crash semantics" under
[The promises](engine.md#the-promises-and-what-the-build-measured).

## Memory

A store in the clear holds little memory of its own. Segments are read
through mappings, so their bytes are the kernel's page cache, shared
between processes and taken back by the kernel under pressure. What the
process itself holds is the unsealed tables, the block cache, a scan's
snapshot of the unsealed keys, and what a seal or a merge has in flight.
The tables are bounded by the seal threshold and the number of seals in
flight, and the block cache by a budget of its own
(`Options::scan_cache_bytes`).

How mappings are advised follows what the store is doing: random while it
answers point reads, the kernel's default while it scans
(`ReadAdvice::Adaptive`).

A store larger than memory still reads at the rate of its page faults, and
that is where the compact form earns its place: it trades CPU on each read
for fewer pages touched. The controller described under Forms decides when.

*Measurements:* `docs/engine.md`,
[Out of core: what the process holds beside the page cache](engine.md#out-of-core-what-the-process-holds-beside-the-page-cache)
and the passages beside it; `bench/DESIGN.md`,
[Scale](../bench/DESIGN.md#scale), for how a bounded pass is run.

## Under a key

Encryption is kept out of the read path. A store in the clear runs no
instruction for it, and each way of keeping data under a key is placed
where it leaves the readers as they are: around a finished file, under
the filesystem, or behind the one module through which the store reaches
its files.

- **A finished segment, published.** `supdb::crypt` wraps the file in an
  envelope: a header, then the file in chunks, each encrypted and
  authenticated on its own under a cipher the caller supplies. An envelope
  is itself a byte source, so the same readers read it, natively and in
  the browser. A reader decrypts each part once, on first touch.
- **A live store, by the kernel** (`Encryption::Kernel`). Linux encrypts
  the store's directory. The page cache holds plaintext, so no read path
  changes. It protects the device and does not authenticate.
- **A live store, by the store** (`Encryption::Cipher`). Every file the
  store writes is an envelope under a key drawn for that file, and the
  caller's cipher wraps the one key that protects those. The cipher is in
  the process, so the kernel cannot hold the plaintext: the store keeps a
  cache of its own, decrypts a chunk where it is first read, and gives
  memory back past a budget. A file being written is in memory until it is
  finished and has its envelope.

Two rules keep the third from costing the others anything. The **door**:
every file, mapping, advice and sync in the library goes through seven
modules, so there is one place where a store's files are plain files or
envelopes, and a lint holds it. The **wall**: no module of the forms names
the encryption, and none of the encryption names a form. And a store in the
clear pays nothing for encryption, not an instruction on a read path,
which the `cost` check counts by function against the base.

*Measurements:* the headers of `src/crypt.rs`, `src/db/vault.rs`,
`src/db/pager.rs` and `src/db/dirkey.rs` say what each layout refuses and
does not; `README.md` says what a caller is promised.

## The browser

The read path is `blob`, `flatindex`, `block` and `bytes`, and it compiles
to wasm with no engine in it. It is synchronous throughout, because a
lookup returns a borrow into the index and a borrow cannot be held across
an `await`. The waiting is done in JavaScript: a page cache over ranged
HTTP fetches the ranges a read will touch, and the read then runs with no
miss. Knowledge of the format stays in Rust; the one exception is the
envelope's layout, which the browser's decrypter also knows and which a
checked-in file holds both to.

*Measurements:* [`web/README.md`](../web/README.md).

## Formats and versions

Each kind of file carries a magic with its version, and a store's manifest
records one format version for the store as a whole (`STORE_FORMAT`). A
release opens a store of any version from `STORE_FORMAT_OLDEST` to its own
and refuses any other at open, naming both, before it removes, replays or
writes anything.

The rule for moving a magic is that it moves when an older reader would
misread the file, and does not when the older reader would refuse it
anyway or would skip what is new. A field added behind what an older
reader reads, which that reader never reaches, moves nothing.

## How it is held

Three mechanisms keep the design's claims true as the code changes.

- **The gate**, `sh scripts/check.sh`, is the one definition of the checks,
  and CI calls it by the same group names. Beside building and testing, it
  runs every test again with a form file serving the store and again with
  the store in one file, holds the door by lint, and holds a set of lists
  that may only shrink.
- **The suite**, under `bench/`, measures the engine against LMDB, RocksDB
  and FASTER, each comparison matched in what it guarantees. A run writes
  one row of raw samples, the figures are drawn from the committed rows,
  and a row is judged against the last rows of its machine class.
- **The arms.** Many fields of `Options` exist so that the suite can run an
  older or alternative shape beside the default in one process. They are
  how a default is chosen, and an engine default changes only once the
  suite has read it better.

A measurement is cited as the command that reproduces it at the commit it
ran at. `CLAUDE.md` has the rules for measuring and for changing the code,
each left by a defect.

*Measurements:* `bench/DESIGN.md`, [Arms](../bench/DESIGN.md#arms) and
[The gate](../bench/DESIGN.md#the-gate).

## The source by file

The browser reader is under `web/` and the suite under `bench/`.

| file | what it holds |
|---|---|
| `src/lib.rs` | the crate's root: what is public, and on which target |
| `src/format.rs` | the superblock's fixed quantities |
| `src/bytes.rs` | the byte source a reader reads through |
| `src/blob.rs` | the reader of a segment, over any byte source |
| `src/flatindex.rs` | the key section: its layout, lookup and builders |
| `src/index.rs` | the extent |
| `src/block.rs` | blocks: packing, compression, checksums |
| `src/ordindex.rs` | the ordered index |
| `src/reserve.rs` | the head reserve's size, computed |
| `src/crypt.rs` | the envelope |
| `src/wasmapi.rs` | the interface the browser calls |
| `src/db.rs` | the engine: log, tables, seals, merges, manifest, readers |
| `src/db/zpages.rs` | the compact and stride forms' layout |
| `src/db/zfile.rs` | a form file mapped, checked, read and built |
| `src/db/zselect.rs` | the controller |
| `src/db/zlz4.rs` | the compact form's encoder |
| `src/db/vault.rs` | a store under a cipher, and the door |
| `src/db/pager.rs` | the cache of plaintext |
| `src/db/dirkey.rs` | a store's directory under the kernel's key |
| `src/db/onefile.rs` | a store's segments in one file |
| `src/db/blocks.rs` | where the engine's large memory blocks come from |
