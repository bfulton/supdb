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
./target/release/bench run --scale quick        # tens of minutes
./target/release/bench run --scale full         # hours, on a quiet machine
sh scripts/ooc.sh 1610612736                     # out of core under a 1.5 GiB bound; Linux (DESIGN.md, The bounded scale)
./target/release/bench run --resume runs/inflight/<utc>-<sha7>  # a cut run, taken up at its last whole rep
./target/release/bench gate runs/quick/<row>.json # a row against the series
./target/release/bench figures --scale quick    # every figure, from runs/
./target/release/bench cells --scale quick      # every cell against each comparator, from runs/
./target/release/bench cells --siblings ROW...   # the default against the arms that fix its choices
./target/release/bench cells --encrypted ROW     # a row of the encrypted roster
./target/release/bench readme --print ../README.md  # the README's results, from the rows it names
./target/release/bench machine                  # the host as a row records it
python3 scripts/charts.py ROW OUT                # a printable set of one row's durable and buffered arms
sh scripts/pair.sh A B SIZE [ab options]          # two arms paired, a sitting in each order
sh scripts/zram.sh -- pair.sh A B SIZE --bound BYTES --passes read  # the same in memory, for counts only; never a row
```

`quick` tops its ladder at 300 000 keys. `full` sizes its ladder to the
machine, up to a store of 1.5× its memory, unless `--top` stops it lower: no banked full row is past three million keys, which is in memory. A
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
