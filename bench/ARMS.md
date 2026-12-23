# The arms

What each arm of the suite is, setting by setting, with the measurement or
the page of a comparator's own guide behind each. [`DESIGN.md`](DESIGN.md)
has the rosters, how a group is matched and how an arm is run. A command
here is run from `bench/` at the commit beside it.

## LMDB and RocksDB

`rocksdb-plain` is RocksDB on PlainTable files, its own form for a store
that is all in memory: `rocksdb-tuned`'s write side, and tables a read
reaches through a mapping and a hash of the whole key, with no block and no
block cache between ("PlainTable Format" in RocksDB's wiki). Hashed so, the
format keeps no order a scan could walk, so its scans and E have no cell.
It is in no bounded roster, where the store does not fit.

`lmdb-writemap` is `lmdb` with `MDB_WRITEMAP`, and in no roster: `--arms`
opens it. A commit there is an `msync` of the map's whole used length. Over
`lmdb` at ten, thirty, a hundred and three hundred thousand keys it loads in
order at 0.60x, 0.43x, 0.35x and 0.25x on ARM and 0.46x, 0.35x, 0.31x and
0.32x on x86-64, runs mix A at 0.19x, 0.11x, 0.08x and 0.14x and at 0.21x,
0.12x, 0.09x and 0.12x, and reads points and scans, on one thread and three,
at 0.98x-1.02x and 0.98x-1.10x (`bench run --scale quick`, medians, both
machines of the hosted run `51272641715`, at `5dfd819ca`). So `lmdb` alone
stands for LMDB where commits are durable.

A comparator runs one stated configuration in both groups, the two
differing in the sync alone: RocksDB at its defaults but where a quote of
its own pages or a pairing in the suite's shape says otherwise
(`rocksdb-tuned`, `rocksdb-tuned-nosync`, below), and LMDB as it opens,
which in memory is how its documentation configures it (past memory the
bounded roster's LMDB has its readahead off, below), loading in order with
`MDB_APPEND`, the verb LMDB has for keys that come in order, as a user who
knows they do would set it: each key goes at the tree's end with no search.
What it saves is the search: a plain put of the next key in order is split
the same way, the full page kept and the new key alone on the next
(`mdb_page_split` biases a split at a page's last place: "This yields
better packing during sequential inserts."). Every LMDB arm's ordered load
takes it, and the row's audit says it fired (`appended_per_record`, one),
counted by LMDB's own answer to each append, which refuses a key not above
its tree's last before it changes anything; a row whose audit has no such
count loaded LMDB by plain puts.

`load` times the arm's `sync` inside its window, and the engines' do not
wait for the same work there. RocksDB's flushes its memtables and waits for
the compactions its writes queued. Supdb's waits for its seals: `supdb`
partitions what it sealed before it answers (`Options::partition_on_flush`),
and `supdb-ingest` does not, and leaves a merge in flight whose work is after
the window. LMDB has no background work. Each pass at an offered rate begins
once an engine has nothing in flight (`Engine::settle`).

RocksDB stores its blocks uncompressed in every arm but
`rocksdb-tuned-lz4`, the tuned durable arm with
[LZ4](https://github.com/lz4/lz4) over its SSTs, which the bounded roster
(`ooc`) carries: past memory what the device holds is what a read costs,
and an uncompressed RocksDB there is a shape no deployment would run. Every
arm runs RocksDB on the system allocator, its own guidance being jemalloc;
the `rocksdb-alloc` workflow builds the suite with and without the crate's
prefixed jemalloc, runs `rocksdb-tuned` over the quick ladder from each on
one hosted runner, and prints the two beside each other with the reps'
spread. A switch of the suite's RocksDB to jemalloc is made with the row
that priced it, never by the table alone.

## RocksDB's settings

The tuned RocksDB arms (`Rocks::with`). A departure from RocksDB's defaults
stays on a quote from a named RocksDB page or on a pairing in the suite's
shape read by its rounds -- worse where most rounds go against it in both
sittings, level otherwise -- that shows RocksDB better with it on a load and
worse on none; anything else is RocksDB's default. Quoted, from "Setup
Options and Basic Tuning" (the wiki page as edited on 1 November 2022): a
Bloom filter of `10` bits a key ("a good value is `10`"),
`cache_index_and_filter_blocks = true` and
`pin_l0_filter_and_index_blocks_in_cache = true` from its suggested general
options, `max_background_jobs = 6`, `block_size = 16 * 1024` and
`bytes_per_sync = 1048576`, and a block cache of "about 1/3 of your total
memory budget", which is a third of the bound under one and of the machine's
memory in core (`rocks_block_cache`). The pin reads RocksDB's
single-threaded point reads 1.08x, its threaded reads 1.19x-1.27x and the mixes
B, C and D 1.10x-1.17x, its ordered and shuffled loads 0.93x-0.94x in one
sitting and level in the other (`bench run --scale quick --reps 1 --passes
load,read,read-threaded,mixes --arms rocksdb-tuned,rocksdb-tuned-nosync`
with and without a probe that turned it off, six alternated rounds in each
of two sittings, at `f9449a3c`). Compression is off, which is RocksDB's
default as the suite builds it, with no Snappy linked; the page recommends
LZ4, which `rocksdb-tuned-lz4` runs. The write side is RocksDB's own, two
buffers of 64 MiB and level 0 compacted at four files, slowed at 20 and
stopped at 36, and `rocksdb-tuned-smallbuffers` beside it in the roster
shows the other answer (*The write buffers*, below). In that arm level 0
compacts at eight files where RocksDB's default is four: at three million
keys, ordered and shuffled loads of both arms, six rounds a sitting in two
sittings of opposite orders, eight files read 1.06x-1.33x on six of the
eight cells by most rounds and level on the durable ordered load (0.984 with
three rounds of six, then 1.063); the level sizes scaled to the buffer
(files of two buffers, a first level of thirty-two) read the durable
shuffled load 0.901 and 0.952 by most rounds of both sittings and are
RocksDB's defaults again (each with `SUPDB_ROCKS_L0=8`,
`SUPDB_ROCKS_MERGE=2` and `SUPDB_ROCKS_LEVELS=1` against none, `bench run
--scale quick --top 3000000 --bottom 3000000 --reps 1 --passes load --arms
rocksdb-tuned,rocksdb-tuned-nosync`, the options rotated within each round,
at `b5213446`). Keys of several values (`multi`) are kept in each
comparator's faster form. Each engine's own form -- LMDB's `MDB_DUPSORT`
duplicates, and the form RocksDB's "Prefix Seek" page (as edited on 3 August
2021) gives for "representing multi-maps": a fixed prefix extractor of the
key before its round, prefix Bloom filters in the tables and the memtable,
an iterator bounded by `prefix_same_as_start` -- was paired against the
composite keys read by an ordered scan, both arms of each engine at every
quick rung, six alternated rounds in each of two sittings
(`SUPDB_MULTI_FORM=own` against `composite`, `bench run --scale quick --reps
1 --passes multi --arms
lmdb,lmdb-nosync,rocksdb-tuned,rocksdb-tuned-nosync`, at `7501efd7`). LMDB's
duplicates read faster by most rounds at a hundred and three hundred
thousand keys in both sittings (1.04x-1.20x) and level below, and LMDB keeps
them; a value past its key size, as the held-out workload's of up to 4 KiB
are, keeps composite keys. RocksDB's prefix seek read slower by most rounds
of both sittings from ten to a hundred thousand keys (0.53x-0.93x) and split
at three hundred thousand, and RocksDB keeps the composite keys.

**The write buffers.** No one size serves RocksDB's loads and its reads.
Buffers sized to the store with level 0 at eight files
(`rocksdb-tuned-smallbuffers`, `rocksdb-tuned-nosync-smallbuffers`) are
paired against RocksDB's own, both guarantees, from ten thousand keys to
three million (`bench/scripts/pair.sh rocksdb-tuned rocksdb-tuned-stockwrite
SIZE --passes load,read,read-threaded,scan,mixes,beside --reps 5`, and the
nosync pair, at `60cf4d71`, where `rocksdb-tuned` is the arm of small
buffers and `-stockwrite` RocksDB's own). RocksDB's own load slower,
0.75x-1.12x in order and 0.52x-0.84x shuffled where commits are durable,
0.59x-1.01x and 0.45x-0.80x where they are not, and update at 0.37x-0.83x
beside a reader. They read faster: beside a rewrite 1.25x-3.6x to a million
keys and level at three, scans 1.07x-1.47x in most sittings to a million,
and the buffered arm's threaded reads up to 1.9x at a hundred thousand. With
the write side the other way round, small buffers against the tuned arm, the
buffered pair at three million keys agrees: loads 1.10x-1.16x in order and
1.43x-1.50x shuffled, reads 0.86x-0.98x (at `92e93ad8`). Under a bound of 1
GiB at ten million keys small buffers read no cell but the shuffled load,
1.04x and 1.22x, better in both sittings, and scans worse in one (`--bound
1073741824 --ops-div 10 --passes load,read,scan --reps 2`, at `11082119`),
so they are no arm of the bounded roster. Small buffers also read YCSB's E
faster at the small rungs: 1.54x and 1.81x zipfian and 4.56x and 1.36x
scrambled at ten thousand keys, in every round of two sittings, 2.81x and
split at a hundred thousand zipfian, and at three hundred thousand scrambled
0.69x in the one sitting run (`bench ab --arms
rocksdb-tuned,rocksdb-tuned-smallbuffers --size N --passes
mixes,mixes-scrambled`, at `92e93ad8`). Each is the worse somewhere, so
the tuned arms keep RocksDB's default, and the arms of small buffers stand
beside them in every in-core row, where a load is read against both.

**What else was paired**, each a setting moved alone in both arms, two
sittings of opposite orders (`bench/scripts/pair.sh rocksdb-tuned
rocksdb-tuned-SETTING SIZE --passes load,read,read-threaded,scan,mixes`, and
the nosync pair, at `92e93ad8`, whose arm had the write side above, a 256 MB
cache and blocks of 4 KiB). Blocks of 16 KiB (`block16k`), at a hundred
thousand and a million keys: reads on two threads 1.03x-1.22x in every
sitting, scans 0.95x-1.47x and better in seven of eight, the durable
shuffled load 0.94x and 0.95x at a million and level at a hundred thousand,
the other loads level; and at ten and thirty thousand keys, durable, blocks
of 4 KiB against them scan 0.64x-0.89x and read and load neither way
(`bench/scripts/pair.sh rocksdb-tuned rocksdb-tuned-block4k SIZE --passes
load,read,read-threaded,scan --reps 5`, at `d28ae0d1`). `bytes_per_sync` (`bytespersync`): the durable loads
1.01x-1.10x, the rest level. A cache of a third of the memory
(`thirdcache`), at three million keys, where 256 MB no longer holds the
store: reads 1.07x-1.11x on one thread and 1.26x-1.34x on two and three, in
every round, the loads level. So all three are as the guide has them. Level
0 at eight files beside RocksDB's own buffers (`l0eight`), at three million
keys: level or slower on the durable loads (0.93x-0.98x), level on the
buffered; it is RocksDB's four. A hash index in each data block (`datahash`)
read no quantity the same way in every sitting, and is off, as RocksDB ships
it.

**Recycled logs.** `recycle_log_file_num`, which RocksDB ships at 0, keeps
retired log files to be written over, "more efficient because the blocks are
already allocated and fdatasync does not need to update the inode after each
write" (its `options.h`). At four it reads YCSB's durable A and F
1.51x-1.73x and B and D 1.27x-1.40x at a million keys in both sittings, and
every other cell there and at a hundred thousand level or split
(`bench/scripts/pair.sh rocksdb-tuned rocksdb-tuned-recyclelog SIZE --passes
load,ycsb`, at `11082119`), so the tuned arms keep four.

**The block cache.** RocksDB opens with an LRU cache, whose every hit takes
a lock, and its `HISTORY.md` calls HyperClockCache its "production-ready
alternative". Sized by itself (an estimated entry charge of 0, which the
header still marks experimental) it reads points 1.14x-1.36x on two and
three threads in every sitting, both guarantees, at a hundred thousand and a
million keys, and one thread, scans and loads level (`bench/scripts/pair.sh
rocksdb-tuned rocksdb-tuned-hyperclock SIZE --passes
load,read,read-threaded,scan`, and the nosync pair, at `11082119`). So in
core the tuned arms run it. At ten and thirty thousand keys the LRU cache
against it reads 0.69x-0.97x on two and three threads in every sitting of
both guarantees, one thread neither way, and scans 0.97x-1.38x at ten
thousand, better in three sittings of four, and neither way at thirty
(`bench/scripts/pair.sh rocksdb-tuned rocksdb-tuned-lrucache SIZE --passes
load,read,read-threaded,scan --reps 15`, and the nosync pair, at
`d28ae0d1`). Under a bound of 1 GiB at ten million keys one
sitting gave it no cell, reads 0.93x-1.02x and scans 0.79x (`--bound
1073741824 --ops-div 10 --passes read,read-threaded,scan --reps 2`), and the
arms keep RocksDB's LRU cache there.

**The blocks under a bound.** At ten million keys under 1 GiB no one size
serves RocksDB's point reads and its scans: blocks of 4 KiB read points
1.36x-1.61x on one to three threads and scans 0.61x and 0.62x, the loads
level or 1.1x (`bench/scripts/pair.sh rocksdb-tuned rocksdb-tuned-block4k
10000000 --bound 1073741824 --ops-div 10 --passes
load,read,read-threaded,scan --reps 2`, at `11082119`). The tuned arm keeps
the guide's 16 KiB, and `rocksdb-tuned-block4k` stands beside it in the
bounded roster.

The options the guide lists that RocksDB already opens with
(`format_version` but for its newest, which changes custom compression
alone, `optimize_filters_for_memory`, dynamic level sizes, the compaction
priority) are left as they are. The arms that move each setting are
`engines::ROCKS_PRICED`, in no roster but for the two above.

Two buffers merged at a flush, where RocksDB merges one, paired beside level
0's eight, read the durable shuffled load faster by most rounds of both
sittings and the buffered shuffled load slower by most rounds of both (two
rounds of six favouring them, then one), so the arm merges one
(`SUPDB_ROCKS_MERGE=2` against none, the same command, at `d73932bc`). Level
0's slowdown and stop stand where RocksDB ships them from its trigger,
sixteen and thirty-two files past it, so 24 and 40: at RocksDB's 20 and 36
over a trigger of eight, the buffered shuffled load meets level 0's slowdown
in two runs of six at three million keys (`shuffled_stalls_l0_delays` 1,
`bench run --scale quick --top 3000000 --bottom 3000000 --reps 1 --passes
load --arms rocksdb-tuned,rocksdb-tuned-nosync`, at `26e8d67a`). The trigger
is that arm's departure; the headroom past it is RocksDB's. All of it is of
the arms of small buffers.

## FASTER

`faster` is Microsoft's FASTER, its C++ store: the comparator a user would
otherwise pick for point gets and puts alone, a hash index over a log that
updates in place. Its promise is weaker than a buffered commit's and it has
no stronger one to configure. A write is in the process's memory when it
returns and reaches the device at a checkpoint, so a process that is killed
loses what it wrote since, where a buffered arm's every commit is in the
kernel. That is a guarantee of its own, `supdb-held` the engine's arm of it.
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

A store larger than memory is what FASTER's log is made for -- its tail
in memory, the rest read from the device with `O_DIRECT`, past the page
cache -- and it sizes its index and that tail at open and reads nothing
of the group it runs in, so the pass tells it the bound beside the key
count and it divides the bound as a user of it would
(`engines::faster_sizes`): the index at its own benchmark's ratio rounded
down, the two 64 MiB pages of overflow buckets it allocates at open, an
eighth of the bound for the process, and the rest to the log in whole pages.

The store is not a crate. `scripts/faster.sh` fetches its sources at the
commit `vendor/faster/PIN` names and installs the libraries they link, and
the build fails without them; the upstream repository is no longer
maintained, so the pin is its last commit. It is built on Linux x86-64
alone, the one platform the store supports that the suite runs on, and a
row from an ARM or macOS host has no `faster` cells.

## Supdb under FASTER's guarantee

`supdb-heldnoframes` is `supdb-ingest` opened under the one policy of the
engine's that promises what FASTER does (`SyncPolicy::Explicit`) with its
log building no frames (`Options::held_frames` off): a commit is in the
memtable alone, the arm's `sync` is its drain as its sibling's is, and a
process that is killed loses what it committed since. It is in the roster
where `faster` is and in no other, the pair being what it is measured for.
`supdb-held` is the same arm with the frames the log holds, which the drain
that covers them drops unwritten, kept for pricing.

Its live table follows who writes it (`Options::share_on_write`, the
engine's under this log): the one writer's, with the block cache, the upkeep
thread and ordered ingest, until a thread's handle writes, and then one
every handle writes at once with no lock between them, sized from the
store's keys as FASTER's log is, until the handles have gone and the writer
has left it. So in the `threads` workloads its threads write through their
own handles, as FASTER's sessions do, and in every other workload it is the
arm it was. The handles are claimed as handles that write, where the threads
are given them and outside every clock (`Db::writer`,
`Engine::thread_writers`): the claim installs the shared table and makes it
whole, its index and its arena populated, so that a cell times its
operations and not the first touches of a table made inside it. FASTER's
store for those workloads is opened with its log allocated and zeroed whole
(`Sizing::log_whole`, FASTER's own `pre_allocate_log`), for the same reason:
left to itself it takes each 32 MiB page as its tail comes near, on the
thread that moves it. Everywhere else its log grows inside the clock of the
load that fills it, as supdb's table does. `supdb-heldnoshare` is that arm
with the table the one writer's whoever writes, its threads taking the
writer in turn; and `supdb-heldsharedbig` is the arm whose every table is
shared, with what a shared table refuses turned off for the store's life.
`supdb-heldhandle` makes the arm's own updates a write at a time through
such a handle, with no batch behind a commit, which is the one isolation
level FASTER has, and never leaves the shared table. All three are for
pricing.

A burst of its own writer's -- the lag sweep's -- is lent to the upkeep
thread and never filed by a commit or waited for
(`Options::held_bursts_lend`, the engine's under this log), so the burst
cells are the writer's rate, as FASTER's are of a store that files nothing
and scans nothing, and the scan pass straight after a burst is the one that
pays for the block forms the burst did not file ([Acceptable
losses](DESIGN.md#acceptable-losses)). That pass has no cell in `faster` to
stand beside, and reads against the arm's own rows. `supdb-heldfiles` files
a burst's batches in their commits, as the engine does under every other
policy; `supdb-heldnfnocache`, with no block cache, files nothing at all.

The two differ on the ordered scan and the reopen, which `faster` has not
got and has no setting for. The check that holds a guarantee's arms to one
set of features (`engines::check_matched`, where a run starts) refuses
every difference but the ones written down for it by arm and by axis
(`engines::ALLOWED_GAPS`): `faster`, those two axes, and only where
`faster` is the arm without the feature. An arm beside it that lacked a
scan, a difference on any other axis, and a `faster` that had what its
neighbour lacked are each refused. So the comparison is over the
workloads both arms have, the loads, the point reads, the mixes without a
scan and the update bursts, and a figure of the group is drawn where both
have the cell; `supdb-heldnoframes` runs the scan workloads, E and the recovery
workloads as well, with nothing beside it there and no figure, and what a
killed process cost it is its `unrecovered_batches`: of a shuffled load,
every batch no seal's manifest covered, which at a rung
that seals nothing is all of them; of an ordered load none, a run's
records going to the run's own file at each commit under every policy.

`supdb-held1m` and `supdb-held8m` pin the bytes the held log spills at
(`Options::wal_hold_bytes`) where the arm takes the engine's; both are in
no roster.

The in-core roster's arm of the guarantee is the buffered arm's shape,
which leaves partitioning a flush to the background; the bounded roster's,
`supdb-heldpart`, partitions at the flush, as `supdb` does everywhere. That
shape pays its shuffled load for its scans. With the partitioning the flush
is 2.4 to 2.9 s of a shuffled load of 4.1 to 4.5 at three million keys
under 1.25 GiB, and without it 0.6 to 1.7 of 2.4 to 3.2: `supdb-heldpart`
reads 0.66 to 0.73 million keys a second and `supdb-held` 0.93 to 1.23,
which beside FASTER, which has no ordered scan, reads 0.94 to 1.16 against
0.91 to 1.01. At ten million keys the two read 0.57 and 0.95, and
`supdb-held` 1.17 and 1.30 beside FASTER's 1.07 and 1.11
(`SUPDB_LOAD_PHASES=1 bench ab --arms supdb-heldpart,supdb-held --size
3000000 --bound 1342177280 --passes load,read,scan,mixes --reps 2 --ops-div
10`, and `--arms supdb-held,faster --passes load --reps 3`, each in both
orders, and at `--size 10000000 --reps 1`, at `035e0e59`). The read, the
scan and the mixes after the load do not tell the two apart at three
million keys, where the arm run first leads by a tenth in either order.
What the partitioning buys is the scans a smaller bound leaves: at ten
million keys under 1 GiB the lag sweep's scan after the load reads 2.5 and
3.1 million entries a second with it and 0.27 and 0.30 without, at seven
and thirteen times the major faults, and the scan after the one-percent
burst 7.9 and 8.2 million against 0.56 and 0.39 (`bench ab --arms
supdb-heldpart,supdb-held --size 10000000 --bound 1073741824 --ops-div 10
--reps 1 --passes load,lag`, and in the other order). So the shuffled load
under a bound is a price the roster's held arm pays for scans in order
under that bound ([Acceptable losses](DESIGN.md#acceptable-losses)).

## Supdb's durable arms

Every shipping option is an arm because a user can choose it and deserves
the number. The default keeps the range-read structure current at every
commit once a caller's handle is live, so a reader walks one structure. No
two arms open the store alike, option for option
(`engines::tests::no_two_arms_are_the_same`). `supdb-settle` files the
writes at the commit with no forms, and `supdb-nosnap` gives each handle a
scan snapshot of its own instead of the one the state publishes
(`Options::share_snapshot` off). The pair prices the trade directly -- what
the writer pays at its commits against what a scan past unsealed writes
costs -- and `scan-mixed`, the threaded scans on the store the mixes leave,
is the workload that reads it. A cache is matched like a guarantee:
`supdb`'s block cache has no bound, as LMDB's page cache has none but the
machine's, RocksDB's holds a third of the machine's memory in core, more
than any in-core rung's store, and `supdb-cache256` bounds the engine's at
256 MB, what `rocksdb-tuned-cache256` gives RocksDB's. Under a bound
RocksDB's cache is a third of it (`engines::rocks_block_cache`), as supdb
sizes its own from the group it runs in. An option that is never better than
the default on any machine class is a question the series answers.

## Buffers, seals and what a load ends with

The scale model. The suite's stores at quick are tens of megabytes at most,
far below the memory any engine is configured for in a deployment, and each
engine meets that as its own settings make it. RocksDB's write buffers are
the 64 MiB it ships, so a quick rung's store is one or two flushes at the
`sync` that ends its load; in the arms of small buffers they are scaled by
the store: a thirty-second of its records, so a load flushes about
thirty-two of them whatever the rung, between four commits and 128 MiB
(`rocks_write_side`). Four commits is the floor because a buffer smaller
than one commit, the store's thirty-second at ten and thirty thousand keys,
has RocksDB stall its own writers inside the timed loads. The batch is not
scaled: a commit is a thousand records at every rung, for every engine. That
arm is given thirty-two buffers while they are small, since every stall
RocksDB takes there is its memtable limit -- a writer is delayed once all
but one buffer wait to flush -- and fewer as a buffer rises, so their total
never passes 512 MiB, four at the cap and a third of the bound under one.
With the buffers merged alone, RocksDB's own stall time read zero in every
rep of both loads of both arms at every quick rung, in two sittings
(`load_stall_us` and `shuffled_stall_us` in the row's audit, RocksDB's own
count of the time `DelayWrite` held a writer; `bench run --scale quick
--reps 3 --passes load --arms supdb,rocksdb-tuned,rocksdb-tuned-nosync`, at
`b5213446`). supdb's live table seals at 32 MiB (`Options::seal_bytes`)
until a partition stands, and at a tenth of the store's files after
(`Options::seal_max_pct`), so up to three hundred thousand keys its shuffled
load never seals before the `sync` that ends it, and its ordered load goes
to a run's file directly. LMDB has nothing to scale but its map, sized at
three times the records. Each engine's `sync` makes the store the reads
after it read: supdb's default drains, sealing its live table, and answers
once the seal's segments are published (`Options::drain_answers_readable`),
with the seal's fsyncs, the directory's sync of their names and the manifest
slot still to come in the segment work, durability resting on the log until
that slot retires it (`load_seal_in_flight` and `shuffled_seal_in_flight`
record whether that work was standing; the arm that waits for it,
`supdb-drainstrict`, is in no roster); and RocksDB's flushes its memtables,
returning behind its tables' fsyncs, and waits out the compactions they
queue, so the reads at every rung are of each engine's files and neither's
memory tables (`memtable_entries` in the audit, zero for both after every
load of those rows). A load's cell ends where the engine's `sync` returns,
and what the engine still runs there is recorded and not waited for, for
every engine alike: supdb's seal and merge in flight, RocksDB's compactions
and flushes running and the compaction bytes it estimates pending, by load
(`load_merge_in_flight`, `shuffled_running_compactions` and the rest of the
audit's `load_` and `shuffled_` names, read after the `sync` and outside the
clock, `Engine::background`); LMDB's commit does all its work and FASTER's
adapter starts none its writes do not finish, so neither has any. The gate
judges none of it. A load's bytes on disk are read after the read pass,
outside every clock: reads write nothing, so it is the load's store, and the
work its `sync` left standing has had the pass to land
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

What each engine verifies. The checksum axis is matched downward: LMDB has
no checksum to turn on, so every arm that can leave one off at a read does
(`Features::checksums`, false for every arm of the rosters). The supdb arms
write their blocks with no CRC (`SegmentOptions::checksums` off) and
RocksDB reads with `ReadOptions::verify_checksums` off (`rocks_read`).
What each engine checks beside that is what it has no setting to leave
off:

- supdb. Every commit's batch in the log carries a CRC-32C, checked where
  an open replays it, which is the recovery workloads' open, as an
  ordered load's commit markers in its run's file are, and a manifest
  slot carries one, checked where an open reads it. A segment's
  superblock carries a checksum, checked at every open of the segment,
  and its key section a checksum row whatever the switch says, checked
  whole at the open of a segment this process did not write -- a merge's
  output, every segment of a reopened store (`Options::key_check` at
  `KeyCheck::AtOpen`, every arm's but `supdb-keyfirstread`'s, which
  checks a piece at the first read that touches it) -- and at no read; an ordered index's file carries a CRC, checked at
  its open. A form file's page carries a CRC, checked at the page's first
  decode in a process and not again, except in a stride file this process
  built and read back from the device, whose pages it trusts; only the
  bounded roster builds form files. The switch the arms turn off reaches the blocks alone, and the
  suite's stores hold none: no segment of `supdb` or `supdb-ingest`
  holds a block after the ordered load, the shuffled load or a full
  rewrite of either, at three hundred thousand keys or three million,
  where a 300-byte value puts 138 in a store of thirty thousand
  (`cargo run --release --example check_reach -- 3000000
  supdb,supdb-ingest,rocksdb-tuned,rocksdb-tuned-nosync,lmdb`, and the
  control `-- 30000 supdb 300`, at `2a502e8`). So it reaches no cell.
- supdb under a cipher (`supdb-cipher` and its family). Every chunk of
  every file is under a GCM tag, checked as the chunk is decrypted into
  the store's cache: at its first read, and again at a read after the
  cache gave it back. A read of a chunk the cache holds checks nothing.
  A log record, a manifest slot and an envelope's header are checked as
  they are read. The key section's row and the ordered index's CRC are
  not taken, the tags having covered every byte they cover; a form
  file's page CRC is, as it is in the clear.
- RocksDB. Every log record carries a CRC-32C, checked where an open
  replays the log whatever the read's options say (`log::Reader` is made
  with its checksum on in `db_impl_open.cc`). Every block of a table
  carries an XXH3 checksum written at the flush (`checksum` is `kXXH3` at
  10.4.2, the version the suite links), and the flush that wrote a table
  opens it with checks on, its footer, index and filter included. With
  `verify_checksums` off, a block a read fetches from a table file is not
  checked (`BlockFetcher::ProcessTrailerIfPresent`); a block found in the
  block cache is checked by no read, whatever the option says; and the
  memtable carries no protection (`memtable_protection_bytes_per_key` is
  0). A load's `sync` flushes, so every RocksDB store a quick pass reads
  is of table files (`check_reach SIZE rocksdb-tuned` lists them); a
  block a read fetches from them past the block cache is one the option
  leaves unchecked, and out of core every block-cache miss is such a
  read.
- `rocksdb-tuned-enc`. The same, under an Env whose AES-256-CTR has no
  tag: a changed byte decrypts to a changed byte, and the block checksums
  over the plaintext, which would see it, are the ones its reads leave
  unchecked (`shim/rocks_enc.cc`). The arm authenticates nothing. Its
  tables are the plain arm's (the same example in the encrypted build,
  `cargo run --release --no-default-features --features enc,cipher
  --target-dir target-enc --example check_reach -- SIZE
  rocksdb-tuned-enc`).
- LMDB. Nothing: its pages carry no checksum. `lmdb3-enc` checks a page's
  GCM tag at every decryption LMDB asks of its hook, and refuses a page
  whose tag does not match (`shim/lmdb_enc.c`); LMDB decrypts a page, and
  checks its tag, once for each transaction that reads it.
- FASTER. Nothing: its log records carry no checksum.

What the matching leaves is the work no setting removes, and it falls on
the arms that do it: supdb's checks at an open, at a replay and at a form
page's first decode, and RocksDB's at its replay, are each engine's price
for refusing a damaged file rather than answering from it, a price no
setting of theirs takes back and LMDB's cells do not pay. In the encrypted
roster, `supdb-cipher` and `lmdb3-enc` authenticate every byte they
decrypt and `rocksdb-tuned-enc` authenticates none, so a cell of
`supdb-cipher` against it prices an authenticated store against one that
is not, and is read so.

## One build

Every arm is compiled to one build (`.cargo/config.toml`): one machine level
and one code-generation policy for the engine's Rust and the comparators'
C and C++ alike. x86-64 Linux is held at x86-64-v3 with PCLMUL and ARM Linux
at ARMv8 with CRC and the crypto extensions; macOS takes Apple's default CPU.
The C and C++ have frame pointers as rustc has them for the target, and none
of the stack protector, CET or fortified string calls a host compiler may add
to C and C++ alone, which rustc does not add to the engine. GCC is told that
no global function of a library is replaced when the program loads, which
the position-independent code `cc` compiles otherwise makes it assume and
which keeps it from inlining them; clang and rustc assume nothing of the
kind. Each row records the flags (`build`). `bench` refuses a host without the
level, and the build refuses to run where the file did not reach it.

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
holds that list to RocksDB's own detection run on the host. On Linux the
preallocation moves one quantity: RocksDB allocates its files ahead
(`fallocate` with `FALLOC_FL_KEEP_SIZE`) and gives back what it did not
write when it closes one, so the store's blocks after the load, read while
it is open, count the whole allocation. With the buffer sized to the store
and the memtables flushed at `sync`, the log after the load holds nothing
and the MANIFEST's 4 MiB allocation is most of a small store: the rows of
`bench run --scale quick --reps 1 --passes load,read,read-threaded,mixes
--arms rocksdb-tuned,rocksdb-tuned-nosync` at `f9449a3c` read 4.67-4.68,
2.23, 1.37-1.38 and 1.12-1.13 bytes on disk a byte stored by rung
(`check_reach SIZE rocksdb-tuned` lists the files beside the tables). The
quantity is the store as RocksDB holds it open, preallocation and all, and
falls toward the stored bytes as the store grows past the MANIFEST's
allocation.

## The first version

The first version. `supdb-v0` and `supdb-v0held` are the engine at
`19131fa` (2026-08-22), the first that reads back what it wrote, in no
roster: what today's engine is read against in the same cells (`bench
cells`, below). It is built as it was, its own sources, its own release
profile and the compiler the earliest banked row records (rustc 1.94.1,
`vendor/v0/rust-toolchain.toml`; the commit names none), into a library
with a C interface that the suite opens (`vendor/v0`, `scripts/v0.sh`,
`v0`), at the suite's one machine level. The commit has no lockfile, and
its dependencies are those of the first lockfile the repository committed,
seven days on. Its store has no read: a read goes through a reader of the
last checkpoint, so every read after a write takes a checkpoint of the
whole key set and a reader of it, and a checkpoint is its one way to put a
batch on the device. `supdb-v0` takes one at every batch, the durable
group's promise; `supdb-v0held` takes one at `sync` and wherever a read
asks for one, and sits in the memory group, its commit in the process
until then. It has no arm in the buffered group, whose promise it cannot
keep: a batch it has handed the kernel is unreachable without the index a
checkpoint writes. It cannot reopen a store for writing, so it runs no
recovery workload (`engines::ALLOWED_GAPS`), and its block checksums are
off, as the axis is matched. Its threads write through the one store at
once, which takes writes from several threads under its shards' locks,
and take their checkpoints one at a time. A reader it holds past thirty
seconds it counts abandoned and reuses what it pinned, which the snapshot
cell would read as kept nothing.

## The encrypted comparators

And the comparators encrypted, which is what `supdb-cipher` is for being
read against: a user who needs a store encrypted at rest would otherwise
pick one of these, each the comparator's own mechanism under a cipher the
application supplies, as the engine's is (`src/enc.rs`). LMDB encrypts on
its 1.0 line alone, a page through a hook: `lmdb3-enc` is that under
AES-256-GCM, and `lmdb3` the same library with no hook, so the pair prices
the encryption on LMDB's own side. RocksDB encrypts through an Env that
wraps every file in a cipher stream: `rocksdb-tuned-enc` is `rocksdb-tuned`
on that Env under AES-256-CTR, which authenticates nothing where the
other two stores authenticate every byte, and the arm says so rather than
being given a tag RocksDB's mechanism does not have. Both ciphers are
OpenSSL's, a context a thread keyed once, the shape their deployments run;
each has a buffered twin (`-nosync`). They are a build of their own,
`--no-default-features --features enc,cipher`, since LMDB's two lines define
the same C symbols and one binary links one of them: in that build the `lmdb`
arms are refused by name and every other arm is as it is in the default
one, so a pairing against `supdb-cipher` or the plain arms is one process.
The engine's cipher (`cipher`) is in that build and in no default one: the
default binary links the engine as it ships, and refuses a cipher arm by
name (`engines::CIPHER_REFUSED`).
`bench run --arms enc` is the encrypted roster, both guarantee groups, each
encrypted store beside its plain twin; its rows are no part of the
standing series, whose class they would otherwise share, so they are
written with `--out` somewhere of their own, and `bench cells --encrypted
ROW.json` reads one cell by cell: the store under a cipher against each
encrypted comparator and against its plain twin, by the rule every cell is
read by. A pairing
against one is `scripts/pair.sh` with `BIN` naming that build's binary
(`BIN=$PWD/target-enc/release/bench`). LMDB's encryption is on a
line it has not released, and the arm is that line as it stands: its
sample hook's shape is load-bearing under reader threads
(`shim/lmdb_enc.c`), and an encrypted environment fails a write
transaction that reaches across some two thousand of its sixteen-page
chunks, which the suite's shuffled load does between three hundred
thousand keys and a million (`src/enc.rs`, with the test that reproduces
it on LMDB's C API alone). So the encrypted roster runs to the quick
scale's top, and past it the encrypted comparator is RocksDB's.

## Arms for a pairing alone

Two families are arms for a pairing and never the roster's. A write-once
segment, the format's other producer: `supdb-segment` takes the ordered
load through the segment writer, finishes the file at `sync` and reads it
through `Blob`; `supdb-segment-enc` publishes the same file as an
encrypted envelope and reads it through the reader that keeps what it
decrypts, and `supdb-segment-encbounded` through the one that keeps
nothing. The three again with every value in a block
(`supdb-segmentblocks...`), since the suite's hundred-byte value lies
inline in the index record and a read there reaches the index alone. They
take `load`, `read` and `scan`, threaded or not; the shuffled load is left
out for them and a pass that writes is refused by its first update. And a
store under a key: `supdb-dirkey` is `supdb`, and `supdb-ingestdirkey`
`supdb-ingest`, with the kernel encrypting the store's directory
(`Encryption::Kernel`). Both arms of that pairing stand on a filesystem that
can encrypt, which `scripts/fscrypt.sh` makes in a file behind a loop
device, so `ab` names the device at its table's head and its rates are
read as two arms on one device and not as a disk's. And a store under a
cipher of the caller's (`Encryption::Cipher`), here AES-256-GCM:
`supdb-cipher` and `supdb-ingestcipher`. Its pair is `supdb`, or
`supdb-ingest`, itself, which differs from it by the cipher and the
store's own cache of plaintext. More price a store under a cipher
against itself: `supdb-cipherlog` and `supdb-ingestcipherlog`, an
ordered load through the log with no run under a cipher;
`supdb-ciphernoauto` and `supdb-ingestciphernoauto`, the compact form's
controller left out under a cipher (`Options::zpages_under_cipher` off);
and `supdb-cipherautolandmodel`, the controller pinned on with its
builds ahead at landing started by the
controller's budget alone (`Options::zpages_land_cache_pct` at zero),
where the engine starts them past a share of the store's own cache as
well. `supdb-cipherautomergeapart` is `supdb-cipher` with the controller
pinned on and
its merges asking nothing ahead of their walks of their inputs
(`Options::merge_read_ahead_cipher` at zero), and
`supdb-cipherautomergestream` the same with its merges reading their
inputs beside the store's cache (`StoreCipher::merges_beside_cache`), and
`supdb-cipherautoaheadflat` the same with its merges asking ahead in one
window for every input and over their records alone
(`Options::merge_ahead_shares` off). And three kept
in one file (`Options::one_file` beside the cipher), the store's
envelopes extents of its data file where the arms above keep each a
file of the directory: `supdb-cipheronefile` beside `supdb-cipher`,
and `supdb-ingestcipherautoonefile` beside `supdb-ingestcipher`, the
controller pinned on; the
plain store kept so is `supdb-onefile` beside `supdb`, and
`supdb-ingestonefile` buffered. And
two that force the compact form
there, each coding priced by itself: `supdb-cipherzpages`, every
partition's form file in the block coding, and `supdb-cipherzstride`,
every build asking for the stride form. That
cache follows the room the process has, read as the store runs, unless an
arm says otherwise, which at the suite's in-core rungs is a store that
fits it;
`supdb-cipher64` is the same store with a cache of sixty-four mebibytes,
which from a million keys up is a store several times its cache, read by
the chunk it decrypts and gives back. The suite does not reopen a store,
so an open under a cipher is
`cargo run --release --features cipher --example cipher_store` and no cell.

Further arms exist for a bounded pairing and are in no roster, because each
prices one engine option against the arm it differs from in one process
(`bench ab --arms <base>,<arm>`) and is chosen by hand: `supdb-nocache` is
the default with no block cache, the compact form the controller's to
choose (a pass asks nothing of the form under the controller: what it
builds and reads through is its decision, carried by the `zpage_*` rows,
and only a form file out of service refuses the pass),
`supdb-nocacheordread` reads a point through the ordered index,
`supdb-nocachezpages` forces the compact second form for point reads and
counts (a pass refuses it unless every partition has its form file and the
reads went through the form files), and `supdb-nocachezpagesnodrop`,
`supdb-nocachezpagesnowarm`, `supdb-nocachezpagessettle`,
`supdb-nocachezpagesnomemo` and `supdb-nocachezpagesprefetch` are that arm
with one of its options moved: the build's release of the raw records off,
the warm of a form file after its attach off, every build left to the
settle of the form rather than started as its partition lands, the memo of
decoded groups off, and a scan's prefetch of the pages it will cross on;
and `supdb-nocacheautozpageseager` is `supdb-nocache` with the controller
buying the form at SUSPECT on the model's prediction, once the sampler has
priced it and the partitions have stood for the settle, instead of after
the ski rental's wait; `supdb-cache64tofit` is `supdb-cache256tofit` with
its bound at 64 MB, and `supdb-cache64tofitautozpages` is that arm with the
compact form the controller's to choose, the block cache's merged forms
over the hot blocks kept to fit beside the compact form for the rest of the
store, so that the pair against `supdb-nocache` prices the cache under a
bound: what the short scans of the Zipfian head gain from the merged forms
against what the point reads lose to the page cache the cache displaces,
and `supdb-cache128tofitautozpages` and `supdb-cache256tofitautozpages` are
the combined arm with the block cache's budget at 128 and 256 MB
(`Options::scan_cache_bytes`), where the combined arm's is 64;
`supdb-cache64tofitzpages` is the forced form with the combined arm's block
cache and budget, the form installed from the start whatever the controller
would decide; `supdb-nocachezpagesrecordraw` and
`supdb-cache64tofitzpagesrecordraw` are the two under the record coding
with every tail stored raw (`Options::zpages_raw_tails`), the heads
front-coded and the values the records' own bytes;
`supdb-cache64tofitzpagesdrop` is `supdb-cache64tofitzpages` with each
partition's raw file and ordered index unmapped and dropped from the page
cache once its form file serves it (`Options::zpages_drop_raw`), and
`supdb-cache64tofitzpagesrecordrawdrop` `supdb-cache64tofitzpagesrecordraw`
with the drop, the two sides of the fit line the drop moves;
`supdb-nocachezstride` is `supdb-nocachezpages` with every build of a form
file asking for the stride form -- a partition's values alone at their
stride, where its keys are one run of numbers at one width and every record
one inline value of one width -- and making the block form in the same call
where the partition does not qualify (`Options::zpages_stride` at
`Forced`); a pass refuses it after the ordered load unless the store holds
a stride file, beside the forced arm's own rules, and the `zpage_stride_*`
counters say what the stride files served and why a partition declined;
`supdb-nocachezstrideprefetch` is it with a walk's pages asked for ahead
(`Options::zpages_scan_prefetch`), and `supdb-cache64tofitzstride` and
`supdb-cache64tofitzstrideprefetch` are `supdb-cache64tofitzpages` with the
stride form, and with the ask beside it; `supdb-cache64tofitzstridedrop` is
`supdb-cache64tofitzpagesdrop` with the stride form, the arm to read a
bounded cell from: `supdb-cache64tofitzpages` keeps the raw records in the
page cache, and under a bound they hold the room the stride files need,
which then fault at their first touches; no arm moves the trust in this
process's builds (`Options::zpages_stride_trust_built`), which reaches only
a build whose read-back read the device, and a forced build keeps its pages
and reads them back from the cache, so the forced form's every arm checks
the pages it touches, as a file found on disk is checked;
`supdb-cache64tofitautozpagessettlebuilds` is
`supdb-cache64tofitautozpages`, which pins a commit near reads leaving a
batch under the backlog bound to the scans, with every such commit filing
its batch and building the blocks it filed into
(`Options::forms_settle_every`, `forms_settle_builds`);
`supdb-settlegallop`, `supdb-settleformnear`, `supdb-settlepatchwhole`,
`supdb-settlevaluenear` and `supdb-settletablenear` are `supdb` with one of
a settle's asks ahead taken away -- each raw resolve a gallop over the
heads where its stride is planned (`Options::settle_seek_ahead`), the next
form's header read where its buffers are asked for
(`Options::settle_form_ahead`), a copy patched by its rank asked for whole
(`Options::settle_patch_at_cut`), a written chunk's header asked for
without its value (`Options::settle_value_ahead`), the block table's own
lines not asked for (`Options::settle_table_ahead`) -- and
`supdb-settlenoahead` with all five; `supdb-headsmapped` is `supdb` with
the ordered indexes' heads read through their mappings throughout, no copy
of a raw-served partition's held in the process's own memory out of core
(`Options::heads_owned` off); `supdb-znopointkeys` is `supdb` with no table
of where the keys read through a form file's memo lie
(`Options::zpages_point_keys` off); `supdb-zbulknoahead` is `supdb` with
the bulk walk through a form file (`ZFile::scan_at`) asking for no group's
lines ahead of its open (`Options::zpages_bulk_ahead` off), and
`supdb-zbulkaheadwithin` with its ask made for the next group of a page as
well as the next page's head (`Options::zpages_bulk_ahead_within`);
`supdb-settlebuildsfiled` and `supdb-ingestsettlebuildsfiled` are `supdb`
and `supdb-ingest` with a burst's batch filed in the commit building the
forms its settle filed into (`Options::forms_settle_builds_filed`);
`supdb-convert16` and `supdb-ingestconvert16` are `supdb` and
`supdb-ingest` with the upkeep thread's fill converting a sparse form to a
copy only at the dense count (`Options::forms_convert_from`), and
`supdb-densefrom` and `supdb-ingestdensefrom` take the line from
`DENSEFROM`, with the reads a form takes first from `CONVREADS`
(`Options::forms_convert_reads`), 128 where it is unset, so that unset each
is a shape of its own; `supdb-zhotfillquiet` is `supdb` with the hot-raw
fill's quiet looks taking the growth share into their room
(`Options::zpages_hot_fill_quiet`); `supdb-applydeaf` and
`supdb-heldpartapplydeaf` are `supdb` and `supdb-heldpart` with the upkeep
thread's settle hearing the ask to give its forms up only once a batch's
writes are applied (`Options::settle_apply_looks` off). The forced arm's
`sync` builds the form files, so its load carries the build, and in memory
it reads slower than the raw form: it is an arm for the bound, not a
default.