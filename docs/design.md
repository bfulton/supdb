# Design

[The glossary](glossary.md) defines its words and opens with [the literature's
terms](glossary.md#the-standard-terms) beside the ones used here. [The file layout](layout.md) gives every file
of a store in the clear to the byte. [`docs/measurements.md`](measurements.md)
holds the measurements behind the decisions, each as the command that
reproduces it at a commit, [`bench/DESIGN.md`](../bench/DESIGN.md) says how a
quantity is measured, and [`ROADMAP.md`](../ROADMAP.md) holds what is open.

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

It departs from a textbook LSM-tree in five ways, each known from elsewhere.

| here | known from |
|---|---|
| **Segments are hash-indexed, and read where they lie.** A segment (an SSTable) carries a hash table over its keys, and small values inside its records, which are in key order for scans. A lookup is arithmetic on mapped bytes, and nothing is decoded at open. | RocksDB's [PlainTable](https://github.com/facebook/rocksdb/wiki/PlainTable-Format) |
| **Two levels, the second read without a filter.** The memtable grows with the store in place of more levels. | the two-component [LSM-tree](https://doi.org/10.1007/s002360050048) (O'Neil et al., 1996); RocksDB's [optimize_filters_for_hits](https://github.com/facebook/rocksdb/blob/main/include/rocksdb/advanced_options.h) keeps no filter for the last level |
| **Ascending keys are not rewritten.** A commit of small values above every key in the store is appended to a segment, which becomes a partition by rename. | RocksDB's trivial move and file ingestion, LMDB's `MDB_APPEND` |
| **A partition can have a second layout.** The engine builds a compressed layout, or a plain array of values, beside a partition's own file, and switches back when it does not pay ([Forms](#forms)). | [fractured mirrors](https://www.vldb.org/conf/2002/S12P03.pdf) |
| **The page cache is the buffer pool, and readers use epochs.** Files are read through `mmap` ([the objections](#reading-through-a-mapping)). A read pins an epoch and follows one pointer to an immutable version, with no lock and no reference count. | LMDB; [epoch-based reclamation](https://www.cl.cam.ac.uk/techreports/UCAM-CL-TR-579.html) (Fraser, 2004) |

This engine adds the choice of its partitions' layout while it runs, from the
faults it measures, keeping the original beside the second layout, and pricing
the switch by [ski rental](https://arxiv.org/abs/2002.05808).

The store pays in bytes on disk.
[`bench/DESIGN.md`](../bench/DESIGN.md#acceptable-losses) gives every quantity
the design is willing to lose and what the loss buys, and the README says [when
not to use it](../README.md#when-not-to-use-it).

## The data model and the API

Keys and values are byte strings. `append` adds a value to a key's run, `put`
replaces the run with one value, and `delete` removes it. Writes are staged
until `commit`, which commits them as one batch: after a crash the batch is
there whole or not at all. `sync`, `flush`, `close` and `checkpoint` commit what
is staged first; `rollback`, a `commit` that fails, and a `Db` dropped without
`close` drop it. A
`Txn` builds a batch apart and commits it the same way. `put_if` is a
compare-and-set on a key's newest value.

`read_all` hands a key's values to a callback in the order they were
written, `count` counts them without reading them, and `scan` hands over keys from a
starting key in key order. `flush` is a `sync` that also writes the commits into
segments.

**Isolation.** Writes are serial: there is one `Db`, and a `Txn` borrows it
exclusively, so no two transactions that write overlap. The `Db` reads its
own staged writes. `Db::reader` makes a handle for another thread, whose
isolation is one of three. In a store of batches (`Atomicity::Batch`, the
default):

| `Isolation` | what a read sees | in standard terms |
|---|---|---|
| `Latest`, the default | every commit that returned before the read began, nothing staged; one read or scan sees one version, reads nested in its callback or made beside its cursor included | linearizable beside one writer: a commit, or a read not so nested, takes effect at one moment of its call |
| `Snapshot` | the store as of `Reader::snapshot`, until `Reader::release` | snapshot isolation; a prefix of the commit order, so a read-only transaction over it is serializable, and may be stale |
| `Dirty` | the writer's staged batch as well, which may yet be rolled back | read uncommitted |

A store opened with `Atomicity::Write` has no batches. Each write is whole by
itself and takes effect at one moment of its call, whichever handle makes it, so
one key's reads and writes are linearizable beside any number of writers. A scan
reads each key at a moment of its own. A snapshot is of one moment for every key.

**Durability.** After a power cut the store holds a prefix of the commit order,
each batch whole, and the policy says how much of it. A process's death alone
takes a returned commit under `Explicit` and `Unlogged` only.

| `SyncPolicy` | of the commits that returned | another handle reads a batch |
|---|---|---|
| `Always`, the default | all | once its sync has returned |
| `EveryN(n)` | all but the last `n - 1` at most | from its commit, or once its sync has returned where it makes one |
| `Explicit` | all up to the last `sync`, `flush` or `close` | from its commit, durable or not |
| `Unlogged` | the same, and a `sync` is a `flush` | the same |

Under `Atomicity::Write`, which `Unlogged` alone takes, read a write for a commit:
a crash leaves every write that had returned by some moment, the last `sync`,
`flush` or `close` or a later one, and none begun after it. [The guide's
tables](rust.md#durability-and-isolation) say which mode is for what.

**Limits.** A key is at most 65,535 bytes (`MAX_KEY_LEN`), and a value is a
little under 4 GiB (`MAX_VALUE_LEN`); a longer one is refused by its `commit`.
One segment's index records are bounded at 4 GiB (`flatindex::MAX_RECS`),
and seals and merges cut their output below that. A batch is at most what one
memtable holds, 4 GiB of keys, 16 GiB of values and 2^28 writes, or 4 GiB in a
run of ordered ingest; a larger one is refused. The browser's reader refuses an
object of 4 GiB or more. One process has a store open at a time. A process's
memory mappings [bound a store's size](rust.md#a-stores-files).

**Platforms.** The engine runs on [64-bit little-endian
Unix](rust.md#using-supdb-from-rust).

## A store on disk

A store is its manifest, its log, its runs of ordered ingest and the segments
the manifest names. **A directory is not to be cleaned by hand.** A `direct-`
file, or a segment no manifest names, can hold the only copy of commits that
were acknowledged.

| file | what it is |
|---|---|
| `LOCK` | held under `flock` while the store is open |
| `manifest`, `manifest.alt` | the two slots the manifest is written to in turn |
| `wal-<id>` | the log's files; `spare-<id>`, a retired one kept for reuse |
| `seg-*.sup`, `pcs-*.sup` | level-0 pieces, a `pcs-` one cut at a partition's boundary or a segment's limit |
| `par-*.sup` | partitions, with their key range in the name |
| `ord-*.oidx` | a segment's ordered index |
| `zpg-*.zpg` | a partition's form file |
| `direct-<id>.tmp` | a run of ordered ingest: the log of the commits in it |
| `*.tmp` | any other file before its rename |
| `store.one` | the data file of a store kept in one file |
| `cov-*`, `wal-<id>.aside`, `<name>.guard`, `dir-lost` | left by a recovery, or made after a failed sync of the directory; each is in the glossary |

The manifest names the live segments and the log sequence they cover. The log,
or a run of ordered ingest, holds every commit past that sequence that has been
written out ([Writing](#writing) says which wait). A segment the manifest does
not name is either a closed run, whose commits past the manifest's sequence the
open replays, or left over from an interrupted flush or merge, which the open
removes. An ordered index and a form file are functions of their segment: in a
store of files no manifest names them, each is checked against its segment where it is opened,
and each is made again or set aside where it is missing or fails its check.

A file the store has named never changes. New bytes go to a new file, which
is renamed into place. That lets a checkpoint share segments by hard link,
and lets a reader map a segment with no lock. The log, the manifest's slots, an
open run and `store.one` are the files written in place.

A store may instead keep its segments, ordered indexes and form files as
extents of one data file (`Options::one_file`). Each manifest slot then
lists where each lies, and the log, the slots and the runs stay files.

## The segment

A segment is this store's SSTable: an immutable sorted file with its own index.
Its regions, with the blocks before the key section where they outweigh its
records or `Options::inline_bytes` is 0:

- the **superblock**, the first 4,096 bytes, which says where every other
  region lies;
- the **key section**, which is the index: one record a key, in key order,
  holding the key and either its values or where they lie; every n-th key
  copied out, to start a search; a directory of the records' offsets; the hash
  table; and a row of checksums;
- the **blocks**, which hold the values too large for a record. A block packs
  the runs of many keys and is checksummed by the chunk;
- the **block table**, which says where each block lies.

The hash table has 8-byte slots, each a tag and the offset of the key's
record, and is at most three-quarters full. A point read hashes the key,
probes the table and compares the key in the record it lands on. A run of up
to `Options::inline_bytes` (256) is in the record itself, so reading it
touches no block. An absent key ends at an empty slot, so a partition needs no
filter. The hash is keyed by a seed the segment carries, so keys cannot be
chosen in advance to share a slot.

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

A commit appends its batch to the log as frames, ends it with a commit
frame, and, where the policy syncs, makes one `fdatasync`. Each record takes
the next sequence number in one count for the store's whole history, so a
manifest says what it covers with one number. The same writes go to the
**live table**, the active memtable, a hash table.

The log is laid in 4,096-byte pages. Each page begins with a header that
names the sequence that was durable when the header was last written. That
tells damage from a torn tail at open: a commit a header names was durable, so
losing it is damage and the open refuses, while the last commit may be torn and
ends the log before it.

When the live table reaches the **seal threshold**, the commit freezes it,
starts a new one, and hands the **frozen table**, an immutable memtable, to
a thread that flushes it. This is a **seal**. Its output is cut at the
partitions' boundaries into one level-0 file for each partition its keys
touch, called a **piece**. They are installed in the published
version, a **landing**, in the order the seals were handed out and in two
steps: readable, once synced, when readers see them and the frozen table is
let go, and durable, when a manifest names them. A flush that makes the first
partition, of writes durable in the log, is answered once the files are
written. Commits go on while seals run. At most three frozen tables stand
(`FROZEN_CAP`). The writer waits when that list is full, when the tables' bytes
pass `Options::frozen_bytes`, or, near the memory's limit, when merges have
fallen far behind.

The log is rotated by size, not by a seal. A log file is retired once a
durable manifest covers every record in it, and is kept to be written over
as a later one.

A **run of ordered ingest** is the path for keys that arrive above the store's
greatest key with an inline value, while the live table is empty and nothing
else is staged. After a write of another kind the log takes them, until the
table is sealed. They are already in their final order, so a commit appends them
to a segment and syncs that file, not the log. The keys wait in an ordered table
in memory for reads and scans. When the run closes, its file joins level 0 as it
is. Under a cipher the file being written is in memory, so the batch goes
through the log, and the run saves the sort and the merge.

Under `SyncPolicy::Explicit` a commit's frames are held in the process until
a `sync`, a rotation or a size cap writes them. A held batch that a durable
manifest comes to cover is never written to the log.

There a run of ordered ingest holds its commits too, until 2 MiB of its records
can be written at once, and the thread behind the run writes them. The page
cache keeps a file in pages the size of the writes that made them, and a point
read of a large store misses the processor's tables of addresses less the larger
they are. At most `Options::wal_hold_bytes` wait for that thread. Where the
process has one processor the thread would run in the commits' way, and each
commit writes its own.

## Compaction and routing

Compaction, called a **merge** here, routes a read. It rewrites level-0 pieces,
and the partitions under them, into new partitions cut to a target size
(`Options::partition_bytes`, 64 MiB). A partition's boundary is a **fence**, a
short prefix of the first key above it. The published version holds the fences
in one array, so a key's partition is found in memory.

A partition's range is due for a merge when `Options::l0_trigger` (4) pieces
lie over it, or deletes of a quarter of its keys. A merge takes due
ranges, up to 64 MiB of partitions at a time. A seal's landing starts one,
a merge's the next while the store is scanned, or a range holds eight pieces
or is due by its deletes. `flush` merges every range with a piece.

Pieces may overlap, so a read considers each piece over its key, newest first.
Each has a [blocked Bloom filter](https://doi.org/10.1007/978-3-540-72845-0_9)
held in memory, of 10 bits a key and 4 probes in one 64-byte block, so a piece
without the key usually costs one cache line. A partition's own file has no
filter: it would cost a miss of its own, and the fences have already said which
file to read.

Where pieces lie wholly above their partition's last key, they become
partitions by rename. This is **promotion**. A piece holding a key whose
last write is a delete is not promoted, since every record of a partition
holds a value.

Emptied and small partitions are joined to their neighbours
(`Maint::join_ranges`).

A delete writes a tombstone, and so does a `put` of a key that may have older
values, whose value lies above it. A read starts at the newest source with a
tombstone for its key. A merge writes level 1, which has nothing below it, so
no tombstone outlives a merge, nor do the values under it.

## Reading

A read takes the published version once and works from it. A key's values
can be in the live table, in a frozen table, in the pieces over the key, and
in one partition. The read finds the newest of these with a tombstone for
the key, and hands over the values from there on in the order they were
written.

`count` answers without handing over a value, and `count_fixed`, for values of
one width, by arithmetic on the records.

A scan seeks to its first key in each source and merges them. Two structures
make that cheap:

- The **ordered index** holds eight bytes a key, the bytes after the segment's
  common prefix, so a seek is a binary search over words and reads a record
  only where two keys tie.
- The **block cache** holds merged results, not disk blocks. For each stretch
  of 64 partition records that a scan reads beneath unsealed writes, unless its
  values are long, it keeps one merged copy for the next scan to walk. The
  copies are kept current with each commit.

## Amplification

Costs in pages of 4,096 bytes that are not in memory. *N* keys hold *D* bytes
of keys and values, *B* of them a page; a scan reads *k* keys. *M_t* is the
seal threshold, in the unit of *D*. For the others, *L* levels grow by a ratio
*R*, their filters take *M* bits, and a B-tree is *h* pages high.

| | Supdb, by its defaults | B-tree: LMDB | LSM, leveled | LSM, tiered |
|---|---|---|---|---|
| point read | raw 2, compact or stride 1 | *h*, or 1 with the inner pages in memory | O(1) | O(1) |
| of an absent key | raw 1, compact 0; 0.03 a piece | the same | O(*L* e^(-*M*/*N*)) | O(*R L* e^(-*M*/*N*)) |
| scan | raw 3 + *k*/*B*, compact 1 + *k*/*B*; a seek more a piece | *h* + *k*/*B* | short O(*L*), long O(*k*/*B*) | short O(*R L*), long O(*R k*/*B*) |
| random write | (3 + *D*/4*M_t*)/*B* | up to *h* copied, shared by a commit's keys | O(*R L*/*B*) | O(*L*/*B*) |
| memory beside cached pages | up to 4 *M_t* of tables; 10 bits a key in pieces; compact, 10 bits a key and a key a page | a transaction's changed pages | *M*, and the memtables | *M*, and the memtables |
| bytes kept a byte live | 1.3 to 1.4; a compact copy more | the pages' unused part, and pages an old reader holds | O((*R* + 1)/*R*) | O(*R*) |
| open | every key section, then the log | two pages | the log | the log |

Supdb's column is derived below. LMDB's is read from the source the suite
builds.
The LSM columns are Table 1 of [Luo and Carey's
survey](https://arxiv.org/abs/1812.07527), worst cases for whole levels. FASTER
is a hash index over a log: no ordered scan, one read where the record is on
disk and its hash chain is short, and 8 bytes of memory a key
([F2](https://arxiv.org/abs/2305.01516) describes it).

Measured beside the table, an ordered load of three million keys:

| bytes a byte of keys and values | Supdb | LMDB | RocksDB, leveled |
|---|---|---|---|
| written to the device | 1.34 | 1.36 | 2.07 |
| the same, loaded in a random order | 5.43 | 52.18 | 2.69 |
| kept on disk | 1.31 | 1.11 | 0.99 |

<!-- rows: bench/runs/full/20270101T033822Z-6bee8d8.json -->

**Read.** A range is merged at four pieces, so there are normally up to three,
and more while merges are behind. The standard formula for a blocked filter of
this shape gives a false-positive rate near 1.3%, so a piece without the key is
rarely read, and one that has it costs what a partition does.

A partition lookup touches a hash slot and a record: two pages of the raw
form, and at most one of the compact form. A run over 256 bytes adds its
block's. A scan's seek reads one page each of the ordered index, whose
every 64th entry is in memory, the directory and the records.

**Write.** The seal threshold follows the store's size
(`Reader::seal_threshold`):

| *D* | *M_t* | rule |
|---|---|---|
| 0, nothing partitioned yet | 32 MiB | `Options::seal_bytes` |
| up to about 230 MiB | 14% of *D*, and at least 1 MiB | `Options::seal_max_pct`, 10% of the estimated file size, 1.4 *D* |
| to about 370 MiB | 32 MiB | `Options::seal_bytes` |
| above that, to about 9 GiB | 8.75% of *D* | the estimated file size over 4 × `Options::l0_trigger` |
| past it | about 0.8 GiB | a table's records at a quarter of the index's limit, 1 GiB (`MemTable::recs_bound`), 32 bytes of each overhead |

Take new keys drawn uniformly, and
merges that keep up: each takes four pieces beside a partition and writes both.

```text
 bytes merged per new byte   = 1 + D / (4 M_t)      2.8 to 3.9 for D of 8 MiB to 9 GiB
 bytes written per new byte  = 1 (log) + 1 (seal) + 1 + D / (4 M_t)     4.8 to 5.9
```

This leaves out the format's overhead and forms rebuilt. At three million keys
the table above measures 5.4 and the model gives 5.6.
[Pairings](measurements.md#bytes-the-device-writes-beside-rocksdb) count the
device's bytes to three million keys: 1.4 to 2.9 times RocksDB's for a shuffled
load or random updates, two thirds of them for an ordered load. A leveled
LSM-tree bounds the factor by adding levels; this one grows the memtable, and so
keeps the one level a read has to probe.
**Past about 9 GiB the table stands still and the factor grows with the
store:** in the suite's shape, 16-byte keys and 100-byte values, the model
gives 6 at 10 GiB, 35 at 100 GiB and 330 at 1 TiB. Under a memory limit the
table is also sealed at its share of the room (`Options::room_top`), which
brings that point nearer. Keys that take the run of ordered ingest are written
once in a store in the clear.

The growing table costs memory and a longer replay after a crash.

**Space.** A partition takes 1.3 to 1.4 times its key and value bytes in the
suite's shape (the engine reckons by 1.4, `DATA_PER_FILE`), most of the rest
being the index. Add the values newer pieces supersede or delete, until their
range is merged; the outputs of a merge beside its inputs, until it
lands; the log and one retired file of it; and a compact form where one is
built.

**A held snapshot** keeps the files, tables and versions it reads until its
release: a store rewritten under it, once or again, keeps the old one beside the
new. The writer never waits for it.

## Forms

A **form** is a physical layout of a partition's records. The segment is the
**raw form**. A second form holds the same records in another layout, is
built from the segment, and can be dropped and built again. Two are built:

- The **compact form** packs records, in groups of about two kilobytes, into
  4,096-byte pages. A group is compressed with
  [LZ4](https://github.com/lz4/lz4), or, where the form still fits the memory
  that way, only its keys are packed. The first key of each page and a Bloom
  filter over every key are held in memory, so a point read touches at most one
  page of the file and decodes one group: CPU spent to save page faults. It
  needs a partition whose values are all inline (a key's together at most
  `Options::inline_bytes`), and a record too large for a page is read raw. Each handle keeps a small cache of decoded groups.
- The **stride form** is a plain array of values: value `r` is at `r * width`,
  and a read is arithmetic with no search. It needs a partition whose keys are
  a fixed prefix and consecutive numbers of one width, and whose every key has
  one value, all of one width, inline and of at most a page. A variant for
  numbers with gaps is off by default (`Options::zpages_stride_sparse`).

Two layouts both read need the memory of both, so the layout is chosen for the
workload, not the operation: one store-level word, the gate, sends reads to the
raw form or to the form files. Within that, a partition's form file is compact
or stride, and where memory is left the costliest partitions are served raw.

A form file carries its segment's identity, mixed into every page's checksum.
A page is checked once, before its first decode: LZ4 decodes damaged input
into plausible bytes. If it fails, the file leaves service and the raw form
answers. One that changes later and no longer reads is answered from the segment,
or refused once where it gave out a wrong value; one that still reads can answer
wrongly.

### How a form is chosen

A controller (`ZSelect` in `src/db/zselect.rs`;
[measured](measurements.md#forms)) sets the gate under `ZPages::Auto`, the
default. It weighs decoding against page faults, and is handed the time and its
inputs, so a test feeds it a trace.

| input | where it comes from |
|---|---|
| *M_p*, the memory for file pages | the cgroup's limit less the group's anonymous memory, or the machine's memory less the process's; each less a margin; or `Options::memory_budget`, less the store's own and a twentieth |
| `raw`, faults a read in the raw form | a model: two sets of pages, the partitions' hash tables and records, each read uniformly under an LRU cache of size *M_p* ([Che's approximation](https://doi.org/10.1109/JSAC.2002.801752)); zero while both fit |
| `z`, faults a read in the compact form | a model: the share of the form's pages that does not fit in *M_p*, with the form's size taken from a sample of partitions |
| faults and operations | counted by the handles' threads each 100 ms, only while `raw` says the store may not fit |
| `t_f`, `t_z`, `t_hit` | the time of a page fault, of a read that decodes and of one that does not: measured, with priors until then |

The rules follow from one quantity, the break-even saving *s*: the faults a
read must save to pay for its decode.

```text
 s       = (t_z - t_hit) / t_f
 suspect : raw >= s / 2, or the memory group is refaulting
           for more than the block cache's memory
 buy     : raw - z >= 1.5 * s, predicted (or the group is refaulting)
           and measured, and
           sum over reads of t_f * (faults - z - s)  >=  build
 leave   : raw < s / 4, or the measured saving < s, or a trial of raw holds

 faults  = measured faults a read
 build   = CPU time of the build + the time its displaced cache costs
```

1. Until the store is suspect it serves the raw form. Nothing is counted, and a
   read pays the gate's test alone.
2. While it is suspect, faults are counted, and the compact form is bought once
   the time it would have saved so far has paid for its build: the ski-rental
   rule, which bounds what a workload that ends early spends.
3. It goes back to the raw form when the model says that fits again, or when
   the form stops earning its decode. Where reads of the form stop faulting,
   the raw form is served as a trial, and kept unless the form would save 1.5
   times the break-even again.

Two switches are at least a minute apart, and at least ten times the last
build's length. Files are kept for a time after a switch back. A build may also
start ahead, as partitions land, once the raw form's pages pass half of *M_p*
(`Options::zpages_land_pct`). Its files are not read until the form is bought,
and since they are built, the predicted saving alone can buy it.

A build writes the stride form in place of the compact one where keys and
values qualify and the values alone fit in *M_p*. A partition is converted
between the two once the time the other form would have saved exceeds the price
of building it.

## Threads and publishing

A reader follows one pointer to an immutable **state**, the version of the
store as of one publish: the live segments, the live table and the frozen
tables. Two parties publish, the writer and the thread that installs seals
and merges, each by one compare-and-swap.

Memory is reclaimed by epochs. A reader pins before each operation by
recording the current epoch in its own slot of a reader table. A publisher
that replaces something bumps the epoch, and frees what it replaced once no
reader pinned before the bump reaches it. Neither side waits for the other: a
pin holds memory alone, a snapshot's nothing published after it. Past a quarter
of the cache's budget in replaced forms pinned, the writer publishes none.
Only a cipher's cache waits for readers, before it frees plaintext it lent.

The pin and the publisher's sweep are each a store and then a load of the other
side's word, the store-buffering shape, ordered by sequentially consistent
accesses. The code for the pins, the publish and a shared table's stripes is
model-checked with [loom](https://github.com/tokio-rs/loom)
(`src/db/loom_models.rs`).

Beside the caller's writer, a store has a thread for each seal and merge in
flight, one that installs their output and syncs its manifest, one
that keeps the block cache current, and others that build and sample forms and
check segments at an open. Under a cipher one more evicts plaintext.

The writer lends the block cache's upkeep: one atomic word says who holds it,
and the writer takes no lock that thread holds. Its forms go to handles that
scan, given up where writer and point reads waited for them longer, less what
scans used, than a rebuild takes.

## Crashes

Crash safety is an order of steps: a crash between any two leaves a state the
open understands.

- **A commit** is a log append and one sync, or in a run of ordered ingest in
  the clear an append and a sync of the run's file. Replay takes the batch
  whole or stops before it.
- **A seal** writes its segment under a temporary name, renames it, syncs it,
  gives it to readers, and then names it in a manifest: a failed sync leaves the
  table answering, or copies in memory, which reads after a flush are given
  ahead of the syncs. A crash before the manifest leaves a file none names, and
  the open replays the log. Its index may follow: an open remakes one.
- **A manifest** is written into the slot that is not the newest known durable,
  and synced. A crash tears at most that slot; the open takes the other.
- **A merge** starts only over inputs that a manifest on the device names, and
  its inputs are retired once a manifest names its outputs.

An open takes the lock, gives a guarded file its name back, takes the newest
valid slot, and checks the format version and then the slot against the
directory before it removes or writes anything else. It refuses a slot that
cannot be the store. Its segments checked, it removes what the manifest does not
name, and replays the log and the runs of ordered ingest as one history past the
manifest's sequence, under a cipher from the place the slot names. It reads its
log and a run's unsynced end from the device, since the page cache keeps what a
failed writeback lost, and syncs what it replayed before it returns.

A commit that returns `Err` has committed none of its batch, unless a sync
failed: then what the device holds is unknown. Linux reports a writeback error
once, so a second would answer `Ok` over bytes the device never took. A
failed sync, a seal that fails, and a write that cannot be put back are kept
(`Db::lost`), never retried: no manifest is written after them, and every later
commit, `sync`, `flush` and `settle` answers the first failure until a reopen.
Reads go on.

Two things are still synced after a failure, neither relying on the sync that
failed: the directory, once a file whose name that sync may have lost has a
second name (a [guard](glossary.md#tables-and-seals)); and a manifest slot
written before the failure, which names only segments that were durable by then.

The tests hold this: `tests/power.rs` cuts a store at every step under each
sync policy, over a file layer that keeps only what a sync covered and tears
the rest (`tests/cutfs`), and `tests/kill.rs` kills a child that commits.

One case is given up for speed: damage among the last sync's commits before a
crash reads as a torn tail, since nothing durable names them
([acceptable losses](../bench/DESIGN.md#acceptable-losses)). Damage that takes
earlier commits with everything written after them [reads the
same](rust.md#damage).

## Memory

Segments are read through mappings, so their bytes are the kernel's page
cache, taken back under pressure. The process holds the tables, two pools of freed blocks of at most 64 MiB each, a sorted
view of the tables for scans, the block cache (merged
results of scans, no [disk blocks](glossary.md#the-standard-terms)), the filters,
and what seals and merges have in flight. Frozen tables have a budget
(`Options::frozen_bytes`), the writer's block cache another, and the callers'
handles at most twice that (`Options::scan_cache_bytes`). Each starts from an
eighth of memory, and the block cache grows into what the store's files leave
free.

### Reading through a mapping

[Crotty, Leis and Pavlo](https://www.cidrdb.org/cidr2022/papers/p13-crotty.pdf)
(CIDR 2022) give four reasons not to use `mmap` in a database. This store's
answers:

- **Transactional safety.** The kernel may write a dirty mapped page back
  before its transaction commits. Here file mappings are read-only, a named file
  never changes, and every write is a write call.
- **I/O stalls.** A read of a page that is not in memory is a page fault, and
  it blocks the calling thread. Several in flight take several threads. Mappings are advised as random for point reads and short
  scans, and as the kernel's default where a long scan walks, the page cache has
  room or writes go unread (`ReadAdvice::Adaptive`), out of core a scan asks for
  its pages ahead with `MADV_WILLNEED`, and the compact form takes a point read
  to one page.
- **Error handling.** Checksums are verified as [The segment](#the-segment)
  says, once an open and not each time the kernel reads a page in, so a page the
  device returns wrong later, with no error, is not caught. An
  I/O error under a mapped read, or a file cut short by another process,
  arrives as `SIGBUS` and ends the process ([the
  contract](rust.md#a-stores-files)): a signal handler is the host program's.
- **Performance out of core.** The kernel evicts pages on few threads, faults
  contend for the page table, and unmapping a page interrupts the other cores
  to clear their TLBs. The store pays all three when larger than memory, and
  lowers the rate: the compact form shrinks the pages in use, a raw file's
  pages are dropped in one call once a form serves
  (`Options::zpages_drop_raw`), and large blocks are pooled (`src/db/blocks.rs`).
  The suite does not measure this on many cores.

What the mapping buys is a hit with no buffer-pool lookup, no pin of its page
and no copy. A store under its own cipher decrypts from a mapping of the
encrypted file into a cache it evicts itself (`src/db/pager.rs`): a stall and a
`SIGBUS` are the same there, and a wrong byte fails authentication.

## Under a key

[The encryption guide](encryption.md) gives the three ways to keep data under
a key: a finished segment in an envelope the same readers read
(`supdb::crypt`), a directory the kernel encrypts (`Encryption::Kernel`), and
a store that encrypts its own files (`Encryption::Cipher`).

A store in the clear runs no instruction for any of this on a read, which the
`cost` check counts by function. Two rules keep the third apart, but for the
places `tests/data/door.txt` and `tests/data/couplings.txt` list. The **door**:
every file, mapping, advice, sync and `/proc` read in the library goes through
seven modules, which a lint holds. The **wall**: no module of the forms names
the encryption, and none of the encryption names a form.

## The browser

The read path (`blob`, `flatindex`, `block` and `bytes`) compiles to wasm with
no engine in it. It is synchronous, since a lookup returns a borrow into the
index: JavaScript fetches the ranges a read will touch over HTTP into a page
cache, and the read then runs with no miss. [`web/README.md`](../web/README.md)
describes the reader.

## Formats and versions

Each kind of file carries a magic with its version, and every manifest slot
records one format version for the store. An open refuses a version it does not
read before it changes anything ([which it reads](rust.md#format-versions)).

A magic moves only when an older reader would misread the file.

## Related systems

[The README](../README.md#prior-work) covers engines that adapt their layout.
Nearest to choosing one at run time:

- [H2O](https://doi.org/10.1145/2588555.2610502) (Alagiannis et al., SIGMOD
  2014) picks row, column and column-group layouts from the queries it sees.
- [Adaptive Hybrid Indexes](https://doi.org/10.1145/3514221.3526121) (Anneser
  et al., SIGMOD 2022) choose compact or fast encodings within one index, from
  sampled accesses. A form is chosen from faults, and leaves the original.
- [Hazy](https://arxiv.org/abs/1103.3107) (Koc and Ré, PVLDB 2011) reorganizes
  a classification view once the waste since the last time has paid for it, as
  here over page faults.

[PebblesDB](https://doi.org/10.1145/3132747.3132765) (Raju et al., SOSP 2017)
divides keys by guards, within which files may overlap, as pieces do between
fences. [REMIX](https://www.usenix.org/conference/fast21/presentation/zhong)
(Zhong et al., FAST 2021) keeps a sorted view across table files, where the
block cache keeps merged copies of what scans read.

## The source by file

| file | what it holds |
|---|---|
| `src/lib.rs` | crate root |
| `src/not_lent.rs` | calls that must not compile |
| `src/error.rs` | the error and its kinds |
| `src/sync.rs` | atomics, std's or loom's |
| `src/litmus.rs`, `src/scratch.rs` | tests' helpers |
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
| `src/db/options.rs`, `src/db/bounds.rs`, `src/db/modes.rs`, `src/db/stats.rs` | what a store is opened with and counts |
| `src/db/wal.rs`, `src/db/db_log.rs` | the log |
| `src/db/memtable.rs`, `src/db/snapshot.rs` | the live table and its ordered snapshot |
| `src/db/segment.rs`, `src/db/segment_writer.rs`, `src/db/segment_open.rs`, `src/db/ords.rs` | a segment held, written, opened |
| `src/db/merge.rs` | a merge's plan and walk |
| `src/db/manifest.rs`, `src/db/open.rs` | the manifest, and a store's open |
| `src/db/state.rs`, `src/db/handle.rs`, `src/db/txn.rs`, `src/db/forked.rs` | the published state, the two handles, a transaction, a fork |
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
| `src/db/guided.rs` | the parsers the fuzzers under `fuzz/` call alone |
