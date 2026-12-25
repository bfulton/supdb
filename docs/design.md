# Design

How supdb works and why it is built this way. [The glossary](glossary.md)
defines its words and opens with
[a table](glossary.md#the-standard-terms) from the standard terms of the
literature to the ones used here. [The file layout](layout.md) gives every
file to the byte. [`docs/measurements.md`](measurements.md) holds the
measurements behind the decisions, each as the command that reproduces it
at a commit, [`bench/DESIGN.md`](../bench/DESIGN.md) says how a quantity is
measured, and [`ROADMAP.md`](../ROADMAP.md) holds what is open.

## What the store is

Supdb is an embedded key-multivalue store: a key holds an ordered list of
values, called its run. There is one writer, and any number of readers on
other threads that take no lock.

The engine is a log-structured merge-tree (LSM-tree) of two levels. A commit
appends to a write-ahead log and to a memtable. A full memtable is flushed
to level 0 as sorted, immutable files whose key ranges may overlap.
Compaction merges those into level 1, whose files, called partitions, cover
disjoint key ranges.

```text
 WRITE                                                 READ, newest to oldest

 commit --+--> log (WAL): append, one sync
          |
          +--> live table (active memtable) .......... hash probe
                   | freeze, at the seal threshold
                   v
               frozen tables (immutable), at most 3 .. hash probe each
                   | seal (memtable flush)
                   v
 L0            pieces: key ranges may overlap ........ Bloom filter each,
                   |                                   then a hash probe
                   | merge (compaction), or
                   | promotion (a rename) for ascending keys
                   v
 L1            partitions: disjoint key ranges ....... fence search picks one,
                   :                                   then a hash probe
                   : built only where it pays
                   v
               form file: a partition's records ...... in place of the
               again, compact or stride                partition's own file

 ascending keys --> run file: append, one sync --> joins L0 when it closes

 manifest: two slots written in turn; names the files of L0 and L1 and the
           log sequence they cover
```

It departs from a textbook LSM-tree in five ways:

- **Segments are hash-indexed, and read where they lie.** A segment (an
  SSTable) carries a hash table over its keys, with small values inside the
  index records and no compression by default. A lookup is arithmetic on
  mapped bytes, and nothing is decoded at open. The records are also in key
  order, for scans.
- **Ascending keys are not rewritten.** Keys above every key in the store,
  with values small enough for the index, are appended straight to a
  segment, whose file then becomes a partition by rename: no log write, no
  flush and no compaction.
- **A partition can have a second physical layout.** The engine builds a
  compressed layout, or a plain array of values, beside a partition's own
  file where what it measures of the workload says that is faster, and
  switches back when it is not ([Forms](#forms)).
- **Files are read through `mmap`.** The page cache is the buffer pool. The
  known objections are answered in
  [Reading through a mapping](#reading-through-a-mapping).
- **Readers use epochs.** A read pins an epoch and follows one pointer to an
  immutable version of the store. It takes no lock and touches no reference
  count.

The problem all of this serves is reading. A point read and an ordered scan
should cost as little as the hardware allows, from a mapped file on a server
and from a browser that fetches byte ranges of the same file out of object
storage. No one layout is fastest for every workload: data that fits in
memory wants no decoding, data far larger than memory wants fewer pages
touched, and keys that are consecutive numbers want no search.

The store pays in bytes on disk and in code. Segments are not compressed by
default, a second layout is a second copy, and each layout must be held
correct beside the others. Every quantity the design is willing to lose is
in [`bench/DESIGN.md`](../bench/DESIGN.md#acceptable-losses), with what the
loss buys.

## The data model and the API

Keys and values are byte strings. `append` adds a value to a key's run,
`put` replaces the run with one value, and `delete` removes it. Writes are
staged until `commit`, which commits them as one batch: after a crash the
batch is there whole or not at all. `rollback` drops what is staged. A `Txn`
builds a batch apart and commits it the same way. `put_if` is a
compare-and-set on a key's newest value.

`read_all` hands a key's values to a callback in the order they were
written, `count` says how many there are without reading them, and `scan`
hands over keys from a starting key in key order.

A sync policy (`SyncPolicy`) says when a commit is durable: at every commit
(the default), at every n-th, or only when the caller calls `sync`. `flush`
also writes everything committed into segments.

**Isolation.** Writes are serial: there is one `Db`, and a `Txn` borrows it
exclusively, so no two transactions that write overlap. The `Db` reads its
own staged writes. `Db::reader` makes a handle for another thread, whose
isolation is one of three:

| `Isolation` | what a read sees | in standard terms |
|---|---|---|
| `Latest`, the default | every commit made before the read began, nothing staged; one read or scan sees one version throughout | read committed, with a snapshot per operation |
| `Snapshot` | the store as of `Reader::snapshot`, until `Reader::release` | snapshot isolation; since the writer is serial, a snapshot is a prefix of the commit order, and a read-only transaction over it is serializable |
| `Dirty` | the writer's staged batch as well, which may yet be rolled back | read uncommitted |

Under `SyncPolicy::Always` a handle reads a batch only once its sync has
returned. Under the other policies it reads a batch from its commit, before
the batch is durable.

**Limits.** A key is at most 65,535 bytes (`MAX_KEY_LEN`), and a value is a
little under 4 GiB (`MAX_VALUE_LEN`); a longer one is refused at the write.
One segment's index records are bounded at 4 GiB (`flatindex::MAX_RECS`),
and a merge cuts its output below that. The store as a whole has no fixed
size limit: it grows by adding partitions. The browser's reader refuses an
object of 4 GiB or more.

**Platforms.** The engine runs on little-endian Unix. The checks run it on
Linux on x86-64 and arm64, and on macOS on arm64. Choosing a layout at run
time, and both ways of encrypting a live store, need Linux. The reader alone
also builds for `wasm32`.

A sorted data set that is written once needs no engine: `SegmentWriter`
writes one segment, which the same readers read.

## A store on disk

A store is a manifest and a log. Every other file is a segment the manifest
names, or is made from one and can be made again.

| file | what it is |
|---|---|
| `LOCK` | held under `flock` while the store is open |
| `manifest`, `manifest.alt` | the two slots the manifest is written to in turn |
| `wal-<id>` | the log's files; `spare-<id>`, a retired one kept for reuse |
| `seg-*.sup`, `pcs-*.sup` | level-0 pieces: segments a seal wrote, a `pcs-` one cut at the partitions' boundaries |
| `par-*.sup` | partitions, with their key range in the name |
| `ord-*.oidx` | a segment's ordered index |
| `zpg-*.zpg` | a partition's form file |
| `direct-<id>.tmp` | a run of ordered ingest, not yet named |
| `*.tmp` | any other file before its rename |
| `cov-*`, `wal-<id>.aside`, `<name>.guard`, `dir-lost` | left by a recovery; each is in the glossary |

The manifest names the live segments and the log sequence they cover. The
log, or a run of ordered ingest, holds every commit past that sequence. A segment the manifest does not
name is left over from an interrupted flush or merge, and the open removes
it. An ordered index and a form file are functions of their segment: no
manifest names them, each is checked against its segment where it is opened,
and each is made again or set aside where it is missing or fails its check.

A file the store has named never changes. New bytes go to a new file, which
is renamed into place. That lets a checkpoint share segments by hard link,
and lets a reader map a segment with no lock. The log and the manifest's two
slots are the files written in place.

A store may instead keep its segments, ordered indexes and form files as
extents of one data file (`Options::one_file`). Each manifest slot then
lists where each lies, and the log, the slots and the runs stay files.

## The segment

A segment is this store's SSTable: an immutable sorted file with its own
index. A store writes its regions in one order:

- the **superblock**, the first 4,096 bytes, which says where every other
  region lies;
- the **key section**, which is the index: one record a key, in key order,
  holding the key and either its values or where they lie; every n-th key
  copied out, to start a search; a directory of the records' offsets; the
  hash table; and a row of checksums;
- the **blocks**, which hold the values too large for a record. A block
  packs the runs of many keys and is checksummed by the chunk;
- the **block table**, which says where each block lies.

The hash table has 8-byte slots, each a tag and the offset of the key's
record, and is at most three-quarters full. A point read hashes the key,
probes the table and compares the key in the record it lands on. A run of up
to `Options::inline_bytes` (256) is in the record itself, so reading it
touches no block. A key that is not there ends at an empty slot, so a
partition needs no filter in front of it. The hash is keyed by a seed the
segment carries, so keys cannot be chosen in advance to share a slot.

The index is designed for data in memory, where the unit of transfer is a
64-byte cache line and the scarce thing is dependent misses. A B-tree's
fanout buys little there, and its cheap point inserts are never needed,
since a segment is written whole from sorted input. Fields have fixed
widths, because decoding a variable-length code costs time on the path where
latency is the cost. The price is file size, and a little-endian format,
which the open checks.

The key section's checksums, which cover the values stored inline, are
verified once: at open by default, or piece by piece at the first read that
touches each (`Options::key_check`). A block's are verified by the first
read of it through an open segment. Damage found by either is an error,
never an absent key.

`Blob` reads this format over any byte source (`Bytes`). Over a mapping it
borrows every byte and copies nothing. `SparseBlob` fetches only the ranges
a read plans, for a segment behind a network; a segment written for
publishing can carry copies of its small regions near the front
(`SegmentWriter::set_head_reserve`), so that it opens in one round trip.

## Writing

A commit does the least a durable commit can, an append and one sync.
Making the data fast to read is done afterwards on other threads. The cost
is read work on recent data, which is in memory tables and overlapping
level-0 files until a merge has placed it.

A commit appends its batch to the log as frames, ends it with a commit
frame, and, where the policy syncs, makes one `fdatasync`. Each record takes
the next sequence number in one count for the store's whole history, so a
manifest says what it covers with one number. The same writes go to the
**live table**, the active memtable, which is a hash table.

The log is laid in 4,096-byte pages. Each page begins with a header that
names the sequence a sync had made durable when the page was begun. That
tells damage from a torn tail at open: a commit that a header names was
durable, so losing it is damage and the open refuses, while the last commit
may have been torn by the crash and ends the log before it.

When the live table reaches the **seal threshold**, the commit freezes it,
starts a new one, and hands the **frozen table**, an immutable memtable, to
a thread that flushes it. This is a **seal**. Its output is cut at the
partitions' boundaries into one level-0 file for each partition its keys
touch, called a **piece**. The new files are then installed in the published
version, a **landing**, in the order the seals were handed out and in two
steps: readable, when readers see them and the frozen table is let go, and
durable, when their syncs have returned and a manifest names them. Commits
go on while seals run. At most three frozen tables stand at once
(`FROZEN_CAP`), and the writer waits when that list is full.

The log is rotated by size, not by a seal. A log file is retired once a
durable manifest covers every record in it, and is kept to be written over
as a later one (`Options::recycle_wal`).

A **run of ordered ingest** is the path for keys that arrive above the
store's greatest key with an inline value. They are already in their final
order, so a commit appends them to a segment open for append and syncs that
file, and the log is not written. The keys wait in an ordered table in
memory for reads and scans. When the run closes, its file joins level 0 as
it is. The store detects such keys itself. Other engines call this direct or
bulk ingestion; here each commit of it is durable on its own.

Under `SyncPolicy::Explicit` a commit's frames are held in the process until
a `sync`, a rotation or a size cap writes them. A held batch that a durable
manifest comes to cover is never written to the log.

## Compaction and routing

Compaction, called a **merge** here, is what routes a read. It rewrites
level-0 pieces, and the partitions under them, into new partitions cut to a
target size (`Options::partition_bytes`, 64 MiB). A partition's boundary is
a **fence**, a short prefix of the first key above it. The published version
holds the fences in one array, so finding the one partition a key can be in
is a search of memory already in cache, and no file is probed in vain.

A partition's range is due for a merge when `Options::l0_trigger` (4) pieces
lie over it. A merge takes ranges that are due, up to 64 MiB of partitions
at a time, and leaves the rest of the store alone. `flush` merges every
range that has a piece.

Pieces may overlap, so a read considers each piece over its key, newest
first. Each has a blocked Bloom filter held in memory, of 10 bits a key and
4 probes in one 64-byte block, so a piece without the key usually costs one
cache line. Partitions carry no filter: any structure that is consulted on
every lookup and grows with the number of keys pays a miss of its own, and
the fences have already said which file to read.

Where pieces lie wholly above their partition's last key, as an ascending
load's do, they become partitions by rename. This is **promotion**, the
trivial move of other LSM-trees. A piece holding a key whose last write is a
delete is not promoted, since every record of a partition holds a value.

A delete writes a tombstone, and so does a `put`, whose value lies above it.
A read starts at the newest source with a tombstone for its key. A merge
writes level 1, which has nothing below it, so no tombstone outlives a
merge: the values under it are dropped, and a key with nothing left is left
out.

## Reading

A read takes the published version once and works from it. A key's values
can be in the live table, in a frozen table, in the pieces over the key, and
in one partition. The read finds the newest of these with a tombstone for
the key, and hands over the values from there on in the order they were
written.

`count` answers without handing over a value. Where a caller knows every
value has one width, `count_fixed` answers by arithmetic on the records, and
claims a count only when two independent quantities agree.

A scan seeks to its first key in each source and merges them. Two structures
make that cheap:

- The **ordered index** holds eight bytes a key, the bytes after the
  segment's common prefix, so a seek is a binary search over words and reads
  a record only where two keys tie.
- The **block cache** holds merged results, not disk blocks. For each
  stretch of 64 partition records that a scan reads beneath unsealed
  writes, it keeps one sorted, merged copy, so the next scan walks that
  where it would merge again. The copies are kept current with each commit.

## Amplification

These follow from the defaults in `Options::default` and the code named. `D`
is the key and value bytes the partitions hold and `T` is the seal threshold
in the same unit.

**Read.** A point read probes the live table, at most three frozen tables,
the Bloom filter of each piece over the key's partition, and one partition.
A range is merged at four pieces, so there are normally up to three, and
more while merges are behind. The standard formula for a blocked filter of
this shape gives a false-positive rate near 1.3%, so a piece without the key
is rarely read. A read of a key last written by `put` stops at the newest
source that holds it. After a `flush` one partition is all there is to
probe.

A partition lookup touches a hash slot and a record. Where neither page is
in memory, a read of an inline value therefore takes about two page faults
from the raw form, and it takes at most one from the compact form.

**Write.** The seal threshold follows the store's size
(`Reader::seal_threshold`):

| `D` | `T` | rule |
|---|---|---|
| up to about 230 MiB | 14% of `D`, and at least 1 MiB | `Options::seal_max_pct`, 10% of the estimated file size, 1.4 `D` |
| to about 370 MiB | 32 MiB | `Options::seal_bytes` |
| above that | 8.75% of `D` | the estimated file size over 4 × `Options::l0_trigger` |

Take new keys drawn uniformly, and merges that keep up. A merge then takes
four pieces beside each partition it rewrites, and writes both:

```text
 bytes merged per new byte   = 1 + D / (4 T)      2.8 to 3.9 for D over 8 MiB
 bytes written per new byte  = 1 (log) + 1 (seal) + 1 + D / (4 T)     4.8 to 5.9
```

These are key and value bytes, before the format's own overhead. Were `T`
fixed, the factor would grow with the store. A leveled LSM-tree bounds it by
adding levels; this one bounds it by growing the memtable, and so keeps the
one level a read has to probe. Keys that take the run of ordered ingest are
written once: the file a commit appends to is the file the partition keeps.

The table stops growing when its records reach a quarter of the index's
limit, 1 GiB (`MemTable::recs_bound`), and under a memory limit it is also
sealed at its share of the room (`Options::room_top`). Past either point `T`
stands still and the factor grows with the store. What the growing table
costs is memory, and a log whose length, and so whose replay after a crash,
follows the store's size.

**Space.** A partition takes about 1.4 times its key and value bytes in the
suite's shape (`DATA_PER_FILE`), most of the rest being the index. To that
add the values that newer pieces supersede, until their range is merged; the
outputs of a merge beside its inputs, until it lands; the log and one
retired file of it; and a compact form where one is built, which is a second
copy.

**A held snapshot** keeps every file, table and version that was retired
after it was taken, until it is released. Rewriting the store under a
snapshot therefore keeps the old store as well, in memory for what was in
tables and on disk for what was in files. The writer never waits for it.

These are derived from the code. What the suite measures of them is
`device_read_bytes_per_op`, `device_bytes_per_byte` over the ordered load,
`bytes_on_disk_per_byte` and `held_disk_bytes_per_byte`
([`bench/DESIGN.md`](../bench/DESIGN.md)).

## Forms

A **form** is a physical layout of a partition's records. The segment is the
**raw form**. Every read path can use it, and it is the right one while the
store fits in memory. A second form holds the same records in another
layout, is built from the segment, and can be dropped and built again. Two
are built:

- The **compact form** compresses records in groups of about two kilobytes
  with [LZ4](https://github.com/lz4/lz4) and packs the groups into
  4,096-byte pages. The first key of each page and a Bloom filter over every
  key are held in memory, so a point read touches at most one page of the
  file and decodes one group. It spends CPU on each read to save page
  faults. It needs a partition whose values are all inline, and a record too
  large for a page is read from the raw form. Each handle keeps a small
  cache of decoded groups.
- The **stride form** is a plain array of values: value `r` is at
  `r * width`, and a read is arithmetic with no search. It needs a partition
  whose keys are a fixed prefix and consecutive numbers of one width, and
  whose every key has one value, all of one width of at most a page. A
  variant for numbers with gaps is off by default
  (`Options::zpages_stride_sparse`).

Two layouts that are both read need the memory of both, so a store that fits
in memory with either alone can stop fitting. The layout is therefore chosen
for the workload and not for the operation: one store-level word, the gate,
says whether reads go to the raw form or to the form files. Within that, a
partition's form file is compact or stride, and where memory is left over
the partitions whose reads cost the most are served raw
(`Options::zpages_hot_raw`).

A form file carries the identity of its segment, and every page's checksum
is mixed with it. A page is checked before its first decode, since LZ4
decodes damaged input into plausible bytes. A page that fails takes the form
file out of service, and the read goes to the raw form.

### How a form is chosen

A controller (`ZSelect` in `src/db/zselect.rs`) sets the gate under
`ZPages::Auto`, the default. It weighs decoding against page faults, and
takes the time and its inputs from its caller, so a test feeds it a trace.
[Its measurements](measurements.md#forms) are under the same name.

| input | where it comes from |
|---|---|
| `B`, the memory for file pages | the cgroup's limit or the machine's memory, or `Options::memory_budget`, less the process's anonymous memory and a margin |
| `raw`, faults a read in the raw form | a model: two sets of pages, the partitions' hash tables and records, each read uniformly under an LRU cache of size `B` (Che's approximation); zero while both fit |
| `z`, faults a read in the compact form | a model: the share of the form's pages that does not fit in `B`, with the form's size taken from a sample of partitions |
| faults and operations | counted by the handles' threads each 100 ms, only while `raw` says the store may not fit |
| `t_f`, `t_z`, `t_hit` | the time of a page fault, of a read that decodes and of one that does not: measured, with priors until then |

The rules follow from one quantity, the break-even saving *s*: the faults a
read must save to pay for its decode.

```text
 s       = (t_z - t_hit) / t_f
 suspect : raw >= s / 2, or the memory group is refaulting
 buy     : raw - z >= 1.5 * s, predicted and measured, and
           sum over reads of t_f * (faults - z - s)  >=  build
 leave   : raw < s / 4, or the measured saving < s, or a trial of raw holds

 faults  = measured faults a read
 build   = CPU time of the build + the time its displaced cache costs
```

1. Until the store is suspect it serves the raw form. Nothing is counted,
   and a read pays the gate's test alone.
2. While it is suspect, faults are counted, and the compact form is bought
   once the time it would have saved so far has paid for its build. This is
   the ski-rental rule: it bounds what is spent on a workload that ends
   early.
3. It goes back to the raw form when the model says that fits again, or when
   the form stops earning its decode. Where reads of the form stop faulting,
   the raw form is served as a trial, and kept unless the form would save
   1.5 times the break-even again.

Two switches are at least a minute apart, and at least ten times the last
build's length. Files are kept for a time after a switch back, so that a
return does not pay for the build again. A build may also start ahead, as
partitions land, once the raw form's pages pass half of `B`
(`Options::zpages_land_pct`). Its files are not read until the form is
bought, and since they are built, the predicted saving alone can buy it. A store well inside its memory builds nothing.

A build writes the stride form in place of the compact one where the keys
and values qualify and the values alone fit in `B`. After that each
partition may be converted between the two, when the time the other form
would have saved, on the reads it has had, exceeds the price of building it.
A store in memory is served raw whatever its keys are.

## Threads and publishing

A reader follows one pointer to an immutable **state**, the version of the
store as of one publish: the live segments, the live table and the frozen
tables. Two parties publish, the writer and the thread that installs seals
and merges, each by building a new state and swapping the pointer with one
compare-and-swap.

Memory is reclaimed by epochs. A reader pins before each operation by
recording the current epoch in its own slot of a reader table. A publisher
that replaces something bumps the epoch, and frees what it replaced once no
reader is pinned before the bump. Neither side waits for the other: a pin
holds memory and nothing else. The one exception is a store under a cipher,
where the cache waits for readers before it frees plaintext it lent them.

The pin and the publisher's sweep are each a store and then a load of the
other side's word, the store-buffering shape, ordered by sequentially
consistent accesses. The engine's own code for the pins, the publish and a
shared table's stripes is written against `src/sync.rs`, which under
`cfg(loom)` is the atomics of [loom](https://github.com/tokio-rs/loom), a
model checker, and the models in `src/db/loom_models.rs` explore every
interleaving their bounds admit (`sh scripts/check.sh loom`).

The threads of a store:

- the **writer**, the caller's own thread, which holds the `Db`;
- **seal threads**, one a seal in flight;
- the **segment work**, which installs seals in order, starts merges, each
  on a thread of its own, and writes manifests;
- the **upkeep thread**, which keeps the block cache current. That work is
  the writer's, lent: one atomic word says who holds it, and the writer
  never takes a lock the upkeep thread holds;
- the **manifest thread**, which syncs the slots;
- a segment writer's **helper**, which syncs a file in slices as it is
  written;
- **form builders**, and threads that warm a form file into the page cache,
  sample partitions, and give freed pages back;
- under a cipher, the cache's evictor.

## Crashes

Crash safety is an order of steps, chosen so that a crash between any two
leaves a state the open understands.

- **A commit** is a log append and one sync, or in a run of ordered ingest
  an append and a sync of the run's file. The batch is durable whole, or its
  frames fail their check and replay stops before it.
- **A seal** writes its segment under a temporary name, renames it,
  publishes it to readers, syncs it, and only then is a manifest written
  that names it. A crash before the manifest leaves a file no manifest names
  beside a log that still holds its writes: the open removes the one and
  replays the other.
- **A manifest** is written into whichever slot does not hold the newest
  manifest known durable, and synced. A crash tears at most that slot, and
  the open takes the other.
- **A merge** starts only over inputs that a manifest on the device names,
  and its inputs are retired once a manifest names its outputs.

An open takes the lock, takes the newest valid slot, and checks the format
version and then the slot against the directory before it removes or writes
anything. Where the slot cannot be the store, it refuses and leaves every
file as found. Then it replays the log and the runs of ordered ingest as one
history past the manifest's sequence. Under `SyncPolicy::Always` it makes
what it replayed durable before it returns.

A log past a length is not copied (`Options::found_log_bytes`). The replay
checks every batch and notes where each record lies in its file, and the
notes stand as a frozen table over the file's own bytes, which reads answer
from as from any other. A long file is read in stretches, a thread to each,
which begins behind the first commit it finds there. A stretch counts only
where the walk of what comes before it arrives at that commit, and from
anywhere else it is read again, so the answer is that of one walk from the
file's start. The open hands the table's seal over before it returns, and the
store's next commit begins a log file of its own behind the ones found. A
scan that comes before the seal has put the table in key order takes the
window of keys it needs in one pass over the notes.

What no caller waits for, the segment work's thread does behind the open,
before anything else. It syncs both slots as the open read them. Then it
removes what the manifest does not name, so that the slot a power cut leaves
names no file that is gone. A sync there that fails is kept, as below. Where
the log's last file ends in a batch that never committed, the open begins the
next file behind it, and the thread cuts the old one.

A commit that returns `Err` has committed none of its batch, unless what
failed is a sync, after which it is not known what the device holds. A
failure of that kind is kept, never retried. Linux reports a writeback error
once and marks the pages clean, so a second sync would answer `Ok` over
bytes the device never took. A failed sync, a seal that fails, and a write
that cannot be put back are all kept (`Db::lost`): no manifest is written
after them, and every later commit, `sync`, `flush` and `settle` answers the
first failure until the store is reopened. Reads go on.

The tests hold the store to this by cutting its history. A file layer under
the whole test binary (`tests/cutfs`) keeps only what a sync covered, drops
or tears the rest by 512-byte sector, and fails a sync as Linux does.
`tests/power.rs` cuts a store at every step under each sync policy and holds
each reopen to a prefix of what was committed that holds every promised
commit. `tests/kill.rs` kills a child that commits without end and finds
every acknowledged batch.

One case is given up for speed: damage among the commits of the last sync
before a crash reads as a torn tail, since nothing durable names them yet.
Naming them would cost a second sync a commit. `bench/DESIGN.md` states it
as an acceptable loss.

## Memory

Segments are read through mappings, so their bytes are the kernel's page
cache, shared between processes and taken back under pressure. The process
itself holds the unsealed tables, the block cache, the pieces' filters, the
parts of the form files kept resident, a scan's sorted view of the unsealed
keys, and what seals and merges have in flight. The tables are bounded by
the seal threshold and the number of seals in flight. Frozen tables and the
block cache each have a budget of their own, by default an eighth of memory
(`Options::frozen_bytes`, `Options::scan_cache_bytes`).

### Reading through a mapping

Crotty, Leis and Pavlo (CIDR 2022, below) give four reasons not to use
`mmap` in a database. Each, and where this store stands:

- **Transactional safety.** The kernel may write a dirty mapped page back
  before its transaction commits. Here file mappings are read-only and a
  named file never changes. All writes to files go through write calls and
  explicit syncs, so there is no dirty mapped page to write back.
- **I/O stalls.** A read of a page that is not in memory is a page fault,
  and it blocks the calling thread. The store does not remove this: there is
  no asynchronous read, and a caller that wants several reads in flight uses
  several threads. It reduces the stalls. Mappings are advised as random
  while the store answers point reads and as the kernel's default while it
  scans (`ReadAdvice::Adaptive`), out of core a scan asks for its pages
  ahead with `MADV_WILLNEED`, and the compact form takes a point read to one
  page. Appending a commit to the log and syncing it read no segment.
- **Error handling.** Checksums are verified as [The segment](#the-segment)
  says, once for each open and not each time the kernel reads a page in, so
  a page that the device returns wrong later, with no error, is not caught.
  An I/O error under a mapped read, or a file cut short by another process,
  arrives as `SIGBUS` and ends the process. The store installs no signal
  handler, which would be the host program's to do;
  [the Rust guide](rust.md#a-stores-files) states the contract, and
  `ROADMAP.md` holds the open work.
- **Performance out of core.** The kernel evicts pages on few threads, and
  unmapping a page interrupts the other cores to clear their TLBs. The store
  pays both when it is larger than memory. It lowers the rate: the compact
  form shrinks the pages in use, a raw file's pages are dropped in one call
  once a form serves (`Options::zpages_drop_raw`), and large blocks are
  pooled instead of unmapped (`src/db/blocks.rs`). The suite does not
  measure this cost on machines of many cores.

What the mapping buys is a hit with no lookup in a buffer pool, no pin on a
buffer and no copy, and an index that is read without being loaded. A store
under its own cipher keeps its plaintext in a cache of its own and evicts it
itself (`src/db/pager.rs`). It decrypts from a mapping of the encrypted
file, so a stall and a `SIGBUS` are the same there, while a wrong byte fails
the chunk's authentication each time it is decrypted.

## Under a key

Encryption is kept out of the read path. A store in the clear runs no
instruction for it on any read, which the `cost` check counts by function.
There are three ways to keep data under a key:

- **A finished segment, published.** `supdb::crypt` wraps the file in an
  envelope: a header, then chunks, each encrypted and authenticated under a
  cipher the caller supplies. The same readers read it, natively and
  in the browser.
- **A live store, by the kernel** (`Encryption::Kernel`). Linux encrypts the
  store's directory. The page cache holds plaintext, so no read path
  changes. It does not authenticate.
- **A live store, by the store** (`Encryption::Cipher`). Every file is an
  envelope under a key of its own, protected by the caller's key
  (`crypt::KeyWrap`), and file names are sealed too. The store decrypts a
  chunk into its own cache where it is first read. A caller that keeps the
  store's mark (`CipherMark`) and hands it back to the open has a store
  taken back to an earlier copy refused.

Two rules keep the third apart from the rest. The **door**: every file,
mapping, advice, sync and `/proc` read in the library goes through seven
modules, which a lint holds. The **wall**: no module of the forms names the
encryption, and none of the encryption names a form.
[The encryption guide](encryption.md) says what each way refuses and what it
does not.

## The browser

The read path is `blob`, `flatindex`, `block` and `bytes`, and it compiles
to wasm with no engine in it. It is synchronous, because a lookup returns a
borrow into the index and a borrow cannot be held across an `await`. The
waiting is done in JavaScript: a page cache over ranged HTTP fetches the
ranges a read will touch, and the read then runs with no miss.
[`web/README.md`](../web/README.md) describes the reader.

## Formats and versions

Each kind of file carries a magic with its version, and every manifest slot
records one format version for the store: 4 for a store of files
(`STORE_FORMAT`) and 5 for one kept in one file (`STORE_FORMAT_ONE`). An
open also reads versions 2 and 3, the same two kinds, and rewrites their
slots at the current version. It refuses any other before it changes
anything, with an error that names both versions.

A magic moves when an older reader would misread the file, and not when that
reader would refuse it anyway or skip what is new.

## How it is held

- **The gate**, `sh scripts/check.sh`, runs every test, then again with a
  form file serving the store and again with the store in one file, and
  reads the checked-in stores of every format with a second reader written
  from [the file layout](layout.md) alone.
- **The suite**, under `bench/`, measures the engine against
  [LMDB](https://github.com/LMDB/lmdb),
  [RocksDB](https://github.com/facebook/rocksdb) and
  [FASTER](https://www.microsoft.com/en-us/research/project/faster/), each
  comparison matched in what it guarantees
  ([`bench/DESIGN.md`](../bench/DESIGN.md)).
- **The arms.** Many fields of `Options` exist so that the suite can run
  another shape beside the default in one process
  ([`bench/ARMS.md`](../bench/ARMS.md)). An engine default changes only once
  the suite has read it better.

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
| `src/lib.rs` | the crate's root |
| `src/not_lent.rs` | doctests: calls that must not compile |
| `src/error.rs` | the error and its kinds |
| `src/sync.rs` | the atomics: the standard library's, or the model checker's |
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
| `src/db.rs` | the engine's module, its parts in the files below |
| `src/db/options.rs`, `src/db/modes.rs`, `src/db/stats.rs` | what a store is opened with, and what it counts |
| `src/db/wal.rs`, `src/db/db_log.rs` | the log |
| `src/db/memtable.rs`, `src/db/snapshot.rs` | the live table and its ordered snapshot |
| `src/db/found_log.rs` | a log an open found, read where it lies |
| `src/db/segment.rs`, `src/db/segment_writer.rs`, `src/db/segment_open.rs` | a segment held, written and opened |
| `src/db/merge.rs` | a merge's plan and walk |
| `src/db/manifest.rs`, `src/db/open.rs` | the manifest, and a store's open |
| `src/db/state.rs`, `src/db/handle.rs`, `src/db/txn.rs` | the published state, the two handles, a transaction |
| `src/db/reader_enter.rs`, `src/db/reader_get.rs`, `src/db/reader_scan.rs` | reads |
| `src/db/block_cache.rs`, `src/db/reader_forms.rs`, `src/db/build.rs`, `src/db/ahead.rs` | the block cache and what builds it |
| `src/db/write.rs`, `src/db/flush.rs` | writes, commits and runs; seals and checkpoints |
| `src/db/upkeep.rs` | the upkeep thread |
| `src/db/db_seams.rs` | work handed over, and the tests' seams |
| `src/db/segment_work.rs`, `src/db/maint.rs`, `src/db/maint_forms.rs`, `src/db/maint_join.rs` | the segment work |
| `src/db/zpages.rs` | the compact and stride forms' layout |
| `src/db/zfile.rs` | a form file mapped, checked, read and built |
| `src/db/zselect.rs` | the controller |
| `src/db/zlz4.rs` | the compact form's encoder |
| `src/db/vault.rs` | a store under a cipher, and the door |
| `src/db/pager.rs` | the cache of plaintext |
| `src/db/dirkey.rs` | a store's directory under the kernel's key |
| `src/db/onefile.rs` | a store's segments in one file |
| `src/db/blocks.rs` | where the engine's large memory blocks come from |
| `src/db/loom_models.rs` | the models of the lock-free protocols |
