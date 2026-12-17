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
cd bench
cargo build --release
./target/release/bench run --scale quick        # tens of minutes; gates a PR
./target/release/bench run --scale full         # hours, on a quiet machine
sh scripts/ooc.sh 1610612736                     # out of core under a 1.5 GiB bound; Linux, cgroup v1
./target/release/bench run --resume runs/inflight/<utc>-<sha7>  # a cut run, taken up at its last whole rep
./target/release/bench gate runs/quick/<row>.json # a row against the series
./target/release/bench figures --scale quick    # every figure, from runs/
./target/release/bench cells --scale quick      # every cell against each comparator, from runs/
./target/release/bench machine                  # the host as a row records it
python3 scripts/charts.py ROW OUT                # the published figure set, from one row
sh scripts/pair.sh A B SIZE [ab options]          # two arms paired, a sitting in each order
sh scripts/zram.sh -- pair.sh A B SIZE --bound BYTES --passes read  # the same on a RAM-backed device, for counts only; never a row
```

`quick` tops its ladder at 300 000 keys. `full` sizes its ladder to the
machine: the store crosses 1.5× memory wherever it runs. A row lands at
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

## What is measured

| workload | shape |
|---|---|
| `load` | keys in order, 100-byte values, durable per batch |
| `load-shuffled` | the same keys in a shuffled order |
| `read` | uniform point reads over the loaded set, on one thread and on each of the class's reader-thread counts |
| `scan` | ordered scans of 100 entries from uniform starts, on one thread and on each of the class's reader-thread counts |
| `scan-lag` | scans after a burst of updates over 1%, 10% and 100% of the keys, before the engine has caught up, and the bursts' own rates |
| `ycsb-A` … `ycsb-F` | the YCSB core mixes on the loaded store |
| `scan-mixed` | threaded scans on the store the mixes leave |
| `threads-A`, `threads-RMW` | point reads and updates from several threads at once, with Zipfian and uniform keys; only where `--passes mixes-threaded` asks |
| `wal-floor`, `scan-floor`, `mem-floor`, `page-floor` | what the host does with no engine in the way |

`DESIGN.md` has every workload and quantity, and the bounded scale's
floors.

Arms: `supdb`, `supdb-settle`, `supdb-nosnap`,
`supdb-noadvice`, `supdb-nocache`, `supdb-cache256`, `lmdb`, `rocksdb-tuned`
(durable per batch); `supdb-ingest`, `lmdb-nosync`, `rocksdb-tuned-nosync`
(buffered); `supdb-heldnoframes`, `faster` (in memory until a checkpoint; both
where `faster` is built, Linux x86-64). Every comparison is within a
guarantee, and a comparator differs between the first two groups in the
sync alone; in the third, `faster` has no ordered scan and reopens no
store, so the pair is compared over the workloads both run (`DESIGN.md`,
Arms).

## Checks

`sh scripts/check.sh` runs build, test, lint and one quick run; the engine's
`scripts/check.sh` and CI call the same groups by the same names.
