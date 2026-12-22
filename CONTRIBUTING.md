# Contributing to supdb

## Getting the code

    git clone https://github.com/bfulton/supdb
    cd supdb
    cargo supdev setup             # what the checks need, installed where missing
    cargo supdev check             # build, test, stride, onefile, lint, wasm, ships, bench, lists -- what CI runs
    cargo supdev check lint        # or one group; `cargo supdev check --list` names them

`supdev` is the developer command (`supdev/`), reached as `cargo supdev`
from the root of the tree, or from anywhere in it as a bare `supdev` after
`cargo install --path supdev`. It is a front over the scripts and exits
with the script's exit: `setup` runs `scripts/deps.sh` and holds it to its
`all deps ready` line, `check` runs `scripts/check.sh` with the same group
names, whose header says what each group is, and `measure A B SIZE
[options]` runs `bench/scripts/pair.sh`, a pairing of two arms, which is a
timing run and needs the machine to itself, and `cells` runs the suite's
`bench cells`, which reads the rows under `bench/runs/` and says where the
engine stands against each comparator, cell by cell. On a host with no
cargo, `sh scripts/deps.sh` comes first.

Rust stable with `rustfmt` and `clippy`; the browser reader also wants the
`wasm32-unknown-unknown` target (`web/build.sh`). The `bench` group builds
the comparators, which is a ten-minute C++ build the first time and needs
libclang; `bench/scripts/libclang.sh` checks the host has one and installs
it where it has not.
`cargo supdev setup` checks for all three and installs what is missing, and
`cargo supdev setup profile` adds perf and valgrind. CI calls the same
check script with the same group names, so what passes here passes there.

## The suite

`bench/` is the benchmark suite and its own cargo workspace. It measures
every arm over a ladder of store sizes and writes one row of raw samples
under `bench/runs/<scale>/`; `bench/DESIGN.md` is the specification and
`bench/CLAUDE.md` the rules. The rows and the figures drawn from them
(`docs/figures/`) are marked generated: GitHub folds their diffs
(`.gitattributes`), and `rg` passes over them unless the directory is named
(`.ignore`). Two scales:

- `quick` runs in every run of `ci`, on each of the three hosted
  platforms, twenty to forty minutes. It gates the change against the last
  ten rows of that runner's class in `bench/runs/`, and until a class has
  ten rows it prints what it read against the rows there are and fails on
  a killed pass alone.
- `full` sizes its ladder past the machine's memory and takes hours. Run it
  on a quiet machine (`cargo supdev check quick` for the shape; `bench run
  --scale full` for the run), and commit the row if it is worth keeping:

      git add bench/runs/

A `quick` row from a machine you were also using for something else is not
worth keeping.

## How a change lands

One pull request. If it changes the engine and the suite together, say what
moved and why in the description; the row's `sha` names the commit that
produced it, so a suite change that moves a number draws a new band from
the first rows after it and nothing has to be pinned.

A change is checked and measured once, by `ci`, which runs where it is
started on a branch and on a tag, and on no pull request and no push to
`main`. Merge `main` into your branch, start `ci` on it (Actions, `ci`,
"Run workflow", your branch) and open the pull request when the run is
green: the request shows its head commit's checks and runs none of its
own, and its merge starts nothing. A pull request from a fork is run by a
maintainer, on a branch of this repository.

The rows the run measured are its artifacts, and they are committed with
the next change, in its first commit: `python3 bench/scripts/hosted_rows.py`
takes the rows of the requests merged since, and `sh
bench/scripts/figures.sh` redraws the figures. A row from a machine that
was disturbed is left out, by a line in `bench/runs/left-out.txt`.

## What goes where

Code, tests and the design notes (`docs/design.md`, `docs/measurements.md`)
here; the suite, its rows and its figures under `bench/`. Keep `README.md`
and the crate docs to what is true now and likely to stay so: no standing
figures, a figure attached to a change goes in the pull request that made
it, rounded. The rules go in `CLAUDE.md` on each side; the measurement or
incident behind a new rule goes in the pull request that adds it.
