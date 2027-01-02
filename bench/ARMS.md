# The arms

How each arm of a row is configured, and why: the measurement or the page of
a comparator's own guide behind each setting. [`DESIGN.md`](DESIGN.md#arms)
has how a group is matched and how an arm is run, and
[`EVIDENCE.md`](EVIDENCE.md#rocksdbs-settings-paired) the pairings behind
RocksDB's settings. An arm that exists to price one option is documented
where it is defined, in `src/engines.rs`. A command here named
`bench/scripts/...` is run from the repository's root and any other from
`bench/`, at the commit beside it.

## The rosters

"In core" is the roster of `quick` and `full`, "bounded" that of `ooc`, a
store under a memory limit. What a commit survives is a machine's crash, its
process's death alone, or neither until the arm's `sync`.

| arm | in | a commit survives | what it is |
|---|---|---|---|
| `supdb` | both | a crash | the default |
| `supdb-nozpages` | both | a crash | no second form of a partition (`Options::zpages` at `Off`) |
| `supdb-settle` | in core | a crash | files its writes at the commit and builds no forms |
| `supdb-nosnap` | in core | a crash | a scan snapshot for each handle (`Options::share_snapshot` off) |
| `supdb-noadvice` | both | a crash | the kernel's plain readahead (`Options::read_advice` at `Normal`) |
| `supdb-nocache` | both | a crash | no block cache (`Options::scan_block_cache` off) |
| `supdb-cache256` | in core | a crash | the block cache's budget at 256 MB |
| `supdb-cache256tofit` | bounded | a crash | the same, counted and kept to fit (`Options::forms_to_fit`) |
| `supdb-nosync` | in core | its process | the default with no sync at a commit |
| `supdb-ingest` | in core | its process | that, with partitioning left to the background (`Options::partition_on_flush` off) |
| `supdb-heldpartinplace` | both | neither | `supdb-nosync` with nothing durable before a `sync`, no log, each write seen as it is made and a put written over the value it replaces |
| `lmdb` | in core | a crash | LMDB as it opens |
| `lmdb-nordahead` | bounded | a crash | `MDB_NORDAHEAD` |
| `lmdb-nosync-writemap` | in core | its process | `MDB_NOSYNC` and `MDB_WRITEMAP` |
| `rocksdb-tuned` | both | a crash | [the settings below](#rocksdbs-settings) |
| `rocksdb-tuned-memtable` | in core | a crash | the same, its `sync` flushing nothing |
| `rocksdb-tuned-smallbuffers` | both | a crash | the same as `rocksdb-tuned`, its write buffers sized to the store |
| `rocksdb-tuned-lz4` | bounded | a crash | the same as `rocksdb-tuned` with LZ4 |
| `rocksdb-tuned-lz4-block4k` | bounded | a crash | that in blocks of 4 KiB |
| `rocksdb-tuned-nosync` | in core | its process | `rocksdb-tuned` with no sync at a commit |
| `rocksdb-tuned-nosync-memtable` | in core | its process | that, its `sync` flushing nothing |
| `rocksdb-tuned-nosync-smallbuffers` | in core | its process | `rocksdb-tuned-nosync`, its write buffers sized to the store |
| `rocksdb-plain` | in core | a crash | PlainTable files |
| `faster` | both | neither | FASTER as released, its memory on pages of 2 MiB |
| `faster-readcache` | bounded | neither | the same with FASTER's read cache |

## Versions

| comparator | version | from |
|---|---|---|
| RocksDB | 10.4.2 | the `rocksdb` crate |
| LMDB | 0.9.70, its development branch `mdb.master`, whose header is dated December 2015 | the `heed` crate |
| LMDB, encrypted build | 0.9.90, its development branch `mdb.master3`, whose header is dated May 2017 | the `lmdb-master3-sys` crate |
| FASTER | its C++ store at [332ea7d](https://github.com/microsoft/FASTER/commit/332ea7d), the last commit of the repository | `scripts/faster.sh` |

RocksDB's latest release is 11.14.0 (November 2026), and the latest the `rocksdb`
crate carries is 11.8.1. Over the 10.4.2 the arms run, 11.8.1 is no faster: at a
hundred thousand and a million keys, durable and buffered, no rate of the five
arms paired is higher in every round, and at a million 32 of their 58 are lower in
every round, the median of an arm's rates 0.85x to 0.93x (`python3
scripts/pair_builds.py BENCH BENCH_OF_11_8_1 SIZE --passes
load,read,read-threaded,scan,mixes --arms
rocksdb-tuned,rocksdb-tuned-nosync,rocksdb-tuned-memtable,rocksdb-tuned-nosync-memtable,rocksdb-plain`,
`ROUNDS=6` at the first and `4` at the second, over the suite of `234f019b4`, the
second build with that commit's `handover/patches/rocks11.patch` laid in). So the
arms stay with 10.4.2.

LMDB's latest release is 1.0.2 (September 2026). Over the 0.9.70 the arms run it
loads, reads, scans and runs the mixes no faster: at a hundred thousand and a
million keys, durable and buffered, no rate of either is higher in every round.
Its scans at a hundred thousand are 0.70x and 0.90x, lower in every round, and
mix E with adjacent hot keys at a million is 0.93x and 0.78x, lower in every
round (`bench/scripts/lmdb-release.sh 1.0.2`, then `python3
scripts/pair_builds.py target/release/bench target-lmdb-1.0.2/release/bench SIZE
--passes load,read,read-threaded,scan,mixes --arms lmdb,lmdb-nosync`, `ROUNDS=6`
at the first and `4` at the second, the two scripts as they are at `c74aa2b58`,
over the suite of `90c9c0a5c`). So the arms run what the crate carries. The
pairing was of `lmdb` and `lmdb-nosync`: neither `lmdb-nosync-writemap`, whose
commits write through the map, nor `lmdb-nordahead` was in it.

## LMDB and RocksDB

`rocksdb-plain` is RocksDB on PlainTable files, its own form for a store
that is all in memory: `rocksdb-tuned`'s write side, and tables a read
reaches through a mapping and a hash of the whole key, with no block and no
block cache between ("PlainTable Format" in RocksDB's wiki). Hashed so, the
format keeps no order a scan could walk, so its scans and E have no cell.
It is in no bounded roster, where the store does not fit.

`lmdb-writemap` is `lmdb` with `MDB_WRITEMAP`, which `lmdb.h` says "may be
slightly faster for DBs that fit entirely in RAM", and in no roster:
`--arms` opens it. A commit there is an `msync` of the map's whole used
length. Over `lmdb` at ten, thirty, a hundred and three hundred thousand
keys, two sittings each, it loads in order at 0.90x and 0.92x, 0.87x and
0.95x, 0.77x and 0.85x, and 0.89x and 0.81x, and shuffled at 0.93x and
0.88x, 1.09x and 1.14x, 1.04x and 1.04x, and 0.70x and 0.73x. It runs mix A
at 0.99x and 0.90x at the least and 0.33x at the most, where a shuffled load
hands the device 8.5 times the bytes, and reads points and scans level
(`bench/scripts/pair.sh lmdb lmdb-writemap SIZE --reps 4 --passes
load,read,scan,mixes-scrambled`, at `804436a97`). So `lmdb` alone stands for
LMDB where commits are durable.

Where commits are not synced the map is LMDB's faster form, as its author's
report of stores in memory runs it, and the buffered arm is
`lmdb-nosync-writemap`: `MDB_NOSYNC` and `MDB_WRITEMAP`. Over `lmdb-nosync`,
which has the first alone and is opened by name, at ten thousand, a hundred
thousand and a million keys: the shuffled load 1.17x-1.20x, 1.71x-1.74x and
2.15x-2.47x, and with adjacent hot keys mix A 1.30x-1.35x, 1.61x-1.75x and
1.50x-1.64x, mix F 1.26x-1.33x, 1.66x-2.07x and 1.70x-1.74x, and the ordered
load, the reads, the scans and mix C level; its file is 1.08x as large at ten
thousand keys and level above (`bench/scripts/pair.sh lmdb-nosync
lmdb-nosync-writemap SIZE --passes load,read,scan,mixes`, at `90c9c0a5c`).

What a buffered arm keeps is the same after its process is killed, every
commit being in the page cache, and is not after its machine fails. There
`supdb-ingest` reopens to a prefix of its commits, each whole, that holds
everything a `sync` promised, and RocksDB, whose log is written and not
synced, replays it to the first record that did not reach the device.
`lmdb-nosync-writemap` may not open: `lmdb.h` says of `MDB_NOSYNC` that "a
system crash can corrupt the database or lose the last transactions", that
integrity stands only if the filesystem keeps the order of writes "and the
MDB_WRITEMAP flag is not used", and of the two flags together that they leave
"the system with no hint for when to write transactions to disk". Its lead
over `lmdb-nosync` is bought with that.

A comparator runs one stated configuration in both groups, the two differing
in the sync and in what a sync decides (LMDB's writable map above and
RocksDB's recycled logs below): RocksDB at its defaults but where a quote of
its own pages or a pairing in the suite's shape says otherwise
(`rocksdb-tuned`, `rocksdb-tuned-nosync`), and LMDB as it opens. Under a
bound the durable LMDB is `lmdb-nordahead`, with `MDB_NORDAHEAD`, which
`lmdb.h` says "may help random read performance when the DB is larger than
RAM": at ten million keys under 1 GiB it reads points at 79,000 a second
against 33,000 with the readahead, scans at 2.06 million entries a second
against 2.11 on one thread and 4.68 against 3.39 on three, loads in order at
0.92 million keys a second against 0.97 and shuffled at 24,000 against
19,000, and runs every mix faster, A at 64,000 operations a second against
54,000 and C at 239,000 against 175,000 (one rep, the table of
`docs/engine.md` at `37ea8f2a9`).

Every LMDB arm loads in order with `MDB_APPEND`, the verb LMDB has for keys
that come in order, as a user who knows they do would set it: each key goes
at the tree's end with no search. It saves the search and one leaf page in
32: a plain put of the next key in order is split almost the same way, the
old page's last record moving over with the new key. The row's audit says it
fired (`appended_per_record`, one), counted by LMDB's own answer to each
append, which refuses a key not above its tree's last before it changes
anything; a row whose audit has no such count loaded LMDB by plain puts.

RocksDB's own call for sorted keys, a file written by `SstFileWriter` and
ingested, is not used: nothing of it is in the store until a finished file
is ingested, and the load commits every thousand records.

`load` times the arm's `sync` inside its window, and the engines' do not
wait for the same work there. RocksDB's flushes its memtables and waits for
the compactions its writes queued, a wait that costs its loads nothing the
pairing resolves: without it they read 0.98x-1.06x at three million keys,
both guarantees, in order and shuffled (`bench/scripts/pair.sh rocksdb-tuned
rocksdb-tuned-nowait 3000000 --passes load --reps 5`, and the same of
`rocksdb-tuned-nosync`, at `90c9c0a5c`). Where a load sealed nothing before it,
up to a hundred thousand keys, Supdb's returns once its segment is written, the
fsyncs still to come (*What a `sync` leaves*); past that it waits for them.
Waiting for them always, `supdb-drainstrict` loads at ten, thirty and a hundred
thousand keys at 0.91x and 1.00x, 0.95x and 0.93x, and 1.00x twice in order, and
at 0.90x and 0.99x, 0.94x and 0.98x, and 1.05x twice shuffled
(`bench/scripts/pair.sh supdb supdb-drainstrict SIZE --reps 6 --passes load`, at
`804436a97`). `supdb` partitions what it sealed before it answers
(`Options::partition_on_flush`), and `supdb-ingest` does not, and after a
shuffled load of more than one seal, from three hundred thousand keys on, leaves
a merge in flight whose work is after the window. LMDB has no background work.
Each pass at an offered rate begins once an engine has nothing in flight
(`Engine::settle`).

RocksDB stores its blocks uncompressed in every arm but `rocksdb-tuned-lz4`
and `rocksdb-tuned-lz4-block4k`, the tuned durable arm with
[LZ4](https://github.com/lz4/lz4) over its SSTs, which the bounded roster
(`ooc`) carries: past memory what the device holds
is what a read costs, and an uncompressed RocksDB there is a shape no
deployment would run. Every arm runs RocksDB on the system allocator, its
own guidance being jemalloc; the `rocksdb-alloc` workflow builds the suite
with and without the crate's jemalloc, which on Linux is `malloc` for the
whole process, the harness's allocations with RocksDB's, runs
`rocksdb-tuned` over the quick ladder from each on one hosted runner, and
prints the two beside each other with the reps' spread. Neither is ahead
throughout: jemalloc over glibc under `rocksdb-tuned-memtable`, at ten, a
hundred and three hundred thousand keys and a million, two sittings each,
loads in order at 0.95x and 1.01x, 1.05x and 0.86x, 1.12x and 1.01x, and
1.05x and 0.90x, and shuffled at 1.03x and 1.04x, 0.97x and 0.92x, 0.97x and
1.00x, and 1.08x and 0.93x. It reads points at 0.96x-1.13x and scans at
0.98x-1.09x; under the buffered arm the scans are 1.00x-1.11x and the rest
divide alike (`ROUNDS=4 bench/scripts/pair_builds.py` of the build and of
one with the suite's jemalloc feature, `--arms
rocksdb-tuned-memtable,rocksdb-tuned-nosync-memtable --passes
load,read,scan,mixes-scrambled`, at `804436a97`). A switch of the suite's
RocksDB to jemalloc is made with the row that priced it, never by the table
alone.

Under a memory limit every arm of RocksDB's has one heap of glibc's
(`MALLOC_ARENA_MAX=1` in its process, `engines::heaps`). By default glibc gives
each thread a heap of its own and gives back little of what is freed in one, so
blocks that RocksDB reads on one thread and drops on another stay the process's,
past the budget of the block cache, and the kernel's cache of its files goes
without the room. Over the default, at ten million keys under 1 GiB and, over
random ids, under 1.25 GiB, two rounds on a machine each, one heap has
`rocksdb-tuned-lz4` read points at 1.1x on one thread and 2.8x-4.0x on two and
three, scan at 2.5x-4.0x, run the mixes at 1.3x-4.2x and load at 1.0x-1.2x; and
`rocksdb-tuned`, uncompressed, read at 1.1x and 1.7x-2.2x, scan at 1.5x-1.9x,
run the mixes at 1.0x-1.8x and load at 0.9x-1.1x. Over the suite built with
jemalloc it is level in the loads with LZ4 and ahead on average in the rest
(0.9x-2.2x). Uncompressed it reads at 1.2x-1.4x and scans at 1.1x-1.5x, and runs
the mixes at 1.1x on average under 1.25 GiB and 0.9x under 1 GiB (`bench run
--scale ooc --bound 1342177280 --keys ids --arms ARM --top 10000000 --bottom
10000000 --reps 1 --passes
load,read,read-threaded,scan,scan-threaded,mixes,mixes-scrambled`, and `--bound
1073741824 --keys numbered`, by the one build with `MALLOC_ARENA_MAX=1` and
without it, and by one with `--features rocksdb-jemalloc`, in turn, at
`2a8b72d9a`). Without it `rocksdb-tuned-lz4` is killed within 105 seconds in
each of six runs of the long pass of uniform updates over ten million keys under
276 MiB (the rows of `bench long --workloads updates-uniform --quarter` at
`15b5e3a39` and at `6bee8d8a1`), and with it ends three of three there. A pass
under a limit records the heaps it ended with (`malloc_heaps`), and a row under
a limit that gave RocksDB more than one counts for no cell of RocksDB's.

## RocksDB's settings

The tuned RocksDB arms (`Rocks::with`), a line a setting. "The guide" is
"Setup Options and Basic Tuning", the wiki page as edited on 1 November 2022.
The table is of the arms as they are opened now; the rows the README counts may
have had others ([which](README.md#what-the-readme-counts)).

| setting | RocksDB opens with | the tuned arms | source |
|---|---|---|---|
| Bloom filter | none | 10 bits a key | the guide: "a good value is `10`" |
| index and filter blocks | outside the block cache | inside it, level 0's pinned | the guide; the pin paired, an exception to the rule below |
| `max_background_jobs` | 2 | 6 | the guide |
| `block_size` | 4 KiB | 16 KiB | the guide; paired |
| `bytes_per_sync` | 0 | 1 MiB | the guide; paired |
| block cache size | 32 MiB | a third of the machine's memory in core, a third of the bound under one | the guide: "about 1/3 of your total memory budget"; paired in core alone |
| block cache kind | LRU | HyperClockCache in core, LRU under a bound | paired; an exception to the rule below |
| `recycle_log_file_num` | 0 | 1 where commits are durable, 0 elsewhere | `options.h`; paired in core and under a bound |
| write buffers and level 0 | two of 64 MiB; compacted at 4 files, slowed at 20, stopped at 36 | the same | paired; the arms of small buffers show the other answer |
| compression | Snappy where it is linked | none; LZ4 at every level in `rocksdb-tuned-lz4` | the build links no Snappy; the guide has LZ4, and ZSTD at the last level |
| a memtable flushed for the scans that step over its old versions (`memtable_op_scan_flush_trigger`) | off | off | paired: one mix gains by it and two lose |
| glibc's heaps | one for each thread, up to eight for each processor | the same in core, one under a memory limit | [paired](#lmdb-and-rocksdb) |

**The rule.** A departure from RocksDB's defaults stays on a quote from a
named RocksDB page or on a pairing in the suite's shape read by its rounds --
worse where most rounds go against it in both sittings, level otherwise --
that shows RocksDB better with it on a workload and worse on none; anything
else is RocksDB's default. The Bloom filter's bits and the background jobs
stand on the guide's word alone, and the cached index and filter blocks on
that and on a trial without them (*the guide's store in memory*, below). An
arm moves each of the others by itself (`engines::ROCKS_PRICED`, and
`rocksdb-tuned-lz4` the compression), but the buffers, which `-smallbuffers`
moves with level 0, and glibc's heaps, which none moves.
[`EVIDENCE.md` ](EVIDENCE.md#rocksdbs-settings-paired) has the pairings.

**The pin is an exception to it.** At a million keys reads on three threads
gain by it, scans and mix A lose, and both loads are level
([`EVIDENCE.md`](EVIDENCE.md#rocksdbs-settings-paired)).

**So is the block cache.** RocksDB's `HISTORY.md` calls
HyperClockCache a "production-ready alternative" to the LRU cache "with some
documented caveats and limitations", its Block Cache page says it is "for
advanced usage only", and the entry charge of 0 that lets it size itself is
marked experimental in the header. It is kept for the reads on two and three
threads, 1.14x-1.36x the LRU cache's at a hundred thousand and a million
keys, at a price: at ten thousand keys the LRU cache scans up to 1.38x as
fast.

**The write buffers.** No one size serves RocksDB's loads and its reads.
`rocksdb-tuned-smallbuffers` and `rocksdb-tuned-nosync-smallbuffers` run the
other write side: buffers of a thirty-second of the store's records, between
four commits and 128 MiB, up to thirty-two of them and 512 MiB in all, and
level 0 compacted at eight files, slowed at 24 and stopped at 40. Where
commits are durable they load faster than RocksDB's own buffers, and scan
and read beside a writer slower. Each is the worse somewhere, so the tuned
arms keep RocksDB's default, and the arms of small buffers stand beside them
in every row, where a load is read against both. Past memory neither is the
better on every cell: at ten million keys under 1.25 GiB small buffers over
RocksDB's own load shuffled 1.17x and 1.10x and scan 1.35x and 1.23x, and
run mix E with adjacent hot keys at 0.78x and 0.98x, one repetition a sitting
(`bench/scripts/pair.sh rocksdb-tuned rocksdb-tuned-smallbuffers 10000000
--bound 1342177280 --ops-div 10 --passes load,read,scan,mixes,beside --reps
1`, at `90c9c0a5c`, where neither side [kept a retired
log](EVIDENCE.md#recycled-logs-under-a-memory-limit)). So the durable one is
in the bounded roster too.

**The blocks under a bound.** No one size serves RocksDB's point reads and
its scans there. Uncompressed, at ten million keys under 1 GiB, blocks of 4
KiB read points 1.36x-1.61x and scans 0.61x and 0.62x. Over
`rocksdb-tuned-lz4` at ten million keys under 1 GiB, LZ4 with 4 KiB blocks
reads 1.06x and 1.06x on one thread, 1.39x and 1.52x on two and 1.33x and
1.47x on three, and scans at 0.62x and 1.06x (`bench/scripts/pair.sh
rocksdb-tuned-lz4 rocksdb-tuned-lz4-block4k 10000000 --bound 1073741824
--ops-div 10 --passes load,read,read-threaded,scan --reps 2`, at
`90c9c0a5c`). Two sittings more, with `--passes load,read,scan` at
`1a0ad76e1`, scan at 0.67x and 0.61x, the scan reading five to six times the
bytes of the device, and read points at 1.08x and 1.11x. The tuned arms keep
the guide's 16 KiB, and `rocksdb-tuned-lz4-block4k` stands beside
`rocksdb-tuned-lz4` in the bounded roster.

**Recycled logs.** `recycle_log_file_num` keeps retired log files to be
written over, "more efficient because the blocks are already allocated and
fdatasync does not need to update the inode after each write" (`options.h`).
That is of a store that syncs its commits, so the durable arms keep one, in
core and [under a bound](EVIDENCE.md#recycled-logs-under-a-memory-limit).
The buffered arm keeps none, as RocksDB ships: a new log is deleted before
the kernel writes it back, where one kept is written to the device. A
retired log holds nothing of the store and is not among its bytes on disk.

**Keys of several values** (`multi`) are kept in the faster of two forms for
each comparator: LMDB's duplicates (`MDB_DUPSORT`), and for RocksDB
composite keys read by an ordered scan. Neither LMDB's form for values of one
length, `MDB_DUPFIXED` read by `MDB_GET_MULTIPLE`, nor RocksDB's merge operator
that appends to a key's value is tried. LMDB returns a key's values in the order
of their bytes, and Supdb in the order they were added.

The options the guide lists that RocksDB already opens with
(`format_version` but for its newest, which changes custom compression
alone, `optimize_filters_for_memory`, dynamic level sizes, the compaction
priority) are left as they are.

**What Supdb has on that a comparator ships off.** Each of these but the last,
which is `supdb-heldpartinplace`'s, is on in `supdb`, and a comparator has its
own, off as it opens.

| in Supdb | the comparator's | as it opens | in the arms |
|---|---|---|---|
| a hash table over a segment's keys | RocksDB's hash index in each data block (`data_block_index_type`) | off | off; `rocksdb-tuned-datahash` |
| a Bloom filter for each file of level 0 | RocksDB's (`filter_policy`), for each file of any level | none | on |
| a hash table over the live writes | RocksDB's filter over its memtable's keys (`memtable_whole_key_filtering`) | off | off; `rocksdb-tuned-pointlookup`, with the hash index |
| files read through a mapping | RocksDB's (`allow_mmap_reads`) | off | off; `rocksdb-tuned-mmapreads` |
| a retired log written over | RocksDB's (`recycle_log_file_num`) | none kept | one kept where commits are durable |
| the shared table on pages of 2 MiB | RocksDB's memtable on them (`memtable_huge_page_size`), which wants pages the machine has set aside | off | off, and unpriced |

Two of these were paired and not taken. `rocksdb-tuned-pointlookup` runs mix
D at 1.17x-1.32x and reads beside a writer at 1.21x-1.44x from three hundred
thousand keys, reads points alone level, and loads slower but for one
shuffled sitting: at ten thousand, three hundred thousand and a million keys
0.83x and 0.84x, 0.93x and 0.97x, and 0.95x and 0.82x in order, and 0.92x
and 0.89x, 0.88x and 0.90x, and 1.01x and 0.97x shuffled.
`rocksdb-tuned-mmapreads` loads level and reads slower, points on one thread
at 0.78x, 0.78x, 0.94x, 0.93x, 0.97x and 0.99x and mix C at 0.69x-0.85x
(`bench/scripts/pair.sh rocksdb-tuned rocksdb-tuned-pointlookup SIZE
--passes load,read,read-threaded,scan,scan-threaded,mixes,beside`, and the
same of `rocksdb-tuned-mmapreads`, at `4bbfc626b`).

**The guide's store in memory.** `rocksdb-tuned-mmapreads` keeps the block
cache, and the guide's example of a store in memory has none: its files are
mapped, its index and filter blocks are outside a cache, and it has a restart
point every four keys. That whole, and the index and filter blocks alone taken
out of the cache, were each run beside the tuned arms, and neither is taken.
At one and three million keys, the sizes at which `rocksdb-tuned-memtable` has
table files for them to act on, the first reads at 0.94x and 0.92x of it and
scans at 0.95x and 0.83x, the second at 0.87x and 0.91x and at 0.81x and 0.94x,
and their mixes run from 0.83x to 1.26x. Below, where nothing of theirs is
read, the same passes moved by up to 1.19x, so the mixes' lean is not resolved
(`bench run --scale full --arms rocksdb-tuned-memtable,rocksdb-tuned --bottom
10000 --top 3000000 --reps 1 --passes
load,read,read-threaded,scan,scan-threaded,mixes,mixes-scrambled`, three rounds,
scratch builds of `2a8b72d9a`).

Nor was the flush that scans ask for. RocksDB can flush a memtable once a scan
steps over many versions in it that it does not return
(`memtable_op_scan_flush_trigger` and `memtable_avg_op_scan_flush_trigger`).
`rocksdb-tuned-scanflush` and `rocksdb-tuned-nosync-scanflush` are the two arms
that keep their memtable with it set, to fifty versions in one step of a scan,
or fifty in all at two a step. Over those, mix E with adjacent hot keys runs at
1.4x-2.5x, 1.9x-2.7x and 4.1x-5.1x at a hundred thousand, three hundred thousand
and a million keys. With scattered hot keys mixes B and C run at 0.49x-0.88x
from ten to three hundred thousand keys and at 1.09x-1.50x at a million, and mix
D at 0.65x-1.03x. The other cells lean neither way (two machines, three rounds on
each: `bench run --scale full --arms ARM,ARM-SCANFLUSH --bottom 10000 --top
1000000 --reps 3 --passes load,read,scan,mixes,mixes-scrambled,lag`, at
`818c70674`). So a RocksDB set for mix E alone is that much nearer to Supdb there
than a row says.

## FASTER

`faster` is Microsoft's FASTER, its C++ store: the comparator a user would
otherwise pick for point gets and puts alone, a hash index over a log that
updates in place. Its promise is weaker than a buffered commit's and it has
no stronger one to configure. A write is in the process's memory when it
returns and reaches the device at a checkpoint, so a process that is killed
loses what it wrote since, where a buffered arm's every commit is in the
kernel. Its isolation is weaker too: each write is seen by itself as it is
made, and there is no batch that is seen whole. That is a guarantee of its own,
and `supdb-heldpartinplace` is the engine's arm of it.
It has no ordered scan and the arm does not reopen a store, so it runs no
scan workload, no mix E and no recovery workload, and its row has no cell
there. A load's window ends where the arm's guarantee is met, which for
FASTER is a checkpoint of its log, written in whole pages of 32 MiB through
`O_DIRECT`, with no flush asked of the device, where supdb's arm ends in an
`fdatasync`. The checkpoint is FASTER's fold-over, which makes every record
then in the log read-only: a key's first update after it is copied to the
tail and its later ones are made in place. A store recovers from an index
checkpoint and a log checkpoint of one version, so the index checkpointed at
the open serves the first `sync`, which writes the log alone, and a later
`sync` checkpoints both. Read-modify-write in the `threads` workloads is
FASTER's own single operation, supdb's a read and a put no other thread's
write of the key comes between, and a read and then a write for every other
arm.

**What the checkpoint does to the pass after it.** The fold-over is a
constant of FASTER's class (`fold_over_snapshot`), and no option of the open
or of the checkpoint chooses its other kind, the snapshot, which writes the
log to a file of its own and leaves the records updated in place. The suite
changes no line of FASTER's source, so `faster` keeps the fold-over, and every
pass begins with a store whose every record is read-only. Two settings
beside it say what that costs. `faster-nocheckpoint`, opened by name, is
`faster` whose `sync` does nothing, and so has put its load on no device.
The snapshot is a scratch build with the one line of `src/core/faster.h`
changed to `fold_over_snapshot = false`; it is no arm.

Over `faster`, at ten thousand, a hundred thousand, three hundred thousand
and a million keys, the first column the range of four sittings on two
machines, of two on one at three hundred thousand, and the second one
sitting's median:

| | no checkpoint | the snapshot kind |
|---|---|---|
| Ordered load | 4.5-6.0, 1.3-1.6, 1.3, 0.8-1.4 | 1.06, 1.00, 0.96, 0.96 |
| Shuffled load | 4.1-5.6, 1.3-1.5, 1.2, 1.0-1.4 | 0.99, 1.00, 1.01, 0.98 |
| Updates beside a reader | 0.7-0.9, 1.1-1.6, 1.6, 1.3-1.6 | 0.8, 1.2, 1.6, 1.5 |
| The lag sweep's bursts over every key | 1.0-1.2, 1.0-1.5, 1.4, 1.0-1.5 | 1.1, 1.2, 1.4, 1.4 |

The bursts over a hundredth of the keys are not resolved: at ten thousand
such a burst is a hundred updates, and at a million the sittings disagree.
The point reads, the mixes and the `threads` workloads are level under both
but for a cell here and there. (`bench/scripts/pair.sh faster
faster-nocheckpoint SIZE --reps 4 --passes
load,read,read-threaded,mixes,mixes-scrambled,beside,mixes-threaded,lag`,
and `bench/scripts/pair_builds.py` over the two builds, `--arms faster` and
the same passes, six rounds and four at a million, at `a8854a4aa`. The
second build is that commit with line 439 of the fetched
`vendor/faster/src/core/faster.h` edited by hand, `static constexpr bool
fold_over_snapshot = true;` to `false`, which no commit holds. Two of the
four sittings are at that commit; the other two were taken at `d595ec702`
merged with a branch of the engine, a tree no commit holds either.)

The arm gives a key to FASTER's own hash, which multiplies once an element,
as eight elements of two bytes. Over sixteen of one byte it reads points on
one thread at 1.09x, 1.05x, 1.03x and 1.05x at those four sizes, and loads
level, ordered and shuffled (`bench/scripts/pair_builds.py`, the two builds
at `a8854a4aa` and `25f3741c3`, `--arms faster --passes
load,read,read-threaded,mixes,mixes-scrambled,beside,mixes-threaded`). Of
the suite's numbered keys it puts a few under one index entry, which costs a
lookup of the older of the two a second record: there are 12 more keys than
entries at ten thousand and 928 at a hundred thousand, none at a million,
and with the bytes none at any of the three.

A store larger than memory is what FASTER's log is made for -- its tail in
memory, the rest read from the device with `O_DIRECT`, past the page cache --
and it sizes its index and that tail at open and reads nothing of the group it
runs in, so the pass tells it the bound beside the key count and it divides
the bound (`engines::faster_sizes`): the index at its own benchmark's ratio
rounded down, the two 64 MiB pages of overflow buckets it allocates at open, a
sixteenth of the bound for the process, and the rest to the log in whole
pages. A sixteenth is room enough: at three and at ten million keys under 1
GiB and under 1.25 GiB every pass of a row ends with it, the read cache's arm
below included where it has room. With an eighth, two pages of 32 MiB fewer for
the log, `faster` reads points at ten million random ids under 1.25 GiB at
0.81x, 0.88x and 0.89x on one to three threads, and runs the mixes at
0.87x-1.02x (two rounds, a scratch build of `2a8b72d9a`).

Every engine is asked one read or scan at a time on each thread, so FASTER's
asynchronous reads of the device are waited for one by one, where its
documentation has an application issue many and complete them together. Its read
cache and its log compaction are off, as it ships them, and its tuning page
recommends the cache "if you need to frequently read disk-resident records".
`faster-readcache` gives it a third of the log's memory, six pages of 32 MiB at
the least, and leaves free what a checkpoint then copies: its index and each
overflow page in use, which FASTER writes from copies with the cache's addresses
taken out (`engines::faster_copy`). A bound with no room for both logs beside
the copies has no such arm, and its row says so: at ten million keys 1 GiB has
none. Over `faster` at ten million keys under 1.25 GiB it runs mix C at 2.29x
and 2.16x where the hot keys are side by side, B at 1.72x and 1.78x, A at 1.43x
and 1.39x and F at 1.26x and 1.23x, and D, which reads the newest keys, at 0.59x
and 0.62x. Where the hot keys are scattered it is behind in all five, from 0.95x
in C to 0.32x in D; uniform keys read at 0.58x to 0.67x on one to three threads,
and the loads are level (`bench/scripts/pair.sh faster faster-readcache 10000000
--bound 1342177280 --ops-div 10 --passes
load,read,read-threaded,mixes,mixes-scrambled --reps 2`, at `6ad03f8a6`). Each
is the worse somewhere, so both stand in the bounded roster. In core no read is
of the device, and the two are one.

Both arms are FASTER's released source with no line changed, its memory put on
pages of 2 MiB from outside it, and neither is F2, the store its authors
made of it for skewed data several times memory
([Kanellis et al., 2025](https://arxiv.org/abs/2305.01516)): a log of the
records being written and a second of the rest, each under an index of its
own, with a read cache before the first.

The store is not a crate. `scripts/faster.sh` fetches its sources at the
commit `vendor/faster/PIN` names and installs the libraries they link, and
the build fails without them; the upstream repository is no longer
maintained, so the pin is its last commit. It is built on Linux x86-64
alone, the one platform the store supports that the suite runs on, and a
row from an ARM or macOS host has no `faster` cells.

## Supdb under FASTER's guarantee

`supdb-heldpartinplace` is `supdb-nosync` opened in the two modes that promise
what FASTER does. No log is kept (`SyncPolicy::Unlogged`): a commit is in the
memtable alone, the arm's `sync` is its drain as its sibling's is, and a
process that is killed loses what it committed since. Each write is whole by
itself (`Atomicity::Write`): the writer reads each as it makes it, and so does a
reader on a thread, with no commit between. No batch being kept, a put is
written over the value it replaces where the two are of one length, and a commit
shows nothing: it is the store's own upkeep, which the arm makes once in 64
puts, as often as FASTER's shim refreshes its session, and after each call that
inserts. It is in the roster where `faster` is and in no other, the pair being
what it is measured for. Its lag sweep scans behind the last burst alone
(`run::scanned_at`), since FASTER, which has no scan, makes its bursts one after
another.

`supdb-heldnoframes` is the arm that commits a batch whole under the same
promise, and `supdb-held` is that with a log, held in the process, which the
drain that covers it drops unwritten. Both promise more than FASTER, so no run
sets either beside it, and both are kept for pricing.

The live table of `supdb-heldpartinplace` follows who writes it: the one
writer's, with the block cache, the upkeep thread and ordered ingest, until a
thread's handle writes or the writer itself puts, and then one every handle
writes at once with no lock but the key's own, sized from the store's keys as
FASTER's log is (`Options::shared_table_bytes`), with an index of three slots a
key as FASTER's is sized for them (`Options::shared_index_slots`), which a bound
holds to the room it leaves the table, until the handles have gone and the
writer has left it. The first the writer's own puts ask for has an index for
four of the store's seals and no more, since the put that asks waits while it is
zeroed; where they fill it, the next has the whole. So in the `threads`
workloads its threads write through their own handles, as FASTER's sessions do,
and in the loads and the scans it is the arm it was. The handles are claimed as
handles that write, where the threads are given them and outside every clock
(`Db::writer`, `Engine::thread_writers`): the claim installs the shared table
and makes it whole, its index and its arena populated, so that a cell times its
operations and not the first touches of a table made inside it. FASTER's store
for those workloads is opened with its log allocated and zeroed whole
(`Sizing::log_whole`, FASTER's own `pre_allocate_log`), for the same reason:
left to itself it takes each 32 MiB page as its tail comes near, on the thread
that moves it. Supdb's shared table asks the kernel for pages of 2 MiB. FASTER
asks for none, and its arm's shim asks for its index, its log and its overflow
buckets. `faster-smallpages`, opened by name, is the arm without that ask, and
`faster` over it reads on one to three threads 1.04x-1.18x, 1.13x-1.20x and
1.18x-1.35x at a hundred thousand, a million and three million keys, runs mixes
A, B, C, D and F with adjacent hot keys at 0.97x-1.34x, 1.07x-1.18x and
1.16x-1.30x, loads in order at 1.06x-1.35x, 1.24x-1.34x and 1.20x-1.35x and
shuffled at 1.40x, 1.26x-1.30x and 1.02x-1.22x, and runs the `threads` workloads
at 0.81x-1.22x, 1.00x-1.20x and 1.06x-1.39x (`bench/scripts/pair.sh faster
faster-smallpages SIZE --passes load,read,read-threaded,mixes,mixes-threaded`,
`--reps 5`, `5` and `3`, at `1a0ad76e1`). Past memory pages of 2 MiB cost it
nothing the counts show: at ten million keys under 1 GiB and under 1.25 GiB the
two read the same bytes of the device an operation in every read and mix,
`faster` loads in order at 1.15x-1.37x and shuffled at 1.16x-1.24x, and its
reads and mixes read 0.87x-1.24x, one repetition a sitting (the same with
`10000000 --bound 1073741824 --ops-div 10 --passes load,read,read-threaded,mixes
--reps 1`, and `--bound 1342177280`). Everywhere else FASTER's log grows inside
the clock of the load that fills it, as supdb's table does. In
`supdb-heldnoframes` a thread's writes take the one writer in turn.
`supdb-heldsharedbig` is the arm whose every table is shared, with what a shared
table refuses turned off for the store's life, and `supdb-heldhandle` makes the
arm's own updates through such a handle and never leaves the shared table. Both
are for pricing.

In `supdb-heldnoframes` a burst of its own writer's -- the lag sweep's -- is
lent to the upkeep thread and never filed by a commit or waited for
(`Options::held_bursts_lend`, the engine's under this log), so the burst cells
are the writer's rate, as FASTER's are of a store that files nothing and scans
nothing, and the scan pass straight after a burst is the one that pays for the
block forms the burst did not file ([Acceptable
losses](DESIGN.md#acceptable-losses)). That pass has no cell in `faster` to
stand beside, and reads against the arm's own rows. `supdb-heldfiles` files a
burst's batches in their commits, as the engine does in a commit of `EveryN`
that does not sync; `supdb-heldnfnocache`, with no block cache, files nothing at
all.

An ordered load's commits are kept in the run's table until two mebibytes of
its records can be written at once, by the thread behind the run
(`Options::held_runs_whole`, the engine's under this log), so that the page
cache keeps the run's file in pages of 2 MiB, as FASTER's shim asks for its log.
`supdb-heldrunout` writes each commit to the file as it returns, as the engine
does under `Always` and `EveryN`, and under this policy on a single processor.

The two differ on the ordered scan, which `faster` has not got, and on the
reopen, which its arm does not do. The check that holds a guarantee's arms
to one set of features (`engines::check_matched`, where a run starts)
refuses every difference but the ones written down for it by arm and by axis
(`engines::ALLOWED_GAPS`): in this group FASTER's arms, those two axes, and only
where FASTER's is the arm without the feature. An arm beside it that lacked a
scan, a difference on any other axis, and a `faster` that had what its neighbour
lacked are each refused. So the comparison is over the workloads both arms have,
the loads, the point reads, the mixes without a scan and the update bursts, and
a figure of the group is drawn where both have the cell; `supdb-heldpartinplace`
runs the scan workloads, E and the recovery workloads as well, with nothing
beside it there and no figure, and what a killed process cost it is its
`unrecovered_batches`: of a shuffled load, every batch no seal's manifest
covered, which at a rung that seals nothing is all of them; of an ordered load
of numbered keys the last two mebibytes and what the thread that writes them is
behind by, and of one over random ids none, since the key the suite stages last
closes the run.

`supdb-held1m` and `supdb-held8m` pin the bytes the held log spills at
(`Options::wal_hold_bytes`) where the arm takes the engine's; both are in
no roster.

The arm writes its partitions at the flush, as `supdb` does everywhere
(`Options::partition_on_flush`), so that a load's clock stops with the store in
the shape it is read in. `supdb-heldinplace`, opened by name, leaves them to a
merge behind it, which a shuffled load's clock then leaves out: the arm's
shuffled load over it is 0.90x and 1.07x at a hundred thousand keys, 0.69x and
0.76x at three hundred thousand, 0.53x and 0.55x at a million, and 0.36x and
0.27x at three million, numbered and over random ids. Ordered loads and point
reads tell the two apart at no size (`bench run --scale full --arms
supdb-heldpartinplace,supdb-heldinplace,faster`, five rounds to a million keys
and four at three million, `--reps 1` a round, at `2a8b72d9a`). What the
partitioning buys is the scans a small bound leaves. On the two arms that keep a
batch whole, at ten million keys under 1 GiB, the lag sweep's scan after the load
reads 2.5 and 3.1 million entries a second with it and 0.27 and 0.30 without, at
seven and thirteen times the major faults, and the scan after the one-percent
burst 7.9 and 8.2 million against 0.56 and 0.39 (`bench ab --arms
supdb-heldpart,supdb-held --size 10000000 --bound 1073741824 --ops-div 10
--reps 1 --passes load,lag`, in both orders, at `035e0e59`). So the shuffled load
under a bound is a price the arm pays for scans in order under that bound
([Acceptable losses](DESIGN.md#acceptable-losses)).

## Supdb's durable arms

An option whose price a reader would ask for is an arm. The default keeps the
range-read structure current at every commit once a caller's handle is live, so
a reader walks one structure. No two of Supdb's arms are alike in both the
options the store opens with and what the suite does beside it, but for three
that the test excuses by name (`engines::tests::no_two_arms_are_the_same`).
`supdb-settle` files the writes at the commit with no forms, and `supdb-nosnap`
gives each handle a scan snapshot of its own instead of the one the state
publishes (`Options::share_snapshot` off). The pair prices the trade directly --
what the writer pays at its commits against what a scan past unsealed writes
costs -- and `scan-mixed`, the threaded scans on the store the mixes leave, is
the workload that reads it. What each engine's cache is and how the caches are
matched is in [`DESIGN.md`](DESIGN.md#arms); `rocksdb-tuned-cache256` gives
RocksDB's block cache the 256 MB `supdb-cache256` holds Supdb's to. Under a
bound RocksDB's cache is a third of it (`engines::rocks_block_cache`), as supdb
sizes its own from the group it runs in. An option that is never better than the
default on any machine class is a question the series answers.

## Buffers, seals and what a load ends with

The suite's stores at quick are tens of megabytes at most, far below the
memory any engine is configured for in a deployment, and each engine meets
that as its own settings make it. A load's commit is a thousand records at
every rung, for every engine.

**What is buffered.** RocksDB's write buffers are the 64 MiB it ships, so a
quick rung's store is one flush at the `sync` that ends its load. In the arms
of small buffers a load in memory fills about thirty-two of them from three
hundred thousand keys up, and 2.5, 7.5 and 25 at ten, thirty and a hundred
thousand (`rocks_write_side`). Four commits is their floor because a buffer
smaller than one commit, the store's thirty-second at ten and thirty thousand
keys, has RocksDB stall its own writers inside the timed loads. They are
thirty-two while they are small, since every stall RocksDB takes there is its
memtable limit -- a writer is delayed once all but one buffer wait to flush --
and fewer as a buffer rises, four at the cap and a third of the bound under one.
supdb's live table seals at 32 MiB (`Options::seal_bytes`) until a partition
stands, and by the table in [`docs/design.md`](../docs/design.md) after, so up
to a hundred thousand keys its shuffled load never seals before the `sync` that
ends it, and its ordered load goes to a run's file directly. LMDB has nothing to
scale but its map, sized at three times the records.

**What a `sync` leaves.** Each engine's `sync` makes the store the reads
after it read. supdb's default drains, sealing its live table. Where that seal
is the store's first, up to a hundred thousand keys, it answers once the segment
is written (`Options::drain_answers_readable`), with the seal's fsyncs, the
directory's sync of their names and the manifest slot still to come in the
segment work; past that it answers behind its seals' fsyncs and the merges they
handed on. Until those fsyncs answer, reads go on over the table, and some tens
of them have the segment work copy the segment into memory, which the rest take
it from (`Options::drain_lands_copied`). Durability rests on the log until that
slot retires it (`load_seal_in_flight` and `shuffled_seal_in_flight` record
whether that work was standing; the arm that waits for it, `supdb-drainstrict`,
is in no roster). RocksDB's flushes its memtables, returning behind its tables'
fsyncs, and waits out the compactions they queue. So the reads at every rung are
of each engine's files and neither's memory tables (`memtable_entries` in the
audit, zero for both after every load), but for the two arms of the next
paragraph, whose reads up to three hundred thousand keys are of the memtable.

**A RocksDB that flushes nothing.** Nothing asks RocksDB to flush, and its
write buffers of 64 MiB hold a store of a few hundred thousand records
whole. `rocksdb-tuned-memtable` and `rocksdb-tuned-nosync-memtable` are the
two arms with a `sync` that syncs the log, waits for what the writes queued
and flushes nothing, so that a small store is read from memory and a larger
one's newest records are. LMDB's `sync` has no such step, FASTER's is a
checkpoint that leaves its log in memory, and supdb's seals. The flushing
arms were chosen so that each engine is read from its files, and their
`sync` flushes from `7e479bd4b`: a row of `rocksdb-tuned` at a commit before
it is of a `sync` that syncs the log alone. Over them the arms that keep the
memtable are faster at ten thousand to three hundred thousand keys on loads,
point reads, scans and most mixes, by the most at the smallest, and at a
million level but for the durable scan on one thread, which is slower, and
mix D, which is faster
([`EVIDENCE.md`](EVIDENCE.md#rocksdbs-settings-paired)).

Under a memory limit the arms that flush are RocksDB's, since what a kept
memtable holds is memory the block cache then lacks. With it kept
`rocksdb-tuned-lz4` is level at three million keys under 1 GiB, where
nothing presses on the limit, but for a faster mix D. At ten million it
reads points at 0.67x and 0.81x, scans at 0.81x and 0.74x and runs mix C at
0.65x and 0.62x, with four to five times the pages read again, and loads in
order at 0.95x and 1.16x and shuffled at 1.01x and 0.97x
(`bench/scripts/pair.sh rocksdb-tuned-lz4 rocksdb-tuned-lz4-memtable
10000000 --bound 1073741824 --reps 2 --ops-div 10 --passes
load,read,scan,mixes-scrambled,recover`, at `fea643e4c`, where neither side
[kept a retired log](EVIDENCE.md#recycled-logs-under-a-memory-limit)).

**What is not waited for.** A load's cell ends where the engine's `sync`
returns, and what the engine still runs there is recorded, for every engine
alike: supdb's seal and merge in flight, RocksDB's compactions and flushes
running and the compaction bytes it estimates pending, by load
(`load_merge_in_flight`, `shuffled_running_compactions` and the rest of the
audit's `load_` and `shuffled_` names, read where the clock stops and before
anything waits for it, `Engine::background`). After a shuffled load the pass
then waits for all of it, outside the clock, and records how long that took
(`shuffled_settle_us`). LMDB's commit does all its work and FASTER's adapter
starts none its writes do not finish, so neither has any. The gate judges none
of it.

**When a load's bytes are read.** Its bytes on disk are read after the read
pass, outside every clock: reads write nothing, so it is the load's store,
and the work its `sync` left standing has had the pass to land
(`read_seal_in_flight`, read with it, says whether any stood still). Read
straight after the `sync`, supdb's store at ten thousand keys read 1.31 in
six reps of six with its seal in flight, and 1.3135, as `supdb-ingest`'s
does, once settled (`SUPDB_LOAD_SETTLE=1 bench run --scale quick --top 10000
--bottom 10000 --reps 6 --passes load --arms supdb,supdb-ingest` against the
same without it, at `e215820a`). Its device bytes are read after the `sync`,
with the journal's spread at ten thousand keys. The audit counts RocksDB's
tree as well: the levels holding a file and the files below level 0
(`sst_levels`, `sst_files_below_l0`).

## What each engine verifies

The checksum axis is matched downward: LMDB has no checksum to turn on, so
every arm that can leave one off at a read does (`Features::checksums`,
false for every arm of the rosters). The supdb arms write their blocks with
no CRC (`SegmentOptions::checksums` off) and RocksDB reads with
`ReadOptions::verify_checksums` off (`rocks_read`). What each engine checks
beside that, at its defaults:

- supdb. Every commit's batch in the log carries a CRC-32C, checked where an
  open replays it, which is the recovery workloads' open, as an ordered
  load's commit markers in its run's file are, and a manifest slot carries
  one, checked where an open reads it. A segment's superblock carries a
  checksum, checked at every open of the segment, and its key section a
  checksum row whatever the switch says, checked whole at the landing of a
  merge's output and at the open of every segment of a reopened store
  (`Options::key_check` at `KeyCheck::AtOpen`), and at no read; an ordered
  index's file carries a CRC, checked at its open. A form file's page carries a
  CRC, checked at the page's first decode in a process and not again, except in
  a stride file this process built and read back from the device, whose pages it
  trusts; only a store past memory builds form files, under a bound or at the
  top of a full ladder that `--top` does not stop. The switch the arms turn off
  reaches the blocks alone, and in a row of 100-byte values only the stores of
  `multi` and `heldout` have any, where a key's values pass 256 bytes together:
  no segment of `supdb` or `supdb-ingest` holds a block after the ordered load,
  the shuffled load or a full rewrite of either, at three hundred thousand keys
  or three million, where a 300-byte value puts 138 in a store of thirty
  thousand (`cargo run --release --example check_reach -- 3000000
  supdb,supdb-ingest,rocksdb-tuned,rocksdb-tuned-nosync,lmdb`, and the control
  `-- 30000 supdb 300`, at `2a502e8`). So it reaches the cells of those two
  alone.
- supdb under a cipher (`supdb-cipher` and its family). Every chunk of every
  file is under a GCM tag, checked as the chunk is decrypted into the
  store's cache: at its first read, and again at a read after the cache gave
  it back. A read of a chunk the cache holds checks nothing. A log record, a
  manifest slot and an envelope's header are checked as they are read. The
  key section's row and the ordered index's CRC are not taken, the tags
  having covered every byte they cover; a form file's page CRC is, as it is
  in the clear.
- RocksDB. Every log record carries a CRC-32C, checked where an open replays
  the log whatever the read's options say (`log::Reader` is made with its
  checksum on in `db_impl_open.cc`). Every block of a table carries an XXH3
  checksum written at the flush (`checksum` is `kXXH3` at 10.4.2, the
  version the suite links), and the flush that wrote a table opens it with
  checks on, its footer, index and filter included. With `verify_checksums`
  off, a block a read fetches from a table file is not checked
  (`BlockFetcher::ProcessTrailerIfPresent`), but a compaction checks every
  block it reads; a block found in the block cache is checked by no read,
  whatever the option says; and the memtable carries no protection
  (`memtable_protection_bytes_per_key` is 0). A load's `sync` flushes but in
  the two arms that keep the memtable, so every other RocksDB store a quick
  pass reads is of table files (`check_reach SIZE rocksdb-tuned` lists
  them); a block a read fetches from them past the block cache is one the
  option leaves unchecked, and out of core every block-cache miss is such a
  read.
- `rocksdb-tuned-enc`. The same, under an Env whose AES-256-CTR has no tag:
  a changed byte decrypts to a changed byte, and the block checksums over
  the plaintext, which would see it, are the ones its reads leave unchecked
  (`shim/rocks_enc.cc`). The arm authenticates nothing. Its tables are the
  plain arm's (the same example in the encrypted build, `cargo run --release
  --no-default-features --features enc,cipher --target-dir target-enc
  --example check_reach -- SIZE rocksdb-tuned-enc`).
- LMDB. Nothing: its pages carry no checksum. `lmdb3-enc` checks a page's
  GCM tag at every decryption LMDB asks of its hook, and refuses a page
  whose tag does not match (`shim/lmdb_enc.c`); LMDB decrypts a page, and
  checks its tag, once for each transaction that reads it.
- FASTER. Nothing: its log records carry no checksum.

What the matching leaves falls on the arms that do it: supdb's checks at an
open, at a replay and at a form page's first decode, and RocksDB's at its
replay, are each engine's price for refusing a damaged file rather than
answering from it, which LMDB's cells do not pay. Two settings would take
back a part of it and are left as they ship: Supdb's `KeyCheck::Never`,
which opens a segment with its key section unchecked, and RocksDB's
`kNoChecksum`, which writes its blocks with none and is worth nothing the
pairing resolves: `rocksdb-tuned-nochecksum` and its buffered twin load at
0.94x-1.08x in order and 0.96x-1.07x shuffled and read points at
0.96x-1.04x, from ten thousand keys to a million, and no mix is faster in
both sittings at every size (`bench/scripts/pair.sh rocksdb-tuned
rocksdb-tuned-nochecksum SIZE --passes load,read,mixes-scrambled`, and the
same of `rocksdb-tuned-nosync`, at `804436a97`). In the encrypted roster,
`supdb-cipher` and `lmdb3-enc` authenticate every byte they decrypt and
`rocksdb-tuned-enc` authenticates none, so a cell of `supdb-cipher` against
it prices an authenticated store against one that is not, and is read so.

## One build

Every arm is compiled to one build (`.cargo/config.toml`): one machine level
and one code-generation policy for the engine's Rust and the comparators' C
and C++ alike. x86-64 Linux is held at x86-64-v3 with PCLMUL and ARM Linux
at ARMv8 with CRC and the crypto extensions; macOS takes Apple's default
CPU. On x86-64 Linux three engines are optimised across their files when
`bench` is linked: Supdb by `lto = true` with one codegen unit, and RocksDB
and FASTER by GCC's `-flto` (`scripts/whole.sh` reads the binary for it).
LMDB is not, whose scans are slower with it. On ARM and macOS Supdb alone
is. The C and C++ have frame pointers as rustc has them for the target, and
none of the stack protector, CET or fortified string calls a host compiler
may add to C and C++ alone, which rustc does not add to the engine. GCC is
told that no global function of a library is replaced when the program
loads, which the position-independent code `cc` compiles otherwise makes it
assume and which keeps it from inlining them; clang and rustc assume nothing
of the kind. Each row records the flags (`build`). `bench` refuses a host
without the level, and the build refuses to run where the file did not reach
it.

What that is worth, each engine with it over without, one thread, at ten
thousand, three hundred thousand and a million keys: RocksDB reads points at
1.03x, 1.01x and 1.03x and scans at 0.97x, 1.00x and 0.99x; Supdb reads at
1.02x, 1.02x and 1.01x and scans at 1.07x, 1.03x and 1.01x (`python3
bench/scripts/duet.py collect WITHOUT WITH OUT ARM:PASS:SIZE... --runs 12`,
6 at a million, with builds of `d3bb704e7` for RocksDB and `4b100b5ed` for
Supdb). LMDB reads at 0.98x, 1.02x and 1.01x and scans at 0.93x, 0.96x and
0.99x, behind in every run of the first two, and `lmdb-nosync-writemap`
scans at 0.93x, 0.94x and 0.96x; FASTER reads at 1.03x, 1.01x and 1.01x (the
same with builds of `573ba8610`).

RocksDB is built with what its own build finds on the host. It reads the
platform from macros its build defines after testing the host
(`build_tools/build_detect_platform`, and the same tests in its CMake file),
and `librocksdb-sys` defines only some of them: on macOS it leaves out
`HAVE_FULLFSYNC`, without which `rocksdb-tuned` syncs its log with `fsync`,
which on macOS leaves the write in the drive's cache, while the engine
(Rust's `sync_data` and `sync_all` are `fcntl(F_FULLFSYNC)` on Apple), LMDB
(`MDB_FDATASYNC`) and the log floor flush the drive at every commit; on
Linux it leaves out the files' preallocation, the range sync, the adaptive
mutex, the caches' charge of the bytes an allocation was given and the
128-bit arithmetic. `.cargo/config.toml` gives RocksDB every macro its own
build defines on the target, and `scripts/rocksdb_platform.py`, in `lint`,
holds that list to RocksDB's own detection run on the host. RocksDB
allocates its files ahead (`fallocate` with `FALLOC_FL_KEEP_SIZE`) and gives
back what it did not write when it closes one. A store's bytes on disk count
none of it, for any engine: a file is counted at the lesser of its blocks
and its length (`engines::held_bytes`), which is what stands once the store
is closed. Rows from before this counted the blocks, and at small sizes the
MANIFEST's 4 MiB allocation was most of RocksDB's figure: 4.65, 2.21, 1.36
and 1.11 bytes a byte of either guarantee at ten, thirty, a hundred and
three hundred thousand keys (`bench run --scale quick --reps 1 --passes load
--arms rocksdb-tuned,rocksdb-tuned-nosync`, at `1a0ad76e1`).

## The first version

`supdb-v0` and `supdb-v0held` are the engine at `19131fa` (2026-08-22), the
first that reads back what it wrote, in no roster: what today's engine is
read against in the same cells ([`bench cells`](DESIGN.md#cells)). It is
built as it was, its own sources, its own release profile and the compiler
the earliest banked row records (rustc 1.94.1,
`vendor/v0/rust-toolchain.toml`; the commit names none), into a library with
a C interface that the suite opens (`vendor/v0`, `scripts/v0.sh`, `v0`), at
the suite's one machine level. The commit has no lockfile, and its
dependencies are those of the first lockfile the repository committed, seven
days on. Its store has no read: a read goes through a reader of the last
checkpoint, so every read after a write takes a checkpoint of the whole key
set and a reader of it, and a checkpoint is its one way to put a batch on
the device. `supdb-v0` takes one at every batch, the durable group's
promise; `supdb-v0held` takes one at `sync` and wherever a read asks for
one, and sits in the memory group, its commit in the process until then. It
has no arm in the buffered group, whose promise it cannot keep: a batch it
has handed the kernel is unreachable without the index a checkpoint writes.
It cannot reopen a store for writing, so it runs no recovery workload
(`engines::ALLOWED_GAPS`), and its block checksums are off, as the axis is
matched. Its threads write through the one store at once, which takes writes
from several threads under its shards' locks, and take their checkpoints one
at a time. A reader it holds past thirty seconds it counts abandoned and
reuses what it pinned, which the snapshot cell would read as kept nothing.

## The encrypted comparators

`supdb-cipher`, the store encrypted at rest, is read against the comparators
encrypted, which a user who needs that would otherwise pick: each is the
comparator's own mechanism under a cipher the application supplies, as the
engine's is (`src/enc.rs`). LMDB encrypts on its 1.0 line alone, a page
through a hook: `lmdb3-enc` is that under AES-256-GCM, and `lmdb3` the same
library with no hook, so the pair prices the encryption on LMDB's own side.
RocksDB encrypts through an Env that wraps every file in a cipher stream:
`rocksdb-tuned-enc` is `rocksdb-tuned` on that Env under AES-256-CTR, which
authenticates nothing where the other two stores authenticate every byte,
and the arm says so rather than being given a tag RocksDB's mechanism does
not have. Both ciphers are OpenSSL's, a context a thread keyed once, the
shape their deployments run; each has a buffered twin (`-nosync`). They are
a build of their own, `--no-default-features --features enc,cipher`, since
LMDB's two lines define the same C symbols and one binary links one of them:
in that build the `lmdb` arms are refused by name and every other arm is as
it is in the default one, so a pairing against `supdb-cipher` or the plain
arms is one process. The engine's cipher (`cipher`) is in that build and in
no default one: the default binary links the engine as it ships, and refuses
a cipher arm by name (`engines::CIPHER_REFUSED`). `bench run --arms enc` is
the encrypted roster, both guarantee groups, each encrypted store beside its
plain twin; its rows are no part of the standing series, whose class they
would otherwise share, so they are written with `--out` somewhere of their
own, and `bench cells --encrypted ROW.json` reads one cell by cell: the
store under a cipher against each encrypted comparator and against its plain
twin, by the rule every cell is read by. A pairing against one is
`bench/scripts/pair.sh` with `BIN` naming that build's binary
(`BIN=$PWD/target-enc/release/bench`). LMDB released its encryption in 1.0.0
(June 2026), and the arm runs the branch before it, 0.9.90: its sample
hook's shape is load-bearing under reader threads (`shim/lmdb_enc.c`), and
an encrypted environment fails a write transaction that reaches across some
two thousand of its sixteen-page chunks, which the suite's shuffled load
does between three hundred thousand keys and a million (`src/enc.rs`, with
the test that reproduces it on LMDB's C API alone). So the encrypted roster
runs to the quick scale's top, and past it the encrypted comparator is
RocksDB's.

## Arms in no roster

An arm in no roster prices one option: `bench ab --arms BASE,ARM` runs it
beside the arm it differs from. Each is documented in `src/engines.rs`, at
its constructor or at the field of `Policy` it sets. Three families need
more than the default build and a directory:

- `supdb-cipher` and the arms named after it want `--features cipher`. An
  open under a cipher is no cell: `cargo run --release --features cipher
  --example cipher_store` times one.
- `supdb-dirkey` and `supdb-ingestdirkey` have the kernel encrypt the store's
  directory, and want the filesystem `scripts/fscrypt.sh` makes. Both arms of
  such a pairing stand on it, so its rates are of two arms on one device and
  not a disk's.
- The write-once `supdb-segment` and its siblings run `load`, `read` and
  `scan` alone.

`supdb-zpages`, `supdb-zpagesrecordraw` and `supdb-zstrideforced` hold a
second form from the start, the compact form under each of its codings and the
stride form where a partition qualifies, which it does at any width it is
given. `supdb-nozpages`, of the rosters, holds none. Each is the default in
everything else, its block cache, its budget and its filters, and
`bench long --workloads moves --quarter` reads the default's choice of layout
against the four.
