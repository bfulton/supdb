# The benchmark suite

The suite measures supdb against LMDB, RocksDB and FASTER, and against its
own past. A run measures every arm over a ladder of store sizes and writes
one row of raw samples under `runs/`; medians, error bars and the machine
class are computed when the rows are read. [`DESIGN.md`](DESIGN.md) is the
specification.

## Running it

```sh
cd bench
sh ../scripts/deps.sh                           # what every arm needs, FASTER's sources among it
cargo build --release                           # about ten minutes and 5 GB the first time
./target/release/bench run --scale quick        # tens of minutes
./target/release/bench run --scale full         # hours, and days past memory, on a quiet machine; `--top` stops it
sh scripts/ooc.sh 1610612736                     # out of core under a 1.5 GiB bound; Linux
./target/release/bench run --resume runs/inflight/<utc>-<sha7>  # a cut run, taken up at its last whole rep
./target/release/bench gate runs/quick/<row>.json # a row against the series
./target/release/bench figures --scale quick    # every figure, from runs/
./target/release/bench cells --scale quick      # every cell against each comparator, from runs/
./target/release/bench cells --fixed ROW...      # the default against the arms that fix its choices
./target/release/bench cells --encrypted ROW     # a row of the encrypted roster
./target/release/bench readme --print ../README.md  # the README's results, from the rows it names
./target/release/bench machine                  # the host as a row records it
python3 scripts/charts.py ROW OUT                # a printable set of one row's durable and buffered arms; needs matplotlib
sh scripts/pair.sh A B SIZE [ab options]          # two arms paired, a sitting in each order
sh scripts/zram.sh -- pair.sh A B SIZE --bound BYTES --passes read  # the same in memory, for counts only; never a row
```

`quick` tops its ladder at 300 000 keys. `full` sizes its ladder to the
machine: a store of 1.5× its memory is its top, unless `--top` stops it lower,
as it did the committed full rows, at three million keys and in memory. A row
lands at `runs/<scale>/<utc>-<sha7>.json`. The rows CI measures on `main` all
join the series, but for those [`runs/left-out.txt`](runs/left-out.txt) names
with a reason. A run
writes what it measures to `runs/inflight/` as it goes and composes its
row from that, so a run that was cut is resumed rather than repeated;
a bounded row with a pass the bound killed lands under `runs/killed/`
instead, with the kill named, and the command exits 137.

Build from `bench/`. Its `.cargo/config.toml` compiles every engine, the
Rust and the comparators' C and C++, to one machine level and one
code-generation policy, and cargo reads that file from the directory it runs
in; a build that did not get it refuses to finish, and `bench` refuses a host
without the level. On x86-64 the level is x86-64-v3 with PCLMUL.

`sh ../scripts/deps.sh` readies a host for every arm. Two comparators need more
than a Rust toolchain: RocksDB's build loads libclang
(`sh scripts/libclang.sh` finds it, or installs it on a Debian-family host), and
FASTER's sources are fetched at the commit pinned in `vendor/faster/PIN` by
`sh scripts/faster.sh`. FASTER's arm is built on Linux x86-64 alone.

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
