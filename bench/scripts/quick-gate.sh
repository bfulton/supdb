#!/bin/sh
# The quick gate: the suite built at the head against the suite built at
# its base, each round a quick row of one rep from each build, alternated a
# process at a time, in two sittings with the order flipped
# (`scripts/alternate.py`), the row split into slices that each run on a
# machine of their own (`scripts/quick-slices.txt`) and read as one family.
# Called as `scripts/check.sh quick`, which decides the base; CI runs its
# phases as jobs of their own.
#
#   QUICK_BASE=SHA sh scripts/quick-gate.sh build   # both binaries, to OUT/bin
#   sh scripts/quick-gate.sh slices                 # the slices' names
#   QUICK_SLICE=NAME sh scripts/quick-gate.sh slice # one slice's two sittings
#   sh scripts/quick-gate.sh read                   # the verdict, the drift, the figures
#   QUICK_BASE=SHA sh scripts/quick-gate.sh all     # every phase, on this machine
#   sh scripts/quick-gate.sh --self-test            # the phases over stand-in binaries
#
# From the environment: QUICK_OUT (default quick-gate), QUICK_ROUNDS the
# rounds a sitting (default 20), ARMS the arms (default the roster) and KEYS
# the keys' shape, as the quick row takes them.
#
# The verdict: a cell worse by a tenth in every sitting fails (1); a sitting
# that did not run, or slices that are not the row, fail (2); a cell the
# rounds could not resolve is printed with its interval and its rounds, and
# fails (3) only where QUICK_UNRESOLVED_FAILS is 1. Both builds run the
# head's plan: the base's binary may predate `--print-plan`, and a base
# that refuses an arm of the head's plan ends its sitting, which did not
# run.
#
# `read` holds the slices to the row first: the arms and rungs each slice
# ran, as `bench run --print-plan` gives them, are every pair of the row's
# plan once, or it exits 2 naming what is missing or doubled. Then the read
# of every slice's sittings is the verdict (`alternate.py read`). Then one
# row of the head's rounds (`alternate.py rows`) is gated against the
# banked rows (`bench gate`) as a report of drift, and the figures are drawn
# from it. Gated on explicit tests and never on `set -e` (CLAUDE.md).
# Itself by a path that holds after the `cd`: `all` and the self-test call
# it again.
self="$(cd "$(dirname "$0")" && pwd -P)/$(basename "$0")"
cd "$(dirname "$0")/.." || exit 2
out=${QUICK_OUT:-quick-gate}
# Whether a cell the rounds could not resolve fails the gate (1) or is
# printed with its interval and its rounds and fails nothing (0). Worse and
# did-not-run fail either way.
unresolved_fails=${QUICK_UNRESOLVED_FAILS:-0}
rounds=${QUICK_ROUNDS:-20}
slices=${QUICK_SLICES:-scripts/quick-slices.txt}

# The options every process of the pairing and every plan shares.
common="--scale quick --reps 1"
[ -n "${KEYS:-}" ] && common="$common --keys $KEYS"

# plan BIN [OPTIONS]: the pairs `ARM RUNG` a run with OPTIONS would measure.
plan() {
  b=$1
  shift
  # Its --out a directory of its own: a binary that took the flag for
  # nothing would measure a row, and write it nowhere the series reads.
  # shellcheck disable=SC2086
  "$b" run $common --print-plan --out "$out/plan-out" "$@" > "$out/plan.txt" || return 2
  grep -q '^arms ' "$out/plan.txt" || {
    echo "quick-gate: $b printed no plan (built before \`bench run --print-plan\`?)" >&2
    return 2
  }
  arms=$(sed -n 's/^arms //p' "$out/plan.txt" | tr ',' ' ')
  rungs=$(sed -n 's/^rungs //p' "$out/plan.txt" | tr ',' ' ')
  for a in $arms; do
    for r in $rungs; do
      echo "$a $r"
    done
  done
}

# roster BIN: the row's arms, comma-separated, as the run chooses them.
roster() {
  if [ -n "${ARMS:-}" ]; then
    plan "$1" --arms "$ARMS" > /dev/null || return 2
  else
    plan "$1" > /dev/null || return 2
  fi
  sed -n 's/^arms //p' "$out/plan.txt"
}

# within LIST ROSTER: the arms of LIST that ROSTER holds, comma-separated.
within() {
  echo "$2" | tr ',' '\n' > "$out/roster.txt"
  echo "$1" | tr ',' '\n' | grep -x -F -f "$out/roster.txt" | paste -sd, -
}

# paired HEAD BASE: the arms the pairing runs, comma-separated: those of the
# head's row the base's plan names too. An arm only the head names is new,
# and one only the base names is removed (OUT/new.txt, OUT/removed.txt):
# neither has a build to be paired with, and the pairing judges nothing of
# either. A base that prints no plan was built before `--print-plan`, and
# runs the head's plan; an arm of it the base refuses ends the sitting, which
# did not run. That case is the base of the change that brings the flag,
# and goes once the flag is on the base.
paired() {
  h=$(roster "$1") || return 2
  : > "$out/new.txt"
  : > "$out/removed.txt"
  # shellcheck disable=SC2086
  if ! "$2" run $common --print-plan --out "$out/plan-out" > "$out/base-plan.txt" ||
    ! grep -q '^arms ' "$out/base-plan.txt"; then
    echo "quick-gate: the base printed no plan, so it runs the head's" >&2
    echo "$h"
    return 0
  fi
  b=$(sed -n 's/^arms //p' "$out/base-plan.txt")
  [ -n "${ARMS:-}" ] && b=$(within "$b" "$ARMS")
  echo "$h" | tr ',' '\n' | grep -v -x -F -f "$(echo "$b" | tr ',' '\n' > "$out/b.txt" && echo "$out/b.txt")" > "$out/new.txt"
  echo "$b" | tr ',' '\n' | grep -v -x -F -f "$(echo "$h" | tr ',' '\n' > "$out/h.txt" && echo "$out/h.txt")" > "$out/removed.txt"
  within "$h" "$b"
}

if [ "${1:-}" = "--self-test" ]; then
  # Stand-ins for the two builds: `run --print-plan` prints the arms and
  # the rungs asked for, `run --out` writes a row whose point reads are its
  # rate file's, and `gate` reports drift (1) or cannot read (2) as its
  # file says. Over them the phases are held to: a head the same as its
  # base reads within with the drift reported and not failed; a head made
  # slower by hand is worse; slices that leave a pair of the row out, or
  # hold one twice, or lack a sitting, are no verdict; and a gate that
  # cannot read the drift's row is no verdict either.
  t=$(mktemp -d) || exit 2
  mkdir -p "$t/bin" || exit 2
  cat > "$t/stub" <<'STUB'
#!/bin/sh
cmd=$1
shift
case $cmd in
  run)
    arms=$(cat "$0.roster" 2>/dev/null || echo a1,a2,c1) top=300000 bottom=0 out="" plan=0
    while [ $# -gt 0 ]; do
      case $1 in
        --arms) arms=$2; shift ;;
        --top) top=$2; shift ;;
        --bottom) bottom=$2; shift ;;
        --out) out=$2; shift ;;
        --print-plan) plan=1 ;;
      esac
      shift
    done
    rungs=""
    for r in 10000 30000 100000 300000 1000000; do
      [ "$r" -ge "$bottom" ] && [ "$r" -le "$top" ] && rungs="$rungs,$r"
    done
    rungs=${rungs#,}
    if [ "$plan" = 1 ]; then
      # A binary from before the flag prints no plan.
      [ -e "$0.stale" ] && exit 0
      echo "arms $arms"
      echo "rungs $rungs"
      exit 0
    fi
    if [ -e "$0.refuse" ] && echo ",$arms," | grep -q ",$(cat "$0.refuse"),"; then
      echo "no arm named $(cat "$0.refuse")" >&2
      exit 2
    fi
    rate=$(cat "$0.rate")
    # A head whose rate swings a sixth either way, round by round.
    if [ -e "$0.swing" ]; then
      n=$(cat "$0.n" 2>/dev/null || echo 0)
      echo $((n + 1)) > "$0.n"
      rate=$((rate + (n % 2) * rate / 3 - rate / 6))
    fi
    mkdir -p "$out/quick" || exit 1
    {
      printf '{"sha": "s", "measurements": [{"workload": "mem-floor", "arm": "floor", "size": null, "quantity": "ops_per_s", "samples": [9.0]}'
      for a in $(echo "$arms" | tr ',' ' '); do
        for r in $(echo "$rungs" | tr ',' ' '); do
          printf ', {"workload": "read", "arm": "%s", "size": %s, "quantity": "reads_per_s", "samples": [%s]}' "$a" "$r" "$rate"
        done
      done
      printf ']}\n'
    } > "$out/quick/20261208T000000Z-s.json"
    ;;
  gate) echo "gate: a report"; exit "$(cat "$0.gate")" ;;
  figures) exit 0 ;;
esac
STUB
  cp "$t/stub" "$t/bin/base" && cp "$t/stub" "$t/bin/head" && chmod +x "$t/bin/base" "$t/bin/head" || exit 2
  echo 1000 > "$t/bin/base.rate"
  echo 1 > "$t/bin/head.gate"
  printf 's1 10000 100000 a1,c1\ns2 10000 100000 a2\n# a comment\ns3 300000 300000 a1,a2,c1,zz\n' > "$t/slices"
  fails=0
  # case NAME RATE SLICES WANT [SLICE TO SKIP]: the phases over the stand-ins.
  check() {
    o="$t/out-$1"
    mkdir -p "$o" && cp -r "$t/bin" "$o/bin" || exit 2
    echo "$2" > "$o/bin/head.rate"
    for name in $(QUICK_SLICES="$3" QUICK_OUT="$o" sh "$self" slices); do
      [ "$name" = "${5:-}" ] && continue
      QUICK_SLICES="$3" QUICK_OUT="$o" QUICK_ROUNDS=10 QUICK_SLICE=$name sh "$self" slice > "$o/slice-$name.txt" 2>&1 || { echo "quick-gate self-test: $1: the slice $name did not run" >&2; sed "s/^/  /" "$o/slice-$name.txt" >&2; exit 2; }
    done
    QUICK_SLICES="$3" QUICK_OUT="$o" QUICK_ROUNDS=10 sh "$self" read > "$o/read.txt" 2>&1
    got=$?
    if [ "$got" -ne "$4" ]; then
      echo "quick-gate self-test: $1 exited $got, not $4" >&2
      sed 's/^/  /' "$o/read.txt" >&2
      fails=1
    fi
  }
  check same 1000 "$t/slices" 0
  grep -q "^gate: a report" "$t/out-same/read.txt" || { echo "quick-gate self-test: no drift report" >&2; fails=1; }
  n=$(python3 -c 'import json,sys; r=json.load(open(sys.argv[1])); print(sorted({len(m["samples"]) for m in r["measurements"]}))' "$t"/out-same/drift/quick/*.json)
  # Every pair of the row in one slice, ten rounds a sitting; the floor in
  # every slice's.
  [ "$n" = "[20, 60]" ] || { echo "quick-gate self-test: the drift's row holds $n samples a cell" >&2; fails=1; }
  check slower 850 "$t/slices" 1
  # A head the rounds cannot resolve is printed and passes, and fails
  # where unresolved is made to fail.
  : > "$t/bin/head.swing"
  check swing 1000 "$t/slices" 0
  grep -q "UNRESOLVED" "$t/out-swing/read.txt" && grep -q "fail nothing" "$t/out-swing/read.txt" \
    || { echo "quick-gate self-test: the unresolved cells not printed" >&2; fails=1; }
  QUICK_UNRESOLVED_FAILS=1 QUICK_SLICES="$t/slices" QUICK_OUT="$t/out-swing" sh "$self" read > /dev/null 2>&1
  [ $? -eq 3 ] || { echo "quick-gate self-test: unresolved made to fail passed" >&2; fails=1; }
  rm "$t/bin/head.swing"
  # An arm both plans name that one build fails to run did not run.
  echo a2 > "$t/bin/base.refuse"
  o="$t/out-refused"
  mkdir -p "$o" && cp -r "$t/bin" "$o/bin" && echo 1000 > "$o/bin/head.rate" || exit 2
  QUICK_SLICES="$t/slices" QUICK_OUT="$o" QUICK_ROUNDS=2 QUICK_SLICE=s2 sh "$self" slice > /dev/null 2>&1
  [ $? -eq 2 ] || { echo "quick-gate self-test: a base that failed an arm ran" >&2; fails=1; }
  # A base built before `--print-plan` runs the head's plan, and the same
  # refusal ends its sitting.
  : > "$t/bin/base.stale"
  o="$t/out-stale-base"
  mkdir -p "$o" && cp -r "$t/bin" "$o/bin" && echo 1000 > "$o/bin/head.rate" || exit 2
  QUICK_SLICES="$t/slices" QUICK_OUT="$o" QUICK_ROUNDS=2 QUICK_SLICE=s2 sh "$self" slice > /dev/null 2>&1
  [ $? -eq 2 ] || { echo "quick-gate self-test: a base with no plan skipped the head's arm" >&2; fails=1; }
  rm "$t/bin/base.refuse"
  check stale-plan 1000 "$t/slices" 0
  rm "$t/bin/base.stale"
  # An arm the base's plan lacks is new, and one the head's lacks removed:
  # each printed and judged by nothing, the rest paired as before.
  echo a1,c1,zz > "$t/bin/base.roster"
  check new 1000 "$t/slices" 0
  grep -q "a2 is new" "$t/out-new/read.txt" && grep -q "zz is removed" "$t/out-new/read.txt" \
    || { echo "quick-gate self-test: the new and removed arms not named" >&2; fails=1; }
  grep -q "^a2 " "$t/out-new/read.txt" && { echo "quick-gate self-test: a new arm was judged" >&2; fails=1; }
  [ -d "$t/out-new/slices/s2-base-first" ] && { echo "quick-gate self-test: a new arm's slice ran" >&2; fails=1; }
  rm "$t/bin/base.roster"
  # Arms named by ARMS: the base's other arms are not of the row, and no
  # arm is removed.
  o="$t/out-armed"
  mkdir -p "$o" && cp -r "$t/bin" "$o/bin" && echo 1000 > "$o/bin/head.rate" || exit 2
  for name in s1 s3; do
    ARMS=a1,c1 QUICK_SLICES="$t/slices" QUICK_OUT="$o" QUICK_ROUNDS=10 QUICK_SLICE=$name sh "$self" slice > /dev/null 2>&1 || exit 2
  done
  ARMS=a1,c1 QUICK_SLICES="$t/slices" QUICK_OUT="$o" sh "$self" read > "$o/read.txt" 2>&1
  [ $? -eq 0 ] && ! grep -q "removed" "$o/read.txt" || { echo "quick-gate self-test: an arm outside ARMS read as removed" >&2; fails=1; }
  printf 's1 10000 100000 a1,c1\ns3 300000 300000 a1,a2,c1\n' > "$t/missing"
  check missing 1000 "$t/missing" 2
  grep -q "in no slice: a2 10000" "$t/out-missing/read.txt" || { echo "quick-gate self-test: the missing pair not named" >&2; fails=1; }
  printf 's1 10000 300000 a1,c1\ns2 10000 100000 a2\ns3 300000 300000 a1,a2,c1\n' > "$t/doubled"
  check doubled 1000 "$t/doubled" 2
  grep -q "in two: a1 300000" "$t/out-doubled/read.txt" || { echo "quick-gate self-test: the doubled pair not named" >&2; fails=1; }
  check unrun 1000 "$t/slices" 2 s2
  grep -q "the slice s2 has no sitting" "$t/out-unrun/read.txt" || { echo "quick-gate self-test: the unrun slice not named" >&2; fails=1; }
  # A rung past the row's top is a pair outside the row.
  printf 's1 10000 100000 a1,c1\ns2 10000 100000 a2\ns3 300000 1000000 a1,a2,c1\n' > "$t/outside"
  check outside 1000 "$t/outside" 2
  grep -q "not of the row: a1 1000000" "$t/out-outside/read.txt" || { echo "quick-gate self-test: the pair outside the row not named" >&2; fails=1; }
  echo 2 > "$t/bin/head.gate"
  check unread 1000 "$t/slices" 2
  echo 1 > "$t/bin/head.gate"
  # A head built before `--print-plan` is no plan, and no verdict.
  check same-again 1000 "$t/slices" 0
  : > "$t/out-same-again/bin/head.stale"
  QUICK_SLICES="$t/slices" QUICK_OUT="$t/out-same-again" sh "$self" read > "$t/stale.txt" 2>&1
  [ $? -eq 2 ] && grep -q "printed no plan" "$t/stale.txt" || { echo "quick-gate self-test: a binary with no plan was read" >&2; fails=1; }
  rm -rf "$t"
  [ "$fails" -eq 0 ] || exit 1
  echo "quick-gate self-test: ok"
  exit 0
fi

mkdir -p "$out" || exit 2
# A binary handed between CI's jobs as an artifact arrives without its
# mode.
for b in "$out/bin/base" "$out/bin/head"; do
  [ -f "$b" ] && chmod +x "$b"
done
case "${1:-}" in
  build)
    [ -n "${QUICK_BASE:-}" ] || { echo "quick-gate: build needs QUICK_BASE" >&2; exit 2; }
    mkdir -p "$out/bin" || exit 2
    cargo build --release --bin bench || exit 2
    base=$(sh scripts/pair-gate.sh --build-base "$QUICK_BASE") || exit 2
    # Without their debug information, which nothing here reads: the
    # binaries travel between the jobs of CI, at a few hundred megabytes
    # each with it.
    objcopy --strip-debug target/release/bench "$out/bin/head" || exit 2
    objcopy --strip-debug "$base" "$out/bin/base" || exit 2
    echo "quick-gate: head $(git rev-parse HEAD), base $QUICK_BASE"
    ;;
  slices)
    sed -n 's/^\([a-z][a-z0-9-]*\) .*/\1/p' "$slices"
    ;;
  slice)
    name=${QUICK_SLICE:-}
    line=$(grep "^$name " "$slices") || { echo "quick-gate: no slice named '$name' in $slices" >&2; exit 2; }
    for b in base head; do
      [ -x "$out/bin/$b" ] || { echo "quick-gate: no $b binary at $out/bin/$b (the build phase)" >&2; exit 2; }
    done
    # shellcheck disable=SC2086
    set -- $line
    bottom=$2 top=$3
    all=$(paired "$out/bin/head" "$out/bin/base") || exit 2
    arms=$(within "$4" "$all")
    if [ -z "$arms" ]; then
      echo "quick-gate: $name holds no arm of this row"
      exit 0
    fi
    for first in base head; do
      echo "quick-gate: $name, $first first, $(date -u +%T)" >&2
      # shellcheck disable=SC2086
      python3 scripts/alternate.py run "$out/bin/base" "$out/bin/head" "$out/slices/$name-$first-first" \
        --first "$first" --rounds "$rounds" -- run $common --top "$top" --bottom "$bottom" --arms "$arms" \
        || { echo "quick-gate: the sitting $name, $first first, did not run" >&2; exit 2; }
    done
    ;;
  read)
    head="$out/bin/head"
    for b in base head; do
      [ -x "$out/bin/$b" ] || { echo "quick-gate: no $b binary at $out/bin/$b (the build phase)" >&2; exit 2; }
    done
    all=$(paired "$head" "$out/bin/base") || exit 2
    while read -r a; do
      [ -n "$a" ] && echo "quick-gate: $a is new, with no base to pair it with: judged by nothing"
    done < "$out/new.txt"
    while read -r a; do
      [ -n "$a" ] && echo "quick-gate: $a is removed, with no head to pair it with: judged by nothing"
    done < "$out/removed.txt"
    [ -n "$all" ] || { echo "quick-gate: no arm of the row is in both builds" >&2; exit 2; }
    plan "$head" --arms "$all" | sort > "$out/want.txt" || exit 2
    : > "$out/got.txt"
    dirs=""
    while read -r name bottom top list; do
      case "$name" in ''|'#'*) continue ;; esac
      arms=$(within "$list" "$all")
      [ -n "$arms" ] || continue
      plan "$head" --top "$top" --bottom "$bottom" --arms "$arms" >> "$out/got.txt" || exit 2
      for first in base head; do
        d="$out/slices/$name-$first-first"
        [ -d "$d" ] || { echo "quick-gate: the slice $name has no sitting $first first ($d)" >&2; exit 2; }
        dirs="$dirs $d"
      done
    done < "$slices"
    sort "$out/got.txt" > "$out/got-sorted.txt"
    missing=$(comm -23 "$out/want.txt" "$out/got-sorted.txt")
    outside=$(sort -u "$out/got-sorted.txt" | comm -13 "$out/want.txt" -)
    doubled=$(uniq -d "$out/got-sorted.txt")
    if [ -n "$missing" ] || [ -n "$outside" ] || [ -n "$doubled" ]; then
      echo "quick-gate: the slices are not the row" >&2
      [ -n "$missing" ] && echo "  in no slice: $(echo "$missing" | paste -sd, -)" >&2
      [ -n "$outside" ] && echo "  not of the row: $(echo "$outside" | paste -sd, -)" >&2
      [ -n "$doubled" ] && echo "  in two: $(echo "$doubled" | paste -sd, -)" >&2
      exit 2
    fi
    # shellcheck disable=SC2086
    python3 scripts/alternate.py read $dirs
    verdict=$?
    # The drift: the head's rounds as one row, against the banked rows.
    rm -rf "$out/drift" && mkdir -p "$out/drift/quick" || exit 2
    row="$out/drift/quick/$(basename "$(ls "$out"/slices/*/1-head.row/quick/*.json | head -n 1)")"
    # shellcheck disable=SC2086
    python3 scripts/alternate.py rows head $dirs > "$row" || exit 2
    echo
    echo "drift: the head's rounds against the banked rows, a report (bench gate)"
    "$head" gate "$row" --runs runs
    [ $? -eq 2 ] && exit 2
    "$head" figures --runs "$out/drift" --out "$out/figures" --scale quick > /dev/null || exit 2
    if [ "$verdict" -eq 3 ] && [ "$unresolved_fails" != 1 ]; then
      echo "quick-gate: the unresolved cells are printed above with their intervals and rounds, and fail nothing"
      exit 0
    fi
    exit "$verdict"
    ;;
  all)
    sh "$self" build || exit $?
    for name in $(sh "$self" slices); do
      QUICK_SLICE=$name sh "$self" slice || exit $?
    done
    sh "$self" read
    exit $?
    ;;
  *)
    echo "usage: quick-gate.sh build|slices|slice|read|all" >&2
    exit 2
    ;;
esac
