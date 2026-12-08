#!/bin/sh
# The pairing gate: the suite at HEAD against the suite at BASE, two
# builds alternated a process at a time, two sittings with the order
# flipped, every cell read for a tenth (`scripts/alternate.py`). Called as
# `scripts/check.sh pair`, which decides the base; nothing else defines it.
#
#   sh bench/scripts/pair-gate.sh BASE
#   sh bench/scripts/pair-gate.sh --red     # the gate held to its red input
#   sh bench/scripts/pair-gate.sh --build-base BASE   # BASE's binary, its path printed
#
# What it pairs, from the environment, the same for both builds:
#   PAIR_RUN    `bench run` options: where set, a round's process is a row
#               of the series (`--scale quick --reps 1`), every arm and
#               rung it runs in the pairing, and PAIR_AB and PAIR_SIZES are
#               not read
#   PAIR_AB     `bench ab` options: the arms, the passes, the bound, the
#               reps a process (default: --arms supdb,lmdb --passes
#               load,read,scan,mixes --reps 1). Where the two builds' default
#               passes differ, name the passes both have: the engine's
#               counters sum over the whole pass
#   PAIR_SIZES  the rungs of an `ab` pairing, a pair of sittings each
#               (default 10000 100000)
#   PAIR_SETS   VAR=VALUE words given to both builds' processes, as a
#               count a pairing reads needs (`SUPDB_LOAD_PHASES=1`); every
#               other SUPDB_ variable is scrubbed from both
#   PAIR_ROUNDS the rounds a sitting runs (default 12), fixed before the
#               first: no verdict is read before the last
#   PAIR_OUT    where the sittings' tables go (default bench/pair-gate)
#   PAIR_HEAD_BIN, PAIR_BASE_BIN  binaries to pair instead of building
#               HEAD's and BASE's; the red input names its liar so
#
# The verdict is one read of every sitting, every rung's cells one family
# (`scripts/alternate.py`): 0 every cell within a tenth in both sittings;
# 1 a cell worse by a tenth or more in both; 3 a cell the rounds could not
# resolve, printed with its interval and count; 2 a sitting that did not
# run. A sitting under a bound makes room above it first
# (`scripts/room.sh`), as `pair.sh` does. Gated on explicit tests and
# never on `set -e` (CLAUDE.md).
#
# Itself by a path that holds after the `cd`: the red input calls it again.
self="$(cd "$(dirname "$0")" && pwd -P)/$(basename "$0")"
cd "$(dirname "$0")/.." || exit 2
here=$(pwd -P)

# build_base BASE: the base's suite built in a worktree of its own, with a
# target of its own (CLAUDE.md), the head's tree and target untouched; the
# binary's path on stdout. One definition, the quick gate's as well
# (`pair-gate.sh --build-base BASE`).
build_base() {
  wt="$here/target-pair-base/tree"
  rm -rf "$here/target-pair-base" && mkdir -p "$here/target-pair-base" || return 2
  git worktree add --detach -f "$wt" "$1" >/dev/null 2>&1 || { echo "pair-gate: no worktree at $1" >&2; return 2; }
  # FASTER's sources are fetched, not committed: the base's build needs
  # them where its own tree has them.
  if [ -d vendor/faster/src ]; then
    cp -r vendor/faster/src vendor/faster/COMMIT vendor/faster/LICENSE "$wt/bench/vendor/faster/" 2>/dev/null
  fi
  (cd "$wt/bench" && CARGO_TARGET_DIR="$here/target-pair-base/target" cargo build --release --bin bench) >&2 || return 2
  git worktree remove --force "$wt" >/dev/null 2>&1
  echo "$here/target-pair-base/target/release/bench"
}

if [ "${1:-}" = "--build-base" ]; then
  [ -n "${2:-}" ] || { echo "usage: pair-gate.sh --build-base BASE" >&2; exit 2; }
  build_base "$2"
  exit $?
fi

if [ "${1:-}" = "--red" ]; then
  # The red input: a build that reports its engine arms a tenth slower
  # (feature `liar`, `run::LIAR_SCALE`) against the head fails, worse or
  # unresolved, with not one of its engine cells within a tenth, and the
  # head against itself passes, at a hundred thousand keys over the point
  # reads. A cell slowed by exactly a tenth sits on the line, so its
  # verdict is worse where the rounds' median falls at or under it and
  # unresolved where they cannot tell; either fails, and within never.
  # Not over the loads: the p99 of a load's hundred commits there is its
  # second slowest, and the head against itself read it at [0.85, 1.04]
  # after a hundred rounds, a cell no count here resolves; a pairing that
  # times it names it unresolved with its count.
  cargo build --release --bin bench >/dev/null 2>&1 || { echo "pair-gate red: the head would not build" >&2; exit 2; }
  CARGO_TARGET_DIR="$here/target-liar" cargo build --release --bin bench --features liar >/dev/null 2>&1 \
    || { echo "pair-gate red: the liar would not build" >&2; exit 2; }
  head="$here/target/release/bench"
  liar="$here/target-liar/release/bench"
  ab=${PAIR_RED_AB:---arms supdb,lmdb --passes read --reps 1}
  PAIR_AB="$ab" PAIR_SIZES=100000 PAIR_OUT="${PAIR_OUT:-pair-gate}/red-liar" \
    PAIR_BASE_BIN="$head" PAIR_HEAD_BIN="$liar" sh "$self" red-liar
  st=$?
  if [ "$st" -ne 1 ] && [ "$st" -ne 3 ]; then
    echo "pair-gate red: a head a tenth slower by hand exited $st, not 1 (worse) or 3 (unresolved)" >&2
    exit 1
  fi
  d="${PAIR_OUT:-pair-gate}/red-liar"
  passed=$(python3 scripts/alternate.py read "$d/100000-base-first" "$d/100000-head-first" \
    | awk '$1 ~ /^supdb/ && $NF == "within"' | wc -l)
  if [ "$passed" -ne 0 ]; then
    echo "pair-gate red: $passed of the liar's engine cells read within a tenth" >&2
    exit 1
  fi
  PAIR_AB="$ab" PAIR_SIZES=100000 PAIR_OUT="${PAIR_OUT:-pair-gate}/red-self" \
    PAIR_BASE_BIN="$head" PAIR_HEAD_BIN="$head" sh "$self" red-self
  st=$?
  if [ "$st" -ne 0 ]; then
    echo "pair-gate red: the head against itself exited $st, not 0" >&2
    exit 1
  fi
  echo "pair-gate red: a tenth slower by hand is worse, the head against itself within"
  exit 0
fi

base=${1:-}
[ -n "$base" ] || { echo "usage: pair-gate.sh BASE | --red" >&2; exit 2; }
out=${PAIR_OUT:-pair-gate}
mkdir -p "$out" || exit 2
headbin=${PAIR_HEAD_BIN:-}
basebin=${PAIR_BASE_BIN:-}
if [ -z "$headbin" ]; then
  cargo build --release --bin bench || exit 2
  headbin="$here/target/release/bench"
fi
if [ -z "$basebin" ]; then
  basebin=$(build_base "$base") || exit 2
fi
for b in "$headbin" "$basebin"; do
  [ -x "$b" ] || { echo "pair-gate: no binary at $b" >&2; exit 2; }
done

sets=""
for s in ${PAIR_SETS:-}; do
  sets="$sets --set $s"
done
# sitting NAME BOUNDED PROCESS...: one sitting in each order, under OUT/NAME.
dirs=""
sitting() {
  name=$1 bounded=$2
  shift 2
  for first in base head; do
    d="$out/$name-$first-first"
    [ "$bounded" = 1 ] && sh scripts/room.sh "$headbin" >&2
    echo "pair-gate: $name, $first first, $(date -u +%T)" >&2
    # shellcheck disable=SC2086
    python3 scripts/alternate.py run "$basebin" "$headbin" "$d" --first "$first" \
      --rounds "${PAIR_ROUNDS:-12}" $sets -- "$@"
    if [ $? -ne 0 ]; then
      echo "pair-gate: the sitting $name, $first first, did not run" >&2
      exit 2
    fi
    dirs="$dirs $d"
  done
}
if [ -n "${PAIR_RUN:-}" ]; then
  bounded=0
  case " $PAIR_RUN " in *" --bound "*) bounded=1 ;; esac
  # shellcheck disable=SC2086
  sitting row "$bounded" run $PAIR_RUN
else
  ab=${PAIR_AB:---arms supdb,lmdb --passes load,read,scan,mixes --reps 1}
  bounded=0
  case " $ab " in *" --bound "*) bounded=1 ;; esac
  for size in ${PAIR_SIZES:-10000 100000}; do
    # shellcheck disable=SC2086
    sitting "$size" "$bounded" ab $ab --size "$size"
  done
fi
# shellcheck disable=SC2086
python3 scripts/alternate.py read $dirs
