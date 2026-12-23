# The benchmark suite

How fast is supdb against what you would otherwise use, on the workloads
that matter, on the machines people actually run — and is that getting
better or worse.

The suite is a time series. A run measures every arm over a ladder of store
sizes and writes one row under `runs/`. Nothing in a row is derived; median,
error bars and the machine class are computed when the series is read.
[`DESIGN.md`](DESIGN.md) is the specification.

## Running it

```sh
cargo supdev setup                               # from the repository's root: what the build needs, FASTER's sources among it
cd bench
cargo build --release                            # takes 4.5 GB of disk
./target/release/bench run --scale quick        # tens of minutes
./target/release/bench run --scale full --top 1000000  # hours, on a quiet machine
sh scripts/ooc.sh 1610612736                     # out of core under a 1.5 GiB bound; Linux (DESIGN.md, The bounded scale)
./target/release/bench run --resume runs/inflight/<utc>-<sha7>  # a cut run, taken up at its last whole rep
./target/release/bench long --size 10000000       # ten-minute passes, a count a second (DESIGN.md, Long passes); hours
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
python3 scripts/charts.py ROW OUT                # a printable set of one row's durable and buffered arms; needs Python's matplotlib
sh scripts/pair.sh A B SIZE [ab options]          # two arms paired, a sitting in each order
sh scripts/zram.sh -- pair.sh A B SIZE --bound BYTES --passes read  # the same in memory, for counts only; never a row
```

`quick` tops its ladder at 300 000 keys. `full` sizes its ladder to the
machine, up to a store of 1.5× its memory, unless `--top` stops it lower: on
16 GB that is hundreds of millions of keys and weeks. No banked full row is
past three million keys, which is in memory. A run says what it asks before
it starts: its largest store, the disk it needs beside what is free, and
about how long its timed passes take. A
row lands at
`runs/<scale>/<utc>-<sha7>.json`; commit the ones worth keeping. A run
writes what it measures to `runs/inflight/` as it goes and composes its
row from that, so a run that was cut is resumed rather than repeated;
a bounded row with a pass the bound killed lands under `runs/killed/`
instead, with the kill named, and the command exits 137.

Build from `bench/`. Its `.cargo/config.toml` compiles every engine, the
Rust and the comparators' C and C++, to one machine level and one
code-generation policy, and cargo reads that file from the directory it runs
in; a build that did not get it refuses to finish, and `bench` refuses a host
without the level. On x86-64 the level is x86-64-v3 with PCLMUL.

Building the RocksDB comparator runs bindgen, which loads the libclang
shared library as the build runs and needs clang's own headers beside it.
A host with clang installed has both and needs nothing set.
`sh scripts/libclang.sh` checks for them and names the directory it found;
on a Debian-family host with neither it installs `libclang-dev`. CI runs
the same script, and so does the engine's `scripts/deps.sh`, which readies
a host for every check.

The FASTER comparator is Microsoft's C++ store, which is not a crate and
whose sources are not in this repository. `sh scripts/faster.sh` fetches
them at the pinned commit (`vendor/faster/PIN`) and, on a Debian-family
host, installs the libraries they link (libaio, TBB, uuid); the build fails
until it has run. CI and `scripts/deps.sh` run it too. The arm is built on
Linux x86-64 alone, and the script does nothing anywhere else.

## What the README counts

The suite runs loads, point reads, scans, YCSB's workloads, mixes in their
proportions, held snapshots, and crash recovery, with durability matched ([`DESIGN.md`](DESIGN.md)).

The rows are of virtual machines with 4 CPUs (Intel Xeon @ 2.10GHz, Intel Xeon @ 2.30GHz and Intel Xeon @ 2.80GHz) and 16 GB of memory. In memory stores hold 10K to 3M keys, over 7 rounds with every engine in one process, interleaved. Under a memory limit of 1 or 1.25 GiB stores hold 3M to 10M keys, over 3 rounds with each engine's round in a process of its own. Keys are sixteen digits, numbered with no gap, and values are 100 bytes, 50% of them compressible. A commit holds 1,000 puts in the loads and 100 updates in the mixes.

A cell is one measure of one workload at one size against one competitor. It is counted once for each durability, each configuration of the competitor and each memory limit it ran under, so the 2,614 cells are 1,164 different ones. Another 5 have no verdict, a round of theirs being missing. Supdb wins a cell when it is more than 5% ahead on average and more than 5% behind in no round, and a mixed win is ahead on average with a round more than 5% behind. Losses mirror these, and the rest are level.

Every kind of rate or latency lost under a memory limit, the farthest behind first, as
`Supdb`'s over the competitor's:

| Under a memory limit | To | Lost | Mixed loss | Of | Farthest behind |
|---|---|---|---|---|---|
| While one thread reads and another updates, p99 read latency | LMDB | 1 | 1 | 4 | 0.002x at 3M |
| While one thread reads and another updates, p99.9 read latency | LMDB | 1 | 2 | 4 | 0.006x at 3M |
| While one thread reads and another updates, p99.9 commit latency | FASTER | 4 | 0 | 4 | 0.016x at 3M |
| While one thread reads and another updates, read rate | LMDB | 1 | 1 | 4 | 0.017x at 3M |
| While one thread reads and another updates, p99.9 read latency | FASTER | 3 | 1 | 4 | 0.027x at 3M |
| While one thread reads and another updates, p99.9 read latency | RocksDB | 2 | 2 | 8 | 0.033x at 3M |
| While one thread reads and another updates, p99 read latency | RocksDB | 3 | 0 | 8 | 0.072x at 3M |
| While one thread reads and another updates, p99.9 commit latency | RocksDB | 3 | 4 | 8 | 0.11x at 3M |
| While one thread reads and another updates, p99 commit latency | FASTER | 4 | 0 | 4 | 0.13x at 3M |
| While one thread reads and another updates, p99 commit latency | RocksDB | 4 | 0 | 8 | 0.16x at 3M |
| In the shuffled load, p99 commit latency | FASTER | 4 | 0 | 4 | 0.16x at 3M |
| While one thread reads and another updates, median read latency | LMDB | 3 | 0 | 4 | 0.17x at 3M |
| While one thread reads and another updates, read rate | RocksDB | 2 | 0 | 8 | 0.19x at 3M |
| While one thread reads and another updates, read rate | FASTER | 2 | 1 | 4 | 0.23x at 3M |
| In point reads, p99 read latency | FASTER | 2 | 0 | 4 | 0.32x at 3M |
| While one thread reads and another updates, p99 read latency | FASTER | 3 | 0 | 4 | 0.34x at 3M |
| In the shuffled load, rate | FASTER | 4 | 0 | 4 | 0.39x at 10M |
| With eight values a key, read rate | LMDB | 2 | 0 | 4 | 0.46x at 10M |
| In mix F with adjacent hot keys, rate | FASTER | 2 | 0 | 4 | 0.49x at 3M |
| While one thread reads and another updates, median read latency | FASTER | 2 | 0 | 4 | 0.53x at 3M |
| In mix A with adjacent hot keys, rate | FASTER | 1 | 1 | 4 | 0.55x at 3M |
| While one thread reads and another updates, update rate | FASTER | 4 | 0 | 4 | 0.57x at 10M |
| In the ordered load, p99 commit latency | LMDB | 2 | 0 | 4 | 0.58x at 10M |
| In scans after a burst of updates, scan rate | LMDB | 2 | 0 | 16 | 0.58x at 10M |
| In scans after a burst of updates, update rate | FASTER | 2 | 3 | 12 | 0.58x at 10M |
| While one thread reads and another updates, p99.9 commit latency | LMDB | 0 | 1 | 4 | 0.61x at 3M |
| In mix A, rate | FASTER | 2 | 0 | 4 | 0.62x at 3M |
| With eight values a key, p99 read latency | LMDB | 2 | 0 | 4 | 0.63x at 10M |
| In mix F, rate | FASTER | 2 | 0 | 4 | 0.66x at 3M |
| With eight values a key, p99 read latency | RocksDB | 0 | 1 | 8 | 0.67x at 10M |
| While one thread reads and another updates, update rate | RocksDB | 2 | 2 | 8 | 0.69x at 3M |
| In mix B, rate | FASTER | 2 | 0 | 4 | 0.71x at 3M |
| In mix D with adjacent hot keys, rate | FASTER | 1 | 0 | 4 | 0.74x at 3M |
| In mix B with adjacent hot keys, rate | FASTER | 1 | 0 | 4 | 0.74x at 3M |
| In mix D, rate | FASTER | 2 | 0 | 4 | 0.75x at 3M |
| In scans after a burst of updates, scan rate | RocksDB | 1 | 1 | 32 | 0.76x at 10M |
| In mix C, rate | FASTER | 1 | 1 | 4 | 0.79x at 3M |
| In mix C with adjacent hot keys, rate | FASTER | 1 | 0 | 4 | 0.83x at 3M |
| In point reads, read rate | FASTER | 1 | 0 | 12 | 0.85x at 3M |
| In mix D, rate | LMDB | 0 | 1 | 4 | 0.86x at 3M |
| In mix E, rate | LMDB | 0 | 1 | 4 | 0.92x at 10M |

## Checking a claim

`bench readme` counts every figure of the README's results again from the rows
it names, with no benchmark run, and fails on a passage with no line here or a
line whose row is gone. It also says where a newer row could stand for a named
one. To measure again, take a row by its command and set it beside the
committed one: `bench cells --beside ROW MINE`.

A clone of the main branch does not hold every commit a row names. This
fetches them:

```sh
git fetch origin '+refs/pull/*/head:refs/remotes/pull/*'
```

Each line is a passage of the README's that claims a figure, the rows it is counted from, and what the same rows taken on another machine should give, by the pairs of Linux machines in the last table here:

| The README's passage | Rows | Expect |
|---|---|---|
| [What it wins](../README.md) | A, B, C, D | each share within 6 points |
| [The table of cells](../README.md#results) | A, B, C, D | 70 of 4,280 cells on the other side of level |
| [What the counts are of](../README.md#results) | A, B, C, D | said of the rows alone |
| [What the keys' shape changes](../README.md#results) | E, F, G, H, I, J, K, L | each share within 6 points |
| [What cache and compression change](../README.md#results) | A, B, C, D | each share within 6 points |
| [The comparators no row holds](../README.md#results) | A, B, C, D | said of the rows alone |
| [The cells lost](../README.md#results) | A, B, C, D | 70 of 4,280 cells on the other side of level |
| [The cells lost under a memory limit](../README.md#results) | A, B, C, D | not known: no commit was measured under a limit on several machines |
| [The open after a crash](../README.md#results) | A, B, C, D | the order, and a ratio within 3.03x in nine cells of ten |
| [The table of bytes](../README.md#results) | A, B, C, D | the order, and a ratio within 1.02x in nine cells of ten |
| [The default against its fixed choices](../README.md#how-it-chooses-a-layout) | A, B, C, D | the median within 1.01x and the 90th percentile within 1.13x |
| [The first version's share](../README.md#how-a-change-is-accepted) | M | each share within 6 points |

Each row is of the commit its name ends in. The time is of its timed passes alone, without what lies between them, nor the first round of a run in memory, which is not recorded. The disk is what the run asks to find free.

| | Row | Machine | Taken again by | Timed passes | Disk |
|---|---|---|---|---|---|
| A | [`20261219T134122Z-4c44eb6.json`](runs/full/20261219T134122Z-4c44eb6.json) | Intel Xeon @ 2.30GHz, 4 CPUs, 16 GB | `target/release/bench run --scale full --top 1000000` | 2.3 h | 0.9 GB |
| B | [`20261219T180759Z-4c44eb6.json`](runs/full/20261219T180759Z-4c44eb6.json) | Intel Xeon @ 2.10GHz, 4 CPUs, 16 GB | `target/release/bench run --scale full --bottom 3000000 --top 3000000` | 4.9 h | 2.6 GB |
| C | [`20261219T114529Z-31ad7f1.json`](runs/ooc/20261219T114529Z-31ad7f1.json) | Intel Xeon @ 2.80GHz, 4 CPUs, 16 GB | `sh scripts/ooc.sh 1073741824 --bottom 3000000 --top 10000000` | 4.5 h | 3.6 GB |
| D | [`20261219T163730Z-31ad7f1.json`](runs/ooc/20261219T163730Z-31ad7f1.json) | Intel Xeon @ 2.80GHz, 4 CPUs, 16 GB | `sh scripts/ooc.sh 1342177280 --bottom 3000000 --top 10000000` | 3.8 h | 3.6 GB |
| E | [`20261202T013032Z-5488cd3.json`](runs/full/20261202T013032Z-5488cd3.json) | Intel Xeon @ 2.30GHz, 4 CPUs, 16 GB | `target/release/bench run --scale full --top 3000000 --keys ids` | not recorded | 1.2 GB |
| F | [`20261202T072813Z-5488cd3.json`](runs/ooc/20261202T072813Z-5488cd3.json) | Intel Xeon @ 2.30GHz, 4 CPUs, 16 GB | `sh scripts/ooc.sh 1342177280 --bottom 3000000 --top 10000000 --keys ids` | not recorded | 3.6 GB |
| G | [`20261202T110956Z-5488cd3.json`](runs/ooc/20261202T110956Z-5488cd3.json) | Intel Xeon @ 2.30GHz, 4 CPUs, 16 GB | `sh scripts/ooc.sh 1073741824 --bottom 3000000 --top 10000000 --keys ids` | not recorded | 3.6 GB |
| H | [`20261204T032744Z-acf1c2a.json`](runs/full/20261204T032744Z-acf1c2a.json) | Intel Xeon @ 2.30GHz, 4 CPUs, 16 GB | `target/release/bench run --scale full --top 3000000 --keys ids` | not recorded | 1.2 GB |
| I | [`20261201T200633Z-5488cd3.json`](runs/full/20261201T200633Z-5488cd3.json) | Intel Xeon @ 2.10GHz, 4 CPUs, 16 GB | `target/release/bench run --scale full --top 3000000` | not recorded | 1.2 GB |
| J | [`20261201T124253Z-5488cd3.json`](runs/ooc/20261201T124253Z-5488cd3.json) | Intel Xeon @ 2.10GHz, 4 CPUs, 16 GB | `sh scripts/ooc.sh 1342177280 --bottom 3000000 --top 10000000` | not recorded | 3.6 GB |
| K | [`20261201T154958Z-5488cd3.json`](runs/ooc/20261201T154958Z-5488cd3.json) | Intel Xeon @ 2.10GHz, 4 CPUs, 16 GB | `sh scripts/ooc.sh 1073741824 --bottom 3000000 --top 10000000` | not recorded | 3.6 GB |
| L | [`20261204T025838Z-acf1c2a.json`](runs/full/20261204T025838Z-acf1c2a.json) | Intel Xeon @ 2.30GHz, 4 CPUs, 16 GB | `target/release/bench run --scale full --top 3000000` | not recorded | 1.2 GB |
| M | [`20261219T145815Z-f0e2f38.json`](runs/first-version/quick/20261219T145815Z-f0e2f38.json) | Intel Xeon @ 2.30GHz, 4 CPUs, 16 GB | `sh scripts/v0.sh && target/release/bench run --scale quick --top 300000 --pass-limit 5 --arms faster,lmdb,lmdb-nosync,rocksdb-tuned,rocksdb-tuned-nosync,supdb,supdb-cache256,supdb-heldnoframes,supdb-ingest,supdb-noadvice,supdb-nocache,supdb-nosnap,supdb-nozpages,supdb-settle,supdb-v0,supdb-v0held` | 0.9 h | 0.4 GB |

8 commits were each measured on several machines, over stores of 10K to 300K keys and none under a memory limit. This is how far a cell's ratio, Supdb's over the competitor's, moved between two machines at one commit, and how many cells were ahead on one and behind on the other:

| Between | Measure | Cells | Ahead and behind | Median | 90th percentile | Most |
|---|---|---|---|---|---|---|
| Linux on ARM and Linux on x86-64 | Rates | 3,424 | 43 | 1.16x | 1.55x | 6.8x |
| Linux on ARM and Linux on x86-64 | Latencies | 104 | 9 | 1.39x | 2.68x | 8.7x |
| Linux on ARM and Linux on x86-64 | Opens after a crash | 512 | 16 | 1.25x | 3.03x | 89x |
| Linux on ARM and Linux on x86-64 | Bytes | 240 | 2 | 1.00x | 1.02x | 1.5x |
| Linux on ARM and macOS on ARM | Rates | 2,976 | 147 | 1.38x | 2.21x | 7.3x |
| Linux on ARM and macOS on ARM | Latencies | 104 | 5 | 1.59x | 5.46x | 16x |
| Linux on ARM and macOS on ARM | Opens after a crash | 448 | 31 | 1.64x | 4.02x | 129x |
| Linux on ARM and macOS on ARM | Bytes | 224 | 38 | 1.06x | 4.25x | 122x |
| Linux on x86-64 and macOS on ARM | Rates | 3,392 | 183 | 1.37x | 2.18x | 11x |
| Linux on x86-64 and macOS on ARM | Latencies | 104 | 9 | 1.39x | 3.18x | 16x |
| Linux on x86-64 and macOS on ARM | Opens after a crash | 512 | 41 | 1.64x | 3.85x | 19x |
| Linux on x86-64 and macOS on ARM | Bytes | 256 | 42 | 1.06x | 3.22x | 122x |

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
`scripts/base.sh` names, and needs the machine to itself.
