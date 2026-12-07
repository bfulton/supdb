#!/bin/sh
# The pairing gate: the suite at HEAD against the suite at BASE, two
# builds alternated a process at a time, two sittings with the order
# flipped, every cell read for a tenth (`scripts/alternate.py`). Called as
# `scripts/check.sh pair`, which decides the base; nothing else defines it.
#
#   sh bench/scripts/pair-gate.sh BASE
#   sh bench/scripts/pair-gate.sh --red     # the gate held to its red input
#
# What it pairs, from the environment, the same for both builds:
#   PAIR_AB     `bench ab` options: the arms, the passes, the bound, the
#               reps a process (default: --arms supdb,lmdb --passes
#               load,read,scan,mixes --reps 1). Where the two builds' default
#               passes differ, name the passes both have: the engine's
#               counters sum over the whole pass
#   PAIR_SIZES  the rungs, one pairing each (default 10000 100000)
#   PAIR_SETS   VAR=VALUE words given to both builds' processes, as a
#               count a pairing reads needs (`SUPDB_LOAD_PHASES=1`); every
#               other SUPDB_ variable is scrubbed from both
#   PAIR_MIN, PAIR_MAX  the rounds a sitting runs at least and at most
#               (default 6 and 100): it stops once every cell resolves. The
#               head against itself at a hundred thousand keys resolved
#               every cell of the load and the reads by round 58 in one
#               sitting and needed the hundred in the other
#   PAIR_OUT    where the sittings' tables go (default bench/pair-gate)
#   PAIR_HEAD_BIN, PAIR_BASE_BIN  binaries to pair instead of building
#               HEAD's and BASE's; the red input names its liar so
#
# The verdict is the read's exit, the worst of the rungs': 0 every cell
# within a tenth in both sittings; 1 a cell worse by a tenth or more in
# both; 3 a cell the rounds could not resolve, printed with its interval
# and count; 2 a sitting that did not run. A sitting under a bound makes
# room above it first (`scripts/room.sh`), as `pair.sh` does. Gated on
# explicit tests and never on `set -e` (CLAUDE.md).
# Itself by a path that holds after the `cd`: the red input calls it again.
self="$(cd "$(dirname "$0")" && pwd -P)/$(basename "$0")"
cd "$(dirname "$0")/.." || exit 2
here=$(pwd -P)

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
  # The base's suite in a worktree of its own, with a target of its own
  # (CLAUDE.md): the head's tree and target are not touched.
  wt="$here/target-pair-base/tree"
  rm -rf "$here/target-pair-base" && mkdir -p "$here/target-pair-base" || exit 2
  git worktree add --detach -f "$wt" "$base" >/dev/null 2>&1 || { echo "pair-gate: no worktree at $base" >&2; exit 2; }
  # FASTER's sources are fetched, not committed: the base's build needs
  # them where its own tree has them.
  if [ -d vendor/faster/src ]; then
    cp -r vendor/faster/src vendor/faster/COMMIT vendor/faster/LICENSE "$wt/bench/vendor/faster/" 2>/dev/null
  fi
  (cd "$wt/bench" && CARGO_TARGET_DIR="$here/target-pair-base/target" cargo build --release --bin bench) || exit 2
  basebin="$here/target-pair-base/target/release/bench"
  git worktree remove --force "$wt" >/dev/null 2>&1
fi
for b in "$headbin" "$basebin"; do
  [ -x "$b" ] || { echo "pair-gate: no binary at $b" >&2; exit 2; }
done

ab=${PAIR_AB:---arms supdb,lmdb --passes load,read,scan,mixes --reps 1}
sets=""
for s in ${PAIR_SETS:-}; do
  sets="$sets --set $s"
done
worst=0
for size in ${PAIR_SIZES:-10000 100000}; do
  dirs=""
  for first in base head; do
    d="$out/$size-$first-first"
    case " $ab " in
      *" --bound "*) sh scripts/room.sh "$headbin" >&2 ;;
    esac
    echo "pair-gate: $size keys, $first first, $(date -u +%T)" >&2
    # shellcheck disable=SC2086
    python3 scripts/alternate.py run "$basebin" "$headbin" "$d" --first "$first" \
      --min-rounds "${PAIR_MIN:-6}" --max-rounds "${PAIR_MAX:-100}" $sets -- $ab --size "$size"
    st=$?
    if [ "$st" -eq 2 ]; then
      echo "pair-gate: the sitting at $size keys, $first first, did not run" >&2
      exit 2
    fi
    dirs="$dirs $d"
  done
  echo "pair-gate: $size keys"
  # shellcheck disable=SC2086
  python3 scripts/alternate.py read $dirs
  st=$?
  [ "$st" -eq 2 ] && exit 2
  # The worst of the rungs: worse over unresolved over within.
  if [ "$st" -eq 1 ] || { [ "$st" -eq 3 ] && [ "$worst" -eq 0 ]; }; then
    worst=$st
  fi
done
exit $worst
