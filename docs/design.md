# Design

How supdb works and why it is built this way. The words it uses are defined
in [the glossary](glossary.md), and every file is given to the byte in
[the file layout](layout.md). The measurements behind each decision are in
[`docs/measurements.md`](measurements.md), under the same section names as
here, each as the command that reproduces it at a commit. How a quantity is
measured is in [`bench/DESIGN.md`](../bench/DESIGN.md), and what is still
open is in [`ROADMAP.md`](../ROADMAP.md).

## What the store is

Supdb is an embedded store in which a key holds an ordered run of values. A
program opens a directory, appends values to keys, commits, and reads a
key's values back, counts them, or scans keys in order. There is one writer,
and any number of readers on other threads that take no lock.

The problem it solves is reading. A point read and an ordered scan should
cost as little as the hardware allows, from a file mapped on a server and
from a browser that fetches byte ranges of the same file out of object
storage. No one layout is fastest for every workload: one that fits in
memory wants no decoding at all, one far larger than memory wants fewer
pages touched, and keys that are a run of numbers want no search. So the
store keeps the data in one layout that every reader can read, and builds a
second where what it measures of itself says the second is faster.

It pays for that in bytes on disk and in code. A segment is not compressed
by default, a second form is a second copy, and each layout is code that
must be held correct beside the others. Each quantity the design is willing
to lose is stated in [`bench/DESIGN.md`](../bench/DESIGN.md#acceptable-losses),
with what the loss buys.

Three decisions carry most of the rest:

- **The index is read where it lies.** A segment's key index is a hash
  table over records in the file, laid out so that a lookup is arithmetic
  on mapped bytes. Nothing of a segment is decoded at open or rebuilt in
  memory, so readers in different processes share one copy.
- **A named file never changes.** Every file the manifest names is written
  once under a temporary name and renamed; the log and the manifest's two
  slots are the files written in place. A commit is an append to the log
  and one sync; making the data fast to read happens off the commit path.
- **Routing is done by compaction.** A read should probe one segment.
  Compaction partitions segments by key range, so a search of the
  partitions' fences picks the one a key can be in, and only the few
  segments not yet merged need a filter.

## The data model and the API

A key is a byte string; so is a value. `append` adds a value to a key's
run, `put` replaces the run with one value, and `delete` removes it. Writes
are staged until `commit`, which commits them as one batch: after a crash
the batch is there whole or not at all. `rollback` drops what is staged. A
`Txn` builds a batch apart and commits it the same way. `put_if` writes only
where the key's newest value is the one named.

A commit that returns `Err` has committed none of its batch and left none
of it staged. The exception is a failed sync, after which it is not known
whether the device holds the batch: the failure is kept, as any failed
sync, barrier or seal step of the store's is, and the store refuses every
later commit, `sync`, `flush` and `settle` in the failure's own words until
it is reopened. Reads go on.

`read_all` hands a key's values to a callback in the order they were
written; `count` says how many there are without reading them; `scan` hands
over keys from a starting key in key order. A deleted key is no key of a
scan's.

The `Db` is the writer and reads its own staged writes. `Db::reader` makes
a handle for another thread. A handle reads every commit made before each
read (`Isolation::Latest`), or the store as it stood when it asked for a
snapshot, or the writer's staged batch as well (`Dirty`).

When a commit is durable is the sync policy's: at every commit, at every
n-th, or only when the caller calls `sync` (`SyncPolicy`). `sync` makes
everything committed durable and leaves it in memory; `flush` also seals it
into segments; `close` flushes and waits for the background work.

Beside the store there is a second way to write the same format:
`SegmentWriter` takes sorted input and writes one segment, for data that is
written once and published.

## A store on disk

A store is a manifest and a log. Every other file is a segment the manifest
names, or is made from one and can be made again. That keeps what an open
must decide to two small files and the log's tail.

A store in the clear is a directory:

| file | what it is |
|---|---|
| `LOCK` | held under `flock` while the store is open |
| `manifest`, `manifest.alt` | the two slots the manifest is written to in turn |
| `wal-<id>` | the log's files; `spare-<id>`, a retired one kept for reuse |
| `seg-*.sup`, `pcs-*.sup` | level-0 pieces: segments a seal wrote, a `pcs-` one cut on the partitions' fences |
| `par-*.sup` | partitions: segments a merge wrote, their fences in the name |
| `ord-*.oidx` | a segment's ordered index |
| `zpg-*.zpg` | a segment's form file |
| `direct-<id>.tmp` | a run of ordered ingest, not yet named |
| `*.tmp` | any other file before its rename |
| `cov-*`, `wal-<id>.aside`, `<name>.guard`, `dir-lost` | left by a recovery: a run an open took, a log set aside, a failed directory sync (each in the glossary) |

The manifest names the live segments and the log sequence they cover; the
log holds every commit past that sequence. A segment the manifest does not
name is left over from an interrupted seal or merge, and the open removes
it. An ordered index and a form file are each a function of their segment:
no manifest names them, each is checked against its segment where it is
opened, and each is made again or set aside where it is missing or fails
its check.

A file the store has named never changes. New bytes go to a new file. That
is what lets a checkpoint share the store's segments by hard link, and what
lets a reader map a segment with no lock.

A store may instead keep its segments, ordered indexes and form files as
extents of one data file, `store.one`, with each manifest slot listing where
each lies (`Options::one_file`). The log, the slots and the runs stay files
of the directory. The engine names its files as in a directory, a rename or
a removal is a change to a table in memory, and the room a merge retires is
where a later file is written. The store's format version says which of the
two a store is (see [Formats and versions](#formats-and-versions)).

## The segment

A segment's index is stored in the shape a lookup uses, so a reader maps
the file and decodes nothing. That buys an open that builds nothing in
memory, an index that processes share through the page cache, and one
format for a server and a browser. It spends bytes: the index is not
compressed, and by default neither are the values.

The index is designed for the cost model of a structure that lives in
memory: the unit of transfer is a 64-byte cache line, and what is scarce is
dependent misses, not block reads. At that scale a B-tree's fanout buys
little, and what it pays for, cheap point inserts, the store never needs,
since a segment is written whole from sorted input. A hash table of 8-byte
slots, each holding a tag and the offset of the key's record in the file,
ends a lookup in one probe and a record read, and ends a miss at an empty
slot with no filter in front. Its capacity is the smallest power of two at
or under three-quarters load. The fields a lookup decodes have fixed widths,
because a variable-length code saves bytes on a path where latency is the
cost.

A segment a store writes has its regions in one order, records first:

- the **superblock** page, the first 4,096 bytes: a header written twice,
  and an extension that says where every other region lies;
- the **key section**, which is the index: a header, one record a key, in
  key order, holding the key and its extents; a fence of every n-th key; a
  directory of the records' offsets; the hash table; and a checksum row over
  the whole section;
- the **blocks**, which hold values. A block packs the runs of many keys, so
  that a compressor, where one is set, has more than one key's bytes to work
  on. Each chunk of a block is checksummed;
- the **block table**, last, which says where each block lies.

A segment written for publishing may also carry a **head reserve** after the
superblock, holding copies of the small regions a reader needs first
(`SegmentWriter::set_head_reserve`); a store's own segments carry none.

A point read hashes the key, probes the table, compares the key in the
record it lands on, and follows the record's extents to the values. A run
small enough is stored in the record itself, so reading it touches no
block; a run whose values all have one length is stored without length
prefixes and read as one copy. The hash is keyed by a seed the segment
carries, so keys cannot be chosen in advance to share a slot.

The key section is stored uncompressed and in the machine's byte order,
because a reader addresses it in the mapping with no decode step. The price
is file size, and that the format is little-endian only, which the open
checks.

The key section's checksums are verified once, at open by default, or piece
by piece at the first read that touches each (`Options::key_check`); a
block's are verified by the read that reaches it. Damage fails the open or
the read. It never answers as an absent key.

`Blob` reads this format over any byte source (`Bytes`): a mapping, bytes in
memory, an envelope. Over a mapping it borrows every byte and copies
nothing. Over a source that can only copy, it reads whole sections once. A
third reader, `SparseBlob`, fetches only the ranges a read plans, for a
segment behind a network: the superblock's extension and a head reserve let
it open in one round trip. The three are tested against each other.

## Writing

A commit does the least a durable commit can, an append and one sync, and
everything that makes the data fast to read is done afterwards on other
threads. That puts a commit's cost near the device's own. It spends read
work on recent data, which is found in memory tables and overlapping pieces
until a merge has placed it.

A commit appends its batch to the log as frames, ends it with a commit
frame, and, where the policy syncs, makes one `fdatasync`. Each record takes
the next sequence number, one count for the whole store's history, so a
manifest can say what it covers by one number. The same writes go into the
live table, a hash table in memory, where reads find them.

The log is laid in 4,096-byte pages. Each page begins with a header that
names the sequence a sync had made durable when the page was begun. At open
that lets damage be told from a torn tail: a commit a header names was
durable, so losing it is damage and the open refuses; the last commit, which
no header names yet, may have been torn by the crash, and the log ends
before it.

When the live table reaches the seal threshold, the commit freezes it,
starts a new one, and hands the frozen table to a seal thread, which writes
it out as a segment. The segment work then *lands* the seal, in the order
seals were handed, in two steps: readable, when its segment is published to
readers and its frozen table let go, and durable, when its sync has
returned and a manifest names it. A seal does not touch the log: the log
rotates by size, and a log file is retired once a durable manifest covers
every record in it, and kept to be taken again as a later log file
(`Options::recycle_wal`). Commits continue while seals run; a bounded number
of frozen tables may be in flight, and the writer waits only when that
bound is reached.

Keys that arrive above the store's greatest key take a shorter path, a run
of ordered ingest. They are already in their final order above every
partition, so each commit appends them to a segment open for append, ends
them with a commit marker and, where the policy syncs, syncs that file; the
log is not written, and the run's records take their sequence numbers in
the store's one history. When the run closes, its file joins as a piece.
The store detects such a run itself, since it knows its greatest key.

Under `SyncPolicy::Explicit` a commit's frames are held in the process until
a `sync`, a rotation or a size cap writes them; a held batch that a durable
manifest comes to cover is never written.

## Compaction and routing

Compaction is what routes a read. It rewrites what seals leave into
partitions that do not overlap, so a read goes to one of them by comparing
its key with boundaries it already holds. That buys a point read of one
segment with no filter in front of it. It spends write work: data is
written once by its seal and again by each merge that moves it.

A seal's segment is a level-0 piece. Pieces may overlap each other in key
range, so a read must consider each one over its key, newest first; each
has a Bloom filter in memory, handed over by its writer at its landing or
made at open, so that a piece without the key costs one cache line.

A merge rewrites pieces, and the partitions under them, into new partitions
cut by key range to a target size (`Options::partition_bytes`). Partitions
do not overlap. Each one's boundary is a fence, a short prefix of the first
key above it, and the state keeps the fences so that picking a key's
partition is a search of a small array already in cache. A merge rewrites
the ranges that have gathered enough pieces, not the store.

Routing is done this way because of what a lookup costs: probing a segment
that does not hold the key costs a cache miss, a filter in front of every
segment costs one too, and any structure consulted on every lookup that
grows with the number of keys pays a miss of its own. A fence is
information the reader already holds.

Where pieces lie wholly above their partition's last key, as an ordered
load's do, they become partitions by rename and nothing is rewritten. This
is promotion. A piece holding a key whose last write is a delete is not
promoted, since a partition holds no key without a value: a scan counts a
partition's records as the keys it answers.

A delete is a tombstone. A read starts at the newest source that holds a
tombstone for its key. A merge writes partitions, and nothing lies below a
partition, so a tombstone never outlives a merge: values under it are
dropped, and a key with nothing left is left out.

Both writers of segments, the seal and the merge, go through
`SegmentWriter` and emit the same shape.

## Reading

A read touches one partition and whatever has not yet been merged into it,
and takes no lock to do so.

A read takes the published state once and works from it. A key's values can
be in the one partition whose fences take the key, in the level-0 pieces
over it, in the frozen tables and in the live table, oldest to newest in
that order, and a read hands them over in the order they were written.
Where the store holds tombstones, the read first finds the newest source
with a tombstone for the key and starts there.

`count` answers without handing over a value. Where a caller knows every
value has one width, `count_fixed` answers from the extents' arithmetic, and
claims a count only when two independent quantities agree.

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

## Forms

The segment is a partition's raw form, and it is the right layout while the
store fits in memory. A second form holds the same records in another
layout, is built from the segment, and can be dropped and built again. Two
are built:

- The **compact form** holds the partition's records in groups of about two
  kilobytes, each compressed on its own with [LZ4](https://github.com/lz4/lz4), packed into 4,096-byte
  pages, with a fence of each page's first key and a Bloom filter over every
  key held resident at the file's tail. A point read finds its page by the
  fence and decodes one group. A read costs a decompression and saves page
  faults, so the form pays when the raw form does not fit in memory and
  loses when it does. Each thread keeps a small memo of decoded groups.
- The **stride form** holds, for a partition whose keys are a fixed prefix
  and a number and whose every key has one value of one width, the values
  alone, value `r` at `r * width`. Where the numbers are a run with no gaps
  a key's place is its number less the first, read with no search; where
  they have gaps the numbers are stored beside the values and a key's place
  is found by interpolation within an error the build measured
  (`Options::zpages_stride_sparse`).

Only one form serves a workload at a time. Two forms that are both read
make the memory they need the sum of both, so a store that fits in memory
with either alone stops fitting when both are read. A second form may
accompany the records only if the other paths never touch it, and which
form serves is chosen for the workload and never for the operation.

So one store-level word, the gate, says which form reads are served from,
and a controller sets it (`ZPages::Auto`, the default). The controller is a
state machine that reads no clock and names no engine type, so a test feeds
it a trace. It is given two signals: a model of whether the raw form fits
the memory the store has, read from the platform's count of the store's
memory, and a census of the major faults the handles take. While the model
says the raw form fits, nothing is counted. Where it may not, the handles
count their faults, and the controller buys the compact form when the
faults it would save have paid for its build, the rule of a ski rental. It
leaves the form when the reads stop faulting, after a trial of the raw form.
Between the compact and stride forms it converts a partition when the
saving since the form was first paid covers the build. A store whose model
always fits builds nothing and pays only the gate's test on each read.

A form file is bound to its segment by content: its trailer carries the
segment's identity, and every page's checksum is mixed with it. It is
checked against its segment before it serves, and every page is checked
before it is decoded, since LZ4 decodes damaged input into plausible bytes.
A page that fails takes the form file out of service and the read goes to
the raw form; damage in a form is never an absent key.

## Threads and publishing

Readers never take a lock and nobody waits for a reader. A reader follows
one pointer to an immutable state and keeps what it found until its
operation ends. That buys reads on other threads that neither slow the
writer nor wait for it. It spends memory: what a publish replaces stays
until the readers that could hold it have moved on.

The state holds the live segments, the live table and the frozen tables as
of one publish. Two parties publish, the writer and the segment work, each
by building a new state and swapping the pointer with one compare-and-swap.
Nothing a reader has reached through a state changes under it.

A reader pins before each operation by recording the current epoch in its
slot of a reader table. A publisher that replaces something bumps the epoch
and frees what it replaced only once no reader is pinned before the bump.
Neither side takes a lock and neither waits for the other: a reader that
holds a pin holds memory, nothing else. The one place something waits for
readers is under a cipher, where the cache must not free plaintext a reader
was lent.

The pin and the publisher's sweep are each a store and then a load of the
other side's word, the store-buffering shape, ordered by sequentially
consistent accesses. The engine's own code for the pins, the publish and a
shared table's stripes is written against `src/sync.rs`, which under
`cfg(loom)` is the atomics of [loom](https://github.com/tokio-rs/loom), a model checker,, and the models in
`src/db/loom_models.rs` explore every interleaving their bounds admit
(`sh scripts/check.sh loom`).

The threads of a store:

- the **writer**, the caller's own thread, which holds the `Db`;
- **seal threads**, one a seal in flight;
- the **segment work**, which lands seals in the order they were handed,
  starts merges, each on a thread of its own, and writes manifests;
- the **upkeep thread**, which keeps the block cache current. The upkeep is
  the writer's, lent: one atomic word says who holds it, every hand-over is
  one operation on that word, and the writer never takes a lock the upkeep
  thread holds;
- the **manifest thread**, which syncs the slots the segment work writes,
  through a directory handle of its own;
- a segment writer's **helper**, which syncs the file in slices as it is
  written and hashes its key section's checksum pieces
  (`SegmentOptions::sync_ahead`);
- **form builders**, and beside them threads that warm a form file into the
  page cache, sample a partition to choose its coding, and give the
  allocator's free pages back once forms are freed (the trim thread);
- under a cipher, the cache's evictor.

`Db::settle` waits for the seals and merges in flight, joining the upkeep
first. A store is open in one place at a time: the `LOCK` is taken before
the open reads the directory and given up last.

## Crashes

Crash safety is an order of steps, chosen so that a crash between any two
leaves a state the open understands. No step repairs another: a segment is
synced before a manifest names it, and the manifest is written last.

- **A commit** is a log append and one sync, or under a run of ordered
  ingest an append and a sync of the run's file. The batch is durable whole,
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
  its inputs are retired at its landing, once a manifest names its outputs.

An open takes the lock, reads both slots, takes the newest valid one, and
checks the store's format version before anything else. It syncs both slots
as it found them and checks the slot it takes against the directory before
it removes or writes anything; where the slot cannot be the store, it
refuses and leaves every file as found. A log file whose first sector is
zero is an empty log. Then it removes what the manifest does not name and
replays the log, and the runs of ordered ingest, as one history past the
manifest's sequence. What it replayed is readable at once; under
`SyncPolicy::Always` the open makes it durable before it returns, and under
another policy the next `sync` does.

A retired log file is taken again as a later one, and where every commit
syncs it is written ahead of the commits, so that a commit's sync writes
over blocks already allocated and commits no growth of the file. The file's
last life stays behind its new header. Every frame's check is seeded by the
file's id, so the old frames fail under the new one and the walk ends at
them; a crash that leaves the name on the last life's header leaves a log
with nothing in it.

A failure is kept, never retried. Linux reports a writeback error once and
marks the pages clean, so a second sync would answer `Ok` over bytes the
device never took. A failed sync or barrier of any of the store's files, a
seal that fails at any step, and a write that cannot be put back are kept
(`Db::lost`). The one barrier answered otherwise is the directory's for a
new log file's or run's name: each such name is given a second entry, a
guard, and the directory is synced again; only where that fails too is the
failure kept. Once a failure is kept the seal queue stops, no manifest is
written, and every commit, `sync`, `flush` and `settle` after it answers the
first failure in its own words until the store is reopened. Reads go on.
The reopen reads what the device holds, and a commit is promised only by a
call that answered `Ok` over it.

The store is held to that by cutting its history. The tests' file layer
(`tests/cutfs`) sits under the whole test binary, keeps of each file and
directory only what a sync of it covered, and at a cut drops or tears the
rest by 512-byte sector, each directory at one of the states its changes
passed through; it fails a sync as Linux does, losing the pages dirty at it.
`tests/power.rs` cuts a store at every step from its creation's first, under
each sync policy, in the clear, under a cipher and in one file, and holds
each reopen to a prefix of what was committed that holds every promised
commit; with the log's sync or the directory's taken out, the same
histories fail. `tests/kill.rs` kills a child that commits without end and
finds every acknowledged batch in the reopened store. The fuzz's crash is
such a cut.

What the design pays for this is stated in `bench/DESIGN.md` as acceptable
losses: the commits of the last sync before a crash, in the log or in a
run, are named by nothing durable yet, so damage among them reads as a torn
tail, which spares a sync a second barrier; the log's page headers, paid at
every commit, which make damage to any earlier synced commit a refusal; and
a durable open's two syncs of what it replayed.

## Memory

A store in the clear holds little memory of its own. Segments are read
through mappings, so their bytes are the kernel's page cache, shared between
processes and taken back by the kernel under pressure. What the process
itself holds is the unsealed tables, the block cache, a scan's snapshot of
the unsealed keys, and what a seal or a merge has in flight. The tables are
bounded by the seal threshold and the number of seals in flight, and the
block cache by a budget of its own (`Options::scan_cache_bytes`).

How mappings are advised follows what the store is doing: random while it
answers point reads, the kernel's default while it scans
(`ReadAdvice::Adaptive`).

A store larger than memory reads at the rate of its page faults, and that
is where the compact form earns its place: it trades CPU on each read for
fewer pages touched. The controller described under [Forms](#forms) decides
when, from the memory the platform says the store has rather than from the
store's own count.

## Under a key

Encryption is kept out of the read path. A store in the clear runs no
instruction for it, and each way of keeping data under a key is placed
where it leaves the readers as they are: around a finished file, under the
filesystem, or behind the one module through which the store reaches its
files.

- **A finished segment, published.** `supdb::crypt` wraps the file in an
  envelope: a header, then the file in chunks, each encrypted and
  authenticated on its own under a cipher the caller supplies. An envelope
  is itself a byte source, so the same readers read it, natively and in the
  browser. A reader decrypts each part once, on first touch.
- **A live store, by the kernel** (`Encryption::Kernel`). Linux encrypts the
  store's directory. The page cache holds plaintext, so no read path
  changes. It protects the device and does not authenticate.
- **A live store, by the store** (`Encryption::Cipher`). Every file the
  store writes is an envelope under a key drawn for that file, and the
  caller's key wraps the one key that protects those (`crypt::KeyWrap`).
  The file names are sealed too. The cipher is in the process, so the kernel
  cannot hold the plaintext: the store keeps a cache of its own, decrypts a
  chunk where it is first read, and gives memory back past a budget. A file
  being written is in memory until it is finished and has its envelope. A
  caller that keeps the store's mark (`CipherMark`) and hands it back to the
  open has a store taken back to an earlier copy, or another store under the
  same key, refused.

Two rules keep the third from costing the others anything. The **door**:
every file, mapping, advice, sync and `/proc` read in the library goes
through seven modules, so there is one place where a store's files are
plain files or envelopes, and a lint holds it. The **wall**: no module of
the forms names the encryption, and none of the encryption names a form.
And a store in the clear pays nothing for encryption, not an instruction on
a read path, which the `cost` check counts by function against the base.
The headers of `src/crypt.rs`, `src/db/vault.rs`, `src/db/pager.rs` and
`src/db/dirkey.rs` say what each layout refuses and what it does not.

## The browser

The read path is `blob`, `flatindex`, `block` and `bytes`, and it compiles
to wasm with no engine in it. It is synchronous throughout, because a lookup
returns a borrow into the index and a borrow cannot be held across an
`await`. The waiting is done in JavaScript: a page cache over ranged HTTP
fetches the ranges a read will touch, and the read then runs with no miss.
Knowledge of the format stays in Rust; the one exception is the envelope's
layout, which the browser's decrypter also knows and which a checked-in file
holds both to. [`web/README.md`](../web/README.md) describes the reader.

## Formats and versions

Each kind of file carries a magic with its version, and every manifest slot
records one format version for the store as a whole: 4 for a store of files
(`STORE_FORMAT`) and 5 for one kept in one file (`STORE_FORMAT_ONE`).
[The file layout](layout.md) gives both to the byte, and says what this
release reads of older files and what a later release reads of these.

An open reads a store of format 2, or 3, the same store kept in one file,
and rewrites both of its slots at the current format as it opens it, so a
release that reads only 2 and 3 then refuses the store. It refuses any other
version, older or newer, a store with no readable slot among them, with an
error that names the store's version and the versions it reads, before
anything in the directory is synced, removed, replayed or written
(`STORE_FORMAT_OLDEST`).

A magic moves when an older reader would misread the file, and does not
when the older reader would refuse it anyway or would skip what is new. A
field added behind what an older reader reads, which that reader never
reaches, moves nothing. A magic that moves moves the store's version with
it.

## How it is held

Three mechanisms keep the design's claims true as the code changes.

- **The gate**, `sh scripts/check.sh`, is the one definition of the checks,
  and CI calls it by the same group names. Beside building and testing, it
  runs every test again with a form file serving the store and again with
  the store in one file, holds the door by lint, holds a set of lists that
  may only shrink, and reads the checked-in stores of every format with a
  second reader written from [the file layout](layout.md) alone. Outside the
  default set it runs the lock-free protocols under the model checker, the
  instruction counts by function, and the fuzz past the gate's seeds.
- **The suite**, under `bench/`, measures the engine against [LMDB](https://github.com/LMDB/lmdb), [RocksDB](https://github.com/facebook/rocksdb)
  and [FASTER](https://www.microsoft.com/en-us/research/project/faster/), each comparison matched in what it guarantees. A run writes
  one row of raw samples, the figures are drawn from the committed rows, and
  a row is judged against the last rows of its machine class
  ([`bench/DESIGN.md`](../bench/DESIGN.md#the-gate)).
- **The arms.** Many fields of `Options` exist so that the suite can run
  another shape beside the default in one process
  ([`bench/DESIGN.md`](../bench/DESIGN.md#arms)). They are how a default is
  chosen, and an engine default changes only once the suite has read it
  better.

A measurement is cited as the command that reproduces it at the commit it
ran at. `CLAUDE.md` has the rules for measuring and for changing the code.

## References

The index's cost model and the choices beside it draw on these:

- Aggarwal & Vitter, [*The Input/Output Complexity of Sorting and Related
  Problems*](https://dl.acm.org/doi/10.1145/48529.48535), CACM 1988.
- Brodal & Fagerberg, [*Lower Bounds for External Memory
  Dictionaries*](https://dl.acm.org/doi/10.5555/644108.644201), SODA 2003.
- Athanassoulis et al., [*Designing Access Methods: The RUM
  Conjecture*](https://openproceedings.org/2016/conf/edbt/paper-12.pdf),
  EDBT 2016.
- Pătrașcu & Thorup, [*Time-Space Trade-Offs for Predecessor
  Search*](https://dl.acm.org/doi/10.1145/1132516.1132551), STOC 2006.
- Fredman, Komlós & Szemerédi, [*Storing a Sparse Table with O(1) Worst
  Case Access Time*](https://dl.acm.org/doi/10.1145/828.1884), JACM 1984.
- Crotty, Leis & Pavlo, [*Are You Sure You Want to Use MMAP in Your
  Database Management System?*](https://www.cidrdb.org/cidr2022/papers/p13-crotty.pdf),
  CIDR 2022.

## The source by file

The browser reader is under `web/` and the suite under `bench/`.

| file | what it holds |
|---|---|
| `src/lib.rs` | the crate's root: what is public, and on which target |
| `src/error.rs` | the error every public call answers, and the kinds it reads from what failed |
| `src/sync.rs` | the atomics the lock-free protocols are written against: the standard library's, or the model checker's under `cfg(loom)` |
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
| `src/db/loom_models.rs` | the pins, the publish and a stripe's hold under the model checker |
