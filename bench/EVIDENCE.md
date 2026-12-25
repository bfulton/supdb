# The evidence behind the method

[`DESIGN.md`](DESIGN.md) says how the suite measures. This file holds the
measurements its choices rest on, each with the command that makes it and
the commit it was made at. [`ARMS.md`](ARMS.md) has the ones behind an arm's
settings. "Alternated" is two binaries or two settings run by turns.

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
0.37x-0.80x, run mix E with adjacent hot keys at 4.6x-4.8x, 2.0x-5.2x and 0.67x-0.76x, and scan
level at the first and 0.70x-0.89x above it (`bench/scripts/pair.sh
rocksdb-tuned-nosync rocksdb-tuned-nosync-smallbuffers SIZE --passes
load,read,read-threaded,scan,mixes,beside`, `--reps 5`, `5` and `3`, at
`90c9c0a5c`).

**Level 0 and the level sizes**, of the arms of small buffers. At three million
keys, ordered and shuffled loads of both arms, six rounds a sitting, eight files
over four read 1.06x-1.33x on six of the eight cells by most rounds and level on
the durable ordered load. Level sizes are RocksDB's defaults, held in the same
runs against sizes scaled to the buffer (`SUPDB_ROCKS_L0=8` and
`SUPDB_ROCKS_LEVELS=1` against none, `bench run --scale quick --top 3000000
--bottom 3000000 --reps 1 --passes load --arms
rocksdb-tuned,rocksdb-tuned-nosync`, the options rotated within each round, at
`b5213446`). Two buffers merged at a flush, where RocksDB merges one, read the
durable shuffled load faster by most rounds of both sittings and the buffered
one slower by most of both, so the arm merges one (`SUPDB_ROCKS_MERGE=2` against
none, the same command, at `d73932bc`). Level 0's slowdown and stop keep
RocksDB's distance from the trigger, sixteen and thirty-two files past it: at 20
and 36 over a trigger of eight, the buffered shuffled load meets the slowdown in
two runs of six (`shuffled_stalls_l0_delays` 1, the same command, at
`26e8d67a`). Level 0 at eight files beside RocksDB's own buffers (`l0eight`)
reads level or slower on the durable loads at three million keys, 0.93x-0.98x,
and level on the buffered, so the tuned arm keeps four (`bench/scripts/pair.sh
rocksdb-tuned rocksdb-tuned-l0eight 3000000 --passes
load,read,read-threaded,scan,mixes`, at `92e93ad8`).

**The pin of level 0's index and filter blocks.** With it over without: at a
hundred thousand and a million keys, two sittings each, reads on three threads
1.22x-1.45x at the first and 1.18x-1.41x at the second, on two 1.09x-1.54x and
0.99x-1.23x, and mixes B, C and D, with adjacent hot keys, 1.06x-1.22x at the
first. It costs at a million: scans 0.68x and 0.89x and mix A with adjacent hot
keys 0.86x and 0.87x (`bench/scripts/pair.sh rocksdb-tuned rocksdb-tuned-nopin
SIZE --passes load,read,read-threaded,scan,mixes`, `--reps 5` and `3`, at
`90c9c0a5c`). Both loads are level at a million keys, the ordered 1.00x [0.97,
1.04] and the shuffled 1.00x [0.98, 1.03], at 95% over the pairs
(`bench/scripts/pair.sh rocksdb-tuned rocksdb-tuned-nopin 1000000 --passes load
--reps 10 --pairs load`, two sittings with the arms swapped in the second, at
`cf6f8ed23`). The arm keeps it for the reads, and `rocksdb-tuned-nopin` is the
arm without it.

**Blocks of 16 KiB** over 4 KiB, at a hundred thousand and a million keys:
reads on two threads 1.03x-1.22x in every sitting, scans 0.95x-1.47x and
better in seven of eight, the durable shuffled load 0.94x and 0.95x at a
million and level at a hundred thousand, the other loads level
(`bench/scripts/pair.sh rocksdb-tuned rocksdb-tuned-block16k SIZE --passes
load,read,read-threaded,scan,mixes`, at `92e93ad8`). At ten and thirty
thousand keys, durable, blocks of 4 KiB over 16 scan 0.64x-0.89x and read
and load neither way (`bench/scripts/pair.sh rocksdb-tuned
rocksdb-tuned-block4k SIZE --passes load,read,read-threaded,scan --reps 5`,
at `d28ae0d1`). Under a bound of 1 GiB at ten million keys, blocks of 4 KiB
over 16 read points 1.36x-1.61x on one to three threads and scans 0.61x and
0.62x, the loads level or 1.1x (the same with `10000000 --bound 1073741824
--ops-div 10 --reps 2`, at `11082119`, where neither side [kept a retired
log](#recycled-logs-under-a-memory-limit)).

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
since its log is deleted before the kernel writes it back: with one kept a
load writes it, 2.02 bytes a byte against 1.00 at a hundred thousand keys
and 1.54 against 0.99 at a million, and its rates are 1.07x-1.11x in order
and 1.00x-1.08x shuffled at the first and 0.93x-1.01x and 0.97x-1.03x at the
second (`bench/scripts/pair.sh rocksdb-tuned-nosync
rocksdb-tuned-nosync-recycle1 SIZE --passes load`, `--reps 9` and `7`, at
`90c9c0a5c`).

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

**RocksDB's memtable kept.** `rocksdb-tuned-memtable` over `rocksdb-tuned`, and
the same of the buffered pair, whose `sync` is otherwise RocksDB's flush: the
two sittings of each cell, over one faster but for the open's time.

| durable | 10K | 100K | 300K | 1M |
|---|---|---|---|---|
| Ordered load | 1.70 1.63 | 1.11 1.20 | 1.36 1.25 | 0.88 0.98 |
| Shuffled load | 1.51 1.49 | 1.29 1.25 | 1.15 1.17 | 1.04 1.17 |
| Point reads | 1.90 1.85 | 1.27 1.35 | 1.21 1.14 | 0.96 1.03 |
| on three threads | 2.26 2.20 | 1.31 1.56 | 1.32 1.11 | 1.00 0.98 |
| Scans | 1.23 1.31 | 1.22 1.26 | 1.16 1.64 | 0.77 0.78 |
| on three threads | 1.49 1.33 | 1.07 1.24 | 1.36 1.11 | 1.01 0.97 |
| Mix A | 1.13 0.91 | 1.07 1.04 | 1.02 0.93 | 1.21 1.11 |
| Mix B | 1.52 1.39 | 1.19 1.22 | 1.16 1.04 | 1.05 1.13 |
| Mix C | 1.74 1.76 | 1.30 1.35 | 1.19 1.15 | 1.05 1.11 |
| Mix D | 1.02 0.99 | 1.28 1.38 | 1.44 1.38 | 1.26 1.25 |
| Mix E | 1.38 1.26 | 1.26 1.40 | 1.39 1.29 | 1.08 1.13 |
| Mix F | 1.14 1.03 | 1.28 1.16 | 1.27 1.02 | 1.08 1.23 |
| Open after a crash, shuffled, its time | 1.11 1.00 | 1.25 1.05 | 0.92 0.94 | 0.97 1.02 |

| buffered | 10K | 100K | 300K | 1M |
|---|---|---|---|---|
| Ordered load | 1.73 1.87 | 1.59 1.53 | 1.58 1.39 | 0.98 0.93 |
| Shuffled load | 1.62 1.61 | 1.30 1.28 | 1.22 1.22 | 1.05 1.09 |
| Point reads | 1.88 1.87 | 1.29 1.29 | 1.19 1.18 | 0.97 0.98 |
| on three threads | 2.15 2.40 | 1.84 1.65 | 1.26 1.21 | 1.10 0.88 |
| Scans | 1.09 1.33 | 1.15 1.30 | 0.90 1.20 | 1.10 1.08 |
| on three threads | 1.03 1.37 | 1.12 1.22 | 1.21 1.17 | 1.06 1.04 |
| Mix A | 0.82 1.06 | 1.10 1.04 | 0.91 0.89 | 1.03 0.97 |
| Mix B | 1.20 1.55 | 1.60 1.03 | 1.16 1.12 | 1.04 1.04 |
| Mix C | 1.31 2.38 | 1.54 1.01 | 1.19 1.08 | 1.00 0.99 |
| Mix D | 1.05 0.96 | 1.39 1.33 | 1.55 1.50 | 1.22 1.15 |
| Mix E | 1.49 1.55 | 1.24 1.24 | 1.36 1.39 | 1.08 1.10 |
| Mix F | 0.84 0.99 | 1.26 1.62 | 1.24 1.23 | 1.06 1.04 |
| Open after a crash, shuffled, its time | 1.09 0.97 | 1.02 1.14 | 0.98 0.94 | 0.94 0.95 |

(`bench/scripts/pair.sh rocksdb-tuned rocksdb-tuned-memtable SIZE --passes
load,read,read-threaded,scan,scan-threaded,mixes-scrambled,recover`, `--reps
6` and 4 at a million, and the same of `rocksdb-tuned-nosync`, at
`75fc5592c`).

### Recycled logs under a memory limit

Under 1 GiB one log kept over none, two sittings each at three million keys
and at ten: `rocksdb-tuned` loads in order at 1.37x and 1.28x and at 1.36x
and 1.19x, and shuffled at 1.11x and 1.01x and at 1.01x and 1.09x;
`rocksdb-tuned-lz4` in order at 1.28x and 1.22x and at 1.29x and 1.38x, and
shuffled at 1.09x and 1.11x and at 1.02x and 1.08x. Mix F gains at each,
1.03x-1.23x, and no other mix loses in both sittings but C of the
uncompressed arm at three million keys, 0.97x and 0.95x
(`bench/scripts/pair.sh rocksdb-tuned-norecyclelog rocksdb-tuned SIZE
--bound 1073741824 --ops-div 10 --passes load,mixes-scrambled --reps 3`, and
the same of the two `-lz4` arms, at `6e347b181`). Four kept over none at ten
million under 1.25 GiB load in order at 1.37x and 1.30x and shuffled at
1.08x and 1.03x (`rocksdb-tuned rocksdb-tuned-recycle4`, `--reps 2`, at
`804436a97`), as one does.

## The store read through before the mixes and the bursts

FASTER runs no scans, so its first mix would follow its point reads where
every other arm's follows threaded scans that have pushed the store's index
out of the last-level cache. The read-through (`run::rewarm`) gives every arm
the state FASTER's mixes already begin in, reached by the arm's own reads.

It was priced at a hundred thousand keys by eight alternated pairs in both
orders (`SUPDB_REWARM=none` against `SUPDB_REWARM=mixes,scrambled,lag`,
`bench ab --arms supdb-heldnoframes,faster --size 100000 --reps 30`, at
`cdf0f3c`). The control is the cells before the first read-through.

| rate with the step over without | supdb-heldnoframes | FASTER |
|---|---|---|
| the control | 0.91-1.10x | 0.94-1.13x |
| C | 1.18-1.36x | 0.84-1.11x, median 1.01 |
| scrambled C | 1.22-1.48x | 0.93-1.16x, median 1.04 |
| B and scrambled B | 1.00-1.22x | 0.84-1.19x, as every mix |
| the lag bursts | level | 1.09-1.69x, faster in every pair |

So the step leaves FASTER's mixes as they were and makes its bursts faster,
and every arm's store is read through before both, by the rule that a phase
whose predecessor differs by arm begins from one state. The effect on C
resolves at thirty reps and not at ten: C is a pass of some 17 ms at this
size, and reads two speeds of the host by rep. The threaded mixes run on a
store loaded for them, and are not read through.

Under a bound the step is a trade between the mixes of a family, since what
the reads bring into the page cache something else leaves. For the raw form
alone at ten million keys under 1 GiB it takes C's major faults an operation
from 0.25 to 0.10 and A's from 0.056 to 0.034, and raises E's from 0.21 to
0.23 and the scrambled E's from 0.90 to 1.1 (`SUPDB_REWARM=none` against
unset, `bench ab --arms supdb-nozpages,supdb-nozpages --size 10000000 --bound
1073741824 --passes load,mixes,mixes-scrambled --ops-div 10 --reps 1`, at
`5488cd3c`).

## Cold reads

**The round.** A store warms under its own reads. Over 2,048 fresh keys at a
hundred thousand, every arm's cold get fell by a third to a half from its
first 128 gets to its last: the held arm's from 715 to 347 ns, FASTER's 486
to 233, LMDB's 1,370 to 867 and RocksDB's 3,377 to 1,751
(`bench/examples/cold_curve.rs`, at `33d3a8c`). So a round is 256 gets, and the
cell is many rounds. The churn walks each line twice, since one walk of twice
the cache does not displace what the reads before it reused.

**The premise.** Where the churn did not take, the cell would be the warm one
under another name. So the churned rounds must read slower than the
control's of the same index by a sign test, 23 of 32 or more
(`run::cold_premise_holds`). A failed attempt is taken again whole: the
control retaken alone, after the cold rounds, reads faster than they did and
passes a churn that did nothing. `tests/cold.rs` holds the check to refusing
one, and `the_churn_makes_memory_of_no_stores_cold` holds the churn to
evicting.

**A refusal can be the host's.** In about a fifth of the attempts at ten
thousand keys the reader's warm reads cost near memory's price throughout: a
chase of the harness's own memory beside each round read 90-113 ns a step,
where it read 36-55 in the other attempts. FASTER's first attempt failed most
often, 20 of 100 beside supdb's 11 and LMDB's 4 (`cold_sign
supdb,lmdb-nosync,faster 10000 100`, with `COLD_SIGN_CHASE=32768
COLD_SIGN_ROUNDS=1` for the chase, `bench/examples/cold_sign.rs`, at
`1cc5a1a`). So a refused cell is left out of its row, and only a cell refused
in every rep fails the row (`gate::every_rep_refused`).

**It moves no other cell.** The cells after it, the shuffled load and the lag
sweep, read 0.81-1.25x with it where the cells before it, which it cannot
reach, read 0.86-1.20x (`bench ab --arms supdb-heldnoframes,faster` and
`--arms supdb,lmdb --size 100000 --reps 6 --passes
load,read,read-threaded,scan,scan-threaded,mixes,scan-mixed,mixes-scrambled,lag`
against the same with `read-cold`, alternated in two sittings, at `4999261`).

**Against FASTER**, every arm of the roster in both orders (`pair.sh ARM
faster SIZE --passes
load,read,read-threaded,scan,scan-threaded,mixes,scan-mixed,mixes-scrambled,read-cold
--reps 4`, at `4999261`). FASTER's rate over the arm's:

| arm | 10K keys | 100K | 300K |
|---|---|---|---|
| supdb-heldnoframes | 1.11, 1.13 | 1.01, 0.96 | 0.95, 0.94 |
| the other supdb arms | 1.05-1.23 | 0.93-1.02 | 0.92-1.03 |
| LMDB, with sync and without | 1.40-1.69 | 1.47-1.52 | 1.58-1.81 |
| RocksDB, with sync and without | 3.56-3.87 | 4.32-4.78 | 4.95-5.15 |

**The loss at ten thousand keys.** The held arm's cold get waits on three
dependent loads: the live table's slot (a quarter of the get's samples), then
in the partition behind it the slot (a fifth of that read's) and the record's
header (half). FASTER's waits on two, its hash bucket's entry and its record's
header, 36% and 46% of its samples (`SUPDB_LAG_MARK=1 perf record -e cpu-clock
-c 50000 -k CLOCK_MONOTONIC` over `bench ab --arms supdb-heldnoframes,faster
--size 10000 --reps 30` and the row's passes with `read-cold`, at `4999261`,
with a mark at each round's edges that was not kept). At this size the mixes'
updates leave a large share of the store in the live table. The loss is an
[acceptable one](DESIGN.md#acceptable-losses).

### No cell where the host names no last-level cache

The hosted macOS runner has three cores, one L2 of 12 MiB for the cluster,
and names no L3. Churns of one to sixty-four times the L2 held the premise in
six tries of fourteen, with no trend in the size, and the cold reads read
0.9-1.5x the control (the macOS test leg of `ci.yml`, at `8d91e36` and at a probe
taken out after it, `f47f680`). The control there is as dear as a cold
get, 789-1,728 ns: walking the core's own L2 already goes past the last cache
the host names.

## The page pool primed before each store

The first touch of a page the guest no longer backs is priced by the host. So
the runner touches and frees a fresh mapping of 512 bytes a key, between 16
and 512 MB, before every store opens. The load that follows then draws its
tables and page cache from pages the guest still backs, whichever arm ran
before it. A load at the full scale is gigabytes, which no prime covers. The
pass line prints the prime's microseconds a page.

## The device's bytes

The quantity is the device's counter and not the process's `write_bytes`
from `/proc/self/io`. That one charges a whole folio re-dirtied after a sync
where the device writes the blocks that changed, charges a page dropped
dirty, which the device never sees, and leaves out the journal. The sync
ahead of the load, which the count needs, moves the load's rate by no more
than the sitting moves the shuffled load
(`SUPDB_DEVBYTES_SYNC=after|both bench run --scale quick --reps 3 --passes
load --out DIR`, alternated, at `dba6b69`).

A row carries the count in two parts: the bytes the process handed the
kernel through its write calls (`handed_bytes_per_byte`), and the rest
(`fs_bytes_per_byte`), which is the filesystem's journal and metadata less
what the page cache folded. `lmdb-nosync` rewrites pages the device writes
once, so its rest is below zero.

- The bytes handed are exact: for every arm of the quick roster they equal
  the write calls strace counts in the window (`strace -f -y -e
  trace=write,pwrite64,writev,pwritev,pwritev2,syncfs` around `bench run
  --scale quick --top 10000 --reps 1 --arms ARM --passes load`, at
  `b4c81d4`).
- They agree to the byte between reps, but for one 91-byte write of a
  manifest slot that falls inside the window in some reps of six supdb arms
  below three hundred thousand keys (`bench run --scale quick --reps 3
  --passes load`, at `b4c81d4`). The rest moves by whole 4 KiB blocks, with
  when the journal commits.
- FASTER writes by libaio, which the count does not see, and macOS keeps no
  count. Neither has the split (`engines::Features::write_calls`,
  `env::IoCounters::handed_bytes`).

## A bounded row's divided passes

A pass is divided by ten times the store's size over its bound, and by no
more, because a controller that reads its faults needs a pass long enough to
choose a form once. It does not hold the engine's adaptation: two switches of
layout are at least a minute apart.

### The first commit of a mix

A sync asks the device to flush its write cache, and the flush covers every
byte the device took since the last one, whoever wrote it. On this host a
sync that follows 16, 48 or 145 MB written back with no flush takes 12, 35
or 100 ms. It did so in sixteen rounds of sixteen half a second after the
write, in three of four at seven and a half seconds, and in none of twenty
at twenty seconds or more (`python3 scripts/flushprobe.py DIR 145 7.5 12`,
and the same at 16 and 48 megabytes and at waits of 0.5, 2, 12, 20 and 40
seconds, twice, at `616682e8`).

At ten million keys the default arm's last form builds leave 98 to 146 MB
written so, seven seconds before B, the first mix that writes, whose divided
pass is 0.10 to 0.17 s. B's first commit took 0.8 to 2.2 ms in eleven reps of
twelve. In the twelfth it took 97 ms, and the rep read 0.65 million
operations a second beside the others' 0.98 to 1.57 (`SUPDB_MIX_KINDS=1 bench
ab --arms supdb,lmdb-nordahead --size 10000000 --bound 1342177280 --passes
read,read-threaded,scan,scan-threaded,mixes --reps 3 --ops-div 10`, four
times, at `f3380150`, whose `commit_first_us` is that commit's time). With the
store's filesystem synced once a second beside the run (`sync -f`), no rep of
thirty read under 0.96 million.

So a bounded cell for a mix that writes is read by its reps, each with its
first commit, and two rows are not compared in it. The price is the engine's,
since its builds left the bytes.

### The p99 of a read

A divided read pass's p99 is its first touches, where the arm reads through a
mapping. At three million keys under 1.25 GiB the held arm's reading thread
takes about 5,730 minor faults whatever its count of reads, and FASTER's
none. That is 1.9% of a divided pass's reads and 0.19% of a whole pass's. The
held arm's p99 reads 2.6 to 3.5 µs divided and 0.83 to 0.96 whole, beside
FASTER's 0.83 to 0.96 and 0.83 to 0.92 (`SUPDB_READ_TAIL=1 bench ab --arms
supdb-heldpart,faster --size 3000000 --bound 1342177280 --passes read --reps 3
--ops-div 10`, and `--ops-div 1`, each twice, at `ee598891`, whose `readtail`
line is the pass's percentiles and its thread's faults).

## The memory a bound has to hold

The least bound a row can run under is set by the process's anonymous memory
at the lag sweep's full rewrite, not by the engine's live bytes. Three things
hold that down:

- The engine maps its memtables' blocks from the kernel itself, so a dropped
  table gives them back.
- The roster's budgeted cache is the arm held to its budget by capacity
  (`supdb-cache256tofit`). `supdb-cache256` counts contents, and keeps its
  budget only where a scan builds a block.
- What a trim cannot return of the allocator's fragments is a process's, so a
  bounded run gives each arm's rep a process of its own
  (`Plan::fresh_process`; `--fresh-process` and `--one-process` set it at any
  scale).

## The minimum pass

[`DESIGN.md`](DESIGN.md#the-minimum-pass) has the rule. A pass's count of
operations follows its size, which at the small sizes is milliseconds of work,
and one stall of the host is then most of a pass.

A tenth is where rows stop gaining from length. Over the 107 quick rows
banked before the minimum, each cell's slowest rep over its median, by how
long the pass lasted (`python3 bench/scripts/pass_length.py length` over the
rows of `6889cc8e`):

| the pass lasted | 90th percentile | 99th percentile |
|---|---|---|
| under 10 ms | 1.6-1.8x | 3.2-4.5x |
| 10 to 100 ms | 1.5-1.6x | 2.3-3.4x |
| 0.1 to 10 s | 1.35-1.46x | 1.7-2.1x |

Past a tenth what separates a cell's reps is the host's speed over the
sitting, which no length takes away. This is about how well a pass repeats and
not about what it holds: a flush, a merge, a stall or a switch of layout that
comes every ten seconds is in hardly any pass of a tenth.

### Its cost

The minimum is paid where a pass is short: at the small sizes, by the fastest
arms. In a hosted quick row a rep's timed phases are 168 s summed over arms
and sizes, and the minimum adds 132 s, some eleven minutes for a row of five
reps (`python3 bench/scripts/pass_length.py cost
bench/runs/quick/20261204T190351Z-f22b2fc.json`). A `full` row pays the same up to
300,000 keys and little above, and an `ooc` row almost nothing.

### The two shapes of scan-mixed

`supdb-nocache` has no block cache, and at ten thousand keys its threaded scans
after the mixes read at one of two rates. What separates the reps is the sealed
segments not yet merged into the partitions (`pieces`) when the scans begin, in
60 reps of `SUPDB_MIX_COUNTERS=1 SUPDB_SCAN_COUNTERS=1 bench run --scale quick
--arms supdb-nocache --bottom 10000 --top 10000 --reps 60 --passes
load,mixes,scan-mixed`, at `6065181f`:

| segments beside the partitions | reps | M entries/s, two threads | three threads |
|---|---|---|---|
| none | 5 | 132-216 | 259-296 |
| one to three | 55 | 13-38 | 20-56 |

The table is no part of it: it holds at most 150 keys in every rep of either
kind.

### The limit on a mix, counted

A run may cap how long a mix makes its operations (`bench run --pass-limit
SECS`), for an arm whose mixes would otherwise run for hours: the first
version's, one threaded mix of which takes over an hour at three hundred
thousand keys. Every arm of the run has the same limit, read every hundredth
operation of a thread. A mix past it stops, and its cell is the operations it
made over the seconds it ran, named in the row (`Row::cut`). Such a row goes
under `<out>/limited/<scale>/` and fails the gate.

Where no limit is set the loops are compiled without the check
(`run::mix_in`'s `CUT`). With it, an operation of the two loops and what they
call is 5.9 instructions more, of about 1,965 (`valgrind --tool=callgrind
--collect-atstart=no --toggle-collect='supdb_bench::run::ycsb_in*'
--toggle-collect='supdb_bench::run::threaded_mix_in*'` around `bench run
--scale quick --top 10000 --bottom 10000 --reps 1 --min-pass-ms 1 --passes
load,mixes,mixes-threaded --arms supdb --one-process`, with `--pass-limit
1000` and without, at `18fc1f5`). Timed, the mixes read 1.019x with it beside
the loads, which it cannot reach, at 1.026x (`alternate.py run BIN BIN OUT
--rounds 3 --first base|head --head-args '--pass-limit 1000' -- run --scale
quick --reps 1 --passes load,mixes,mixes-scrambled,mixes-threaded --arms
supdb,supdb-heldnoframes,lmdb,faster`, at `18fc1f5`).

## A restart is a process of its own

`recover` opens the killed store in a process started for it (`bench
reopen`, [`DESIGN.md`](DESIGN.md#recovery)). In the pass's own process an
open pays for what that process has done before. LMDB clears three
megabytes at its open. In a new process they are a mapping of their own and
zero already, but glibc raises the size from which it maps to that of the
largest mapping a process has freed, so in one that has freed a larger they
come from its heap, to be cleared by hand or not by where in it they fall.

So what else a run held moved the reading. At a hundred thousand keys
LMDB's warm open, both its arms after both loads, read 0.66 ms in a run of
its two arms at that one size and 0.20 in a run of six arms from ten
thousand keys, medians of forty samples over two sittings, the samples
0.54-0.82 and 0.13-0.69 (`bench run --scale full --bottom 100000 --top
100000 --reps 5 --passes recover --arms lmdb,lmdb-nosync --out DIR`, and
`--bottom 10000 --arms lmdb,lmdb-nosync,rocksdb-tuned-nosync,supdb,supdb-ingest,supdb-heldnoframes`,
at `eee5b8bc`). With the size from which glibc maps held at a new process's
(`GLIBC_TUNABLES=glibc.malloc.mmap_threshold=131072`) the run of two arms
read 0.11-0.21 in sixty samples.

In a process of its own the open does not depend on what else the run holds.
The same two commands at the commit that brought `bench reopen` both read
0.15 ms, forty samples each from 0.09 to 0.24. supdb's warm opens read there
0.92 to 1.19 of what they read in the pass's process, by arm, load and size.
A first read costs more, since the new process has run none of the engine's
code: supdb's 1.3 to 2.5 times as much, LMDB's 0.9 to 1.4.

A cold open is of a copy of what the kill left. A copy of the store after its
warm open has recovered it leaves less to do: at `eee5b8bc`, which opened such
copies, RocksDB's cold open read 0.21 to 0.41 of what it reads with it, and
supdb's after an ordered load 0.55 to 0.68 (the command of six arms).

## The gates

### What the series' gate can see

Its intervals are a few reps' ranges, and its history is other runs. Gated
against the ten rows before it, the median banked quick row had a seventh of
its engine cells below 0.9 of their window's median after the comparators'
factor was taken out, from a fiftieth to more than half across 65 rows
(`python3 bench/scripts/window_spread.py quick`, over the rows of `a54478a`).

Depth is what tells a loss from that. Of the 46 quick rows with ten before
them, a comparator, which no engine change touches, read below every one of
the last three rows in 20, of the last five in 9 and of the last ten in 7
(`python3 bench/scripts/band_depth.py`, at `0a502e0`).

### An engine cell held to the comparators' lean

Nine hosted pairings of changes that put nothing on a scan's path read 191
engine cells worse. The comparators' lean accounts for 94 of them, and leaves
cells at 0.938x to 0.996x, scans most of them, that no comparator of their
slice leaned as far (the `quick` job of `ci.yml`, at `f23802e3`, `6c069e71`, `8e864f77`, `9727c985` twice,
`c7a787d9`, `49354915`, `4e3907cf` and `f5a0cb93`, read with `alternate.py read
--suites same`). So two builds of one engine source differ by more than the
sitting's lean.

### The arm after a redefined comparator

With RocksDB's arm redefined, `supdb-settle`'s ordered load at three hundred
thousand keys read 0.62x in the slice that runs it straight after
`rocksdb-tuned`, over forty rounds, where the four other arms on that load
path read 0.98-1.00x (the `quick` job of `ci.yml`, at `8684b536`).
Alone it read 1.02x (`alternate.py run BASE HEAD OUT --first base|head
--rounds 20 -- run --scale quick --reps 1 --top 300000 --bottom 300000 --arms
supdb-settle`, both orders, at `6f5c131b` against `283d193e`).

## The prices, counted

The counts behind `DESIGN.md`'s [acceptable
losses](DESIGN.md#acceptable-losses), which say what each buys.

- **The last sync's commits under one barrier a sync.** A run's marker names
  how far the last returned sync of its file reached, so that claim is on the
  device only with the next sync's data. Writing it after each sync and
  syncing again would close the gap, at a price two sittings do not resolve:
  under `Always`, 2,000 commits of a hundred keys read 0.93x-1.06x with the
  second sync, beside 0.95x-1.14x for the shuffled load, which makes none
  (`cargo run --release --example second_sync -- 2000 9 ordered`, and
  `shuffled`, at `243d2b08`, beside the example's build at `786db0ad`).
- **The long keys' fence search.** A search that compared the bytes every
  fence shares once, and then words, reads 50.7 instructions fewer a read and
  a count over twenty partitions of keys behind a namespace of 48 bytes (`sh
  scripts/cost.sh a54478a work_long` at `fc6ab68`, which has the search).
  Paired at three million long keys its point read read 1.04x and 1.07x, with
  the ordered load, which it cannot reach, leaning the same way by as much
  (`sh bench/scripts/pair.sh supdb supdb-fencebytes 3000000 --keys long
  --passes load,read,read-threaded,scan,scan-threaded --reps 4`, at
  `8cac4d3`). Every form of it cost the sixteen-byte keys' read, which never
  takes it, an instruction an operation.
- **The door's look at a long name.** A partition's name carries its fences
  in hex. Past 200 bytes the door gives the file a short name of its own
  (`vault::fitted`), and from then on every call through the door compares
  its path's length. Over 300,000 operations beside a store of long keys, the
  lookups are 88 instructions in all, and the look itself none (`sh
  scripts/cost.sh a54478a work_beside`, at `3e1f24b`).
- **The log's page headers.** Counted at `Db::log_commit`, a synced commit of
  one 128-byte record is 676 instructions against 432 without them (`probe DIR
  vda 128 1 3000`), and one of sixteen 1,578 against 1,612 (`128 16 500`;
  `valgrind --tool=callgrind` over the commit probe of
  `release/findings/wal-pages/commitprobe` at `ee0ae5fc`, the engine at
  `b3a043dc` and `ee0ae5fc`). An open's replay is 32 instructions more a
  record, and takes the same time: 102-108 ms against 99-105 at three hundred
  thousand keys (`bench ab --arms supdb,lmdb --size 300000 --passes recover
  --reps 3`, the suite at `b3a043dc` against `3001060f`;
  `release/findings/recover-open.md` at `3001060f`). Under a cipher it is
  319.3M instructions against 312.5M, and 112-115 ms against 110-123 (`bench ab
  --arms supdb-ingestcipher,supdb-ingest --size 300000 --passes recover --reps
  3`, the suite at `b3a043dc` against `4485d54e`; the same file at
  `4485d54e`). No pairing of loads, reads and mixes resolves the price in time
  or in the device's bytes (`release/findings/wal-pages.md` at `1c46db23`).
- **The checks of a write's length and a scan's limit.** The bound on a key's
  and a value's length is 3.3 instructions an operation of a batch and 2 of a
  single write. The scans' limit, counted in keys that hold a value, is 7 in
  `Reader::scan` and 7 in `Reader::emit_unsealed`. The shared table's copy
  under its record's lock (`Options::shared_writers`), made of atomic accesses
  so that a read beside a writer is no data race, is 24 a point read of a
  hundred-byte value and 34 of values of mixed lengths (`sh scripts/cost.sh
  b3a043dc` at `4485d54e`).
- **The cold open's bytes under the key check.** A record lies inline in its
  key section, so checking the sections at the open reads most of the store.
  Cold, in two sittings of both orders, ordered and shuffled
  (`RESTART_SHUFFLED=0|1 cargo run --release --example restart -- DIR SIZE 4
  supdb:open supdb:first`, and the arms the other way, at `94af66bb`):

  | | 3M keys, at the open | 3M, at first read | 10M, at the open | 10M, at first read |
  |---|---|---|---|---|
  | the open reads | 455-462 MB | 28-29 MB | 1.51-1.57 GB | 89-91 MB |
  | the open takes | 181-280 ms | 23-32 ms | 759-993 ms | 59-84 ms |
  | the first thousand reads | 0.6-1.2 ms | 190-232 ms | 0.8-1.3 ms | 234-313 ms |
  | the open to every piece checked | 0.33-0.49 s | 0.52-0.60 s | 1.38-1.83 s | 1.88-2.26 s |

  One of eight at three million read 583 ms and 0.95 s at first read. An open
  now checks its segments on several threads, which took the one checked at
  the open to two thirds at three million keys
  ([measured](../docs/measurements.md#an-open-checks-its-segments-on-up-to-eight-threads)).
- **The replay's length.** The threshold in step with the store holds the
  bytes written a byte stored to a bound while the table can grow. A table is
  full at 1 GiB of records (`recs_bound`) or at the room its process has left
  (`Options::room_top`), and past the store that fills one the bytes written
  rise with the store again.
- **The durable shuffled recovery's two syncs.** The sixteen opens of `strace
  -f -c -e trace=fsync,fdatasync bench ab --arms supdb,supdb --size 10000
  --passes recover --reps 3` make 336 fdatasyncs and 112 fsyncs at `8b555395`,
  and 328 and 104 with `src/` as of `f0b9bbb6`, the commit before: one of each
  more for each of the eight shuffled opens. An open that takes the log's word
  for what a sync covered makes neither over a store killed between two commits.
- **The held log's scan after a lent burst.** Filed by the burst's own commits
  instead (`supdb-heldfiles`), the sweep's weighted time at three hundred
  thousand keys reads 1.34x and 1.48x of the lent arm's in the two orders
  (`bench/scripts/pair.sh supdb-heldnoframes supdb-heldfiles 300000 --passes
  load,lag --reps 4`, at `ac33a8c`).
- **The bounded full rewrite's pace.** At thirty million keys under 332 MiB, a
  store of ten times its bound, the full rewrite's burst takes 430 s, 26 of
  them the writer's CPU, with 254 waits of 265 s between them and at most
  3,122 pieces standing (`SUPDB_MERGE_TRACE=1 SUPDB_LAG_MARK=1
  SUPDB_LAG_COUNTERS=1 sh bench/scripts/ooc.sh 348127232 --arms supdb --top
  30000000 --bottom 30000000 --reps 1 --ops-div 100 --passes load,lag`, at
  `3164b391`). At `80ca119` the same command is killed by the bound in the
  shuffled load.
