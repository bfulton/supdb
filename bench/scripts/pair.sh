#!/bin/sh
# pair.sh [VAR=VALUE ...] A B SIZE [bench ab options...]
#
# Two arms priced against each other the way the docs cite a pairing: one
# process, the arms alternating rep by rep, one sitting with A first and a
# second with B first, so that what the order does reads as a disagreement
# between the sittings and not as an effect (`bench ab`, DESIGN.md); under
# a bound each pass has a process of its own, as a bounded row's, and a
# pass the bound kills loses its rep's pair and ends the sitting with 137
# once the table is printed, and each sitting begins by making room above
# the bound (`scripts/room.sh`). Options
# after SIZE go to `bench ab` unchanged: `--bound BYTES` for a bounded
# pairing, `--passes`, `--reps`, `--ops-div`, `--len`, `--pairs`.
#
# Writes OUT/NAME-SIZE-1.{out,err} and OUT/NAME-SIZE-2.{out,err}, the table
# on stdout and the progress on stderr, OUT defaulting to `pairs` and NAME
# to `A-vs-B`; the binary's stamp, the commit and the tree's state go to
# OUT/NAME-SIZE-head.txt.
# Every SUPDB_ variable the shell exported is unset, and glibc's two
# tunables with them, so both arms run alike whatever the shell carried:
# the timers, counters and traces turn on for supdb's arms alone, and
# some change what a pass does (`SUPDB_LAG_TRIM`) or the index's layout
# (`SUPDB_FENCE_TARGET`). The scrub takes the names from the environment
# and not from a list, which missed seven variables added after it. A
# VAR=VALUE before the arms sets one for the run on purpose, as a count a
# sentence quotes needs (`SUPDB_MIX_COUNTERS=1`, `SUPDB_ZPAGES_TRACE=1`),
# and its rates are then read knowing supdb timed itself. Run it on an
# otherwise idle machine: two timing runs at once measure each other.
#
# `RESUME=1` keeps a sitting whose table is already whole and runs the
# other, for a pairing a restart cut between its sittings: a sitting is
# half an hour against a comparator at ten million keys, and the machine
# these run on has been restarted inside the second more than once. The
# head file is then left as the first run wrote it, and a binary of another
# stamp than the one it names is refused: once the tree has moved on, the
# first run's is named with `BIN`. So are other variables or options than the
# first sitting's, and a sitting whose head file is gone. A run without it
# begins the pairing again and takes an earlier one's tables away first, so
# that no table stands under another run's head file.
set -u
SETS=""
while [ $# -gt 0 ]; do
  case "$1" in
    *=*) SETS="$SETS $1"; shift ;;
    *) break ;;
  esac
done
[ $# -ge 3 ] || { echo "usage: pair.sh [VAR=VALUE ...] A B SIZE [bench ab options]" >&2; exit 2; }
A=$1; B=$2; SIZE=$3; shift 3
HERE=$(cd "$(dirname "$0")/.." && pwd)
GIVEN=${BIN:-}
if [ -z "${BIN:-}" ]; then
  t=$(sh "$HERE/scripts/target.sh" "$HERE") || exit 2
  BIN=$t/release/bench
fi
OUT=${OUT:-pairs}
NAME=${NAME:-$A-vs-$B}
[ -x "$BIN" ] || { echo "pair.sh: no bench binary at $BIN (cargo build --release)" >&2; exit 2; }
# The binary's own commit, which a figure is cited at. A second sitting's is
# the first's; else one the script chose is the tree's, of no edited source,
# and one the caller gave is whatever the head file says. A binary from before
# the stamp says none.
stamp=$("$BIN" stamp 2>/dev/null | head -1)
[ -n "$stamp" ] || stamp="no stamp: $BIN"
# What the build is of (`bench/build.rs`, the manifests and the compiler's).
SOURCES="src Cargo.toml Cargo.lock .cargo rust-toolchain.toml bench/src bench/Cargo.toml bench/Cargo.lock bench/build.rs bench/.cargo bench/shim bench/vendor"
H=$OUT/$NAME-$SIZE-head.txt
kept=
if [ "${RESUME:-}" = 1 ]; then
  [ ! -s "$H" ] || kept=$(head -1 "$H")
  for f in "$OUT/$NAME-$SIZE-1.out" "$OUT/$NAME-$SIZE-2.out"; do
    [ -n "$kept" ] || [ ! -s "$f" ] || {
      echo "pair.sh: $f has no head file to say what made it: begin again without RESUME" >&2
      exit 2
    }
  done
fi
if [ -n "$kept" ]; then
  # A head file from before a line of these has none to hold the run to.
  for line in "arms: $A $B" "set:$SETS" "options: $*"; do
    had=$(grep "^${line%%:*}:" "$H" | tail -1)
    [ -z "$had" ] || [ "$had" = "$line" ] || {
      echo "pair.sh: the pairing under way has \"$had\" and this run \"$line\"" >&2
      exit 2
    }
  done
  [ "$stamp" = "$kept" ] || {
    echo "pair.sh: the pairing under way is of $kept and $BIN is of $stamp: name the first one's binary with BIN" >&2
    exit 2
  }
elif [ -z "$GIVEN" ]; then
  head=$(git -C "$HERE" rev-parse HEAD) || exit 2
  # shellcheck disable=SC2086
  edited=$(git -C "$HERE/.." status --porcelain -uno -- $SOURCES) || exit 2
  case "$stamp" in
    "$head "*) ;;
    *)
      echo "pair.sh: $BIN is of $stamp and the tree is at $head: build it, or name it with BIN" >&2
      exit 2
      ;;
  esac
  [ -z "$edited" ] || {
    echo "pair.sh: $BIN is of $head and the tree's sources are edited since: commit and build, or name it with BIN" >&2
    exit 2
  }
fi
mkdir -p "$OUT"
if [ -z "$kept" ]; then
  rm -f "$OUT/$NAME-$SIZE-1.out" "$OUT/$NAME-$SIZE-2.out" || exit 2
  { echo "$stamp"; git -C "$HERE" rev-parse --short HEAD; git -C "$HERE" status --short; echo "arms: $A $B"; echo "set:$SETS"; echo "options: $*"; } > "$H"
fi
UNSET="-u GLIBC_TUNABLES -u MALLOC_ARENA_MAX"
for v in $(env | sed -n 's/^\(SUPDB_[A-Za-z0-9_]*\)=.*/\1/p'); do
  UNSET="$UNSET -u $v"
done
for sitting in 1 2; do
  if [ "$sitting" = 1 ]; then arms=$A,$B; else arms=$B,$A; fi
  f="$OUT/$NAME-$SIZE-$sitting"
  if [ "${RESUME:-}" = 1 ] && grep -q ' quantities: ' "$f.out" 2>/dev/null; then
    echo "pair.sh: sitting $sitting, $arms, kept: its table is whole"
    continue
  fi
  echo "pair.sh: sitting $sitting, $arms, $(date -u +%T)"
  # Under a bound, room above it first (`scripts/room.sh`): a sitting begun
  # with the group above at its limit has its first pass squeezed by it.
  case " $* " in
    *" --bound "*) sh "$HERE/scripts/room.sh" "$BIN" >&2 ;;
  esac
  # shellcheck disable=SC2086
  env $UNSET $SETS "$BIN" ab --arms "$arms" --size "$SIZE" "$@" > "$f.out" 2> "$f.err"
  rc=$?
  if [ $rc -ne 0 ] || ! grep -q ' quantities: ' "$f.out"; then
    echo "pair.sh: sitting $sitting did not finish (exit $rc); see $f.err" >&2
    python3 "$HERE/../scripts/said.py" "$f.err" >&2
    exit 1
  fi
done
echo "pair.sh: done $(date -u +%T); tables in $OUT/$NAME-$SIZE-{1,2}.out"
