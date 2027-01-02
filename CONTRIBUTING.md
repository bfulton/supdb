# Contributing to supdb

## Getting the code

    git clone https://github.com/bfulton/supdb
    cd supdb
    cargo supdev setup             # what the checks need, installed where missing
    git fetch origin '+refs/pull/*/head:refs/remotes/pull/*'   # what `lists` reads
    cargo supdev check dev         # the edit loop: unit tests, and on Linux on
                                   # x86-64 five minutes of perf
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
host with no cargo, install [rustup](https://rustup.rs) and run
`sh scripts/deps.sh` first.

`cargo supdev setup` installs what is missing of what the checks need: the Rust
that `rust-toolchain.toml` pins, with `rustfmt`, `clippy` and its targets; Node,
20 or later, for the browser reader's tests; and for the suite libclang,
FASTER's sources and libraries, and the first version of the engine. The
comparators' C++ build takes ten minutes the first time. git, Python 3 and a C++
compiler have to be there already. `cargo supdev setup profile` adds perf and
valgrind. CI calls the same check script with the same group names, so what
passes here on Linux on x86-64 passes there. `cargo supdev check` with no name
runs the groups `--list` calls the default, takes over an hour, and is left to
CI.

A crate added to any manifest here is named, with its licence, in
[`THIRD-PARTY.md`](THIRD-PARTY.md), which the `lists` group holds.

## The suite

`bench/` is the benchmark suite, a cargo workspace of its own: [how to run
it](bench/README.md), [how it measures](bench/DESIGN.md) and [its
rules](bench/CLAUDE.md). GitHub folds the diffs of its rows and of the figures
drawn from them, and `rg` passes over both unless the directory is named
(`.gitattributes`, `.ignore`).

A row names the commit it was taken at. Main is merged by squash, so a clone
has that commit once it fetches the pull requests:

    git fetch origin '+refs/pull/*/head:refs/remotes/pull/*'

## How a change lands

One pull request, every commit in it signed (GitHub shows each as
*Verified*; the `lists` group refuses one that is not). `git config
commit.gpgsign true` signs each as it is made, and GitHub's documentation
covers setting up a key. A merge's message is its request's title and
description, so write the description as the log is to read it: what changed and
why, in twenty lines at most.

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

`dev` is the edit loop: the unit tests, in two parts that each fail past a
minute. Every push to a request runs `ci`, which holds all that `dev` does and
gates the merge.
A job of it past twenty minutes fails, and the timing job past thirty, twenty
of them measuring. Each merge to `main` runs `main`:
every platform, every shape a store is kept in, the race checkers, the long
fuzz and the benchmarks. While its last run is red nothing merges but a
request labelled `fixes-main`.

A check that fails without a cause in the change is fixed or deleted, not
run again.

The rows `main` measures are taken into `bench/runs/` by the project's own next
request (`python3 bench/scripts/hosted_rows.py`). A contributor's request leaves
that directory and the figures alone.

## What goes where

Code, tests and the design notes (`docs/design.md`, `docs/measurements.md`)
here; the suite, its rows and its figures under `bench/`. `examples/basic.rs`,
`cipher_store.rs` and `crypt.rs` show the crate in use; `crypt_cost.rs`,
`second_sync.rs` and `verify_rate.rs` beside them, and `bench/examples/`, are
the probes a measurement cites by command. `ships/` tests the library as a
dependant builds it, and `experiments/` holds trials that nothing ships or
checks.

Keep `README.md` and the crate docs to what is true now and likely to stay so.
No figure stands in the README but those `bench readme` holds to named rows, and
none in the crate docs; a figure attached to a change goes in the pull request
that made it, rounded.

A change must not break what two sections of [`CLAUDE.md`](CLAUDE.md) hold:
*Invariants a change must not break* and *Rules the bugs left*. The rest of that
file is orders to the coding agents that work here. A new rule goes there, and
the measurement or incident behind it in the pull request that adds it.

What a caller of the crate meets goes in `CHANGELOG.md`, under
*Unreleased*. A security problem goes by `SECURITY.md`, not by an issue.
