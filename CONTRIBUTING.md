# Contributing to supdb

## Getting the code

    git clone https://github.com/bfulton/supdb
    cd supdb
    cargo supdev setup             # what the checks need, installed where missing
    cargo supdev check dev         # the edit loop: unit tests, and five minutes of perf
    cargo supdev check ci          # what gates a merge; CI runs its parts side by side
    cargo supdev check lint        # or one group; `cargo supdev check --list` names them

`supdev` is the developer command (`supdev/`), reached as `cargo supdev`
from the root of the tree, or from anywhere in it as a bare `supdev` after
`cargo install --path supdev`. It is a front over the scripts and exits
with the script's exit: `setup` runs `scripts/deps.sh` and holds it to its
`all deps ready` line, `check` runs `scripts/check.sh` with the same group
names, whose header says what each group is. `measure A B SIZE [options]`
runs `bench/scripts/pair.sh`, a pairing of two arms, which is a timing run
and needs the machine to itself. `cells` reads the rows under `bench/runs/`
and says where the engine stands against each comparator, cell by cell. On a
host with no cargo, `sh scripts/deps.sh` comes first.

The Rust that `rust-toolchain.toml` pins, with `rustfmt` and `clippy`, which
rustup installs by that file; the browser reader also wants the
`wasm32-unknown-unknown` target (`web/build.sh`). The `bench` group builds
the comparators, which is a ten-minute C++ build the first time and needs
libclang; `bench/scripts/libclang.sh` checks the host has one and installs
it where it has not.
`cargo supdev setup` checks for all three and installs what is missing, and
`cargo supdev setup profile` adds perf and valgrind. CI calls the same
check script with the same group names, so what passes here passes there.

A crate added to a manifest is named, with its licence, in
[`THIRD-PARTY.md`](THIRD-PARTY.md), which the `lists` group holds.

## The suite

`bench/` is the benchmark suite and its own cargo workspace. It measures
every arm over a ladder of store sizes and writes one row of raw samples
under `bench/runs/<scale>/`; `bench/DESIGN.md` is the specification and
`bench/CLAUDE.md` the rules. The rows and the figures drawn from them
(`docs/figures/`) are marked generated: GitHub folds their diffs
(`.gitattributes`), and `rg` passes over them unless the directory is named
(`.ignore`). Two scales:

- `quick` is the small ladder. On `main`, after each merge, the `main`
  workflow takes one row of it on each of the three hosted platforms
  (`perf-record`).
- `full` sizes its ladder past the machine's memory and takes hours. Run it
  on a machine doing nothing else (`bench run --scale full`), and commit its
  row under `bench/runs/`.

A row is kept or left out by whether the machine was disturbed, never by
what it reads.

A row names the commit it was taken at. Main is merged by squash, so a clone
has that commit once it fetches the pull requests:

    git fetch origin '+refs/pull/*/head:refs/remotes/pull/*'

## How a change lands

One pull request, every commit in it signed (GitHub shows each as
*Verified*; the `lists` group refuses one that is not). `git config
commit.gpgsign true` signs each as it is made, and GitHub's documentation
covers setting up a key.

A change to the engine is timed before it lands:

1. Its pull request names the cells it is for and the command that reads
   them better (`bench/scripts/pair.sh`, which runs two arms in one process).
2. `ci` runs the engine with the change beside the engine without it, for
   twenty minutes, the tests that failed most recently first
   ([the duet](bench/DESIGN.md#the-duet)). A rate that reads slower in two
   sittings fails the change. `main` runs every test after the merge, and
   while it is red nothing else merges.
3. A loss that is meant is a line of `bench/scripts/slower.txt`: the rate,
   how much slower, and what it buys. The repository's owner chooses it. One
   that stays is listed with the
   [acceptable losses](bench/DESIGN.md#acceptable-losses).

What the duet cannot time (contending threads, readers beside a writer, a
cold read, the comparators) is read from the rows `main` takes, and fails
nothing.

If it changes the engine and the suite together, say in the description what
moved and why.

`dev` is the edit loop: the unit tests, which fail past a minute. Every push
to a request runs `ci`, which holds all that `dev` does and gates the merge.
A job of it past twenty minutes fails. Each merge to `main` runs `main`:
every platform, every shape a store is kept in, the race checkers, the long
fuzz and the benchmarks. While its last run is red nothing merges but a
request labelled `fixes-main`.

A check that fails without a cause in the change is fixed or deleted, not
run again.

A `main` run's rows are its artifacts, and they are committed with the next
change, in its first commit: `python3 bench/scripts/hosted_rows.py` takes
the rows of the requests merged since, and `sh bench/scripts/figures.sh`
redraws the figures. A row from a machine that was disturbed is left out, by
a line in `bench/runs/left-out.txt`.

## What goes where

Code, tests and the design notes (`docs/design.md`, `docs/measurements.md`)
here; the suite, its rows and its figures under `bench/`. `examples/basic.rs`,
`cipher_store.rs` and `crypt.rs` show the crate in use; `crypt_cost.rs`,
`second_sync.rs` and `verify_rate.rs` beside them are probes that a
measurement cites by command. `ships/` tests the library as a dependant
builds it, and `experiments/` holds trials that nothing ships or checks.

Keep `README.md`
and the crate docs to what is true now and likely to stay so. No figure
stands in the README but those `bench readme` holds to named rows, and none
in the crate docs; a figure attached to a change goes in the pull request
that made it, rounded. The rules go in `CLAUDE.md` on each side; the measurement or
incident behind a new rule goes in the pull request that adds it.

What a caller of the crate meets goes in `CHANGELOG.md`, under
*Unreleased*. A security problem goes by `SECURITY.md`, not by an issue.
