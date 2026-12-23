# The evidence behind the method

[`DESIGN.md`](DESIGN.md) says how the suite measures. This file holds the
measurements its choices rest on, each with the command that makes it and
the commit it was made at. [`ARMS.md`](ARMS.md) has the ones behind an arm's
settings.

## RocksDB's settings, paired

The pairings behind [`ARMS.md`](ARMS.md#rocksdbs-settings)'s table, each a
setting moved alone in both arms and two sittings of opposite orders, with
the nosync pair beside the one named. A factor is the first named setting
over the second. The arm a pairing calls `rocksdb-tuned` is the one of its
commit.

**The write buffers.** RocksDB's own buffers over buffers sized to the store
with level 0 at eight files, from ten thousand keys to three million
(`bench/scripts/pair.sh rocksdb-tuned rocksdb-tuned-stockwrite SIZE --passes
load,read,read-threaded,scan,mixes,beside --reps 5`, at `60cf4d71`, where
`rocksdb-tuned` is the arm of small buffers). Where commits are durable they
load 0.75x-1.12x in order and 0.52x-0.84x shuffled and update at 0.37x-0.83x
beside a reader. They read beside a rewrite 1.25x-3.6x to a million keys and
level at three, and scan 1.07x-1.47x in most sittings to a million. Mix E
goes the other way in the smallest stores: small buffers over RocksDB's own
read it 1.54x and 1.81x with adjacent hot keys and 4.56x and 1.36x with
scattered ones at ten thousand keys, in every round of two sittings, and
2.81x and split at a hundred thousand (`bench ab --arms
rocksdb-tuned,rocksdb-tuned-smallbuffers --size N --passes
mixes,mixes-scrambled`, at `92e93ad8`). The buffered arm's are paired apart,
its `sync` writing no log: small buffers over RocksDB's own, at ten
thousand, a hundred thousand and a million keys, load in order 0.92x-0.98x,
1.27x-1.30x and 1.20x-1.54x and shuffled 1.17x-1.23x, 1.76x-1.97x and
1.87x-1.98x, update beside a reader 1.42x-2.22x and read beside that writer
0.37x-0.80x, run mix E at 4.6x-4.8x, 2.0x-5.2x and 0.67x-0.76x, and scan
level at the first and 0.70x-0.89x above it (`bench/scripts/pair.sh
rocksdb-tuned-nosync rocksdb-tuned-nosync-smallbuffers SIZE --passes
load,read,read-threaded,scan,mixes,beside`, `--reps 5`, `5` and `3`, at
`90c9c0a5c`).

**Level 0 and the level sizes**, of the arms of small buffers. At three
million keys, ordered and shuffled loads of both arms, six rounds a sitting,
eight files over four read 1.06x-1.33x on six of the eight cells by most
rounds and level on the durable ordered load. Level sizes scaled to the
buffer read the durable shuffled load 0.901 and 0.952 and are RocksDB's
defaults (`SUPDB_ROCKS_L0=8` and `SUPDB_ROCKS_LEVELS=1` against none, `bench
run --scale quick --top 3000000 --bottom 3000000 --reps 1 --passes load
--arms rocksdb-tuned,rocksdb-tuned-nosync`, the options rotated within each
round, at `b5213446`). Two buffers merged at a flush, where RocksDB merges
one, read the durable shuffled load faster by most rounds of both sittings
and the buffered one slower by most of both, so the arm merges one
(`SUPDB_ROCKS_MERGE=2` against none, the same command, at `d73932bc`). Level
0's slowdown and stop keep RocksDB's distance from the trigger, sixteen and
thirty-two files past it: at 20 and 36 over a trigger of eight, the buffered
shuffled load meets the slowdown in two runs of six
(`shuffled_stalls_l0_delays` 1, the same command, at `26e8d67a`). Level 0 at
eight files beside RocksDB's own buffers (`l0eight`) reads level or slower on
the durable loads at three million keys, 0.93x-0.98x, and level on the
buffered, so the tuned arm keeps four (`bench/scripts/pair.sh rocksdb-tuned
rocksdb-tuned-l0eight 3000000 --passes load,read,read-threaded,scan,mixes`,
at `92e93ad8`).

**The pin of level 0's index and filter blocks.** With it over without: at a
hundred thousand and a million keys, two sittings each, reads on three
threads 1.22x-1.45x at the first and 1.18x-1.41x at the second, on two
1.09x-1.54x and 0.99x-1.23x, and mixes B, C and D 1.06x-1.22x at the first.
It costs at a million: scans 0.68x and 0.89x, the ordered load 0.88x and
0.98x and mix A 0.86x and 0.87x (`bench/scripts/pair.sh rocksdb-tuned
rocksdb-tuned-nopin SIZE --passes load,read,read-threaded,scan,mixes`,
`--reps 5` and `3`, at `90c9c0a5c`). The arm keeps it for the reads, and
`rocksdb-tuned-nopin` is the arm without it.

**Blocks of 16 KiB** over 4 KiB, at a hundred thousand and a million keys:
reads on two threads 1.03x-1.22x in every sitting, scans 0.95x-1.47x and
better in seven of eight, the durable shuffled load 0.94x and 0.95x at a
million and level at a hundred thousand, the other loads level
(`bench/scripts/pair.sh rocksdb-tuned rocksdb-tuned-block16k SIZE --passes
load,read,read-threaded,scan,mixes`, at `92e93ad8`). At ten and thirty
thousand keys, durable, blocks of 4 KiB over 16 scan 0.64x-0.89x and read and
load neither way (`bench/scripts/pair.sh rocksdb-tuned rocksdb-tuned-block4k
SIZE --passes load,read,read-threaded,scan --reps 5`, at `d28ae0d1`). Under a
bound of 1 GiB at ten million keys, blocks of 4 KiB over 16 read points
1.36x-1.61x on one to three threads and scans 0.61x and 0.62x, the loads
level or 1.1x (the same with `10000000 --bound 1073741824 --ops-div 10
--reps 2`, at `11082119`).

**`bytes_per_sync`** (`bytespersync`): the durable loads 1.01x-1.10x with it,
the rest level. **A cache of a third of the memory** over 256 MB
(`thirdcache`), at three million keys, where 256 MB does not hold the store:
reads 1.07x-1.11x on one thread and 1.26x-1.34x on two and three, in every
round, the loads level. **A hash index in each data block** (`datahash`) read
no quantity the same way in every sitting, and is off, as RocksDB ships it.
Each is the block pairing's command with its arm, at `92e93ad8`, whose
`rocksdb-tuned` has a cache of 256 MB and blocks of 4 KiB.

**Recycled logs.** Four kept over none, durable: YCSB's A and F 1.51x-1.73x
and B and D 1.27x-1.40x at a million keys in both sittings
(`bench/scripts/pair.sh rocksdb-tuned rocksdb-tuned-recyclelog SIZE --passes
load,ycsb`, at `11082119`). None kept over four, durable, the loads alone:
0.97x and 0.94x in order and 0.93x and 1.01x shuffled at ten thousand keys,
0.95x and 0.93x and 0.97x and 0.98x at a hundred thousand, 0.96x and 1.01x
and 1.01x and 0.98x at three hundred thousand, and 1.02x and 0.95x and 1.03x
and 1.06x at a million. One kept over four, durable, reads level: 1.02x and
1.08x in order and 1.03x and 1.04x shuffled at a hundred thousand keys,
0.99x twice and 1.01x and 1.02x at a million, and YCSB's workloads split
between the sittings (`bench/scripts/pair.sh rocksdb-tuned rocksdb-tuned-ARM
SIZE --passes load`, with `norecyclelog` and `recycle1`, at `0dcba0bae`,
whose `rocksdb-tuned` keeps four). So the arm keeps one. None kept over that
one, at a million keys, durable: YCSB's A 0.76x and 0.69x, B 0.77x and
0.79x, D 0.54x and 0.61x, E 0.84x and 0.81x and F 0.58x and 0.55x, C level,
and the loads 0.96x and 0.89x in order and 1.03x and 0.99x shuffled
(`bench/scripts/pair.sh rocksdb-tuned rocksdb-tuned-norecyclelog 1000000
--passes load,ycsb --reps 4`, at `90c9c0a5c`). The buffered arm keeps none,
since it writes no log: with one kept a load writes one, 2.02 bytes a byte
against 1.00 at a hundred thousand keys and 1.54 against 0.99 at a million,
and its rates are 1.07x-1.11x in order and 1.00x-1.08x shuffled at the first
and 0.93x-1.01x and 0.97x-1.03x at the second (`bench/scripts/pair.sh
rocksdb-tuned-nosync rocksdb-tuned-nosync-recycle1 SIZE --passes load`,
`--reps 9` and `7`, at `90c9c0a5c`).

**HyperClockCache** over the LRU cache, sized by itself: points 1.14x-1.36x
on two and three threads in every sitting, both guarantees, at a hundred
thousand and a million keys, and one thread, scans and loads level
(`bench/scripts/pair.sh rocksdb-tuned rocksdb-tuned-hyperclock SIZE --passes
load,read,read-threaded,scan`, at `11082119`). The LRU cache over it at ten
and thirty thousand keys: reads 0.69x-0.97x on two and three threads in every
sitting of both guarantees and one thread neither way, and scans 0.97x-1.38x
at ten thousand, better in three sittings of four, and neither way at thirty
(`bench/scripts/pair.sh rocksdb-tuned rocksdb-tuned-lrucache SIZE --passes
load,read,read-threaded,scan --reps 15`, at `d28ae0d1`). Under a bound of 1
GiB at ten million keys HyperClockCache over the LRU cache read no cell
better in one sitting, points 0.93x-1.02x and scans 0.79x
(`bench/scripts/pair.sh rocksdb-tuned rocksdb-tuned-hyperclock 10000000
--bound 1073741824 --ops-div 10 --passes read,read-threaded,scan --reps 2`,
at `11082119`).

**The small buffers' stalls.** RocksDB's own stall time read zero in every
rep of both loads of both arms of small buffers at every quick rung, in two
sittings (`load_stall_us` and `shuffled_stall_us` in the row's audit,
RocksDB's own count of the time `DelayWrite` held a writer; `bench run
--scale quick --reps 3 --passes load --arms
supdb,rocksdb-tuned,rocksdb-tuned-nosync`, at `b5213446`).

**The forms of `multi`.** LMDB's duplicates over composite keys read faster
by most rounds at a hundred and three hundred thousand keys in both sittings,
1.04x-1.20x, and level below; a value past LMDB's key size, as the held-out
workload's of up to 4 KiB are, takes composite keys. The form RocksDB's
"Prefix Seek" page (as edited on 3 August 2021) gives for "representing
multi-maps" -- a fixed prefix extractor of the key before its round, prefix
Bloom filters in the tables and the memtable, an iterator bounded by
`prefix_same_as_start` -- read 0.53x-0.93x of composite keys by most rounds
of both sittings from ten to a hundred thousand keys and split at three
hundred thousand (`SUPDB_MULTI_FORM=own` against `composite`, six alternated
rounds a sitting, `bench run --scale quick --reps 1 --passes multi --arms
lmdb,lmdb-nosync,rocksdb-tuned,rocksdb-tuned-nosync`, at `7501efd7`).

## The store read through before each family of mixes

A pass an arm skips leaves the next pass a different machine for that
arm. FASTER has no ordered scan and runs neither scan pass, nor E, nor
`scan-mixed`, nor the lag sweep's scans, so its first mix follows its
threaded reads where every other arm's follows its threaded scans, its
scrambled family follows its D where theirs follows `scan-mixed`, and
its lag bursts follow its own bursts where theirs follow their scans.
Three threads scanning a store a hundred times over push out of the
last-level cache what scans never read, a point read's slot table among
it, and the C after them waited on memory where FASTER's C found its
index in the cache. So before each mix family the runner reads every
arm's store through, outside the clock (`run::rewarm`): the read pass's
count of point reads, each of a key drawn uniformly over the loaded set,
the bytes held to a value of the suite's size each, as the threaded
reads' are. Every arm's mixes then begin on a store a read pass has just
been through, the state the arm with no scans begins them in, and
reached by the arm's own reads, so no replacement policy of the cache
can keep it from a scanning arm.

The rule that places the step: it brings every arm to the state the arm
that skips the pass already begins the phase in, and changes nothing about
how that arm is measured, so the skipping arm's own cells are its count.
Priced by alternated runs with and without it at a hundred thousand keys,
both orders, four rounds, eight pairs, the read-through asked at every
place where a predecessor differs (`SUPDB_REWARM=none` against
`SUPDB_REWARM=mixes,scrambled,lag`, `bench ab --arms
supdb-heldnoframes,faster --size 100000 --reps 30`, at `cdf0f3c`), with
the cells before the first read-through as the control. FASTER's control
read 0.94-1.13x of itself, and every one of its mixes in both families
0.84-1.19x, its C 0.84-1.11x and its scrambled C 0.93-1.16x around a
median of 1.01 and 1.04: inside the control, so the step leaves its mixes
as it measured them. Its lag bursts read 1.09-1.69x, faster in all eight
pairs: there the step would change what FASTER's bursts are, and by the
rule they are not read through. The scanning arm's bursts read the same
either way. The scanning arm's cells before it read 0.91-1.10x, and its
first C 1.18-1.36x, its scrambled C 1.22-1.48x and its B and scrambled B
1.00-1.22x with it, the rest of both families within its control. The
effect on C resolves at thirty reps a sitting and not at ten: at this
rung C is a pass of some 17 ms that reads two shapes by rep in both arms,
3.4-8.4 million a second, the host's two speeds, and four pairs at ten
reps read the scanning arm's C 0.98-1.11x of itself beside a control
leaning 0.90-0.97 (`SUPDB_REWARM=none` against `=mixes,scrambled`,
`bench ab --arms supdb-heldnoframes,faster --size 100000 --passes
load,read,read-threaded,scan,scan-threaded,mixes,scan-mixed,mixes-scrambled
--reps 10`, and `--pairs ycsb-C` for the reps, at `f08b1e8`), so a
re-pricing at the row's five reps reads nothing either way. The
threaded mixes run on a store every arm loads fresh right before them, and
are not read through: the step does not claim them.

Under a bound the read-through is a trade between the mixes of a family,
since what the reads bring into the page cache something else leaves. For
the raw form alone at ten million keys under 1 GiB it takes C's major
faults from 0.25 an operation to 0.10 and A's from 0.056 to 0.034, and
raises E's from 0.21 to 0.23 and the scrambled E's from 0.90 to 1.1
(`SUPDB_REWARM=none` against unset, `bench ab --arms
supdb-nozpages,supdb-nozpages --size 10000000 --bound 1073741824 --passes
load,mixes,mixes-scrambled --ops-div 10 --reps 1`, at `5488cd3c`). So a
bounded row's E after the step reads more faults than its window before
it, and the engine's part is read with the step taken away: without it
the same arm's E and scrambled E fault 0.207-0.209 and 0.895-0.906 an
operation at `b3a043dc` and at `5488cd3c` alike, the two suites by turns.

## Cold reads

The sizes are counts (`examples/cold_curve.rs`, the price of a get by its
place after a churn beside the same keys again, at `33d3a8c`). A store
does not stay cold for long under its own reads: over a round of 2,048
fresh keys at a hundred thousand, every arm's cold get fell from its first
128 gets to its last by a third to a half (the held arm 715 to 347 ns,
FASTER 486 to 233, LMDB 1,370 to 867, RocksDB 3,377 to 1,751) as its upper
levels and pages came back, and by three tenths to two fifths within the
first 512. So a round is the first 256 gets, and the cell is many rounds,
each churned outside the clock. The churn walks each line twice, since a
walk read once over twice the cache does not displace what the reads
before it reused.

Where the churn did not take, the cell would be the warm one under another
name and nothing in a rate would say so, so the premise is held per arm and
per pass: the churned rounds read slower than the control's of the same
index by the sign test at the pairing's level (`run::SIGN_ALPHA`), 23 of 32
or more (`run::cold_premise_holds`). The two sides differ in what the
last-level cache holds and in nothing the core holds: the walk of the
core's own caches takes from the control the lines the read-through left in
the core. An attempt that fails is taken again once, the whole of it in its
order, and a second failure refuses the cell with what both read: a control
the machine disturbs reads as dear as the cold rounds, and passes at the
retake, where a churn that took nothing fails both attempts. The control is
never retaken alone: read after the cold rounds, it reads faster than they
did and lets a liar through. The liar's test has a binary of its own
(`tests/cold.rs`), since a test beside it that churns makes its store cold.
The pass line prints both prices and who ran across each side (`coldread`:
the reading thread's wall, its own CPU, the other threads' CPU and its
preemptions). The cell runs in core alone: under a bound the churn's buffer
would be charged to the pass's group, and out of core a first touch is the
device's.

A refusal is a verdict on one cell, and the host can earn it as well as
the store. In about a fifth of the attempts at ten thousand keys here the
reader's warm reads cost near memory's price for the whole attempt: a
chase of the harness's own memory beside each round read 90-113 ns a step
where it read 36-55 in the other attempts, in step with the control's
rounds (r 0.87-0.94 by arm), on every vCPU, and in a third of the attempts
after the vCPUs had idled four seconds; the cold rounds read memory's price
either way. FASTER's cold get adds the fewest misses to the most fixed
work, so its first attempt failed most, 20 of 100 against supdb's 11 and
LMDB's 4, and its cell was refused most, where FASTER's own threads ran
0-0.8 ms across a cell and its reads were made cold in every cell whose
control was warm (`cold_sign supdb,lmdb-nosync,faster 10000 100`, with
`COLD_SIGN_CHASE=32768 COLD_SIGN_ROUNDS=1` for the chase and
`COLD_SIGN_SLEEP_MS=4000` for the pause, `examples/cold_sign.rs`, at
`1cc5a1a`). So the
premise's verdict is the cell's and never the run's: a refused cell is left
out of its row, named with both attempts' counts (`Row::cold_refused`), and
the run goes on. Placement is an attempt's, so the gate prints a refusal in
some reps of an arm's rung and fails the row on one in every rep, which is
the store's or the churn's, an engine the churn does not reach as much as a
host (`gate::every_rep_refused`). And the churn itself is held to
evicting by a test of its own, since a churn broken outright reads every
cell refused and the run green: a ring of the harness's memory, chased in
the cell's order after the core's own walk and after the churn, reads the
slower after the churn by the same sign test (`run::churn_contrast`,
`the_churn_makes_memory_of_no_stores_cold`). Who ran across each side counts
the threads that lived across it alone: the process's clock books a
thread's last stretch at its exit, which for the churn's own threads comes
after their join and inside the cold round.

The cell is priced by alternated runs with and without it, two
sittings in opposite orders, the cells it cannot reach (every phase before
it) as the control (`bench ab --arms supdb-heldnoframes,faster` and
`--arms supdb,lmdb --size 100000 --reps 6 --passes
load,read,read-threaded,scan,scan-threaded,mixes,scan-mixed,mixes-scrambled,lag`
against the same with `read-cold`, and `--arms supdb-heldnoframes,faster
--reps 10 --passes load,lag` against `load,read-cold,lag`, at `4999261`):
the cells after it, the shuffled load and the lag sweep on the second
store, read 0.81-1.25x with it where the cells before it read 0.86-1.20x,
and FASTER's bursts with only the load and the sweep beside the cell
1.00-1.07x, its load 1.03x and 1.10x: it moves no other cell. The churn
gives its buffers back at the cell's end, so the cells after it do not
run beside memory it holds.

Against FASTER, every arm of the roster in both orders (`pair.sh ARM faster
SIZE --passes
load,read,read-threaded,scan,scan-threaded,mixes,scan-mixed,mixes-scrambled,read-cold
--reps 4`, at `4999261`), FASTER's rate over the arm's, the arm first and
then FASTER first: the held arm 1.11 and 1.13 at ten thousand keys, 1.01
and 0.96 at a hundred thousand, 0.95 and 0.94 at three hundred thousand;
the other supdb arms 1.05-1.23, 0.93-1.02 and 0.92-1.03; LMDB and LMDB
without sync 1.40-1.69, 1.47-1.52 and 1.58-1.81; RocksDB and RocksDB
without sync 3.56-3.87, 4.32-4.78 and 4.95-5.15. Cold, FASTER's gets lead
every supdb arm at ten thousand keys and none of them past it, and lead
both comparators at every rung. Of 840 passes two took a second attempt and
none was refused, the fewest slower rounds 23 of 32.

At ten thousand keys, where the cell reads FASTER ahead, the held arm's
cold get pays three dependent loads where FASTER's pays two, profiled in
the cell itself, its rounds marked and the reading thread's samples cut to
them (`SUPDB_LAG_MARK=1 perf record -e cpu-clock -c 50000 -k
CLOCK_MONOTONIC` over `bench ab --arms supdb-heldnoframes,faster --size
10000 --reps 30` and the row's passes with `read-cold`, at `4999261`, a
mark at each round's edges for the profile and not kept, the cell reading
FASTER at 1.12x under it as without): the live table's slot load (three
quarters of its probe's samples, a quarter of the get), the record header's
load in the partition behind it (half of that read's samples) and its slot
before that (a fifth), where FASTER's waits on its hash bucket's entry (36%
of its read's samples) and its record's header (46%). At this rung the
mixes' updates make the live table a large share of the store, and every
get asks it first. That loss is an acceptable one ([Acceptable
losses](DESIGN.md#acceptable-losses)).

### No cell where the host names no last-level cache

On
the hosted macOS runner (three cores, one L2 of 12 MiB for the cluster,
no L3 named; CI runs 292 and 297 of `ci.yml`, at `8d91e36` and at a probe
taken out after it, `f47f680`) churns of the L2 times one to sixty-four,
12 to 768 MiB, held the premise in six tries of fourteen over stores of
2.7 and 26 MB, with no trend in the size, and the cold reads read
0.9-1.5x the control. The control there is as dear as a cold get,
789-1,728 ns: its walk of twice the core's own L2 is already past the
last cache the host names, so the two sides do not differ in what the
premise sets apart at any size of churn.

## The page pool primed before each store

That price is paid before the measurement, not inside it. Before every
store a pass opens, the runner touches and frees a fresh anonymous mapping
of 512 bytes a key of the rung, between 16 and 512 MB, so the load that
follows draws its tables and its files' page cache from pages the guest
still backs: the pool is larger than a quick load's footprint, and a load
at the full scale is gigabytes, which no prime covers. Without it, which
arm ran before which would decide how large a pool each load met. The pages
stay fresh to the allocator, zeroed on the load's first touch; only the
host's part of the price moves to the prime, whose microseconds a page the
pass line prints and `ab` pairs, and the page floor reads the price inside
the primed pool, which is the price the loads then pay. The scan floor's
file fits in memory at `quick` and is served from the page cache after its
first walk, which is also what a store that fits in memory sees; at `full`
neither fits.

## The device's bytes

The quantity is the device's counter and not the process's `write_bytes`
from `/proc/self/io`, which counts pages the process dirtied: it charges a
whole folio re-dirtied after a sync where the device writes the blocks that
changed, it charges a page dropped dirty, which the device never sees, and
it leaves out the journal. The sync ahead of the load moves the load's rate
by no more than the sitting moves the shuffled load, which no sync reached
then
(`SUPDB_DEVBYTES_SYNC=after|both bench run --scale quick --reps 3 --passes
load --out DIR`, alternated, at `dba6b69`).

The device's bytes are two things in one count, and the row carries them
apart: what the process handed the kernel through its write calls across
the same window (`handed_bytes_per_byte`, `wchar` from `/proc/self/io`,
read between the two syncs that bound the device's count), and the rest
(`fs_bytes_per_byte`): the filesystem's own journal and metadata blocks,
less what the page cache folded, so `lmdb-nosync`, which rewrites pages
the device writes once, reads a remainder below zero. The bytes handed are
the store's files and the harness's own writes to the byte, every arm of
the quick roster, two loads each at ten thousand keys, held to the write
calls strace counts in the window (`strace -f -y -e
trace=write,pwrite64,writev,pwritev,pwritev2,syncfs` around `bench run
--scale quick --top 10000 --reps 1 --arms ARM --passes load`, at
`b4c81d4`). FASTER writes its log and index by libaio, which the
count does not see, so its arm has no split and its total is judged whole
(`engines::Features::write_calls`). Where the platform keeps no count of a
process's write calls, as macOS keeps none, no arm has the split, and a
row there carries the device's bytes alone
(`env::IoCounters::handed_bytes`). The remainder moves in the device's
own steps, whole 4 KiB blocks, with when the journal commits: on the hosted
runners every sample of every supdb arm's load differs from the others by
whole blocks, and the files' bytes are the same in both loads strace counts. The
bytes handed agree to the byte between reps for every arm and rung but six
supdb arms below three hundred thousand keys, which differ by one 91-byte
write of the store's manifest slot: the store's upkeep thread writes it as
the load's `sync` ends, and it falls inside the window in some reps and
after it in others (`bench run --scale quick --reps 3 --passes load`, at
`b4c81d4`).

## A bounded row's divided passes

The base is ten and not more because a
divided pass has to outlast the engine's own adaptation: a controller
that reads its faults to choose a form needs the pass long enough to
choose. A divided pass is a different pass where its first operation
builds what the rest reuse, so a bounded row's divided passes are read
beside an undivided rung of the same size before a trailing cell is
called the engine's, and the engine's anonymous memory is read by phase
first, since under the bound it is page cache the store does not have.

### The first commit of a mix

A divided pass is a different pass, too, where its first commit pays for
what the passes before it wrote. A sync asks the device to flush its write
cache, and a flush covers every byte the device took since the last one,
whoever wrote it. On this host a sync that follows megabytes written back
with no flush asked takes 0.7 ms for each of them, 12 ms after 16 MB, 35
after 48 and 100 after 145, in sixteen rounds of sixteen half a second
after the write, in three of four at seven and a half seconds and in none
of twenty at twenty seconds or more, the guest having flushed nothing
between: the host writes them out by itself, at a moment the guest does not
see (`python3 scripts/flushprobe.py DIR 145 7.5 12`, and the same at 16 and
48 megabytes and at waits of 0.5, 2, 12, 20 and 40 seconds, twice, at
`616682e8`). The default arm's last form builds at ten million keys leave
98 to 146 MB written so, seven seconds before B, the first mix that writes,
and B at a tenth of its operations is 0.10 to 0.17 s. B's first commit took
0.8 to 2.2 ms in eleven reps of twelve and 97 ms in the twelfth, which read
0.65 million operations a second beside the others' 0.98 to 1.57
(`SUPDB_MIX_KINDS=1 bench ab --arms supdb,lmdb-nordahead --size 10000000
--bound 1342177280 --passes read,read-threaded,scan,scan-threaded,mixes
--reps 3 --ops-div 10`, four times, at `f3380150`, whose `commit_first_us`
is that commit's time); under `strace -f -T` at `5488cd3c`, both arms the
default, it took 60 to 96 ms in five passes of six, the calls of the fast
pass and the slow ones the same and the device's flush time across the sync
equal to the sync's. With the store's filesystem synced once a second
beside the run (`sync -f`), no rep of thirty read under 0.96 million a
second, at `f3380150` and at `5fea7c09` and `5488cd3c`, whose B is then one
cell: 1.03 to 1.54 million a second in twelve reps of the one and 0.96 to
1.47 in twelve of the other, the two binaries by turns in two sittings and
both orders, with LMDB's own B beside them at 0.35 to 0.44 and 0.25 to
0.39. So a bounded row's cell for a mix that writes is read by its reps,
and each rep by its first commit, before its median, and two rows are not
compared in such a cell at all, since the host decides which reps pay it.
What it pays is the engine's, since the engine's builds left the bytes, and
it is the price of the first commit after a wave of builds, which a mix of
a sixth of a second states as a third of itself.

### The p99 of a read

A divided read pass's p99 is its first touches, where the arm reads
through a mapping. The reading thread of the held arm's pass takes about
5,730 minor faults at three million keys under 1.25 GiB whatever its
count of reads, and FASTER's none: 1.9% of the divided pass's 300,000
reads and 0.19% of a whole pass's three million. Divided, its p99 reads
2.6 to 3.5 µs beside FASTER's 0.83 to 0.96; whole, 0.83 to 0.96 beside
0.83 to 0.92 (`SUPDB_READ_TAIL=1 bench ab --arms supdb-heldpart,faster
--size 3000000 --bound 1342177280 --passes read --reps 3 --ops-div 10`,
and `--ops-div 1`, each twice, at `ee598891`, whose `readtail` line is
the pass's percentiles and its thread's faults). So a bounded row's read
p99 is read beside the pass's faults as a share of its reads before it
is called the read path's.

## The memory a bound has to hold

What
sets the bound a row can run under is the process's anonymous memory at
the lag sweep's full rewrite, not the engine's live bytes, and three
things hold that. The engine maps its memtables' blocks from the kernel
itself, so a dropped table gives them back. The roster's budgeted cache is
the one held to its budget by capacity (`supdb-cache256tofit`); the arm
whose budget counts contents (`supdb-cache256`) keeps it only where a scan
builds a block, so the full rewrite's forms are shed into the allocator's
free lists, and it stays for the pairing that prices the difference. And
what a trim cannot return of the allocator's fragments is a process's, so
a bounded run gives each arm's rep a process of its own
(`Plan::fresh_process`; `--fresh-process` and `--one-process` set it at
any scale): `run` spawns its own binary again for the pass, inside the
group it entered, hands it the plan and reads the pass's quantities
back.

## The minimum pass

Every timed pass lasts at least a tenth of a second (`run::MIN_PASS_SECS`).
A pass's count of operations is its rung's -- a read a key, a sixth of the
keys a mix (`run::mix_ops_of`), `size` scans a thread -- and at the engines' rates
that is milliseconds at the small rungs and tens of them at the top: in the
hosted row `20261204T190351Z-f22b2fc`, by the count over the rate, 1,554 of
its 1,792 rate cells were passes under a tenth of a second, and supdb's
`mix100s-B` at 300,000 keys lasted 20 ms. One stall of the host is then most
of a pass, and a rep at a fraction of the rate: that cell's five reps read
2.5M, 0.25M, 2.4M, 2.6M and 2.7M ops/s.

A tenth of a second is where the banked rows stop gaining from length. Over
the 107 quick rows banked before the minimum, each cell's slowest rep over
its median, binned by how long the pass lasted, reads at the ninety-ninth
percentile 3.2-4.5x for passes under ten milliseconds, 2.3-3.4x between ten
and a hundred, and 1.7-2.1x from a tenth of a second to ten seconds; at the
ninetieth, 1.6-1.8x, 1.5-1.6x and 1.35-1.46x (`python3
scripts/pass_length.py length` over the rows banked at `6889cc8e`). Past a
tenth what separates a cell's reps is the host's speed over the sitting,
which no length of pass takes away, and every tenth of a second more is
paid by every pass of every arm (below).

### Its cost

Each scale's time has the minimum a timed pass lasts in it, and the minimum
is paid where a pass is short: at the small rungs, by the fastest arms. By
the count over the rate of a hosted row (`python3 scripts/pass_length.py
cost runs/quick/20261204T190351Z-f22b2fc.json`), a quick rep's timed phases
summed over arms and rungs are 168 s, and the minimum adds 132 s to them;
the loads' and the appends' builds made again add their opens and primes
beside that, untimed. A quick row of five reps is then some eleven minutes
longer than its 33-50 on a hosted leg (`perf-record`).
A `full` row pays the same at its rungs to 300,000 keys and little above,
where its passes already last longer than the minimum. An `ooc` row's
passes are tens of seconds at its divided counts, and the minimum reaches
almost none of them.

### The limit on a mix, counted

A run may set the most a mix makes its operations for (`bench run
--pass-limit SECS`, `cut`), for an arm whose mixes would otherwise run for
hours: the first version's, whose every read after a write takes a
checkpoint of the store, runs one threaded mix at three hundred thousand
keys for over an hour. The limit is one for every arm of the run and read
at the same points of the same loops, the mixes and the threaded mixes,
every hundredth operation a thread from the pass's own start; a mix past
it stops there, and its cell is the operations it made over the seconds
it ran. Each pass it cut is printed as it ends (`passcut`) and named in
the row with its operations, its count and its seconds (`Row::cut`), and
the row records the limit (`Row::pass_limit_secs`), goes under
`<out>/limited/<scale>/`, and fails the gate, since a mix that stopped is
not the series' mix. A store's builds, the bursts and the rewrite beside
the reads have no limit, since their length is their store or their
definition. Where no limit is set the loops are compiled without the
check (`run::mix_in`'s `CUT`), so a row of the series pays nothing for
it. With it, the loops' own instructions over the first family and the
threaded mixes at ten thousand keys were 64.0 and 60.0 an operation
without the check and 69.2 and 63.6 with it, and the whole region of the
two loops and what they call 5.9 an operation more of about 1,965,
the clock's reads included (`valgrind --tool=callgrind
--collect-atstart=no --toggle-collect='supdb_bench::run::ycsb_in*'
--toggle-collect='supdb_bench::run::threaded_mix_in*'` around `bench run
--scale quick --top 10000 --bottom 10000 --reps 1 --min-pass-ms 1 --passes
load,mixes,mixes-threaded --arms supdb --one-process`, with
`--pass-limit 1000` and without, at `18fc1f5`). Timed, the same binary
alternated with the check on and a limit no mix reaches against it off,
three rounds in each of two sittings of opposite orders, the mixes' and
the threaded mixes' cells read 1.019x with the check, the median of 376
cells' medians over their six rounds, beside the loads, which no check
reaches, at 1.026x: no effect past the sittings' own lean
(`alternate.py run BIN BIN OUT --rounds 3 --first base|head --head-args
'--pass-limit 1000' -- run --scale quick --reps 1 --passes
load,mixes,mixes-scrambled,mixes-threaded --arms
supdb,supdb-heldnoframes,lmdb,faster`, at `18fc1f5`; six rounds are too few
for `alternate.py read`'s family's interval).

## The gates

### What the series' gate can see

Its
intervals are a few reps' ranges and its history is other runs: gated
against the ten rows before it, the median banked quick row had a seventh
of its engine cells below 0.9 of their window's median, after the row's
comparators' factor was taken out, from a fiftieth to more than half
across the 65 rows of the three largest classes (`python3
bench/scripts/window_spread.py quick`, at `a54478a`).

Replayed over the series, each row against only its last rows, of the 46
quick rows with ten before them a comparator, code no engine change
touches, read below every one of its last three rows in 20, of its last
five in 9 and of its last ten in 7 (`python3 scripts/band_depth.py`, at
`0a502e0`). A kill fails the row at any depth.

### An engine cell held to the comparators' lean

Over nine hosted pairings of
changes that put nothing on a scan's path, one suite at both commits of
each, the lean holds 94 of the 191 engine cells they read worse, 13 of 14
at `f23802e3` and 19 of 22 at `49354915`, and leaves cells at 0.938x to
0.996x, scans most of them, that no comparator of their slice leaned as
far: a build of one engine source whose binary differs is not all a lean
of the sitting (the `quick` jobs of `ci` runs 50611546921, 50623135966,
50601595819, 50607758747, 50634741154, 50614905598, 50663268810,
50677604973 and 50698999131, at `f23802e3`, `6c069e71`, `8e864f77`,
`9727c985` twice, `c7a787d9`, `49354915`, `4e3907cf` and `f5a0cb93`, their
tables read with the lean as `alternate.py read --suites same` takes
it). The red input pairs such builds (below).

### The arm after a redefined comparator

With
RocksDB's arm redefined, `supdb-settle`'s ordered load at three
hundred thousand keys read 0.62x in the slice that runs it after
`rocksdb-tuned`, forty rounds, where the four other arms on the same load
path in that slice read 0.98-1.00x (the `quick` job of `ci` run
48640187922, at `8684b536`), and alone it read 1.02x with 0.62 far outside
its interval (`alternate.py run BASE HEAD OUT --first base|head --rounds 20
-- run --scale quick --reps 1 --top 300000 --bottom 300000 --arms
supdb-settle`, both orders, at `6f5c131b` against `283d193e`).

## The prices, counted

The counts behind each of `DESIGN.md`'s [acceptable
losses](DESIGN.md#acceptable-losses).

- **Disk bytes.** The device's bytes, the bytes handed and the remainder,
  and the bytes on disk are a price the design pays for its rates, so
  every row carries them and the gate shows them and judges them by
  nothing, whichever way they move (`gate::judged_by_nothing`), neither
  by the controls nor by the window. A change that writes more is read in
  the row and the pairing, where a person weighs it against what it
  bought. The figures show the bytes on disk as measured. A segment keeps
  its key section, its ordered index and its filter beside the records,
  and out of core the compact form's files stand beside the raw ones:
  that is the price of the reads those structures serve.
- **The last sync's commits under one barrier a sync.** A run's markers
  each name the extent the last returned sync of its file covered, so the
  claim reaches the device with the next sync's data, and an open refuses
  a run wherever a later marker names more than its walk reads. The
  commits of the very last sync before a crash are named by nothing
  durable yet: damage among them reads as a torn tail, the store opening
  at the last commit the walk reads whole. What it buys is the durable
  ordered load's second sync. The claim written after the sync returns
  and synced again would close it, at a price two sittings do not
  resolve: under `Always`, 2,000 commits of a hundred keys with the
  second sync against one, the ordered load read 0.93x-1.06x of its own
  time and the shuffled load, which takes no run and so makes no second
  sync, read 0.95x-1.14x, three alternated runs of each in each sitting
  (`cargo run --release --example second_sync -- 2000 9 ordered`, and
  `shuffled`, at 243d2b08, beside the example's build at 786db0ad). The
  ordered pairing stands inside the control's lean in both.
- **The durable ordered load's drain.** supdb's `sync` drains: the run's
  trailer, ordered index and landing are made before it answers, a share
  of the load's time at the small rungs. What it buys is the read passes
  after it, which answer from a routed segment, and the segment itself
  -- the trailer's write and the head's copies, the ordered index, the
  landing -- is what they are paid in.
- **The long keys' fence search.** A state whose fences are past a word
  is searched by its fences' bytes, two pointers and a compare from the
  first byte a step. What it buys is the short keys' read. A search that
  compared the bytes every fence shares once and then words, with the
  bytes past a word only where two tied, read 50.7 instructions fewer a
  read and a count over twenty partitions of keys behind a namespace of
  48 bytes (`sh scripts/cost.sh a54478a work_long` at `fc6ab68`, which has
  the search); paired against the byte search over the suite's long keys
  at three million (`sh bench/scripts/pair.sh supdb supdb-fencebytes
  3000000 --keys long --passes load,read,read-threaded,scan,scan-threaded
  --reps 4`, at `8cac4d3`), its point read read 1.04x and 1.07x in the two
  sittings, with the ordered load, which no search reaches, leaning the
  same way by as much, and the threaded reads and the scans with no
  direction. And every form of it -- the search inline in the read, out
  of its line, cold or not -- moved the sixteen-byte keys' read, whose
  fences are words and never take it, by an instruction an operation
  (`Reader::read_sources` in `cost`'s `work`), by how the compiler gave
  the read its registers.
- **The door's look at a long name.** A partition's name carries its
  fences in hex, so a store whose neighbouring keys agree past forty
  bytes or so makes names longer than the 200 bytes the engine hands a
  directory as they are, and the door gives such a file a short name of
  its own (`vault::fitted`). From the first such name in a process, every
  call through the door, for every store of it, adds a compare of the
  path's length to its one load, and looks at the name only where the
  whole path is longer than a name may be; where no store under a cipher
  or in one file is open, every lookup of one is still answered on the
  load. Counted on the writer's thread over the suite's round of 300,000
  operations on sixteen-byte keys, with a store of the long keys opened
  beside it first, the door's look out of its line is no instruction over
  the round, where taking every path apart into its directory and its
  name is 426, and the lookups' 282 are 88 (`sh scripts/cost.sh a54478a
  work_beside`, at `3e1f24b`). What it buys: names of any length a fence
  can make, in a directory that takes 255 bytes.
- **The log's page headers.** Every 4 KB page of a log file begins with
  sixteen bytes naming the sequence below which every commit was synced,
  and a commit's write raises the header of the page it begins in, in the
  same write, where the header names less; a commit hands the file its
  frames and those headers as slices and keeps the page it ends in, so
  that the next write can ride from the page's start. What it buys:
  damage to a commit a sync covered is refused at the open, where without
  the headers it would read as a torn tail and the open would drop that
  commit and every one after it; the last synced commit alone still reads
  as a tear. Counted against the log without the headers
  (`valgrind --tool=callgrind` over the commit probe of
  `release/findings/wal-pages/commitprobe` at `ee0ae5fc`, `Db::log_commit`
  inclusive, the engine at `b3a043dc` and `ee0ae5fc`), a synced commit of
  one 128-byte record pays 676 instructions against 432 (`probe DIR vda
  128 1 3000`), and one of sixteen 1,578 against 1,612 (`128 16 500`);
  against the engine without the pages (`COST_BASE=40c70e4d sh
  scripts/check.sh cost` at `ee0ae5fc`) the commit probes read 0.16 an
  operation lower, the round of mixed work 3.74 higher and the landing
  10.40, the ride and the kept page. An open pays at its replay, which
  walks the mapped file where it lies and steps over the headers: the
  bookkeeping of which frame lies whole in its page and which crosses one
  is 32 instructions a replayed record, 222.9M instructions against
  214.7M for the open of a store killed over a shuffled load of three
  hundred thousand keys, and the same time, 102-108 ms against 99-105 in
  the middle four of six alternated runs each (`bench ab --arms supdb,lmdb
  --size 300000 --passes recover --reps 3`, the suite at `b3a043dc`
  against `3001060f`, and `valgrind --tool=callgrind` toggled on
  `<supdb::db::Db>::open`; `release/findings/recover-open.md` at
  `3001060f`). Under a cipher the open reads each record from around the
  headers into the buffer it is opened in, and walks what the records
  open to: 319.3M instructions against 312.5M with the library's copy
  taken out of both, and the same time, 112-115 ms against 110-123 in four
  alternated runs each (`bench ab --arms supdb-ingestcipher,supdb-ingest
  --size 300000 --passes recover --reps 3`, the suite at `b3a043dc`
  against `4485d54e`; the same file at `4485d54e`). No pairing resolves
  the price in time, the loads, reads and mixes alternated against the log
  without the headers and against the header written in a write of its
  own, nor in the device's bytes (`release/findings/wal-pages.md` at
  `1c46db23`). On disk the headers are sixteen bytes of every 4,096 of a
  log file, which a store under a cipher shows after its ordered load,
  since its load goes through the log and the log stands when the load
  ends: its bytes on disk per byte stored read 2.489 against 2.486 at ten
  thousand keys and 2.469 against 2.465 at three hundred thousand, the
  segment and its ordered index byte for byte the same
  (`bench/examples/store_size.rs SIZE supdb-ingestcipher,supdb-cipher`, at
  `b3a043dc` and at `4485d54e`).
- **The checks of a write's length and a scan's limit.** Counted by
  function against `b3a043dc`, a tree without them (`sh scripts/cost.sh
  b3a043dc` at `4485d54e`), every probe reads fewer instructions an
  operation (4 fewer on a durable load, 74 on a point read, 357 on a
  scan) but the shared table's point reads, and inside those totals three
  checks are paid. The bound on a key's and a value's length, tested at
  every write: 3.3 an operation of a batch (`batch_fits`) and 2 of a
  single write, for the refusal of a key that would be stored as another
  key and of a value that would cut the log. The scans' limit counted in
  keys that hold a value and a page's answer of where the next begins: 7
  an operation of the mixed round in `Reader::scan` and 7 in
  `Reader::emit_unsealed`. And the shared table's copy under its record's
  lock (`Options::shared_writers`), made of atomic accesses so that a
  read beside a writer is no data race: 24 instructions a point read of a
  hundred-byte value and 34 of values of mixed lengths, the one total
  that rose, with the update level.
- **The cold point read at ten thousand keys.** The held arm's cold get
  pays three dependent loads where FASTER's pays two (`read-cold`,
  above). The live table is the write buffer every read consults before
  the files, and a partition is its file as written, the slot table and
  the records two regions of it mapped and read where they lie, nothing
  built at its open and the same bytes the browser's reader reads; a
  store that keeps one index over everything in memory lays one level
  fewer. What it buys is an open that builds nothing and one format for
  every reader.
- **The cold open's bytes under the key check.** The default checks the
  key sections at the open: a record lies inline in its key section, so
  the section is most of the store, and the open reads all of it, where
  an open checked at first read reads the ordered indexes' bytes (about
  eight a key, checked at every open) and the sections' headers. What the
  price buys is the reads after it. Checked at first read, a store's
  first reads ask for each key-section piece they meet and hash it, and
  its time to warm, the open to the settle that has verified every piece
  and returned the segments to the plain mapping, is longer than the open
  that read everything at once; the warm rate after the return is the
  same. Paired in two sittings, the arms' order flipped, at three and ten
  million keys, ordered and shuffled, cold, the open checked at the open
  read 455-462 MB in 181-280 ms at three million against 28-29 MB in
  23-32 ms, and 1.51-1.57 GB in 759-993 ms at ten million against 89-91
  MB in 59-84 ms; the first thousand point reads after it took 0.6-1.2 ms
  at three million and 0.8-1.3 at ten million against 190-232 ms (one of
  eight 583) and 234-313 ms, and the time to warm 0.33-0.49 s against
  0.52-0.60 s (one of eight 0.95), and 1.38-1.83 s against 1.88-2.26 s
  (`RESTART_SHUFFLED=0|1 cargo run --release --example restart -- DIR
  SIZE 4 supdb:open supdb:first`, and the arms the other way, at
  `94af66bb`). The open checks its segments on a thread a core since, which
  took the cold open at three million keys to two thirds
  (`docs/measurements.md`, "An open reads its segments on every core"). An open checked at first read is the store's for a restart
  whose reads are few or late, and the default is the one whose reads
  come first.
- **The replay's length.** The seal threshold grows with the store's data
  (`Reader::seal_threshold`), and with it the table and the log a killed
  store's open replays. That growth is the price of two levels: a merge of
  level-0 pieces rewrites the partitions they reach, so a seal that stayed
  one size as the partitions grew would rewrite more of the store for each
  byte it took, and the threshold in step with the store is what holds the
  bytes written a byte stored to a bound. It holds it while the table can
  grow: a table is full at 1 GiB of records (`recs_bound`) or at the room
  its process has left (`Options::room_top`), and past the store that fills
  one the bytes written rise with the store again (`ROADMAP.md`). The recoveries at
  thirty million keys, after the ordered load and after the shuffled one,
  are the rows that read what the price is.
- **The durable shuffled recovery's two syncs.** Under
  `SyncPolicy::Always` an open returns with what it replayed durable: the
  frames a dead process left are read back out of the page cache, a
  handle of the opened store reads them as committed, and so the open
  fdatasyncs each log file it replayed a frame of and fsyncs the
  directory that names them before it returns. The ordered recovery makes
  both syncs already, where it takes its run, and a buffered arm's open
  makes neither: its policy promises a commit at a sync, and what its open
  replayed is promised there. Counted at the call, the durable arm's
  sixteen opens of `strace -f -c -e trace=fsync,fdatasync bench ab --arms
  supdb,supdb --size 10000 --passes recover --reps 3` make 336
  fdatasyncs and 112 fsyncs at `8b555395` and 328 and 104 with `src/` as
  of `f0b9bbb6`, the commit before: one of each more for each of the
  eight shuffled opens, on a file its commits had synced already. What it
  buys: no reader of a store opened under `Always` reads a commit a power
  cut can still take.
- **The held log's scan after a lent burst.** The held arm lends a
  burst of its own writer's to the upkeep thread and never files it by a
  commit (`Options::held_bursts_lend`), so the scan pass straight after a
  burst pays for the block forms the burst did not file. What it buys is
  the burst at the writer's rate: the pass walks as many entries as the
  store holds from uniform starts, so it meets 1-1/e of whatever the one
  upkeep thread has not filed when it begins, and level would take the
  burst slowed to the thread's filing rate. Filed by its commits instead
  (`supdb-heldfiles`), the sweep's weighted time at three hundred
  thousand keys reads 1.34x and 1.48x of the lent arm's in the two orders
  (`bench/scripts/pair.sh supdb-heldnoframes supdb-heldfiles 300000
  --passes load,lag --reps 4`, at `ac33a8c`).
- **The bounded held arm's shuffled load.** `supdb-heldpart` partitions at
  the flush, and the flush is most of its shuffled load under a bound.
  What it buys is the scans a smaller bound leaves (`Scale`).
- **The bounded full rewrite's pace.** Where the store is many times its
  bound, the full rewrite's burst runs at the merges' pace. A seal leaves
  a piece in every partition, and a piece standing is a file the kernel
  holds and a segment the heap holds, which no table's share of the bound
  makes room for: a writer that outruns its merges takes the bound in
  pieces. So once the pieces standing cost more than one table's share,
  the writer waits for a merge's landing, or for the plan a landing is
  owed, before it hands another seal (`Db::pieces_over`), parked holding
  no state. The price is the burst's wall time. At thirty million keys
  under 332 MiB, a store of ten times its bound, the full rewrite's burst
  takes 430 s, 26 of them the writer's CPU, with 254 waits of 265 s
  between them and at most 3,122 pieces standing (`SUPDB_MERGE_TRACE=1
  SUPDB_LAG_MARK=1 SUPDB_LAG_COUNTERS=1 sh bench/scripts/ooc.sh 348127232
  --arms supdb --top 30000000 --bottom 30000000 --reps 1 --ops-div 100
  --passes load,lag`, at `3164b391`). The loads ahead of it in that run,
  the ordered and the shuffled, take 26 and 74 s. What it buys is the
  pass: at `80ca119` the same command is killed by the bound in the
  shuffled load.
