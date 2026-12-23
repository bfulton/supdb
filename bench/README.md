# The benchmark suite

The suite measures supdb against LMDB, RocksDB and FASTER, and against its
own past. A run measures every arm over a ladder of store sizes and writes
one row of raw samples under `runs/`; medians, error bars and the machine
class are computed when the rows are read. [`DESIGN.md`](DESIGN.md) is the
specification.

## Running it

```sh
cd bench
cargo build --release
./target/release/bench run --scale quick        # tens of minutes
./target/release/bench run --scale full         # hours, on a quiet machine
sh scripts/ooc.sh 1610612736                     # out of core under a 1.5 GiB bound; Linux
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
`runs/<scale>/<utc>-<sha7>.json`. The rows CI measures on `main` all join the
series, but for those [`runs/left-out.txt`](runs/left-out.txt) names with a
reason. A run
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

## The documents

- [`DESIGN.md`](DESIGN.md): the specification. Every workload and what it
  yields, the rosters and how a group is matched, the scales, the gates and
  the figures.
- [`ARMS.md`](ARMS.md): each arm's configuration, and why each setting is what
  it is.
- [`EVIDENCE.md`](EVIDENCE.md): the measurements the method's choices rest on.
- [`CLAUDE.md`](CLAUDE.md): the rules for working on the suite.

## Checks

`sh scripts/check.sh` runs build, test, lint and one quick run; the engine's
`scripts/check.sh` and CI call the same groups by the same names.
