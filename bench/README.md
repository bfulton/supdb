# Running the benchmark suite

The suite measures supdb against LMDB, RocksDB and FASTER, and against its
own past. A run measures every arm over a ladder of store sizes and writes
one row of raw samples under `runs/`; medians, error bars and the machine
class are computed when the rows are read. [`DESIGN.md`](DESIGN.md) is the
specification.

## Running it

```sh
cargo supdev setup                               # from the repository's root: what the build needs, FASTER's sources among it
cd bench
cargo build --release                           # about ten minutes the first time, and 4.5 GB of disk
./target/release/bench run --scale quick        # more than an hour
./target/release/bench run --scale full --top 1000000  # hours, on a quiet machine
sh scripts/ooc.sh 1073741824                     # out of core under a 1 GiB bound; Linux
./target/release/bench run --resume runs/inflight/<utc>-<sha7>  # a cut run, taken up at its last whole rep
./target/release/bench long --size 10000000       # passes of ten minutes and more, a count a second (DESIGN.md, Long passes); hours
./target/release/bench long --row ROW --workloads ycsb1-A  # a cut sitting, taken up where it stopped
./target/release/bench long --show ROW --figures DIR  # a long row's tables, and its figures in DIR
./target/release/bench gate runs/quick/<row>.json # a row against the series
./target/release/bench figures --scale quick    # every figure, from runs/
./target/release/bench cells --scale quick      # every cell against each comparator, from runs/
./target/release/bench cells --fixed ROW...      # the default against the arms that fix its choices
./target/release/bench cells --encrypted ROW     # a row of the encrypted roster
./target/release/bench cells --beside ROW MINE   # one row's cells against another machine's
./target/release/bench readme --print ../README.md  # the README's results, from the rows it names
./target/release/bench machine                  # the host as a row records it
python3 scripts/charts.py ROW OUT                # a printable set of one row's durable and buffered arms; needs matplotlib
sh scripts/pair.sh A B SIZE [ab options]          # two arms paired, a sitting in each order
sh scripts/zram.sh -- pair.sh A B SIZE --bound BYTES --passes read  # the same in memory, for counts only; never a row
```

`quick` tops its ladder at 300 000 keys. `full` sizes its ladder to the
machine: a store of 1.5× its memory is its top, unless `--top` stops it lower.
On 16 GB that top is hundreds of millions of keys, and weeks. The committed full
rows stop at three million keys, in memory. A run says what it asks before it
starts: its largest store, the disk it needs beside what is free, and about how
long its timed passes take. A row lands at `runs/<scale>/<utc>-<sha7>.json`. The
rows CI measures on `main` all join the series, but for those
[`runs/left-out.txt`](runs/left-out.txt) names with a reason. A run
writes what it measures to `runs/inflight/` as it goes and composes its
row from that, so a run that was cut is resumed rather than repeated;
a bounded row with a pass the bound killed lands under `runs/killed/`
instead, with the kill named, and the command exits 137.

The rows counted here were run by the commands in their table. They are taken by
name, each whole on a machine of its own: `python3 scripts/final_rows.py --list`
prints them. The call that takes one checks the machine first, a filesystem
mounted `nobarrier` being refused, where no sync flushes the device's cache. It
starts the row apart from the shell, and is the call that says how it stands,
takes it up after a restart and reads `bench gate` at its end.

Build from `bench/`. Its `.cargo/config.toml` compiles every engine, the
Rust and the comparators' C and C++, to one machine level and one
code-generation policy, on x86-64 Linux with every engine but LMDB optimised
across its files at the link, and cargo reads that file from the directory
it runs in; a build that did not get it refuses to finish, and `bench`
refuses a host without the level. On x86-64 the level is x86-64-v3 with
PCLMUL.

`sh ../scripts/deps.sh` readies a host to build every arm but the encrypted
comparators, which want `sh ../scripts/deps.sh openssl` too. Two comparators
need more than a Rust toolchain: RocksDB's build loads libclang
(`sh scripts/libclang.sh` finds it, or installs it on a Debian-family host), and
FASTER's sources are fetched at the commit pinned in `vendor/faster/PIN` by
`sh scripts/faster.sh`. FASTER's arm is built on Linux x86-64 alone.

## What the README counts

The suite runs loads, point reads, scans, mixes of reads and updates, held
snapshots, and crash recovery, with durability matched
([`DESIGN.md`](DESIGN.md)).

<!-- printed: what was measured on -->

| The rows counted | |
|---|---|
| Machines | virtual machines of 4 CPUs (Intel Xeon @ 2.10GHz, Intel Xeon @ 2.30GHz and Intel Xeon @ 2.80GHz) and 16 GB of memory |
| Stores in memory | 10K to 3M keys, over 7 rounds, every engine in one process, interleaved |
| Stores under a memory limit of 1 or 1.25 GiB | 3M to 10M keys, over 3 rounds, each engine's round in a process of its own |
| Records | Keys are sixteen digits, numbered with no gap, and values are 100 bytes, 50% of them compressible |
| A commit | 1,000 new keys in the loads and 100 updates in the mixes |
| A pass | makes its count of operations and goes on until it has lasted 0.1 s, but for a burst of updates and a cold read, which end at their count, and an open and the first read after it, which are one event. Of the 1,846 rates and latencies with a pass's time recorded, half rest on a pass of Supdb's of 0.12 s or less, and the longest, in the shuffled load of 10M keys, takes 24 s |
| Mixes A to F | the proportions of [YCSB](https://github.com/brianfrankcooper/YCSB)'s workloads A to F. One family draws its keys as YCSB does; in the other the hot keys lie side by side, and D's are uniform. YCSB itself commits each write alone, and no row counted here holds that |

<!-- /printed -->

<!-- printed: what a cell is -->

A cell is one measure of one workload at one size against one competitor. It is counted once for each durability, each configuration of the competitor and each memory limit it ran under, so the 2,614 cells are 1,164 different ones. Another 5 have no verdict, a round of theirs being missing. Another 43 are of tail latencies with too few samples in a round to hold their quantile, and are in no count; Supdb is behind in 24 of them. Supdb wins a cell when it is more than 5% ahead on average and more than 5% behind in no round, and a mixed win is ahead on average with a round more than 5% behind. Losses mirror these, and the rest are level.

<!-- /printed -->

<!-- printed: what chance decides -->

How much of this is chance shows between two arms that do the same work: Supdb, and Supdb with its second layout off, in memory, where none is built. Of 345 rates and latencies between them the rule calls 21 won or lost and another 185 a mixed win or loss. The cells of an arm's round move together: taken a round at a time, one repetition at one size with all its rates at once, the first stands at 0.81x to 1.14x of the second. So a verdict rests on its rounds, and many cells that agree are not as many pieces of evidence.

<!-- /printed -->

<!-- printed: which Supdb the cells are of -->

| Supdb's arm | Cells | What it moves from the defaults |
|---|---|---|
| `supdb` | 1,539 | nothing: every commit is synced |
| `supdb-ingest` | 629 | each commit is written to the log and not synced (`SyncPolicy::EveryN`), and merging is left to the background threads (`Options::partition_on_flush` off) |
| `supdb-heldnoframes` | 250 | against FASTER in memory: nothing is durable until a `sync` (`SyncPolicy::Explicit`), merging is left to the background threads, and no log frames are built (`Options::held_frames` off, an option its documentation hides) |
| `supdb-heldpart` | 196 | against FASTER under a memory limit: nothing is durable until a `sync` (`SyncPolicy::Explicit`), and the log's frames are held in memory, those over `Options::wal_hold_bytes` written and not synced |

<!-- /printed -->

<!-- printed: the keys' shapes beside each other -->

What the keys' shape changes is counted over the 1,934 cells that rows of both kinds hold at the same commits, which are not the commits of the rows above. For 1,736 of them the two rows were taken on different processors, which is in the difference too. Supdb wins:

| Keys | RocksDB | LMDB | FASTER |
|---|---|---|---|
| Numbered | 78% | 74% | 33% |
| Random ids | 76% | 67% | 35% |

Where the store is about as large as its memory limit, the second layout is worth, as Supdb's rate over its own without it in the same rows:

| Keys | Point reads | Scans |
|---|---|---|
| Numbered | 12x (6.11 to 22) | 12x (7.16 to 23) |
| Random ids | 5.15x (2.88 to 10) | 8.37x (3.57 to 18) |

There Supdb's rate over the competitor's is, over numbered keys and over random ids:

| | LMDB | RocksDB | FASTER |
|---|---|---|---|
| Point reads | 6.8x and 2.8x | 29x and 13x | 14x and 8.1x |
| Scans of 100 entries | 4.3x and 3.0x | 26x and 18x | - |
| Mix C, all reads | 4.5x and 2.6x | 32x and 17x | 23x and 8.1x |
| Mix E, scans of 50 | 2.9x and 1.5x | 16x and 6.9x | - |

RocksDB was opened alike for both kinds of row, and not as in the rows above: with four write buffers of 128 MiB, which nothing flushed after a load, so in a small store its reads were of memory and its open after a crash replayed the whole load.

<!-- /printed -->

<!-- printed: what cache and compression change -->

With Supdb's block cache held to 256 MB, as RocksDB's is, it wins 237 of 294 durable rates and latencies against RocksDB in memory, and 237 of them as it opens. Under a memory limit it wins 198 of 304 cells against RocksDB uncompressed (its default, Snappy, is not linked here), and 182 of 304 against RocksDB with LZ4 at every level.

<!-- /printed -->

<!-- printed: RocksDB as each row opened it -->

<!-- /printed -->

<!-- printed: the comparators no row holds -->

RocksDB in these rows has write buffers of 0.5 to 32 MB, sized to the store, and blocks of 4 KiB. The suite also runs RocksDB's PlainTable, LMDB's writable map where commits are not synced and RocksDB with its own write buffers of 64 MiB, its guide's blocks of 16 KiB and a cache of a third of the memory, which these rows are too old to hold. Nor do they hold the HyperClockCache, the `bytes_per_sync` and the recycled log it now opens RocksDB with. Today's settings read faster on several threads and load in random order slower ([each](ARMS.md#rocksdbs-settings)). The time of a point read on one thread holds two reads of the clock in these rows, for every engine, which brings their rates closer together than they are. The suite now times each read in a pass of its own ([how](DESIGN.md#workloads)). RocksDB in the rows in memory here writes its memory tables to files at the end of a load. One that keeps them, as nothing asks it to flush, loads and reads small stores faster, and is what the suite now counts there ([each](EVIDENCE.md#rocksdbs-settings-paired)). RocksDB in the rows under a memory limit here writes each log to a new file. Over a retired one, which the suite now has it keep there too, it loads faster, most in order ([how much](EVIDENCE.md#recycled-logs-under-a-memory-limit)). RocksDB allocates 4 MiB for its manifest and gives them back when it closes, and these rows counted them in its stored bytes: without them 6 more of those cells would be lost. FASTER in these rows had its memory on pages of 4 KiB; on the pages of 2 MiB the suite now gives it, it reads faster ([how much](ARMS.md#supdb-under-fasters-guarantee)). Its bursts of updates came with no read of the store first, which the suite now makes and which speeds FASTER's and not Supdb's ([how much](EVIDENCE.md#the-store-read-through-before-the-mixes-and-the-bursts)), and its keys were hashed in twice the steps, which reads slower ([how much](ARMS.md#faster)).

<!-- /printed -->

<!-- printed: what the rows leave out -->

Several threads that write one store are measured against FASTER alone. A read of FASTER's that has to wait for the device is completed before its thread begins the next, where FASTER can have many under way. The suite has a held-out workload, of random ids with one to sixteen values a key, which no default was chosen on, and no row here holds it. Beside a writer, these rows let each engine write as fast as it can, so those cells compare engines that made different numbers of updates; the suite now offers every engine the same rates of updates, and no row here holds them. What else no row holds is in the [roadmap](../ROADMAP.md#evidence).

<!-- /printed -->

## What Supdb loses

<!-- printed: the cells lost -->

Of every cell, in memory and under a limit, Supdb loses 398 of 2,614: 146 of 1,236 to RocksDB, 128 of 932 to LMDB and 124 of 446 to FASTER. Another 102 are mixed losses. These are the kinds it loses more than half of, or is behind in by over 10x in any cell, with how many it loses of how many, and how many more on mixed rounds:

- To RocksDB: after a crash, open time from a cold cache (18 of 24 and 2 mixed) and open time (13 of 24 and 3 mixed); while one thread reads and another updates, p99 commit latency (10 of 16 and 2 mixed), p99.9 commit latency (6 of 12 and 5 mixed), p99 read latency (3 of 20) and p99.9 read latency (2 of 20 and 2 mixed); in the ordered load, stored bytes (14 of 20); under a held snapshot, growth of its files (12 of 12).
- To LMDB: after a crash, open time (24 of 24) and open time from a cold cache (24 of 24); in the ordered load, stored bytes (16 of 16) and bytes written (11 of 16); under a held snapshot, growth of its files (12 of 12); while one thread reads and another updates, p99 read latency (1 of 16 and 2 mixed), p99.9 read latency (1 of 16 and 8 mixed) and read rate (1 of 16 and 2 mixed).
- To FASTER: while one thread reads and another updates, p99 commit latency (10 of 10), p99 read latency (9 of 10), p99.9 read latency (9 of 10 and 1 mixed), read rate (8 of 10 and 1 mixed), median read latency (7 of 10 and 1 mixed), p99.9 commit latency (6 of 6) and bytes read (4 of 4); in the shuffled load, p99 commit latency (7 of 8 and 1 mixed) and bytes read (3 of 4); in mix F, rate (6 of 10 and 2 mixed); in mix F with adjacent hot keys, rate (6 of 10 and 2 mixed).

The other 155 lost cells are of kinds it loses half of or fewer.

<!-- /printed -->

<!-- printed: where FASTER leads -->

<!-- /printed -->

<!-- printed: the cells lost under a memory limit -->

Under a memory limit of 1 or 1.25 GiB, with 3M to 10M keys, 0.3 to 1.1 GiB of records, Supdb loses 170 of 1,108 cells. Of those cells 554 are at 3M keys, where the store fits under the limit: its passes of point reads and of scans alone read under a byte an operation from the device. The device was read in scans after a burst of updates, in the shuffled load and while one thread reads and another updates. These are the rates and latencies it loses under the limit, how many more on mixed rounds, and by how many times the competitor is ahead at most, its rate over Supdb's or Supdb's latency over its:

| Under a memory limit | RocksDB | LMDB | FASTER |
|---|---|---|---|
| While one thread reads and another updates | 16 of 56 and 8 mixed, by 30x | 6 of 28 and 5 mixed, by 412x | 22 of 28 and 2 mixed, by 63x |
| In the shuffled load | none of 16 | none of 8 | 8 of 8, by 6.20x |
| In point reads | none of 32 | none of 16 | 3 of 16, by 3.11x |
| With eight values a key | 0 of 24 and 1 mixed, by 1.50x | 4 of 12, by 2.18x | not run |
| In the mixes with adjacent hot keys, and D with uniform keys | none of 48 | none of 24 | 6 of 20 and 1 mixed, by 2.05x |
| In the ordered load | none of 16 | 2 of 8, by 1.74x | none of 8 |
| In scans after a burst of updates | 1 of 56 and 1 mixed, by 1.31x | 2 of 28, by 1.73x | 2 of 12 and 3 mixed, by 1.71x |
| In the mixes | none of 48 | 0 of 24 and 2 mixed, by 1.17x | 9 of 20 and 1 mixed, by 1.62x |

<!-- /printed -->

Every kind of rate or latency lost under a memory limit, the farthest behind first:

<!-- printed: every kind lost under a memory limit -->

| Under a memory limit | To | Lost | Mixed loss | Of | Behind by at most |
|---|---|---|---|---|---|
| While one thread reads and another updates, p99 read latency | LMDB | 1 | 1 | 4 | 412x at 3M |
| While one thread reads and another updates, p99.9 read latency | LMDB | 1 | 2 | 4 | 157x at 3M |
| While one thread reads and another updates, p99.9 commit latency | FASTER | 4 | 0 | 4 | 63x at 3M |
| While one thread reads and another updates, read rate | LMDB | 1 | 1 | 4 | 59x at 3M |
| While one thread reads and another updates, p99.9 read latency | FASTER | 3 | 1 | 4 | 37x at 3M |
| While one thread reads and another updates, p99.9 read latency | RocksDB | 2 | 2 | 8 | 30x at 3M |
| While one thread reads and another updates, p99 read latency | RocksDB | 3 | 0 | 8 | 14x at 3M |
| While one thread reads and another updates, p99.9 commit latency | RocksDB | 3 | 4 | 8 | 9.48x at 3M |
| While one thread reads and another updates, p99 commit latency | FASTER | 4 | 0 | 4 | 7.51x at 3M |
| While one thread reads and another updates, p99 commit latency | RocksDB | 4 | 0 | 8 | 6.42x at 3M |
| In the shuffled load, p99 commit latency | FASTER | 4 | 0 | 4 | 6.20x at 3M |
| While one thread reads and another updates, median read latency | LMDB | 3 | 0 | 4 | 5.78x at 3M |
| While one thread reads and another updates, read rate | RocksDB | 2 | 0 | 8 | 5.39x at 3M |
| While one thread reads and another updates, read rate | FASTER | 2 | 1 | 4 | 4.31x at 3M |
| In point reads, p99 read latency | FASTER | 2 | 0 | 4 | 3.11x at 3M |
| While one thread reads and another updates, p99 read latency | FASTER | 3 | 0 | 4 | 2.94x at 3M |
| In the shuffled load, rate | FASTER | 4 | 0 | 4 | 2.53x at 10M |
| With eight values a key, read rate | LMDB | 2 | 0 | 4 | 2.18x at 10M |
| In mix F with adjacent hot keys, rate | FASTER | 2 | 0 | 4 | 2.05x at 3M |
| While one thread reads and another updates, median read latency | FASTER | 2 | 0 | 4 | 1.90x at 3M |
| In mix A with adjacent hot keys, rate | FASTER | 1 | 1 | 4 | 1.81x at 3M |
| While one thread reads and another updates, update rate | FASTER | 4 | 0 | 4 | 1.76x at 10M |
| In the ordered load, p99 commit latency | LMDB | 2 | 0 | 4 | 1.74x at 10M |
| In scans after a burst of updates, scan rate | LMDB | 2 | 0 | 16 | 1.73x at 10M |
| In scans after a burst of updates, update rate | FASTER | 2 | 3 | 12 | 1.71x at 10M |
| While one thread reads and another updates, p99.9 commit latency | LMDB | 0 | 1 | 4 | 1.65x at 3M |
| In mix A, rate | FASTER | 2 | 0 | 4 | 1.62x at 3M |
| With eight values a key, p99 read latency | LMDB | 2 | 0 | 4 | 1.60x at 10M |
| In mix F, rate | FASTER | 2 | 0 | 4 | 1.51x at 3M |
| With eight values a key, p99 read latency | RocksDB | 0 | 1 | 8 | 1.50x at 10M |
| While one thread reads and another updates, update rate | RocksDB | 2 | 2 | 8 | 1.44x at 3M |
| In mix B, rate | FASTER | 2 | 0 | 4 | 1.41x at 3M |
| In mix D with uniform keys, rate | FASTER | 1 | 0 | 4 | 1.35x at 3M |
| In mix B with adjacent hot keys, rate | FASTER | 1 | 0 | 4 | 1.34x at 3M |
| In mix D, rate | FASTER | 2 | 0 | 4 | 1.33x at 3M |
| In scans after a burst of updates, scan rate | RocksDB | 1 | 1 | 32 | 1.31x at 10M |
| In mix C, rate | FASTER | 1 | 1 | 4 | 1.27x at 3M |
| In mix C with adjacent hot keys, rate | FASTER | 1 | 0 | 4 | 1.21x at 3M |
| In point reads, read rate | FASTER | 1 | 0 | 12 | 1.18x at 3M |
| In mix D, rate | LMDB | 0 | 1 | 4 | 1.17x at 3M |
| In mix E, rate | LMDB | 0 | 1 | 4 | 1.09x at 10M |

<!-- /printed -->

<!-- printed: the open after a crash -->

The largest store reopened after a crash holds 3M keys. With a cold cache Supdb opened it, on the machine it was measured on, loaded in order, in 248 ms, against 9.3 ms for RocksDB and 1.6 ms for LMDB; and loaded in random order, in 382 ms, against 9.6 ms for RocksDB and 1.5 ms for LMDB.

<!-- /printed -->

<!-- printed: the table of bytes -->

| Most bytes on disk per byte stored | Supdb | LMDB | RocksDB | RocksDB with LZ4 | FASTER |
|---|---|---|---|---|---|
| Files after the load, 1M keys and up | 2.2x | 1.1x | 1.0x | 0.6x | 2.3x |
| Growth of the files under a held snapshot, any size | 5.2x | 1.8x | 1.0x | not run | not run |

<!-- /printed -->

<!-- printed: the table of memory -->

<!-- /printed -->

## Checking a claim

`bench readme` counts every figure of the README's results again from the rows
it names, with no benchmark run, and fails on a passage with no line here or a
line whose row is gone. It also says where a newer row could stand for a named
one. `bench readme --write` writes every passage of both pages in its place,
so taking newer rows is naming them in the README's `rows` comment and that
command. To measure again, take a row by its command and set it beside the
committed one: `bench cells --beside ROW MINE`.

A clone of the main branch does not hold every commit a row names. This
fetches them:

```sh
git fetch origin '+refs/pull/*/head:refs/remotes/pull/*'
```

<!-- printed: how each claim is checked -->

Each line is a passage of the README's that claims a figure, the rows it is counted from, and what the same rows taken on another machine should give, by the pairs of Linux machines in the last table here:

| The README's passage | Rows | Expect |
|---|---|---|
| [What it is worth](../README.md) | A, B, C, D | the order, and a ratio within 1.55x in nine cells of ten; against FASTER not known; under a memory limit not known |
| [Its rate over each competitor's](../README.md#results) | A, B, C, D | the order, and a ratio within 1.55x in nine cells of ten, an open after a crash within 3.03x; against FASTER not known; under a memory limit not known |
| [Its rate over random ids](../README.md#results) | E, F, G, H, I, J, K, L | a share under 1x; under a memory limit not known |
| [The table of cells](../README.md#results) | A, B, C, D | 331 of 4,280 cells with another verdict, and each share within 6 points; against FASTER not known; under a memory limit not known |
| [What a cell rests on](../README.md#results) | A, B, C, D | said of the rows alone |
| [What it loses](../README.md#results) | A, B, C, D | 331 of 4,280 cells with another verdict, and each share within 6 points; against FASTER not known; under a memory limit not known |
| [The caches beside each other](../README.md#results) | A, B, C, D | said of the rows alone |
| [What a choice is worth](../README.md#how-it-chooses-a-layout) | A, B, C, D | a ratio within 1.55x in nine cells of ten; against the best arm, the median within 1.01x and the 90th percentile within 1.15x; under a memory limit not known |
| [The first version's share](../README.md#how-a-change-is-accepted) | M | each share within 6 points; against FASTER not known; for the first version not known |

Each row is of the commit its name ends in. The time is of its timed passes alone, without what lies between them, nor the first round of a run in memory, which is not recorded. The disk is what the run asks to find free. A row in memory is taken again with the RocksDB that keeps its memory table beside the one it holds, since that is the one the suite now counts there.

| | Row | Machine | Taken again by | Timed passes | Disk |
|---|---|---|---|---|---|
| A | [`20261219T134122Z-4c44eb6.json`](runs/full/20261219T134122Z-4c44eb6.json) | Intel Xeon @ 2.30GHz, 4 CPUs, 16 GB | `target/release/bench run --scale full --top 1000000 --arms supdb,supdb-nozpages,supdb-settle,supdb-nosnap,supdb-noadvice,supdb-nocache,supdb-cache256,lmdb,rocksdb-tuned,rocksdb-tuned-memtable,supdb-ingest,rocksdb-tuned-nosync,rocksdb-tuned-nosync-memtable,supdb-heldnoframes,faster,lmdb-nosync` | 2.3 h | 0.9 GB |
| B | [`20261219T180759Z-4c44eb6.json`](runs/full/20261219T180759Z-4c44eb6.json) | Intel Xeon @ 2.10GHz, 4 CPUs, 16 GB | `target/release/bench run --scale full --bottom 3000000 --top 3000000 --arms supdb,supdb-nozpages,supdb-settle,supdb-nosnap,supdb-noadvice,supdb-nocache,supdb-cache256,lmdb,rocksdb-tuned,rocksdb-tuned-memtable,supdb-ingest,rocksdb-tuned-nosync,rocksdb-tuned-nosync-memtable,supdb-heldnoframes,faster,lmdb-nosync` | 4.9 h | 2.6 GB |
| C | [`20261219T114529Z-31ad7f1.json`](runs/ooc/20261219T114529Z-31ad7f1.json) | Intel Xeon @ 2.80GHz, 4 CPUs, 16 GB | `sh scripts/ooc.sh 1073741824 --bottom 3000000 --top 10000000 --arms supdb,supdb-nocache,supdb-cache256tofit,supdb-noadvice,supdb-nozpages,lmdb-nordahead,rocksdb-tuned,rocksdb-tuned-lz4,supdb-heldpart,faster` | 4.5 h | 3.6 GB |
| D | [`20261219T163730Z-31ad7f1.json`](runs/ooc/20261219T163730Z-31ad7f1.json) | Intel Xeon @ 2.80GHz, 4 CPUs, 16 GB | `sh scripts/ooc.sh 1342177280 --bottom 3000000 --top 10000000 --arms supdb,supdb-nocache,supdb-cache256tofit,supdb-noadvice,supdb-nozpages,lmdb-nordahead,rocksdb-tuned,rocksdb-tuned-lz4,supdb-heldpart,faster` | 3.8 h | 3.6 GB |
| E | [`20261202T013032Z-5488cd3.json`](runs/full/20261202T013032Z-5488cd3.json) | Intel Xeon @ 2.30GHz, 4 CPUs, 16 GB | `target/release/bench run --scale full --top 3000000 --keys ids --arms supdb,lmdb,rocksdb-tuned,rocksdb-tuned-memtable,supdb-ingest,rocksdb-tuned-nosync,rocksdb-tuned-nosync-memtable,lmdb-nosync` | not recorded | 1.2 GB |
| F | [`20261202T072813Z-5488cd3.json`](runs/ooc/20261202T072813Z-5488cd3.json) | Intel Xeon @ 2.30GHz, 4 CPUs, 16 GB | `sh scripts/ooc.sh 1342177280 --bottom 3000000 --top 10000000 --keys ids --arms supdb,supdb-nocache,supdb-cache256tofit,supdb-noadvice,supdb-nozpages,lmdb-nordahead,rocksdb-tuned,rocksdb-tuned-lz4,supdb-heldpart,faster` | not recorded | 3.6 GB |
| G | [`20261202T110956Z-5488cd3.json`](runs/ooc/20261202T110956Z-5488cd3.json) | Intel Xeon @ 2.30GHz, 4 CPUs, 16 GB | `sh scripts/ooc.sh 1073741824 --bottom 3000000 --top 10000000 --keys ids --arms supdb,supdb-nocache,supdb-cache256tofit,supdb-noadvice,supdb-nozpages,lmdb-nordahead,rocksdb-tuned,rocksdb-tuned-lz4,supdb-heldpart,faster` | not recorded | 3.6 GB |
| H | [`20261204T032744Z-acf1c2a.json`](runs/full/20261204T032744Z-acf1c2a.json) | Intel Xeon @ 2.30GHz, 4 CPUs, 16 GB | `target/release/bench run --scale full --top 3000000 --keys ids --arms supdb-heldnoframes,faster` | not recorded | 1.2 GB |
| I | [`20261201T200633Z-5488cd3.json`](runs/full/20261201T200633Z-5488cd3.json) | Intel Xeon @ 2.10GHz, 4 CPUs, 16 GB | `target/release/bench run --scale full --top 3000000 --arms supdb,lmdb,rocksdb-tuned,rocksdb-tuned-memtable,supdb-ingest,rocksdb-tuned-nosync,rocksdb-tuned-nosync-memtable,lmdb-nosync` | not recorded | 1.2 GB |
| J | [`20261201T124253Z-5488cd3.json`](runs/ooc/20261201T124253Z-5488cd3.json) | Intel Xeon @ 2.10GHz, 4 CPUs, 16 GB | `sh scripts/ooc.sh 1342177280 --bottom 3000000 --top 10000000 --arms supdb,supdb-nocache,supdb-cache256tofit,supdb-noadvice,supdb-nozpages,lmdb-nordahead,rocksdb-tuned,rocksdb-tuned-lz4,supdb-heldpart,faster` | not recorded | 3.6 GB |
| K | [`20261201T154958Z-5488cd3.json`](runs/ooc/20261201T154958Z-5488cd3.json) | Intel Xeon @ 2.10GHz, 4 CPUs, 16 GB | `sh scripts/ooc.sh 1073741824 --bottom 3000000 --top 10000000 --arms supdb,supdb-nocache,supdb-cache256tofit,supdb-noadvice,supdb-nozpages,lmdb-nordahead,rocksdb-tuned,rocksdb-tuned-lz4,supdb-heldpart,faster` | not recorded | 3.6 GB |
| L | [`20261204T025838Z-acf1c2a.json`](runs/full/20261204T025838Z-acf1c2a.json) | Intel Xeon @ 2.30GHz, 4 CPUs, 16 GB | `target/release/bench run --scale full --top 3000000 --arms supdb-heldnoframes,faster` | not recorded | 1.2 GB |
| M | [`20261219T145815Z-f0e2f38.json`](runs/first-version/quick/20261219T145815Z-f0e2f38.json) | Intel Xeon @ 2.30GHz, 4 CPUs, 16 GB | `sh scripts/v0.sh && target/release/bench run --scale quick --top 300000 --pass-limit 5 --arms supdb,supdb-nozpages,supdb-settle,supdb-nosnap,supdb-noadvice,supdb-nocache,supdb-cache256,lmdb,rocksdb-tuned,rocksdb-tuned-memtable,supdb-ingest,rocksdb-tuned-nosync,rocksdb-tuned-nosync-memtable,supdb-heldnoframes,faster,lmdb-nosync,supdb-v0,supdb-v0held` | 0.9 h | 0.4 GB |

<!-- /printed -->

<!-- printed: what another machine gives -->

8 commits were each measured on several machines, over stores of 10K to 300K keys and none under a memory limit. This is how far a cell's ratio, Supdb's over the competitor's, moved between two machines at one commit, how many cells were ahead on one and behind on the other, and how many had another verdict:

| Between | Measure | Cells | Ahead and behind | Another verdict | Median | 90th percentile | Most |
|---|---|---|---|---|---|---|---|
| Linux on ARM and Linux on x86-64 | Rates | 3,424 | 43 | 257 | 1.16x | 1.55x | 6.8x |
| Linux on ARM and Linux on x86-64 | Latencies | 104 | 9 | 25 | 1.39x | 2.68x | 8.7x |
| Linux on ARM and Linux on x86-64 | Opens after a crash | 512 | 16 | 46 | 1.25x | 3.03x | 89x |
| Linux on ARM and Linux on x86-64 | Bytes | 240 | 2 | 3 | 1.00x | 1.02x | 1.5x |
| Linux on ARM and macOS on ARM | Rates | 2,976 | 147 | 463 | 1.38x | 2.21x | 7.3x |
| Linux on ARM and macOS on ARM | Latencies | 104 | 5 | 27 | 1.59x | 5.46x | 16x |
| Linux on ARM and macOS on ARM | Opens after a crash | 448 | 31 | 98 | 1.64x | 4.02x | 129x |
| Linux on ARM and macOS on ARM | Bytes | 224 | 38 | 68 | 1.06x | 4.25x | 122x |
| Linux on x86-64 and macOS on ARM | Rates | 3,392 | 183 | 588 | 1.37x | 2.18x | 11x |
| Linux on x86-64 and macOS on ARM | Latencies | 104 | 9 | 28 | 1.39x | 3.18x | 16x |
| Linux on x86-64 and macOS on ARM | Opens after a crash | 512 | 41 | 119 | 1.64x | 3.85x | 19x |
| Linux on x86-64 and macOS on ARM | Bytes | 256 | 42 | 76 | 1.06x | 3.22x | 122x |

<!-- /printed -->

## The documents

- [`DESIGN.md`](DESIGN.md): the specification. Every workload and what it
  yields, the rosters and how a group is matched, the scales, the gates and
  the figures.
- [`ARMS.md`](ARMS.md): each arm's configuration, and why each setting is what
  it is.
- [`EVIDENCE.md`](EVIDENCE.md): the measurements the method's choices rest on.
- [`CLAUDE.md`](CLAUDE.md): the rules for working on the suite.

## Checks

`sh scripts/check.sh` runs the groups build, test, lint, figures and perf;
the engine's `scripts/check.sh` and CI call the same groups by the same names.
`perf` is a timing run against `PERF_BASE`, by default the commit
`../scripts/base.sh` names, and needs the machine to itself.
