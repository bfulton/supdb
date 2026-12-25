# Measurements

The measurements each decision of [the design](design.md) stands on, under
the same section names. Each figure is cited as the command that reproduces
it at the commit it ran at. Main is merged by squash, so a cited commit lives
in its pull request's history, which a clone reaches with
`git fetch origin '+refs/pull/*/head:refs/remotes/pull/*'`. An arm a command
names that `bench/src/engines.rs` does not hold is run at that commit. How
each quantity is measured, what a pairing's two orders and sittings are, and
what resolves a cell, is in [`bench/DESIGN.md`](../bench/DESIGN.md).

A ratio is the rate of the shape a sentence names over the shape it is set
against, given for each of the two orders a pairing runs; a time is given as
a time. "The row's passes" are
`load,read,read-threaded,scan,scan-threaded,mixes,scan-mixed,mixes-scrambled`.
"The full rewrite" of a lag sweep is as many updates as the store has keys,
drawn uniformly at the commits cited here, which wrote 63% of them. A mix, "A"
to "F", is in the proportions of YCSB's workload of that letter and commits a
hundred writes at a time.
"Out of core" is a store larger than the memory bound it runs under
(`--bound`, in bytes: 671088640 is 640 MiB, 1073741824 is 1 GiB, 1342177280
is 1.25 GiB).

## The segment

### Key section checksums verified four pieces at a time

The key section's checksum row holds a CRC32C a 16 KiB piece, and the open
verifies the pieces four at a time (`block::crc32_x4`), since the open reads
the whole section and one CRC stream leaves the core's multiplier idle.

Over a key section of 418 MB held in memory, three million keys of the
suite's shape, verification takes 38 ms at 11.0-11.1 GB/s four at a time,
against 70-71 ms at 5.9-6.0 GB/s a piece at a time; one core sums the same
bytes a word at a time at 9.8-10.2 GB/s.

`cargo run --release --example verify_rate -- 3000000 9`, two rounds each
alternated, over the engine at `b3a043d` and at `5091257`.

## Writing

### Recycled log files, written ahead a run of small commits at a time

A retired log file is taken again as a later one (`Options::recycle_wal`),
so a commit's sync overwrites allocated blocks and carries no change of the
file's size through the journal. Where a run of small commits does not fit
what is pre-written, the commit pre-writes a mebibyte of zeros ahead of it
(`Options::wal_ahead_bytes`); a commit over 32 KiB appends, pre-writes
nothing and ends the run, because pre-writing pays for small commits and
loses from about 48-56 KiB up.

The device's prices: a pre-written log reads 1.4-1.8x of an appended one at
four to twenty-four kilobytes a commit, 1.1-1.3x at thirty-two and forty,
0.96x and 1.20x at forty-eight, 0.92-0.97x at fifty-six and sixty-four, and
0.59-0.85x from eighty up. A megabyte of zeros written and flushed adds
2.3-2.8 ms to a megabyte of a load's commits, and a megabyte pre-written in
four steps costs 0.6-2.2 ms more than in one.
`cargo run --release --example walsync` in `bench/`, two sittings an hour
apart, at `f50d31e`.

Recycling: the commits of A and F and their scrambled forms take 0.26-0.48
ms against 0.48-0.72 for an appended log at three million keys and
0.33-0.42 against 0.47-0.69 at ten million, and those mixes read 1.1-2.1x,
B and D 1.06-1.16x; the lag passes, the reads and the scans sit within
their sittings' spread, and mix C reads 0.81-1.09x with its gets level.
`SUPDB_MIX_KINDS=1 SUPDB_LAG_COUNTERS=1 bench ab --arms supdb,supdb-walappend
--size 3000000 --bound 1342177280 --passes
load,read,read-threaded,scan,scan-threaded,mixes,scan-mixed,mixes-scrambled,lag
--ops-div 10 --reps 2`, both orders, and at `--size 10000000` one rep each
way, at `91bf79f`.

Against an appended log the run rule reads, at a hundred thousand keys, A
1.27x, D 1.25x, F 1.76x and the scrambled A and F 1.48x and 1.27x, nine and
ten pairs of ten, and at three hundred thousand A, F and their scrambled
forms 1.23-1.33x; nothing resolves at ten thousand. Pre-writing ahead of
every commit from a file's first byte, the alternative, costs B 0.32-0.40x
at ten thousand keys and 0.57x at thirty, and the full rewrite's burst
0.76-0.86x, for A 1.27-1.60x and F 1.15-1.4x.
`bench ab --arms supdb,supdb-walappend --size N --reps 12`, one sitting of
ten reps at a hundred thousand and of eight at three hundred thousand, at
`f50d31e`; the alternative,
`bench ab --arms supdb,supdb-walappend --size 10000 --reps 12`, both orders,
and `--size 30000` and `300000`, at `f33f68b`.

### A log held in the process

Under `SyncPolicy::Explicit` a commit's frames are held in the process
until a `sync`, a rotation, the cap (`Options::wal_hold_bytes`) or the
drop, and frames a seal made durable are dropped unwritten. It is the
guarantee [FASTER](https://www.microsoft.com/en-us/research/project/faster/) gives, so the held arms are the ones paired with it.

Against the same store syncing nothing at its commits, no cell is further
from level than 0.84x or 1.13x in either sitting; the read passes on two
and three threads read 1.03-1.13x at the two larger rungs.
`bench/scripts/pair.sh supdb-held supdb-ingest SIZE --reps 6 --passes
load,read,read-threaded,mixes,mixes-scrambled` at ten thousand, a hundred
thousand and three hundred thousand keys, at `03a59d7`.

### A held log that builds no frames

Under the held log a store may build no frames at all
(`Options::held_frames` off), where a `sync` is a `flush`, and what no drain
covered is lost at a drop. It is the arm matched to FASTER's guarantee
(`supdb-heldnoframes`); the default builds frames.

An update of the held arm counts 808 instructions, 120 of them building a
put's two frames and 30 the batch's CRC; with no frames it counts 597,
against FASTER's 555.
`point_ops supdb-held 100000 1 zipf 1` under callgrind toggled on
`point_ops::phase_updates`, at `f0f01e6`.

With no frames A reads 1.13x and 1.12x, F 1.20x and 1.12x, D 1.06x and
1.10x, the scrambled A, D and F 1.07-1.31x and the update bursts
1.12-1.14x; the read-only mix and the threaded reads read 0.90-0.94x in
both orders, which the option cannot reach (placement, unresolved).
`pair.sh supdb-heldnoframes supdb-held 300000 --reps 4 --passes
load,read,read-threaded,mixes,mixes-scrambled,lag`, at `f0f01e6`.

### An update in one reservation, from a pool of blocks

`MemTable::put` takes one reservation and the slot its probe found, and a
chunk's header and value go in with one block lookup. The tables' blocks
come from a store-owned pool (`blocks::BlockPool`) by exact length, capped
at 64 MiB or a sixty-fourth of the memory limit and kept only while the
controller's gate is at the raw form, so an update does not pay fresh pages.

An update of the held arm counts 801 instructions against FASTER's 555.
Made with a tombstone and its value laid over it, two reservations and five
lookups of a block, it counts 978.
`point_ops ARM 100000 1 zipf 1` under callgrind toggled on
`point_ops::phase_updates`, at `88705d0` and at `33d6e8c`.

With the pool the durable arm reads the scrambled A 1.11x and 1.33x, the
only cell past the floor in both orders, and the rest 0.93x to 1.17x either
way.
`pair.sh supdb supdb-nopool 300000 --reps 6 --passes
load,read,read-threaded,mixes,mixes-scrambled`, at `1ef6f05`.

### A put above every key is written as an append

A put of a key the store does not hold needs no delete ahead of it, and a
key above the store's greatest is one it does not hold, by one compare
(`Options::direct_puts`). The put then goes where an append goes: into the
run of ordered ingest, never through the log. A load of a hundred-byte
values by put, in key order, reads 1.5x and 1.6x the load that logs each put at
three hundred thousand keys, in fourteen pairs of fourteen over both
orders, and 1.4x and 1.6x at a million in ten of ten, with the
ninety-ninth percentile of a commit at a third to a half. The load by
append in the same sittings, which the option does not reach, read
0.97-1.07x. Beside the comparators at three hundred thousand keys the load
by put reads 1.5x RocksDB's and 1.1x and 1.2x LMDB's, ten pairs of ten
each. `bench/scripts/pair.sh supdb supdb-putlog 300000 --passes
load,load-put --reps 7`, and `1000000 --reps 5`, and `supdb rocksdb-tuned`
and `supdb lmdb` at `300000 --reps 5`, at `650e6be1`.

### The seal lays runs a batch at a time

A seal piece of keys that each hold one inline value is laid 64 KiB of
records at a time (`Options::seal_lays_runs`, `flatindex::record_into_lean`)
and written in one write; other pieces go a record at a time.

The shuffled load's drain reads 3.89 and 3.95 ms against 4.12 and 4.38 at
ten thousand keys and 46.8 and 44.1 against 47.6 and 48.9 at a hundred
thousand; the shuffled load 1.03x and 1.07x at ten thousand and 1.01x and
1.03x at a hundred thousand, inside the lean of the ordered load beside it,
which the option cannot reach and which reads 0.91x and 1.10x.
`sh bench/scripts/pair.sh SUPDB_LOAD_PHASES=1 supdb supdb-sealputone SIZE
--passes load --reps 24` at `7da3b4a`.

### A live table every handle writes

Under the held log with no frames, a handle's write to the one writer's
table is refused and the writer's next commit installs a shared table
every handle writes with no lock (`Options::share_on_write`); a store goes
back to the one writer's table at a seal with no writing handle. The shared
table is populated whole when it is installed (`MemTable::populate_shared`),
a put or delete recycles the range it replaces by epoch tag, and a
same-length put overwrites in place under a sequence lock.

Populated at its install against left to its writes, A on one thread takes
569-576 page faults against 1,342-1,349 and 0-4 ms in the kernel against
24-78 at three hundred thousand keys, 193-195 against 579-581 and 0 against
0-19 at a hundred thousand, and 16-17 against 400-401 and 0 against 0-2.7 at
ten thousand.
`SUPDB_THREADED_COUNTERS=1 bench run --scale quick --top SIZE --bottom SIZE
--reps 5 --arms supdb-heldnoframes,supdb-heldnopopulate,faster --out DIR`,
at `2c0a1b1`.

Against the one writer's table, the threaded mixes at two and three threads
read 1.4x to 9.5x in both orders at every rung, the read-modify-write mixes
on one thread 2.3x to 4.1x, A with uniform keys on one thread 1.07x to
1.62x, and A on one thread 0.92x and 1.02x, 1.02x and 1.12x, and 0.87x and
0.89x from the largest rung down.
`pair.sh supdb-heldnoframes supdb-heldnoshare SIZE --passes
load,read,read-threaded,scan,scan-threaded,mixes,scan-mixed,mixes-scrambled,lag,recover,mixes-threaded
--reps 4` at ten, a hundred and three hundred thousand keys, at `2c0a1b1`.

Recycling the replaced range reads the scrambled A at three threads 1.62x
and 1.85x of a table that only appends, the uniform A and RMW moving by an
eighth or less
(`pair.sh supdb-heldshared supdb-heldsharednorecycle 300000`, at `7b895b9`).
Overwriting in place reads the uniform RMW at three threads 1.24x in both
orders, the RMW 1.17x by the mean, and A within a sixteenth either way
(`pair.sh supdb-heldsharedbig supdb-heldsharedbignoinplace 300000`, at
`80bf367`).

A scan that finds the shared table idle closes it and settles it past
every pin (`Reader::leave_idle`, `Reader::settle_idle`), so the scans after
the writes stop reach the one writer's rate: at a hundred thousand keys the
sixth pass after the writes reads 633-1,167 thousand scans of a hundred
entries a second, against 86-122 with the table left standing and 156-1,225
for the one writer's table; at three hundred thousand 557-884, against
84-106 and 230-1,015.
`SHARE_LEFT_KEEP=1 share_left supdb-heldnoframes,supdb-heldnoshare SIZE 2 2
6`, the probe at `6e5f487` over the engine at `b535880` and at `6e5f487`,
two sittings.

### The shared table's operations

A key whose live chain is one put's is read from the slot to the record by
one block lookup, its record's next lines asked for at the slot
(`MemTable::ask_record`), and the table's arena and index sit on 2
MiB-aligned `MADV_HUGEPAGE` mappings (`blocks::map_huge`). A store of a
partition and the live table is read by those two alone
(`Reader::read_lone`), and a read-modify-write of an absent key probes
once.

On one thread a get takes 184-191 ns, a put 204-209 and an RMW 200-271,
against FASTER's 210-217, 224-233 and 228-240; with the record not asked
ahead 210-216, 235-242 and 212-227; through the layered path 334-340,
266-269 and 285-296.
`shared_ops ARMS 300000 15 zipf`, three sittings, at `c75da23`.
They count 442, 464 and 488 instructions, the layered path 1,521, 729 and
912, FASTER 378, 416 and 483 (callgrind toggled on `shared_ops::phase_gets`,
`phase_puts` and `phase_rmws`, one round, at `c75da23`).

Over a split store a read that falls through executes 696 instructions,
789 with the fences' bytes and 978 by the placed read, against FASTER's 371
(callgrind toggled on `shared_ops::phase_gets`, `SHARED_OPS_SPLIT=1
SHARED_OPS_ONLY=gets shared_ops ARM 300000 1 zipf`, at `9fb49d9`); it takes
112-220 ns, 144-262 without the slot's ask, against FASTER's 122-205
(`... shared_ops
supdb-heldsharedbig,supdb-heldsharedbignofall,supdb-heldsharedbigfallalways,faster
300000 6 zipf` and the arms the other way round, four sittings each, at
`9fb49d9`).

## Compaction and routing

### Two merges in flight

A merge rewrites the ranges due, and two run at once over disjoint ranges
(`Options::merge_parallel`, `MERGE_PARALLEL`), so a burst's merge debt is
paid sooner; one is a test's shape (`supdb-mergeone`).

At ten million keys under 1.25 GiB the full rewrite's pass reads 1.56x and
1.88x, the clean store's 1.14x and 1.53x, the pass after one percent 1.61x
and level, after ten percent 0.97x and 0.95x; bursts 0.82-1.32x; the mixes
level to a tenth ahead. At three million keys every lag pass reads
1.13-1.80x and the bursts 1.05-1.11x. In core at a million keys the lag
sweep is within noise and F reads 1.23x in four of four.
`SUPDB_LAG_COUNTERS=1 SUPDB_SCAN_OPS=1 SUPDB_LAG_MARK=1 SUPDB_ZPAGES_TRACE=1
bench ab --arms supdb,supdb-mergeone --size 10000000 --bound 1342177280
--passes load,lag --ops-div 10 --reps 2`, and with the arms swapped in the
row's whole order, at `7bc2e15`; in core `--passes load,lag,mixes --reps 4`.

### The merge chain runs through a burst's writes

A merge's landing plans the next while reads are around
(`Options::merge_chains`), and the chain runs through a burst's writes
(`Options::merge_chains_writes`), so a full rewrite does not leave its
pieces standing for the pass after it.

Divided by ten, the full rewrite's pass reads 3.12x (488,000 against
157,000 entries a second), with 33-36 pieces standing against 104 and
0.26-0.31 GB read against 1.71-1.75; the burst pays 0.74x (313,000 against
424,000 updates a second); the passes after one and ten percent read 1.08x
and 1.21x. In the row's whole order the full rewrite's pass reads 2.95x and
its burst 0.68x. No merge lands in the row's mixes (`merges_landed` 0).
`SUPDB_LAG_COUNTERS=1 SUPDB_SCAN_OPS=1 SUPDB_LAG_MARK=1 SUPDB_ZPAGES_TRACE=1
bench ab --arms supdb,supdb-chainwrites --size 10000000 --bound 1342177280
--passes load,lag --ops-div 10 --reps 2`, at `05008c0`. Undivided
(`--ops-div 1`) the full rewrite's pass reads 1.47x (10.1-10.7 s against
14.8-15.1 and [LMDB](https://github.com/LMDB/lmdb)'s 9.1) and the weighted sum 0.995x.

### A third merge in quiet stretches

While the writer's commits see no read and the compact form is installed,
the merge room rises from two to three (`Options::merge_parallel_quiet`); a
merge started under it runs to its landing. A third merge at all times
leans the passes after the smaller bursts behind.

Three at all times, against two, read the passes after ten and one percent
over random ids under 1 GiB 0.95x and 0.71x, and 0.89x and 0.94x
(`pair.sh supdb-boundsleanmerge3 supdb-boundslean 10000000 --bound
1073741824 --keys ids --reps 2 --ops-div 10`, both orders, at `58d2e11`).
Kept to quiet stretches with the form installed, 45 and 54 merges run past
two, and the full rewrite's pass over ids under 1.25 GiB reads 1.14x and
1.29x of the engine without the third merge and 1.21x and 1.11x of LMDB's,
every cell ahead of LMDB in every pair.
`pair.sh supdb-boundsleanquiet3 lmdb-nordahead 10000000 --bound 1342177280
--passes load,lag --keys ids --reps 2 --ops-div 10` at `4d6eef0`.

### Seals and merges at the normal I/O class

Seal and merge threads keep the normal I/O class (`Options::background_io`,
`Normal`): under a bound a merge's reads are the readers' deferred, and a
class that serves readers first serves them the pieces.

At the idle class the full rewrite's pass reads 31.8-32.0 s against
10.4-11.2 in both reps, with 160 pieces standing against 6, 4.4 GB read
against 2.7 and 360,000 major faults against 96,000; the pass after ten
percent 4.3 s against 3.6-3.8.
`SUPDB_LAG_MARK=1 SUPDB_LAG_COUNTERS=1 SUPDB_SCAN_OPS=1 SUPDB_ZPAGES_TRACE=1
bench ab --arms supdb,supdb-bgidle --size 10000000 --bound 1342177280
--passes load,lag --ops-div 1 --reps 2` at `f473092`.

### A merge keeps the records it rewrites in the cache

A merge drops nothing behind its walk: its inputs are read by every scan
until its landing, so their pages stay.

A merge that drops the records it has rewritten reads the full rewrite's
burst in 14.2 s against 20.9 and its pass in 6.0 s against 0.38, with 59
merges landed against 100.
`SUPDB_LAG_COUNTERS=1 SUPDB_MERGE_TRACE=1 sh bench/scripts/pair.sh supdb
supdb-mergedropsrecords 10000000 --bound 1342177280 --passes load,lag
--ops-div 10 --reps 1` at `e32e2ec`.

## Reading

### A point read placed by the state

A point read of a written store asks for its sources in the order of their
cost (`Reader::read_placed`): the state places the partition and the pieces
(`State::placing`), the partition's slot and the pieces' filters are asked
for as soon as the key is hashed, and the live table, the frozen tables,
the pieces and the partition are read after.

A get counts 838 instructions where a get over the layers as one counts
1,052, against 497 for a get of the store just loaded and 417 for FASTER's.
`POINT_OPS_LAND=1` and callgrind toggled on `point_ops::phase_reads_dirty`
(`point_ops ARM 100000 1 zipf 1`), at `95d2404`.

The scrambled B reads 1.10x and 1.15x, C 1.05x and 1.15x, D 1.11x and
1.21x, F 1.08x and 1.13x, A 0.98x and 1.08x; the first family's D 1.00x
and 1.14x and F 0.98x and 1.09x; the loads, the read passes and the mixes
that run with no seal within 0.94x and 1.03x.
`bench/scripts/pair.sh supdb-ingest supdb-ingestlayersasone 300000 --reps 6
--passes load,read,read-threaded,mixes,mixes-scrambled`, at `95d2404`.

### A record asked for at its slot

A segment read waits on three loads: the slot, the record's header and the
value. Once the slot names the record, its lines past the first are asked
for out to the section's mean record length (`FlatIndex::ask_record`).

The slot's load takes 34 of the read's 225 samples, the header's 107 and
the first load from the value 61.
`SUPDB_LAG_MARK=1 perf record -e cpu-clock -F 4999 -k CLOCK_MONOTONIC` over
`bench ab --arms supdb-heldnoframes,faster --size 300000 --reps 1 --passes
load,read,mixes,mixes-scrambled`, at `2ce2ccf`.

With the ask the read pass reads 1.18x and 1.31x, eight pairs of eight in
the sitting whose scan pass reads level, and the mixes 1.04-1.44x, but A at
0.88x and 0.95x, unresolved.
`pair.sh supdb supdb-norecordahead 300000 --passes
load,read,scan,mixes,mixes-scrambled --reps 8`, at `2c110bf`.

### What filing a write costs

The upkeep's settle (`Reader::maintain_forms`) gathers a batch's writes once
into key order, sorted by their prefix words alone, rebuilds keys of
sixteen bytes or fewer from those words, writes a put over a copy whose
entries are its block's records in place, and converts a sparse form the
batch takes to the dense count before the batch is spliced in. A store
nothing has scanned files nothing.

Filing 111,000 writes counts 374 million instructions, 3,400 a write
(against 431 million and 3,900 for the settle that sorts by key offset):
patches through `patch_block` 66 million, conversions of dense forms 33,
the fill beyond them 18, the prefix sort 25, the snapshot's refresh 50 and
the log's read 20. The batch sorted twice counts 396 million, every patch
staged 404, the conversions left to the fill 389.
`valgrind --tool=callgrind --collect-atstart=no
--toggle-collect='<supdb::db::Reader>::maintain_forms'
bench/target/release/examples/lag_only ARM 100000 1`, at `3f4f23f`.

The load of the write holds 6.4% of the thread and the first reads of the
key's bytes 5.9%.
`perf record -e cpu-clock -F 20000 -k CLOCK_MONOTONIC` over
`SUPDB_LAG_MARK=1 lag_only supdb-heldnoframes 300000 4`, addresses through
`llvm-addr2line -i`, at `3e4605c`.

Against the settle that sorts by key offset, the held arm's weighted lag
time reads 0.86x and 0.76x at ten thousand keys, 0.81x and 0.71x at a
hundred thousand and 0.71x and 0.74x at three hundred thousand, and the
pass after the full rewrite 1.19x and 1.76x, 2.67x and 2.40x, and 2.40x and
1.54x; the buffered arm's weighted time 0.99x and 0.92x, 0.88x and 1.01x,
and 0.89x and 1.02x (time, lower better).
`pair.sh A B SIZE --passes load,read,mixes,mixes-scrambled,lag --reps 5`
over `supdb-heldnoframes supdb-heldsettlefat` and `supdb-ingest
supdb-ingestsettlefat`, at `3f4f23f`.

### A copy identified by its keys

A merge counts, for each output, the keys no input partition held; an
output with none, at the same fences and count, takes the partition's key sequence
(`Seg::keyseq`, `Options::identity_by_keys`), so a carried copy keeps its
identity across the merge and a patch or a scan's start lands at a rank.

At three million keys every patch of the burst and every start of the pass
after it is at a rank, where without it a quarter to a third of the patches
and a third of the starts search; the upkeep thread's settle is a sixth to
a fifth shorter on its own clock, and the burst is faster in both orders in
core and under both bounds.
`bench/scripts/pair.sh SUPDB_LAG_COUNTERS=1 supdb supdb-identityblob
3000000 --reps 3 --passes load,lag`, and with `--bound 1073741824 --reps 4
--ops-div 10` and `--bound 1342177280 --reps 4 --ops-div 10`, at `d317c79`.

### Packed copies

A copy whose keys share one length, each with one value of one length, is
one stream of fixed-size records (`Options::copy_packed`,
`CachedBlock::fixed`), a fifth smaller than three buffers; a same-length
patch writes in place and any other write unpacks the block.

The pass after the full rewrite, every walk of it a copy's, reads
1.15-1.58x in eight sittings of eight, the E mix 1.09-1.17x and the
scrambled E 1.10-1.31x at ten and thirty thousand keys, the threaded scans
after the mixes 1.03-1.12x, and the bursts level.
`bench/scripts/pair.sh supdb-ingestcopypacked supdb-ingest 300000 --passes
load,lag --reps 10`, the same with `supdb-copypacked supdb`, and
`supdb-ingestcopypacked supdb-ingest` at 10000 and at 30000 with `--reps
8`, at `eb589ec`.
A and F read 0.97-1.00x buffered, C 0.98x and 0.99x, and E 1.08x in both
sittings, forty pairs of forty-eight, and 1.10x and 1.11x durable.
`SUPDB_MIX_KINDS=1 bench/scripts/pair.sh supdb-ingest supdb-ingestcopythree
30000 --passes load,mixes --reps 24`, and `supdb supdb-copythree`, at
`001781d`.

### A settle's conversion leaves the fill its walk

A settle that converts a form its batch grows dense marks the tables for
the fill (`Options::settle_convert_fills`), so the light forms beside it
are converted by the fill's walk and the scans walk copies.

Leaving the walk to the fill, at ten thousand keys the scrambled E reads
1.34x and 1.35x durable (30
pairs of 32) and 1.11x and 1.28x buffered (26 of 32); at thirty thousand
1.13x and 1.00x, at a hundred thousand 1.06x and 1.01x, at three hundred
thousand 0.94x and 1.00x.
`pair.sh supdb-settleconvertquiet supdb 10000 --passes P --reps 16`, the
buffered pair the same, and the rungs above with `--reps 12`, `16` and
`8`, P the row's passes, at `3b419ea9`.
Under the held log in memory at a hundred thousand keys the mixes and the
lag sweep read 0.89 to 1.23 and the read and scan passes 0.89 to 1.18, and
at three million keys under 1 GiB the mixes 0.75 to 1.13, within the arm's
spread against itself (0.84 to 1.20).
`pair.sh supdb-heldnfsettleconvertquiet supdb-heldnoframes 100000 --passes
P --reps 12`, and `--passes load,lag --reps 8`; `pair.sh
supdb-heldpartsettleconvertquiet supdb-heldpart 3000000 --bound 1073741824
--passes P --ops-div 10 --reps 8`; `pair.sh supdb-heldpart supdb-heldpart`,
the same options, `--reps 6`; at `44ed27e3`.

### The snapshot built at the scan, not kept at the commits

The first scan after a burst sorts the burst's unsealed keys; the snapshot
is not kept current at the commits, since what it holds is memory the
bound would give the page cache.

Kept at the commits it reads the pass after the full rewrite 0.82x and
0.84x under 1 GiB and 0.62x and 0.44x under 1.25 GiB, with 173 snapshot
builds a sweep against three and 70-80 MB more anonymous memory.
`SUPDB_LAG_COUNTERS=1 bench/scripts/pair.sh supdb-snapkept supdb 10000000
--bound 1073741824 --reps 3 --ops-div 10 --passes load,lag`, and under
1342177280, at `8876f01`.

### The builder ahead, started by the scans it serves

In core the builder ahead starts once a state's scans number an eighth of
its blocks (`Options::ahead_in_core_scans_div`); out of core only for
partitions whose pages the cache holds, and only once a state has been
scanned a hundred thousand times (`Options::ahead_out_of_core_scans`).

At three million keys under 1.25 GiB the pass after a ten-percent burst
reads 13-20 ms without the builder in twelve passes of twelve and 20-32
with it in seven of twelve, the builder's forms installed in one step of
3-7 ms inside the pass; the builder's thread spends 13-34 ms of it in
`Snapshot::extend`.
`SUPDB_LAG_COUNTERS=1 SUPDB_SCAN_OPS=1 bench ab --arms supdb,supdb-noahead
--size 3000000 --bound 1342177280 --passes load,lag --ops-div 10 --reps 6`,
both orders, at `f50d31e`.
In core without the builder every lag pass reads within spread at a
hundred thousand, three hundred thousand and a million keys, and E 0.82x at
a million in four pairs of five
(`bench ab --arms supdb,supdb-noahead --size N`, ten, eight and five reps,
at `cbfbaee`).
Out of core E reads 1.10x and 1.07x with the builder in two sittings
(`bench ab --arms supdb,supdb-aheadooc --size 10000000 --bound 1342177280
--passes load,mixes --ops-div 1 --reps 2` at `1f4d2b2`) and 1.04x and 0.98x
in two more (`--arms supdb,supdb-aheadincore` at `8f5aaf2`); on the lag
sweep it never starts (`ahead_starts` 0) and the weighted sum reads 1.02x
(`--arms supdb,supdb-aheadincore --passes load,lag --ops-div 10 --reps 1`
at `8f5aaf2`).

### Sparse forms recut across a merge

The look that carries a table across a merge recuts each sparse form's
deltas against the new partition and keeps it (`Options::rebase_recuts_sparse`),
and no block is shed while the commit's fill stands to undo it
(`Reader::prune_settle_built`), so the full rewrite builds no form twice.

At three million keys under 1.25 GiB each form is built once, 47,000 a
burst, against up to 100,000 with 100 MB more memory and a burst a second
longer; the pass reads 15-41 ms against 15-136 in fifteen sweeps each
(medians 20 and 27.5), with no major fault and 2-7 sparse forms against
100-2,000.
`SUPDB_LAG_COUNTERS=1 SUPDB_SCAN_OPS=1 SUPDB_MIX_EVENTS=1 bench ab --arms
supdb,supdb-rebasedropsshed --size 3000000 --bound 1342177280 --passes
load,lag --ops-div 10 --reps 6`, the arms either way, and `--passes
load,read,read-threaded,scan,scan-threaded,mixes,scan-mixed,mixes-scrambled,lag
--reps 3`, at `ac36b0b`.

### The settle's asks ahead

The settle asks for what its resolves will touch, five ways, each its own
option: the stride of heads a raw resolve will search, named from the top
level (`Options::settle_seek_ahead`); the form header by slot
(`settle_form_ahead`); a copy's patch by the key's cut
(`settle_patch_at_cut`); the written value's lines (`settle_value_ahead`);
and the block table's lines (`settle_table_ahead`).

All five against none: the settle's step takes 4.9-5.0 s against 7.8-8.2,
the writer is held 1.4 s against 2.8-3.2, the full rewrite's burst reads
1.17x and 1.21x, the ten-percent burst 1.17x and 1.20x, the one-percent
1.13x and 1.12x, and the pass after the full rewrite 16.5 and 17.6 ms
against 21.0 and 22.4. Alone, the planned seek reads the burst 1.07x in
both orders and the patch by cut 1.02-1.03x; the header, value and table
asks are each within 4% and unresolved. In core at three hundred thousand
keys the full rewrite's burst reads 1.03x and 1.07x, the rest within 5%.
`SUPDB_LAG_COUNTERS=1 SUPDB_SCAN_OPS=1 SUPDB_MIX_EVENTS=1 SUPDB_LAG_MARK=1
SUPDB_ZPAGES_TRACE=1 bench ab --arms supdb,supdb-settlenoahead --size
3000000 --bound 1342177280 --passes load,lag --ops-div 10 --reps 5`, and
the arms the other way, each option's arm in its place for the one alone;
in core `bench ab --arms supdb,supdb-settlenoahead --size 300000 --passes
load,lag --reps 30`, both orders; at `4b8ff45`.

### A commit near reads files its batch and builds what it filed into

A commit near reads files its batch whatever the backlog
(`Options::forms_settle_every`) and its fill builds the blocks the settle
filed into that held no form (`Options::forms_settle_builds`), only while
the budget the bound leaves exceeds what reads keep resident (`SettleRoom`).

Against the forced form with eight partitions raw-tailed, E reads
1.07-1.17x in four sittings, every other cell level or faster, nothing
faulting.
`pair.sh supdb-cache64tofitzpageshot8dropsettleevery
supdb-cache64tofitzpageshot8drop 5000000 --reps 5 --bound 671088640
--passes read,read-threaded,scan,scan-threaded,mixes --ops-div 10` and the
same of `...settlebuilds`, each run twice, at `16679e4`.
In the row's order under 1.25 GiB the scrambled E reads 1.33x and 1.20x at
ten million keys and 1.56x and 1.48x at three million, every pair of four
sittings, E 1.13x, 1.05x, 1.13x and 1.29x; the scrambled A gives 0.81-0.86x
in all four, and the one-percent burst at ten million 0.68x with the pass
after it 0.86x.
`bench ab --arms supdb,supdb-settlebuilds --size 10000000 --bound
1342177280 --passes
load,read,read-threaded,scan,scan-threaded,mixes,scan-mixed,mixes-scrambled
--ops-div 10 --reps 3`, the arms the other way, both orders at `--size
3000000 --reps 4`, and with `lag` at `--reps 3`, at `0e3f284`.
In core nothing resolves; the scrambled D reads 0.87-0.93x in all four
sittings and the scrambled E 0.84-0.97x.
`bench ab --arms supdb,supdb-settlelate --size N --reps 12` at ten thousand
keys, a hundred thousand in both orders, and three hundred thousand, at
`f33f68b`.

### Scan forms given up where blocks are not reused

Out of core the writer measures at each scan's start whether its block was
a recent scan's start; under an eighth it gives its forms up and takes the
merge path until the share passes a quarter
(`Options::scan_forms_off_unreused`). It takes them back at a run of 512
writes in small commits with no scan between
(`Options::scan_forms_off_stale_writes`).

At ten million keys under 1.25 GiB the full rewrite's pass reads 2.2-2.6x,
after ten percent 1.4-2.2x, after one percent 1.3-1.5x, the bursts
1.05-1.2x, the scan-mixed and threaded passes level, mix E 1.02x and the
scrambled E 0.89-1.01x over five sittings.
`SUPDB_LAG_COUNTERS=1 SUPDB_SCAN_OPS=1 bench ab --arms supdb,supdb-formsoff
--size 10000000 --bound 1342177280 --passes load,lag --ops-div 10 --reps 2`,
and in the row's whole order with `lag`, `--reps 3`, at `d422a8a`.
Kept through stale writes, E's scans build 14,500 sparse forms and the
builder ahead 19,800, with 7,100 first touches in half a second.
`SUPDB_MIX_COUNTERS=1 SUPDB_MIX_EVENTS=1 SUPDB_ZPAGES_TRACE=1 bench ab
--arms supdb,supdb-formsoffkept --size 10000000 --bound 1342177280
--passes
load,read,read-threaded,scan,scan-threaded,mixes,scan-mixed,mixes-scrambled
--ops-div 10 --reps 1` at `3ff359e`.

### The fill gives the upkeep back

The complete-table fill gives the writer its upkeep back at its next block,
the settle before it whole and the pass published, and a fill is left for a
later pass while the writer has posted a newer commit, owed to the
thread's next pass (`FormsState::fill_owed`).

Giving it back at the next block, E reads 0.98x and the scans wait 60 ms
against 788.
`SUPDB_MIX_KINDS=1 SUPDB_MIX_COUNTERS=1 SUPDB_MIX_EVENTS=1 SUPDB_LAG_MARK=1
SUPDB_ZPAGES_TRACE=1 bench ab --arms supdb,supdb-fillholds --size 10000000
--bound 1342177280 --passes load,mixes --ops-div 1 --reps 2` at `1f4d2b2`.
Leaving it while a commit is posted, at three million keys under 1.25 GiB
the pass after one percent reads 1.12-1.84x, its burst 1.16-1.63x, the
other bursts 1.00-1.14x, A, F and the scrambled A 1.05-1.44x, the two-thread
scans beside the mixes 0.85-0.99x; the first scan waits 0.2-0.8 ms and
settles nothing.
`SUPDB_LAG_COUNTERS=1 SUPDB_SCAN_OPS=1 bench ab --arms supdb,supdb-fillposted
--size 3000000 --bound 1342177280 --passes
load,read,read-threaded,scan,scan-threaded,mixes,scan-mixed,mixes-scrambled,lag
--ops-div 10 --reps 2` at `d22c2ad`, three sittings, both orders.

### Block boundaries placed by the ordered index's heads

A walk places a block boundary by its head where the head is not the whole
key, reading the record only on a tie (`Options::bounds_by_heads`), and a
landing leaves its pieces' bounds where no table stands to read them
(`Options::land_bounds_read`). Without them a lag sweep over random ids
under 1 GiB is killed by its bound.

Without both, the full rewrite's burst over ids under 1 GiB is killed in
every rep.
`bench ab --arms supdb,supdb --size 10000000 --bound 1073741824 --passes
load,lag --keys ids --reps 1 --ops-div 10` at `b1ffdf6`.
With both, every lag cell under 1 GiB reads ahead of LMDB in every pair but
the full rewrite's pass (0.99x and 0.93x); the heads alone read the pass
after ten percent 0.46x and 0.60x, and the landing's gate alone the full
rewrite's pass 0.64x and 0.81x. Under 1.25 GiB with both the full
rewrite's burst reads 1.24x and 1.30x of the arm without, the pass after ten
percent 1.35x and 1.57x, and the pass after the full rewrite 0.86x and
0.87x.
`pair.sh A B 10000000 --bound N --keys ids --reps 2 --ops-div 10`, both
orders, over `supdb-boundslean`, `supdb-boundsheads`,
`supdb-landboundsread`, `supdb` and `lmdb-nordahead`, at `00745f1`.

## Forms

### The compact form, out of core and in core

The compact form holds a partition's records in groups LZ4-compressed into
4 KiB pages, with a resident fence and filter. It wins every read cell out
of core and loses every read cell in core to the decode, so it is entered
by the controller, never by default.

Out of core at ten million keys under 1 GiB, the scan pass reads 9.6-10.4x
on one thread and 6.1-6.7x on two and three, with no fault a scan against
the raw form's 3.1 and 1.6; point reads 2.7-2.8x, 4.0-4.4x and 5.0-5.1x;
A 1.4x, B 2.3-2.5x, C 4.3x, D 3.6-4.0x, F 1.5-1.6x; E 1.12x with its
faults down twenty-fold; the loads 0.74-0.79x.
`pair.sh supdb-nocache supdb-nocachezpages 10000000 --reps 6 --bound
1073741824 --passes load,read,read-threaded,scan,scan-threaded,mixes
--ops-div 10` at `18c3a30`.
In core at three million keys the scans read 0.30x on one thread and 0.25x
on two and three, point reads 0.17-0.19x, the mixes 0.19-0.74x.
`pair.sh supdb-nocache supdb-nocachezpages 3000000 --reps 6 --passes
load,read,scan,scan-threaded,mixes --ops-div 10` at `18c3a30`.

### Form files built as partitions land

A form file is built on the store's idle-priority thread as each landing
makes its partition (`Options::zpages_eager`), so a sync that ends a load
does not build them, and an attached file is warmed into the page cache
(`Options::zpages_warm`).

The ordered load reads 1.2-1.3x with builds at the landings, its closing
sync about 0.5 s against 1.6, with the commits up by a tenth of the
difference; the shuffled load reads level, 4-8 builds of 25 superseded, a
third more build bytes.
`pair.sh supdb-nocachezpagessettle supdb-nocachezpages 3000000 --reps 6
--passes load --ops-div 10` at `18c3a30`, the sync and the commits read
with `SUPDB_LOAD_PHASES=1`.

### The handle's memo of decoded groups

Each reader handle keeps a memo of decoded groups (`Options::zpages_memo`,
8 MiB), consulted only for verified pages. A point read's first touch of a
group decodes only as far as its walk reads, into its own buffer
(`Options::zpages_point_part`), and the memo takes a group at its second
touch; a walk's first touch goes to its cursor's own buffer; a handle keeps
where the keys it read lie (`Options::zpages_point_keys`); and a walk's
decode goes only as far as the walk reads.

In core at three million keys the memo reads Zipfian C about 1.5x and E
about 3x, six pairs of six in both sittings, uniform point reads level by
mean with p99 a fifth higher.
`pair.sh supdb-nocachezpages supdb-nocachezpagesnomemo 3000000 --reps 6
--passes load,read,mixes --ops-div 10` at `18c3a30`.

The three levers together, against the memo that decodes a group whole at
every miss, read the read pass 1.15x and 0.94x, on two threads 1.72x and
1.22x, on three 1.37x and 1.23x; C 1.28x and 1.45x, B 1.39x and 1.00x, D
1.20x and 1.36x; the scrambled C 1.26x and 1.31x, B 1.13x and 1.17x, A 1.16x
both, D 1.18x and 0.95x, F 1.27x and 1.06x; E 1.07x and 1.33x, the
scrambled E 1.19x and 0.90x; the single-threaded scan pass 1.39x and 1.06x.
The partial decode alone reads the read pass 1.39x and 1.24x and C 1.38x
and 1.21x; the key table answers 84,000 of C's 167,000 reads and reads C
1.02x, 1.05x, 1.09x and 1.19x in four sittings, D 0.95-0.98x.
`bench ab --arms supdb,ARM --size 10000000 --bound 1342177280 --passes
load,read,read-threaded,scan,scan-threaded,mixes,scan-mixed,mixes-scrambled
--ops-div 10 --reps 3`, and the arms the other way, at `f0093bd`.

The walk's partial decode opens 0.65 groups a scan in part at 59% of their
bytes in the scrambled E and 0.88 at 58% in E; a sitting decodes 4.35 GB
of 7.5. By rate it is unresolved (scan pass 0.93x and 1.00x, E 1.04x and
1.00x); the count is the verdict.
`SUPDB_MIX_COUNTERS=1 SUPDB_MIX_EVENTS=1 bench ab --arms
supdb,supdb-zwalkwhole --size 10000000 --bound 1342177280 --passes
load,read,read-threaded,scan,scan-threaded,mixes,scan-mixed,mixes-scrambled
--ops-div 10 --reps 1`, and without the counters at `--reps 4` with the
arms both ways, at `3ff359e`.

### The fence's seek and the cursor's walk

A covered partition's seek and cut use the form's fence, not the ordered
index's heads and raw records. The overlay walk of a covered partition
holds its group across unsealed keys through one cursor
(`ZCursor::walk_until`).

The fence reads the scan pass 1.2x on one thread and 1.1x on two with a
quarter fewer faults a scan, level on three and across the mixes.
`pair.sh supdb-nocachezpages supdb-nocachezpagesheads 10000000 --reps 6
--bound 1073741824 --passes load,scan,scan-threaded,mixes --ops-div 10` at
`18c3a30`.
The cursor reads E 1.8-1.9x of a walk by rank in core at three million
keys and 1.6x out of core at ten million under 1 GiB, six pairs of six every
time, with group opens 14 and 27 times fewer; scans, the other mixes and
the loads level.
`pair.sh supdb-nocachezpages supdb-nocachezpagesrankwalk 3000000 --reps 6
--passes load,scan,mixes --ops-div 10`, and the same at 10000000 with
`--bound 1073741824 --passes load,scan,scan-threaded,mixes`, at `18c3a30`.

### A scan asks for its pages

A scan the compact form serves asks the kernel for the pages it will read
together, before its seek reads the first of them, and for more as its walk
comes near the end of what it asked for (`zfile::ZAsk`). A handle's scans ask
where a look at the page cache has lately found two of a scan's pages or more
out of it (`ZFile::ask_pays`), so that in memory they ask for nothing.

Ten million keys, 4.3 times a bound of 256 MiB, against the main it is on
(`60ed0fcf`), twelve pairs of the two builds in both orders: scans of a
hundred keys read 1.91x on one thread, 1.42x on two and 1.46x on three, and
over the store the mixes leave 1.52x on two and 1.53x on three; E reads 1.41x
and the scrambled E 1.47x, each interval clear of 1.19x. The loads and the
point reads read 0.98-1.07x.
`PAIR_ROUNDS=6 PAIR_RUN="--scale ooc --top 10000000 --bottom 10000000 --reps 1
--arms supdb --bound 268435456 --passes
load,read,read-threaded,scan,scan-threaded,scan-mixed,mixes,mixes-scrambled
--ops-div 110 --keys numbered" sh bench/scripts/pair-gate.sh 60ed0fcf` at
`0b5f9c7f`.
With passes twenty-two times as long (`--passes load,mixes --ops-div 5`,
twelve pairs again), E reads 1.34x [1.27, 1.46] and the other five 0.95-1.02x.
The lowest of them is C, the first to run and before any scan: 0.99x of the
CPU an op and 1.00x of the pages and the bytes, and 1.05x of the device's time
a read, which rose and fell with the round in all five alike.

Longer scans gain more. Over the form alone (`supdb-nocachezpages`), under the
same bound, a scan of a thousand keys reads 4.9x, 5,100 a second against
1,080; of ten thousand 8.1x, 970 against 120; of a million 10x, 12 against
1.2: the medians of five rounds, no round of them under 4.1x. The engine
before waits for 14, 134 and 14,100 pages a scan, one after another, and this
one for one in five hundred scans.
Asks of 16, 32, 64 and 256 pages, each asking again at half of it, read 0.70x,
0.74x, 0.93x and 0.88x of 128's over ten thousand keys, and 0.63x, 0.70x,
0.83x and 0.95x over a million, so that 128 is the most a scan asks for at
once.
`cargo run --release --example scan_only supdb-nocachezpages 10000000 1 n-none
LEN 268435456` in `bench/` at `0b5f9c7f`, over its engine and `60ed0fcf`'s.

Under a bound of 1 GiB the same ten million keys fit but for the records the
mixes add. Over the store they leave, a scan of a hundred keys reads 1,410
bytes from the disk on two threads and 1,790 on three, and waits for it 0.26
and 0.32 times in the engine before and 0.005 and 0.004 in this one: 1.20x
[1.10, 1.36] and 1.19x [1.04, 1.28]. A scan of a store just loaded reads
nothing from the disk, and is level: 1.01x on one thread, 1.01x and 1.07x on
two and three. None of the 25 rates reads worse, in twelve pairs of `--bound
1073741824 --ops-div 5 --keys ids` in place of those options above, at
`0b5f9c7f`.
The loads there are level, 1.03x [0.89, 1.10] in key order and 1.09x [0.97,
1.15] shuffled, in twelve pairs of `--passes load` whose every process is its
build in an order of the functions drawn from forty. One order a build read
the shuffled load at 0.96x over 48 pairs, which other orders do not repeat. At
thirty thousand to a million keys, forty orders a build, the loads read
0.99-1.02x.

What is saved is a wait and a call into the kernel, not the bytes, so a reader
that spends more on a scan gains less. MySup's ranges of a hundred rows, which
the engine before read with 1.7 requests of the disk and this one with one, and
which take a server 220-310 µs each, read 1.00x and 1.07x on one thread and
1.03x and 1.04x on four (its `bench/runs/m2-turns-ranges`).

In memory no test reads slower. Over `supdb` the 24 of `scan`,
`scan-threaded`, `scan-mixed`, `read`, `mixes`, `beside`, `mixes-scrambled` and
`lag` at thirty, a hundred and three hundred thousand keys, and over
`supdb-nocache` and `supdb-nozpages` the 20 of the first five at the last two:
forty orders of the functions a build, eight to forty of them a test. Ten
rates did not settle, a loss of 3% not ruled out for them and one of 5.2%
ruled out, the lowest F and the scrambled B at thirty thousand keys, 0.99x.
E without the cache at a hundred thousand keys, whose single runs read 0.2x to
6x, came to 1.33x there and to 0.98x in forty runs more: it says nothing.
`PERF_BASE=60ed0fcf sh bench/scripts/duet.sh all TEST...` over those tests,
each `ARM:PASS:SIZE`, at `0b5f9c7f`.

An ask at every scan, with no look, costs a store in memory: over the form
alone at a million keys, scans of a hundred keys that all ask
(`Options::zpages_scan_prefetch`) read 0.92x and 0.95x of those that look
first on one thread, and 0.86-0.87x on two and three.
`sh bench/scripts/pair.sh supdb-nocachezpages supdb-nocachezpagesprefetch
1000000 --reps 6 --passes load,scan,scan-threaded` at `0b5f9c7f`.

### The block cache reads through the form

The block cache's builds and walks of a covered partition go through the
form file, since a second form may accompany the records only if the other
paths never touch them; copies of often-walked blocks are not made beside
the form.

At five million keys under 640 MiB the cache reading raw beside the form
loses every read cell, the mixes 0.2-0.65x, C taking 0.21 faults a read
against 0.001.
`pair.sh supdb-nocacheautozpages supdb-cache64tofitautozpages 5000000
--reps 3 --bound 671088640 --passes
read,read-threaded,scan,scan-threaded,mixes --ops-div 10` at `3df2036`.
Through the form, against the controller with no cache every mix wins, E
1.4x and 1.8x (scans 6-8 µs against 11-13) and D a quarter, the rest within
a sixth, with no faults; against the cache reading raw the mixes read
1.7-5.6x.
`pair.sh A supdb-cache64tofitautozpages 5000000 --reps 3 --bound 671088640
--passes read,read-threaded,scan,scan-threaded,mixes --ops-div 10` at
`642840f`, A each of `supdb-nocacheautozpages` and
`supdb-cache64tofitautozpagesraw`.
Promoting copies beside the form loses every mix, E 0.7-0.8x and the point
mixes a third to a half, faulting where the form faults on none.
`pair.sh supdb-cache64tofitautozpages supdb-cache64tofitautozpagespromote
5000000 --reps 3 --bound 671088640 --passes
read,read-threaded,scan,scan-threaded,mixes --ops-div 10` at `436040c`.

### The controller

`ZPages::Auto`, the default, runs a selector that reads no clock: it models
whether the raw form fits the memory the platform gives the store, counts
the handles' waits on the device only where it may not, and buys the form when
the faults it would save have paid for the build. A read asks one word, the
gate.

In memory at a hundred thousand and three hundred thousand keys, twelve
pairs a sitting and two sittings swapped, nothing is marked under Holm, no
mark keeps its sign, and no build, sample, window or install happens.
`pair.sh supdb supdb-autozpages 100000 --reps 12`, and at 300000, at
`ed734a8`.
At five million keys under 640 MiB the controller loads faster than the
forced form, installs in every rep, and reads level with it after the
install, the rent paid twenty-odd seconds after the first read and the
install 30-45 s after.
`SUPDB_ZPAGES_TRACE=1 pair.sh supdb-nocachezpages supdb-nocacheautozpages
5000000 --reps 3 --bound 671088640 --passes
load,read,read-threaded,scan,scan-threaded,mixes --ops-div 10` at
`9f24e20`.

### Builds ahead at the landings

Once the raw populations pass half the budget (`Options::zpages_land_pct`),
builds ahead start at the landings, oldest partition first, never beside a
merge, and wait from the store's first scan until a seal finds two stores'
worth of writes since (`Options::zpages_land_scans_far`). Past the
selector's line a build drops its records and keeps its file; with files on
disk the purchase is an attach bought on the model
(`Options::zpages_attach_eager`). Two builds run at once
(`Options::zpages_ahead_builders`).

At five million keys under 640 MiB, against the controller with no builds
ahead, the install comes 2.2 s after the load against 40-80, the read pass
reads 1.31-1.39x, the threaded reads 6.3-7.9x, the scan pass 7.9-8.8x; the
ordered load 0.85-0.89x and the shuffled 0.99-1.04x. At three million keys
reads and scans are level.
`SUPDB_ZPAGES_TRACE=1 pair.sh A B 5000000 --reps 3 --bound 671088640
--passes load,read,read-threaded,scan,scan-threaded,mixes --ops-div 10` at
`5971f16`, over the arms `supdb-cache64tofitautozpages...` the entry's
options take away one at a time, the first and the last at 3000000 as
well.
Waiting while scans are near, at ten million keys under 1.25 GiB the pass
after ten percent reads 2.2x and 1.4x in two sittings, the sweep's weighted
sum 1.71x and 1.03x, the read and scan passes after the load level or
ahead.
`bench ab --arms supdb,supdb-landnearscans --size 10000000 --bound
1342177280 --ops-div 30 --reps 1`, at `5648ab5`.
Two builders put 24 of 28 files on disk at the load's end against 19-22,
the install a second into C against 3-4, and read C 1.46x and 1.39x, ahead
in all four pairs.
`SUPDB_MIX_KINDS=1 SUPDB_LAG_MARK=1 SUPDB_ZPAGES_TRACE=1 bench ab --arms
supdb,supdb-zahead2gap --size 10000000 --bound 1342177280 --passes
load,mixes --ops-div 1 --reps 2` at `671ed1d`, and with the arms swapped.

### Form files built at a merge's finish

A merge's thread starts a builder over each output it renames in
(`Options::zpages_build_at_finish`), where the store is past the land
share, past its budget or installed, so the form covers what the merges
write.

At ten million keys under 1.25 GiB, undivided, the form is installed at
the sweep's first point every rep, and every pass is faster in all eight
pairs but the full rewrite's, which is level: the clean store's 2.4-3.0 s
against 3.5-3.8, after one percent 1.4-1.6 against 1.8-2.8, after ten
percent 7.0-7.9 against 9.1-10.4; bursts within 6%, loads level.
`SUPDB_LAG_MARK=1 SUPDB_LAG_COUNTERS=1 SUPDB_SCAN_OPS=1 SUPDB_ZPAGES_TRACE=1
bench ab --arms supdb,supdb-zfinish --size 10000000 --bound 1342177280
--passes load,lag --ops-div 1 --reps 2`, and the arms the other way, at
`4dc34f1`.

### The hot partitions served raw

The budget's spare room goes to the hottest partitions' raw form
(`Options::zpages_hot_raw`): a partition past the median by half is
released from its form file in two looks, its raw pages asked and the file
retired once nine tenths are resident. The release is asked into the room
the group measures (`Options::zpages_hot_raw_slack`), and a partition goes
back to its form in the same two steps.

In core the compact form answers a point read at 2.6x the raw form's time
and a scan of fifty at 2.5x (C 0.38x, E 0.39x, every file resident).
`bench ab --arms supdb,supdb-cache64tofitzpages --size 3000000 --passes
load,mixes --reps 2` at `49a7551`.
At ten million keys under 1.25 GiB in the row's pass order the policy
releases three or four partitions inside C and B, and reads E 1.34x and
1.38x in two sittings and F 1.08-1.22x, C and D swapping sign.
`SUPDB_MIX_KINDS=1 SUPDB_LAG_MARK=1 SUPDB_ZPAGES_TRACE=1 bench ab --arms
supdb,supdb-znohotraw --size 10000000 --bound 1342177280 --passes
load,read,read-threaded,scan,scan-threaded,mixes --ops-div 10 --reps 2` at
`b23ee73`.
Asked into the measured room, six partitions are released a rep against
three, E reads 1.05x in both reps (304,000 against 288,000 operations a
second) and D 1.06-1.07x, with B 0.75x in one sitting.
`bench ab --arms supdb,supdb-zhotline` in the same shape at `96c35b6`.
Going back in two steps reads the scrambled E 1.72x (96,600 against 56,100
operations a second), with no major fault against 0.084 an operation, in
both reps.
`bench ab --arms supdb,supdb-zbacknow --size 10000000 --bound 1342177280
--passes load,read,read-threaded,scan,scan-threaded,mixes,scan-mixed,mixes-scrambled
--ops-div 10 --reps 2` at `05008c0`.

### Groups in a page, and the codec

A form page holds up to sixteen groups, each compressed on its own and cut
at 2 KiB of records (`zpages::ZGROUP_BYTES`), with a directory of the
groups, so a point read decodes one group and the memo's entry is a group.
The groups are [LZ4](https://github.com/lz4/lz4), by the engine's own encoder and decoder (`db::zlz4`):
no other codec pays at this group size, and the lazy parse is kept out of
the builds the install waits for.

A page holds 7,230 bytes decoded from 4,040, at 17,600 instructions a page
against liblz4's 14,400; split into four groups it takes 6% more bytes
(0.590 against 0.558) and its point decode falls from 3.6 µs to 1.0; into
eight, 12% more and 0.55 µs; into sixteen, 24% and 0.32; scans level.
`cargo run --release --features lz4-c --example zdecode -- --size 300000
--split 1,2,4,8,16,32` in `bench/` at `02c2d64`.
The greedy parse stores 0.593 of the records; zstd 0.55-0.58 at levels -3
to 3 and 0.51 with a dictionary, decoding 1.5-2.3x slower; Snappy decodes
1.2x slower; LZAV takes 0.89 of the time at 0.580 for 1.3x the encoder's
CPU; a better LZ4 parse 0.78-0.80 of the time at 0.569 for 2.3-3x.
`cargo run --release --features codecs --example zcodec -- --size 300000`
in `bench/` at `cd2ee19`.
The engine's decoder executes 3,355 instructions a group against liblz4's
3,438 and [`lz4_flex`](https://github.com/PSeitz/lz4_flex)'s 4,112, cold at 0.84-0.88 of `lz4_flex`'s time, and no
cell reads slower in both orders.
`cargo run --release --features lz4-c --example zdecode -- --size 1000000
--rounds 11`, and `pair.sh supdb-cache64tofitzpagesdropflexdec
supdb-cache64tofitzpagesdrop 5000000 --reps 5 --bound 671088640 --passes
read,read-threaded,scan,scan-threaded,mixes --ops-div 10`, at `16b6893`.
The fence is searched over its words by a tree whose descent answers the
untied case without reading a key (`ZFence::above_by_word_wide`); the
search takes 3.9% of E's thread against 6.3% over the keys, E reading
1.05x and C 1.10x in the same rep.
`perf record -e cpu-clock -F 499` over `SUPDB_MIX_KINDS=1 SUPDB_MIX_EVENTS=1
SUPDB_LAG_MARK=1 SUPDB_ZPAGES_TRACE=1 bench ab --arms supdb,supdb-fencekeys
--size 10000000 --bound 1342177280 --passes load,mixes --ops-div 1 --reps
1` at `016ee12`, cut to each arm's E window.

### The coding is the selector's

A group is block-coded, or record-coded with its tails raw where the model
predicts the raw tails fault nothing within the fill share of the budget
(`zselect::choose_coding`, `FORM_FILL` 85%); each form file names its own
coding. A reading taken before the store has served a read picks the block
coding. The controller does not re-code a served partition.

Picked at the whole budget, one pass of four builds 29 raw-tail files and
refaults 4,000-28,000 pages a second, C taking 8.8 s against 3.2-3.4 and E
13.3 against 5.9-6.7 (`SUPDB_MIX_KINDS=1 SUPDB_LAG_MARK=1
SUPDB_ZPAGES_TRACE=1 bench ab --arms supdb,supdb-mergeahead --size 10000000
--bound 1342177280 --passes load,mixes --ops-div 1 --reps 2` at
`cb4f02a`); at the fill share the block coding is picked in all four, C
taking 3.0-3.8 s, D 3.9-4.7 and E 5.7-6.1 (the same command at `a12f8a2`).
At five million keys the selector's coding reads level with the options'
under 640 MiB, picks raw tails at the 720 MiB edge, and reads 1.2-7.7x at
736 MiB.
`pair.sh supdb-cache64tofitautozpagescodingfixed
supdb-cache64tofitautozpages 5000000 --reps 5 --bound N --passes
read,read-threaded,scan,scan-threaded,mixes --ops-div 10` for N 671088640,
754974720 and 771751936, at `04f1808`.
Re-coding hot partitions to raw tails under the controller reads E 0.87x
in both reps, with 0.0135 faults against none.
`SUPDB_MIX_KINDS=1 SUPDB_LAG_MARK=1 SUPDB_ZPAGES_TRACE=1 bench ab --arms
supdb,supdb-zrecodeauto --size 10000000 --bound 1342177280 --passes
load,mixes --ops-div 1 --reps 2` at `bd6d9f4`.

### The raw files dropped once a form serves

Once a form file serves a partition its raw file and ordered index are
dropped from the page cache (`Options::zpages_drop_raw`), and dropped again
a second later (`Options::zpages_drop_again`), so an index left dirty at
the install does not linger. A second drop that finds pages of the index
still dirty or under writeback, by the kernel's count (`cachestat`), is
owed again after twice its wait, six asks at most.

The drop frees the key section's 85 MiB and the ordered index's 38 MiB
beside the form's 373; a form with four partitions raw-tailed faults
nothing where it faulted 0.013, and the read pass reads 1.07-1.10x.
`SUPDB_MIX_CENSUS=1 pair.sh supdb-cache64tofitzpages A 5000000 --reps 5
--bound 671088640 --passes read,read-threaded,scan,scan-threaded,mixes
--ops-div 10` at `90530a9`, A each of `supdb-cache64tofitzpagesdrop` and
`supdb-cache64tofitzpageshot4drop`.
The second drop on the default finds 6 MB a rep under 1 GiB and 16 MB under
1.25 GiB; under 1.25 GiB B reads 1.14x and 1.09x, C 1.07x and 1.23x, D 1.09x
both, the scrambled A 0.92x both and the scrambled D 0.92x and 0.88x; under
1 GiB B 0.91x and 0.94x and the scrambled E 1.19x and 1.13x.
`pair.sh supdb-zdropagain supdb 10000000 --bound 1073741824` and the same
at `--bound 1342177280`, the row's passes, `--reps 3 --ops-div 10`, at
`585f4e4`.

### The stride form

For a partition whose keys are a fixed prefix and a run of numbers, each
with one value of one width, the stride form holds the values alone at
their stride, so a point read parses the key's number and reads one or two
pages. A build asks for it only where the partitions' values fit the
budget read at that build (`Options::zpages_stride_room`); with the form
installed a look converts a partition between forms once the saving would
repay the build (`Options::zpages_stride_convert`), the conversion's file
dropped as written and asked back where it is taken in
(`Options::zpages_convert_drops_output`). Forms order one way by read cost
(stride, raw, block) and the other by bytes (block, stride, raw), so a form
is chosen by fit.

At three million keys under 1.25 GiB, where all fit, stride point reads
read 1.2x of raw on one thread and 1.7-1.85x on two and three, C 1.9-2.2x,
D 1.5-1.7x, scans level; raw keeps E (stride 0.7-0.8x) and A (0.7-0.8x); the
block form trails raw everywhere, reads 2.7-3x. At ten million keys under
1.25 GiB the stride form takes no fault and leads the block form in every
cell but one shuffled load, reads 2.9-4.6x and C 3.6x.
`pair.sh A B SIZE --bound BYTES --passes
load,read,read-threaded,scan,scan-threaded,mixes,scan-mixed,mixes-scrambled
--reps 1 --ops-div 10`, one rep an order, A and B among
`supdb-cache64tofitzstridedrop`, `supdb-cache64tofitzpagesdrop`,
`supdb-cache64tofit` and `supdb-nozpages`, at `3a99f41`.

Asked by room, at ten million keys under 1.25 GiB 29 partitions take the
stride form and four are refused, and against the block form every cell
reads ahead in both orders but B (0.96x and 1.21x): C 3.1x, scans
2.1-2.3x, threaded reads 2.8-3.4x, E 1.9x and 1.6x.
`pair.sh supdb-zstrideroom supdb 10000000 --bound 1342177280 --passes
load,read,read-threaded,scan,scan-threaded,mixes,scan-mixed,mixes-scrambled
--reps 1 --ops-div 10` at `c78fc75`.
Converting in after a block load (`ZStride::Chosen`) is worse: under 1.25
GiB threaded reads read 0.78-0.94x, C 0.90x and 0.59x, E 0.72x and 0.59x
(`pair.sh supdb-zstrideconv supdb 10000000 --bound 1342177280`, the row's
passes, `--reps 1 --ops-div 10`, at `52c6d51`).

With all its options, against the block form alone at ten million keys
under 1.25 GiB, every cell reads ahead in both orders, the shuffled load
among them, but the ordered load (0.94x and 0.99x): the read pass 2.16x and
2.28x and 3.5-3.8x on two and three threads, scans 1.79-2.24x, C 3.77x and
2.42x, D 2.63x and 2.76x, B 1.40x and 2.12x, A 1.22x and 1.15x, E 1.13x
both, F 1.05x and 1.14x, the scrambled mixes 1.23-3.07x; the lag sweep's
weighted time 0.95x of the block form's in both orders, and under 1 GiB
0.98x and 0.97x. At three million keys under 1.25 GiB no build runs in the
row's passes, and in core no form is built at any rung.
`pair.sh supdb-zstridealldropagaincdrop supdb` at `9e47454`, `--ops-div 10`,
`10000000 --bound 1342177280` with the row's passes `--reps 4`, with
`--passes load,lag --reps 3`, under `--bound 1073741824 --passes load,lag
--reps 3`, at `3000000 --bound 1342177280`, and in core at `300000`,
`100000` and `10000` with `--reps 5`.

### The load's end: dropped files asked back, the crossing's raw ask

A form file its build dropped is asked for whole where the build is taken
in past the line (`Options::zpages_ask_dropped`); the crossing asks for the
raw pages of partitions it has no form file for ahead of the form files
(`Options::zpages_cross_asks_raw`); and the builder's turn comes at a
job's end (`Options::zpages_drive_at_job_end`).

After the load at ten million keys under 1.25 GiB the one-thread read pass
takes 26,407 major faults in 5.5 s, 22,067 of them in two form files
(`perf record -e major-faults -c 1 -d -k CLOCK_MONOTONIC` over `bench ab
--arms supdb-zstrideroomconv,supdb --size 10000000 --bound 1342177280
--passes load,read --reps 1 --ops-div 10`, at `c24b7cd`); with the ask
3,550 in 3.4 s, none in a form file (`--arms
supdb-zstrideroomconvaskhot,supdb-zaskdropped` at `1e7ba94`).
Under 1 GiB the three read the one-thread read pass 1.33x and 1.24x (every
pair of six) at 0.008 and 0.010 faults against 0.031 and 0.029; under 1.25
GiB 1.05x and 1.02x; at three million keys none acts.
`pair.sh supdb-zloadend supdb 10000000 --bound 1073741824 --passes
load,read,read-threaded,scan,scan-threaded,mixes,scan-mixed,mixes-scrambled
--reps 3 --ops-div 10`, the same at `--bound 1342177280`, and
`supdb-zloadend supdb 3000000 --bound 1342177280`, at `aef7a0a`.
On the lag sweep at ten million keys under 1.25 GiB the three take the
weighted sum in 0.92x and 0.75x of the time without them, and read the pass
after the full rewrite 1.24x and 2.51x.
`pair.sh supdb-zloadend supdb 10000000 --bound 1342177280 --passes load,lag
--reps 3 --ops-div 10`, at `585f4e4`.

### The settle names a covered key's block by the top level

A covered partition's settle asks the ordered index's top level, one
sample a block in memory (`OrdIndex::floor_stride`), for a key's block, and
the form's span only on a tie.

At ten million keys under 1.25 GiB the pass after one percent reads 1.46x
and 1.72x, its first scan 36-106 ms against 129-212; after ten percent
1.04x and 1.19x; after the full rewrite 1.13x and 0.88x.
`SUPDB_LAG_COUNTERS=1 SUPDB_SCAN_OPS=1 SUPDB_LAG_MARK=1 SUPDB_ZPAGES_TRACE=1
bench ab --arms supdb-settlespan,supdb --size 10000000 --bound 1342177280
--passes load,lag --ops-div 10 --reps 2` at `9a9f812`, and with the arms
swapped in the row's whole order.

### The sparse stride form, an arm

For keys whose numbers have gaps, a sparse stride form holds the values at
their stride and each key's number in order after them, a key's place found
by interpolation over resident samples (`Options::zpages_stride_sparse`). It
stays off: asked at every build it overshoots under 1 GiB, and the rule
that asks it within the fill share moves nothing there.

Over random ids at ten million keys, asked at every build, the read pass
reads 1.38x and 1.96x under 1.25 GiB and the scrambled E 0.53x and 0.66x;
under 1 GiB 44 partitions are built sparse and 24 converted back, the read
pass reading 0.68x and 0.60x.
`pair.sh supdb-zsparse supdb 10000000` with the row's passes and `--keys
ids --reps 3 --ops-div 10`, at `6d692f4`.
Asked free within the fill share and by the rent past it, under 1.25 GiB
4-6 partitions move, E reads 1.03x and 1.00x, D 1.28x and 1.09x, C 0.93x
both; under 1 GiB nothing moves.
`pair.sh supdb-zsparse supdb 10000000 --bound N` with the row's passes,
`--keys ids --reps 3 --ops-div 10`, at `529a062`.

## Threads and publishing

### Bursts lent to the upkeep thread under the held log

Under the held log a burst's batches are lent to the upkeep thread and
never filed by a commit or waited for (`Options::held_bursts_lend`); the
first scan after waits out and settles what was not filed. A buffered
commit with reads around files a burst's batch itself
(`Options::upkeep_inline_bursts`).

At three hundred thousand keys, medians of four, the lent arm's burst
takes 100 ms with the writer's CPU at 96 and the scan pass after it 84 ms,
against 297, 278 and 9.4 for the arm that files; FASTER's burst there is
130 ms.
`SUPDB_LAG_COUNTERS=1 bench ab --arms A,B --size 300000 --passes load,lag
--reps 4`, at `3f413cd`.
Lent against filed, at three hundred and a hundred thousand keys the bursts
read 1.9x to 3.6x and the passes after them 0.70x to 0.92x after one
percent rewritten, 0.31x to 0.58x after ten and 0.09x to 0.18x after a
hundred; the weighted time reads 0.78x to 0.92x.
`pair.sh supdb-heldnoframes supdb-heldfiles SIZE --passes
load,read,mixes,mixes-scrambled,lag --reps 5`, at `3f413cd`.
For buffered commits, lending every batch against filing it inline reads
the sweep's weighted sum at 0.88-0.90x, 0.74x, 0.61x, 0.55x and 0.43x of
the inline fill's at ten thousand, a hundred thousand, three hundred
thousand, a million and three million keys, the bursts 1.4-4x faster and
the passes after the tenth and the full rewrite 1.8-3.5x slower.
`pair.sh SUPDB_LAG_COUNTERS=1 supdb-ingest supdb-ingestlendbursts SIZE
--passes load,lag --reps 8` at `37ea8f2`.

### The pass after a lent burst

The writer's upkeep is lent and never shared, so the thread cannot file
beside the scan that holds it, and settling only what the scan walks cannot
bring the pass after a lent burst level with a filed store's: the pass
walks 1-1/e of the keys, and so that share of the unfiled trail.

At three hundred thousand keys 176 to 229 thousand of the 300 thousand
writes are lent and not filed, 0.630 of them in the keys the pass walks; at
a hundred thousand, 1 to 80 thousand of 100 thousand, 0.631 to 0.638 of
them.
`LAG_TRAIL=1 LAG_PCTS=0,100 bench/target/release/examples/lag_only
supdb-heldnoframes SIZE 4`, at `c57cda5`.
Given time, the pass catches the filed store: at three hundred thousand
keys 6.0-9.3 ms a hundred milliseconds after the burst against 7.2-9.6 for
`supdb-heldfiles`, and 17.5-24.5 at sixty milliseconds; the thread is busy
0.44 to 0.72 µs a write against the writer's burst at 0.26 to 0.52.
`LAG_WAIT_MS=W` beside the same command, the filed arm without it, at
`c57cda5`.

### A syncing commit paced in core

A syncing commit's batch of a burst near reads returns after its fsync
once the upkeep thread trails by at most a quarter of a percent of the
store's keys (`Options::upkeep_pace_syncs_bp`), while the store is in core;
the pace stops only at the compact form's gate. The mixes' batches are
under `UPKEEP_WAKE_WRITES` and never hold.

At three million keys under 1.25 GiB the full rewrite's pass reads 3.29x
and 2.43x, after ten percent 1.02x and 1.41x, after one percent 1.20x and
1.39x; the bursts pay 0.77x and 0.86x for the full rewrite and 0.70-0.85x
for the smaller two.
`SUPDB_LAG_COUNTERS=1 SUPDB_SCAN_OPS=1 bench ab --arms supdb-nopacesyncs,supdb
--size 3000000 --bound 1342177280 --passes load,lag --ops-div 10 --reps 3`
at `71554b8`, and with the arms swapped in the row's whole order at `--reps
2`. In core with no bound at a million and three hundred thousand keys the
full rewrite's pass reads 1.43x and 1.20x and the burst 0.83x and 0.91x.
Pacing on to the compact form's gate, against stopping at the census, reads
the full rewrite's pass 5.3x and 15.0x (15-25 ms against 37-392) and the
burst 0.85x and 0.83x.
`SUPDB_LAG_COUNTERS=1 SUPDB_SCAN_OPS=1 bench ab --arms
supdb,supdb-pacesyncsraw --size 3000000 --bound 1342177280 --passes
load,read,read-threaded,scan,scan-threaded,mixes,scan-mixed,mixes-scrambled,lag
--ops-div 10 --reps 3` at `ac7a816`, and again with the arms swapped.

### The upkeep pass does not yield to a scan

The writer waits a pass in flight out (`Options::upkeep_yields` off): a
pass that yields between its steps leaves the scan its work.

At three million keys under 1.25 GiB the scans after the first take 4.6-5.5
µs against LMDB's 8; the yielding pass reads 0.82-1.20 s against 62-92 ms
in both orders.
`SUPDB_LAG_COUNTERS=1 SUPDB_SCAN_OPS=1 SUPDB_MIX_EVENTS=1 bench ab --arms
supdb,supdb-passyield --size 3000000 --bound 1342177280 --passes load,lag
--ops-div 10 --reps 2` at `8fa06a4`, both orders.

## Crashes

### An open reads its segments on every core

An open under `KeyCheck::AtOpen` reads and checks each segment's key
section, most of the store, and the segments are independent, so they go to
a thread a core. At three million shuffled keys, cold, the open reads its
462 MB in 163-199 ms against 253-268 ms held to one core, and warm in 15 ms
in two of three against 43-57, in three alternated sittings; the first
thousand point reads after it cost the same 0.6 ms. The rest of the cold
open is the device's. `RESTART_SHUFFLED=1 cargo run --release --example
restart -- DIR 3000000 2 supdb:open`, and the same under `taskset -c 0`, at
`650e6be1`.

### A run finished in place at the open

A run of ordered ingest left under its temporary name is finished in place
at the open (`SegmentWriter::resume_run`): the walk keeps each committed
record's offset over a mapping and the finish writes the index behind the
records, so the piece is the run's own file.

The open that copies the run counts 754 million instructions, 85% of it
taking the runs; finished in place it counts 180 million, and takes 62-75
ms against 190-290 under either policy, six alternated pairs of six.
`bench/examples/reopen.rs`, whose head has the steps: `bench crash-load`
killed at its last line, a copy of the store for each open, the probe under
`valgrind --tool=callgrind` or `strace -f -T -y`; at `072d722` and at
`c7fc5ce`.

## Memory

### The frozen tables bounded by bytes

Frozen tables awaiting their seals are bounded by bytes as well as count
(`Options::frozen_bytes`, by default an eighth of the memory available): a
commit whose seal would freeze past the bound waits for the oldest's
readable landing, and a table counts at twice its capacity.

At ten million keys under 1 GiB, the count alone is killed in three sweeps
of twelve and the bound in none of 24; the anonymous memory at the full
rewrite's end is 334-550 MB against 478-884; 26-35 freezes wait a sweep;
the clean store's pass reads 1.02-2.1x and the pass after the one-percent
burst 1.16-3.3x.
`SUPDB_LAG_COUNTERS=1 bench/scripts/pair.sh supdb-heldpart
supdb-heldpartfrozencount 10000000 --bound 1073741824 --reps 3 --ops-div 10
--passes load,lag`, twice, and `pair.sh supdb-heldpart supdb-heldpart` in
the same shape, at `a22f7eb`.

### The upkeep pass gives up its forms when asked

The settle's apply loop hears the writer's ask between writes
(`Options::settle_apply_looks`), so in a full rewrite out of core the
upkeep pass gives its forms and pin up instead of holding them through the
burst.

At ten million keys under 1.25 GiB the store holds at its peak 1,170 MB of
1,280 MiB, 852 MB of it the engine's blocks out of 1,158 MB anonymous.
`SUPDB_BLOCKS_WATCH=10 SUPDB_LAG_MARK=1 bench run --scale ooc --bound
1342177280 --arms supdb-heldpart --bottom 10000000 --reps 3`, at `3e09327`.
A deaf loop gives its forms up 0.7-1.9 s into the burst in seven of eight
reps and is killed in the eighth
(`SUPDB_TABLES_TRACE=1 SUPDB_BLOCKS_WATCH=10 SUPDB_LAG_MARK=1 bench run
--scale ooc --bound 1342177280 --arms supdb-heldpartapplydeaf --bottom
10000000 --reps 8`, at `d682bb7`); with the look, 0.8-1.2 s into each of
eight full rewrites at a peak of 638-802 MB (the same with `--arms
supdb-heldpart`, at `09e3bc5`), and paired, none killed in sixteen with
peaks of 648-778 MB against 607-911
(`SUPDB_LAG_MARK=1 sh bench/scripts/pair.sh supdb-heldpart
supdb-heldpartapplydeaf 10000000 --bound 1342177280 --passes load,lag
--ops-div 10 --reps 4`, at `09e3bc5`).

### The engine's blocks and jobs' arrays mapped from the kernel

Memtable blocks, slabs, hash indexes and snapshot arenas of 128 KB or more
are mapped from the kernel and unmapped at their drop (`blocks::MAP_FROM`),
and a job's large vectors grow as an engine mapping from 128 KB
(`blocks::BigVec`), so a landing or a job's end returns its memory at once
and no ended thread's arena keeps it.

With glibc told to map a megabyte and over and trim past four, the process
holds 0-135 MB beyond use at every point of the lag sweep, against
150-620 MB beyond use and 1.3 GB anonymous as the library leaves glibc.
`GLIBC_TUNABLES=glibc.malloc.mmap_threshold=1048576:glibc.malloc.trim_threshold=4194304`
around `bench ab --arms supdb,supdb-nocache --size 10000000 --passes
load,lag --reps 1 --ops-div 10` under `SUPDB_LAG_COUNTERS=1`, beside the
same run without it, at `f2381c3`.
With the jobs' arrays mapped, at ten million keys under 1 GiB the pass
after ten percent reads 1.58x and 0.92x and after the full rewrite 1.27x
and 1.62x in the row's whole order, and 1.47x, 1.30x, 1.20x and 1.16x in
the lag sweep alone; at three million keys the process holds 21-30 MB
after the load against 45-108.
`SUPDB_LAG_COUNTERS=1 bench/scripts/pair.sh supdb-jobsmapped supdb 10000000
--bound 1073741824 --reps 2 --ops-div 10`, the same under 1342177280, and at
three million keys with `--reps 6 --passes load,lag` under each bound, at
`ca2306e`.
In memory the loads read 0.98-1.08x, where identical arms read 0.83-1.19x
apart (`pair.sh supdb-jobsmapped supdb 300000 --reps 6`, `pair.sh supdb
supdb 300000 --reps 6`, `pair.sh supdb-jobsmapped supdb 3000000 --reps 3
--ops-div 10`, at `c7570a9`).

### The allocator's threshold is the process's

The library sets no allocator threshold (`Options::malloc_mmap_threshold`
zero): that is the process's to set. `supdb-mmapthr` prices what freed
resident bytes cost, and a handle's memo kept in one engine-mapped slab
(`Options::zpages_memo_slab`) is an arm, a win over ids that is no default
over numbered keys.

The threshold reads, over random ids at ten million keys under 1 GiB, the
scrambled mixes 1.05x-1.45x, the scrambled E 1.36x and 1.28x at 0.26
against 0.38 faults, the threaded scans after the mixes 1.34x-1.43x and E
1.32x and 1.07x, ahead in both pairs of both orders in twelve cells and
behind in none.
`pair.sh supdb-mmapthr supdb 10000000 --bound 1073741824` with the row's
passes, `--keys ids --reps 2 --ops-div 10` at `b1ffdf6`, both orders.
Over numbered keys it reads the one-thread read pass 1.42x and 1.29x with a
fifth and a half of the faults, and A 0.90x and 0.94x, B 0.94x and 0.91x.
`pair.sh supdb-mmapthr supdb 10000000 --bound 1073741824`, the row's
passes, `--reps 3 --ops-div 10`, at `585f4e4`.
The memo in slabs over ids reads the scans after the mixes 1.35x and 1.30x
on two threads and 1.87x and 1.50x on three, the scrambled mixes 1.19x-1.85x;
over numbered keys under 1 GiB the scrambled C 0.91x and 0.81x and the
scrambled F 0.91x and 0.84x.
`pair.sh supdb-zmemoslab supdb 10000000 --bound 1073741824`, the row's
passes, `--reps 2 --ops-div 10`, with and without `--keys ids`, both
orders, at `b1ffdf6`.

### The log drops synced frames from the page cache

The log drops its frames from the page cache a megabyte at a time once a
sync has covered them, never the page holding its tail (`drop_synced`), so
a log nothing reads does not hold the bound's room.

At ten million keys under 1.25 GiB the log holds 2 MiB of the cache four
seconds into E against 101-102; the form stays resident whole, E's faults
fall from 0.027 and 0.034 an operation to none, and E reads 1.53x and
1.22x, ahead in all four pairs; the six mixes take 10% and 3% less time,
and the write mixes' commits 2-10% more.
`SUPDB_MIX_KINDS=1 SUPDB_LAG_MARK=1 bench ab --arms supdb,supdb-waldrop
--size 10000000 --bound 1342177280 --passes load,mixes --ops-div 1 --reps
2` at `7389614`, and `--arms supdb-waldrop,supdb`.

### The group's kernel memory

A memory group is bounded on usage that includes kernel memory: a page
cached because it was written carries a buffer head a block for as long as
it stays, one read back carries none. So a conversion's form file is
dropped as written and asked back (`Options::zpages_convert_drops_output`).

The kernel memory of the stride arm's group reads 14 to 22 MB against
10.8-11.3 for the block form's, 111,000 buffer heads (11.5 MB) above it.
`python3 scripts/groupmem.py sample OUT` beside `SUPDB_MIX_COUNTERS=1
SUPDB_MIX_KINDS=1 bench ab --arms supdb-zstridealldropagain,supdb --size
10000000 --bound 1073741824 --passes
load,read,read-threaded,scan,scan-threaded,mixes,scan-mixed,mixes-scrambled
--reps 1 --ops-div 10` under `SUPDB_LAG_MARK=1`, and `scripts/groupmem.py
table OUT ERR`, at `8a65673`.
With the output dropped, the kernel memory reads 9.3-9.7 MB and every
conversion is asked back; on the stride arm the two-thread reads read
1.30x and 1.19x, the scrambled E 1.35x and 1.20x, and the scrambled D's
faults fall to none from 0.0053.
`pair.sh supdb-zstridealldropagaincdrop supdb-zstridealldropagain 10000000
--bound 1073741824` with the row's passes, `--reps 6 --ops-div 10`, at
`9e47454`.

### Forms fitted when the store is short of memory

Forms are fitted to their budget only where the store is short of memory
(`Options::forms_fit_when_short`): the segment work asks once a second
whether the partitions' raw bytes exceed the controller's budget, and the
trim thread starts at the first look that finds it short.

At ten million keys under 1.25 GiB E reads 1.11x and 1.31x, ahead in all
four pairs, with a half and three fifths of the major faults; the point
mixes read 0.78x (C) to 1.11x (A), unresolved.
`SUPDB_MIX_KINDS=1 SUPDB_LAG_MARK=1 bench ab --arms supdb,supdb-fitshort
--size 10000000 --bound 1342177280 --passes load,mixes --ops-div 1 --reps
2` at `6658da4`.
On the lag sweep with no compact form the one-percent pass reads 1.2 and
1.9 s against 2.0 and 3.2, the full rewrite level, and the weighted sum
0.89x of the time in both pairs; the loads level.
`SUPDB_SCAN_OPS=1 SUPDB_LAG_COUNTERS=1 SUPDB_LAG_MARK=1 SUPDB_MERGE_TRACE=1
bench ab --arms supdb-nozpages,supdb-nozpagesfitshort --size 10000000
--bound 1342177280 --passes load,lag --ops-div 1 --reps 2` at `6658da4`.

### The block cache's budget grows into the room

The block cache's budget is drawn from the memory available, an eighth of
the group's bound or the machine's (`Options::scan_cache_auto`), grows into
the room the partitions leave of the controller's page-cache budget
(`Options::scan_cache_auto_room`), and is granted the raw records' place
when a copy of every unserved block fits and no point read is near
(`Options::scan_cache_copies_fit`).

At three million keys under 1.25 GiB the pass after the full rewrite takes
433 ms against LMDB's 27 with the cache's own budget of an eighth; with no
budget of its own it takes 36-38 ms against 452-559 (12.6x).
`SUPDB_LAG_COUNTERS=1 SUPDB_SCAN_OPS=1 bench ab --arms supdb,lmdb-nordahead
--size 3000000 --bound 1342177280 --passes load,lag --ops-div 10 --reps 1`
at `6ae0570`; `--arms supdb,supdb-cachenoauto`, `--reps 2`, at `034edc8`.
Grown into the room the pass reads 6.7x and 9.1x (45-80 ms against
304-525) and the weighted sum 2.0x.
`SUPDB_LAG_COUNTERS=1 SUPDB_SCAN_OPS=1 bench ab --arms supdb,supdb-cacheeighth
--size 3000000 --bound 1342177280 --passes load,lag --ops-div 10 --reps 2`,
two sittings, at `7310dd0`.
With copies fitted and the merge chain's gate, the pass takes 14-27 ms in
11 of 12 against 64-832, the burst reading 1.23-1.25x
(`pair.sh supdb-copiesfitchain supdb` in the same shape at `e57fc5c`), and
reads 1.08-1.13x of LMDB's pass, with the burst 1.22-1.24x of [RocksDB](https://github.com/facebook/rocksdb)'s
(`pair.sh supdb-copiesfitchain lmdb-nordahead` and `rocksdb-tuned-lz4`, at
`3f46cb4`).

### Heads held in memory for partitions left raw

A partition the controller leaves to the raw form has its ordered index's
heads copied into the process (`Options::heads_owned`) and the mapping's
pages let go, and so does a store whose misfit is the block cache's own
bytes far from point reads; under the raw gate the heads are copied once
the store's files pass the fill share of the budget.

At three million keys under 1.25 GiB the settle's step takes 3.4 s against
4.5 and 3.3 against 4.6 and the burst reads 1.04x and 1.06x.
`SUPDB_LAG_COUNTERS=1 SUPDB_SCAN_OPS=1 SUPDB_MIX_EVENTS=1 bench ab --arms
supdb,supdb-headsmapped --size 3000000 --bound 1342177280 --passes load,lag
--ops-div 10 --reps 8`, and the arms the other way, at `7b90eb8`.
The heads line at the fill share, with packed copies, copies every
partition's heads in 12 of 12 sweeps with no pass over 15.4 ms; in the
row's whole order the pass reads ahead in 26 of 30 pairs, 1.32x and 1.34x
by geometric mean, and E 1.13x and 1.17x, with the scrambled A at 0.95x and
0.93x, unresolved.
`SUPDB_LAG_COUNTERS=1 SUPDB_SCAN_OPS=1 bench/scripts/pair.sh
supdb-copypackedheads supdb 3000000 --bound 1342177280 --reps 6 --ops-div
10 --passes load,lag`, and in the row's whole order with `lag`, at
`a71258f`.

### Files asked back for the scans

Out of core with the form installed, scans that return after a quiet second
have the form files under nine tenths resident asked for whole on a thread
of their own, once no merge is in flight; a settle waits for the files the
store has asked for and asks again for those still short; and the raw
form's files are asked for within the group's room and mapped into the
page tables. The ask does not trim the allocator first
(`Options::zpages_rewarm_trims` off): pages given back are fresh pages the
bursts pay for.

Of a pass's 11,939 major faults 11,600 are in the form files and eleven of
29 files are read cold (`perf record -e major-faults -c 1 -g -d` between the
pass's lag marks, at `52b488c`). Asked back, at ten million keys under 1.25
GiB the pass after ten percent reads 1.24x at 0.35 faults a scan against
0.62, after one percent 1.21x, the full rewrite 0.99x; in the row's whole
order after ten percent 1.81x.
`SUPDB_LAG_COUNTERS=1 SUPDB_SCAN_OPS=1 SUPDB_LAG_MARK=1 SUPDB_ZPAGES_TRACE=1
bench ab --arms supdb-norewarm,supdb --size 10000000 --bound 1342177280
--passes load,lag --ops-div 10 --reps 2` at `cd01ed1`, and in the row's
whole order with `lag`.
At three million keys under 1 GiB the raw files asked back and mapped read
the clean store's pass at 12-15 ms by the median, no cold rep in 27,
against 121-201 in every rep, and 1.6x the ask without the mapping.
`SUPDB_LAG_COUNTERS=1 bench/scripts/pair.sh supdb-zrewarmrawmaps supdb
3000000 --bound 1073741824 --reps 8 --ops-div 10 --passes load,lag`, and
against `supdb-zrewarmraw`, at `4c0e886`.
Trimming before the ask returns 79-170 MB at each rewarm and reads the full
rewrite's pass 1.29x and 1.12x, but the pass after ten percent 0.80x and
0.73x and the bursts 0.84-0.88x.
`SUPDB_LAG_COUNTERS=1 SUPDB_SCAN_OPS=1 bench ab --arms
supdb,supdb-rewarmnotrim --size 10000000 --bound 1342177280 --passes
load,lag --ops-div 10 --reps 2`, and the arms swapped at `--reps 3`, at
`0f23188`, where the trim is that tree's default.

## Beside the comparators

### Beside FASTER in memory

The held arms share FASTER's guarantee. A cell FASTER wins is an open
target in `ROADMAP.md`.

With the table following who writes it, ours over FASTER's at three
hundred, a hundred and ten thousand keys, on one, two and three threads: A
1.08, 1.18, 1.27 | 1.09, 1.03, 1.25 | 1.00, 1.00, 1.07; A uniform 1.13,
0.99, 1.02 | 0.99, 1.08, 1.01 | 1.13, 1.13, 1.04; RMW 1.12, 1.14, 0.92 |
1.10, 1.14, 1.15 | 1.09, 1.12, 1.26; RMW uniform 1.23, 1.22, 0.93 | 1.13,
1.29, 1.00 | 1.26, 1.18, 1.04; ours in 91 pairs of 120 at each of the two
larger rungs and 75 at the smallest; F 0.50 to 0.77 at every rung in both
orders, and the lag sweep's bursts 0.29 to 0.93.
`pair.sh supdb-heldnoframes faster SIZE --passes
load,read,read-threaded,scan,scan-threaded,mixes,scan-mixed,mixes-scrambled,lag,recover,mixes-threaded
--reps 5`, at `2c0a1b1`.
Every threaded cell reads ours in both orders of two sittings, the least
1.03x and 1.12x, and 1.09x and 1.08x.
The same command, and with `--reps 10`, at `ac33a8c`.

On one thread, the point mixes trail FASTER for three reasons, each found
by taking it away: the forms filed beside the writer, puts that append,
and the get itself. A write of A costs 193 ns in the held arm, 115 with no
block cache and 130 in FASTER at a hundred thousand keys, and 208, 138 and
166 at three hundred thousand; with no cache F's write is 158 ns and
overwriting 78, against FASTER's 85.
`pair.sh SUPDB_MIX_KINDS=1 ARM faster SIZE --passes
load,read,read-threaded,scan,scan-threaded,mixes,scan-mixed,mixes-scrambled`,
`--reps 12` at a hundred thousand keys and `--reps 8` at three hundred
thousand, at `02bab06`.

### Beside FASTER out of core

The bounded roster runs FASTER beside `supdb-heldpart`, with FASTER's index
and in-memory tail divided from the bound. The compact form keeps the
store's point-read population in the page cache, where FASTER reads each
miss of its tail from the device.

At ten million keys under 1 GiB, FASTER over ours: the ordered load 0.40x
and the shuffled load 2.6x; the read pass on one, two and three threads
0.27x, 0.07x and 0.06x; A, B, C, D and F 0.09x, 0.02x, 0.02x, 0.09x and
0.07x; the scrambled A, B, C, D and F 0.17x, 0.09x, 0.06x, 0.47x and 0.19x;
the update bursts at one, ten and a hundred percent 1.15x, 1.96x and 1.48x.
FASTER holds a 256 MiB index and a 448 MiB tail of 1.36 GB of records.
`bench ab --arms supdb-heldpart,faster --size 10000000 --bound 1073741824
--ops-div 10 --reps 2 --passes
load,read,read-threaded,mixes,mixes-scrambled,lag`, at `49db8b5`.

### Beside LMDB out of core, numbered keys

Out of core the comparison is LMDB with its readahead off
(`lmdb-nordahead`), the configuration its documentation gives for a store
larger than memory.

At ten million keys every cell of these pairings read ahead of LMDB in both
orders at both bounds, the loads among them; the banked bounded rows say
where a cell stands now (`bench cells`). Under 1.25 GiB: E 1.65x and
1.50x, the scrambled D and E 1.8-2.2x, scans 2.1-3.0x, C 2.6x and 3.1x,
one-thread reads 3.4x and 3.3x, threaded 5.4-5.9x, B and D 3.3-3.7x, A, F
and their scrambled forms 9-17x. Under 1 GiB: E 2.2x and 1.7x, the scrambled D and E 2.6-3.3x, C 3.3x and 3.4x,
one-thread reads 5.0x and 4.0x, scans 5.6-9.5x, the rest 3.7-12x.
`pair.sh supdb-zstrideall lmdb-nordahead 10000000 --bound 1342177280
--passes load,read,read-threaded,scan,scan-threaded,mixes,scan-mixed,mixes-scrambled
--reps 2 --ops-div 10`, and `--bound 1073741824`, at `aef7a0a`.
On the lag sweep under 1.25 GiB the pass after the full rewrite reads 1.7
and 2.7 times LMDB's (496 and 334 ms against 831 and 912), the clean
store's 2.2-2.5x, after one percent 1.8-2.1x, after ten percent 2.9-3.3x.
`SUPDB_LAG_COUNTERS=1 SUPDB_SCAN_OPS=1 SUPDB_LAG_MARK=1 SUPDB_ZPAGES_TRACE=1
bench ab --arms supdb,lmdb-nordahead --size 10000000 --bound 1342177280
--passes load,lag --reps 2 --ops-div 10`, at `aef7a0a`.
Under 1 GiB every lag cell reads ahead, the pass after the full rewrite
1.26x and 1.11x.
`pair.sh supdb lmdb-nordahead 10000000 --bound 1073741824 --passes load,lag
--reps 2 --ops-div 10`, at `4fbfe69`.

### Beside LMDB and RocksDB at four times the bound

Ten million keys of 116 bytes are 1.16 GB, 4.3 times a bound of 256 MiB. The
suite's values are half a repeated phrase, which the compact form compresses,
so the comparison is made twice: at those values, and at values that do not
compress (`--compress 0`). Each cell is supdb over the comparator, the
geometric mean of three rounds, above one where supdb is ahead; for the p99 it
is the comparator's latency over ours.

| | LMDB | RocksDB | RocksDB, LZ4 | LMDB, `--compress 0` | RocksDB, `--compress 0` | RocksDB, LZ4, `--compress 0` |
|---|---|---|---|---|---|---|
| Point reads, 1 thread | 0.94 | 1.02 | 1.03 | 1.02 | 1.16 | 1.17 |
| Point reads, 2 threads | 1.01 | 1.18 | 1.14 | 1.03 | 1.20 | 1.26 |
| Point reads, 3 threads | 1.06 | 1.32 | 1.27 | 1.02 | 1.25 | 1.27 |
| Point read p99 | 0.85 | 0.72 | 0.87 | 0.96 | 0.83 | 0.85 |
| Scans of 100, 1 thread | 1.46 | 1.60 | 1.52 | 1.21 | 1.34 | 1.37 |
| Scans of 100, 2 threads | 1.80 | 1.85 | 1.82 | 2.54 | 2.59 | 2.74 |
| Scans of 100, 3 threads | 1.79 | 1.82 | 1.79 | 2.35 | 2.49 | 2.46 |
| Mix A | 2.96 | 1.70 | 1.68 | 3.34 | 1.62 | 1.78 |
| Mix B | 1.15 | 1.50 | 1.56 | 1.20 | 1.48 | 1.45 |
| Mix C | 1.18 | 1.47 | 1.57 | 1.06 | 1.43 | 1.37 |
| Mix D | 0.98 | 1.41 | 1.62 | 1.02 | 1.38 | 1.36 |
| Mix E | 1.25 | 4.84 | 5.01 | 1.17 | 4.40 | 4.21 |
| Mix F | 1.60 | 1.57 | 1.62 | 1.70 | 1.50 | 1.66 |
| Mix A, scrambled | 2.95 | 1.58 | 1.65 | 2.78 | 1.39 | 1.53 |
| Mix B, scrambled | 1.07 | 1.41 | 1.58 | 1.16 | 1.35 | 1.59 |
| Mix C, scrambled | 0.99 | 1.44 | 1.57 | 1.03 | 1.50 | 1.70 |
| Mix D, scrambled | 1.22 | 1.44 | 1.60 | 1.08 | 1.45 | 1.43 |
| Mix E, scrambled | 1.09 | 1.62 | 1.68 | 1.05 | 1.56 | 1.61 |
| Mix F, scrambled | 1.90 | 1.60 | 1.66 | 1.54 | 1.44 | 1.53 |

The first pass of reads runs beside the form builds the load left: at the
suite's values supdb reads 260 to 320 MB in the background during its
one-thread pass, and its faults wait 56 to 64 µs against LMDB's 38 to 48. That
pass's p99, and its rate beside LMDB at the suite's values, are behind for it
(`ROADMAP.md`). A read takes fewer major faults than LMDB's at either value,
0.78 and 0.81 against 0.84.

`sh bench/scripts/ooc.sh 268435456 --top 10000000 --bottom 10000000 --reps 3
--arms supdb,lmdb-nordahead,rocksdb-tuned,rocksdb-tuned-lz4 --passes
read,read-threaded,scan,scan-threaded,mixes,mixes-scrambled`, and with
`--compress 0`, at `f4ea9119`.

### Beside LMDB over random ids

Over random 64-bit ids (`--keys ids`) every stride build declines, the
block form serves, and the hot-raw policy is what is left for a skewed mix.

At three million ids under 1.25 GiB every cell reads ahead of LMDB in every
pair of both orders, 1.4x-13x.
`pair.sh supdb lmdb-nordahead 3000000 --bound 1342177280` with the row's
passes, `--keys ids --reps 3 --ops-div 10` at `aa1f2cb`.
At ten million ids under 1.25 GiB the store reads ahead in every write mix
1.9x-10x, D and E 2.0x-2.4x, the ordered load 1.3x and the shuffled load
11x, threaded reads 1.34x-1.43x; and behind in the threaded scans after the
mixes, 0.91x and 0.86x on two threads and 0.88x and 0.86x on three, and the
three-thread scan pass, 0.95x and 0.94x.
`pair.sh supdb lmdb-nordahead 10000000 --bound 1342177280 --passes
load,read,read-threaded,scan,scan-threaded,mixes,scan-mixed,mixes-scrambled
--keys ids --reps 3 --ops-div 10` at `9bfc436`, both orders.
Under 1 GiB: the ordered load 1.2x and the shuffled load 10x, reads
2.7x-6.8x, scans 4.6x-8.2x, the scans after the mixes 2.6x-3.1x, the mixes
2.1x-9.7x; the scrambled E 0.68x and 0.76x at 0.40 faults an operation.
`pair.sh supdb lmdb-nordahead 10000000 --bound 1073741824` with the row's
passes, `--keys ids --reps 2 --ops-div 10` at `b1ffdf6`.
Under 1.5 GiB: ahead on the ordered and shuffled loads, threaded reads
1.6x-2.0x, write mixes 2.3x-13x, D 1.4x and 2.6x, E 1.2x and 2.0x; behind
in both orders on the one-thread scan pass, 0.28x and 0.54x, the threaded
scans after the mixes, 0.64x-0.77x, and the scrambled C, 0.79x and 0.92x.
`pair.sh supdb lmdb-nordahead 10000000 --bound 1610612736` with the row's
passes, `--keys ids --reps 2 --ops-div 10` at `aa1f2cb`, both orders.
On the lag sweep under 1 GiB the pass after the full rewrite reads 0.93x
and 0.60x of LMDB's, after ten percent 1.35x and 0.91x, every other cell
ahead in every pair.
`pair.sh supdb lmdb-nordahead 10000000 --bound 1073741824 --passes load,lag
--keys ids --reps 2 --ops-div 10`, at `4fbfe69`.

### The buffered scrambled E beside LMDB in memory

The buffered scrambled E at the small rungs is the cell under a comparator
in the quick rows: the scans after the first are level with LMDB's, and the
cell is the first scan's take-back of the upkeep and the commits.

The scans after the first take 1.00 ms against LMDB's 1.05 for 1,585 scans
at ten thousand keys; 4.4 and 4.1 against 4.2 and 4.5 at thirty thousand;
17.0 and 15.1 against 18.4 and 16.2 at a hundred thousand; 52.9 and 48.8
against 61.1 and 53.6 at three hundred thousand. Every commit takes 70-95
µs against 27-42, and the first scan at ten thousand keys 41-242 µs
(100-140 by the median) against LMDB's 2.4.
`pair.sh SUPDB_MIX_KINDS=1 supdb-ingest lmdb-nosync N --passes
load,read,read-threaded,scan,scan-threaded,mixes,scan-mixed,mixes-scrambled
--reps 8`, at `16d68eb`.

## The build

### The engine under a dependent's profile

A program that sets no release profile builds the engine without link-time
optimization, in sixteen codegen units. Its rates over those of the profile the
suite measures under, the geometric mean of the runs of a duet; at a hundred
thousand keys the two sittings are given apart:

| | 100K keys, 12 runs | 100K keys, 12 more | 1M keys, 8 runs |
|---|---|---|---|
| Ordered load | 0.83 | 0.83 | |
| Shuffled load | 0.81 | 0.84 | |
| Point reads | 0.99 | 0.98 | 0.98 |
| Scans | 0.91 | 0.91 | 0.89 |
| Mix A, scrambled | 0.93 | 0.92 | 0.96 |
| Mix B, scrambled | 0.92 | 0.90 | 0.95 |
| Mix C, scrambled | 0.92 | 0.91 | 0.96 |
| Mix D, scrambled | 0.90 | 0.89 | 0.90 |
| Mix E, scrambled | 0.86 | 0.91 | 0.89 |
| Mix F, scrambled | 0.87 | 0.83 | 0.85 |

A hundred thousand keys' loads and mix E spread by a tenth between runs. Both
builds are for the suite's machine level, so what the baseline level costs
beside this is not in the table.

Two builds of the suite at `1e3c10ca`, each linked in forty orders as
`bench/scripts/duet.sh` links them, the second with
`CARGO_PROFILE_RELEASE_LTO=off CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16`, then
`python3 bench/scripts/duet.py collect BASE HEAD OUT --runs 12
supdb:load:100000 supdb:read:100000 supdb:scan:100000
supdb:mixes-scrambled:100000`, again with `--start 12`, and `--runs 8` of the
last three at 1000000.
