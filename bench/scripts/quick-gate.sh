#!/bin/sh
# The quick gate: the suite built at the head against the suite built at
# its base, each round a quick row of one rep from each build, alternated a
# process at a time, in two sittings with the order flipped
# (`scripts/alternate.py`), the row split into slices whose sittings each
# run on a machine of their own (`scripts/quick-slices.txt`) and read as
# one family. Within a sitting both builds alternate on one machine, so its
# speed is common to both sides of every round's ratio, and the read holds
# the two sittings to lean the same way.
# Called as `scripts/check.sh quick`, which decides the base; CI runs its
# phases as jobs of their own.
#
#   QUICK_BASE=SHA sh scripts/quick-gate.sh build   # both binaries, to OUT/bin
#   sh scripts/quick-gate.sh slices                 # the slices' names
#   QUICK_SLICE=NAME sh scripts/quick-gate.sh slice # one slice's two sittings
#   QUICK_SLICE=NAME QUICK_SITTING=base|head sh scripts/quick-gate.sh slice
#                                                   # one of them, base or head first
#   sh scripts/quick-gate.sh red                    # the red input: the liar worse, the head against itself not
#   sh scripts/quick-gate.sh read                   # the red input, then the verdict, the drift, the figures
#   QUICK_BASE=SHA sh scripts/quick-gate.sh all     # every phase, on this machine
#   sh scripts/quick-gate.sh --self-test            # the phases over stand-in binaries
#
# From the environment: QUICK_OUT (default quick-gate), QUICK_ROUNDS the
# rounds a sitting (default 20), ARMS the arms (default the roster) and KEYS
# the keys' shape, as the quick row takes them.
#
# The verdict is `alternate.py read`'s over the engine arms' cells: a cell
# whose interval lies wholly on the worse side fails (1); every other cell
# is printed with its interval, its rounds and its half-width, and fails
# nothing; a sitting that did not run, or slices that are not the row,
# fail (2). The pairing runs the arms both builds' plans name; an arm one
# names alone is new or removed, printed and judged by nothing. Whether the
# base's binary has `--print-plan` is read from its source at the build,
# never by running it: a binary from before the flag takes it for nothing
# and measures a whole row. Such a base runs the head's plan, and an arm of
# it the base refuses ends the sitting, which did not run.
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
rounds=${QUICK_ROUNDS:-20}
slices=${QUICK_SLICES:-scripts/quick-slices.txt}
# The quantities a change removes on purpose, each with its reason.
removed=${QUICK_REMOVED:-scripts/quick-removed.txt}

# The options every process of the pairing and every plan shares.
common="--scale quick --reps 1"
[ -n "${KEYS:-}" ] && common="$common --keys $KEYS"

# red_exit ST: what a red input answers for a read that ended ST where
# another answer was wanted: 1 where the read gave a verdict (0 or 1), the
# wrong one, and 2 for anything else -- its own 2, a kill's 137, a
# command not found -- which is a read that did not run, and is no "worse".
red_exit() {
  case "$1" in
    0 | 1) echo 1 ;;
    *) echo 2 ;;
  esac
}

# suites_of FILE: `same` or `differ`, the first word of the base's suite
# record (`pair-gate.sh --build-base`), or nothing and 2 where the file
# says neither.
suites_of() {
  so=$(sed -n '1s/ .*//p' "$1" 2>/dev/null)
  case "$so" in
    same | differ) echo "$so" ;;
    *)
      echo "quick-gate: $1 does not say which suite the base's binary carries (the build phase)" >&2
      return 2
      ;;
  esac
}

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
  # Names of its own: a POSIX shell has no locals, and the caller's
  # `arms` is a comma-separated list it hands to `bench run`.
  plan_arms=$(sed -n 's/^arms //p' "$out/plan.txt" | tr ',' ' ')
  plan_rungs=$(sed -n 's/^rungs //p' "$out/plan.txt" | tr ',' ' ')
  for plan_a in $plan_arms; do
    for plan_r in $plan_rungs; do
      echo "$plan_a $plan_r"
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
# either. Whether the base has a plan to give is what the build phase read
# from its source (OUT/bin/base.plans). A base from before `--print-plan`
# runs the head's plan; an arm of it the base refuses ends the sitting,
# which did not run. That case is the base of the change that brings the
# flag, and goes once the flag is on the base.
paired() {
  h=$(roster "$1") || return 2
  : > "$out/new.txt"
  : > "$out/removed.txt"
  case "$(cat "$out/bin/base.plans" 2>/dev/null)" in
    yes) ;;
    no)
      echo "quick-gate: the base was built before \`bench run --print-plan\`, so it runs the head's plan" >&2
      echo "$h"
      return 0
      ;;
    *)
      echo "quick-gate: $out/bin/base.plans does not say whether the base has a plan (the build phase)" >&2
      return 2
      ;;
  esac
  # shellcheck disable=SC2086
  "$2" run $common --print-plan --out "$out/plan-out" > "$out/base-plan.txt" || return 2
  grep -q '^arms ' "$out/base-plan.txt" || {
    echo "quick-gate: the base printed no plan, where its source has the flag" >&2
    return 2
  }
  b=$(sed -n 's/^arms //p' "$out/base-plan.txt")
  [ -n "${ARMS:-}" ] && b=$(within "$b" "$ARMS")
  echo "$h" | tr ',' '\n' | grep -v -x -F -f "$(echo "$b" | tr ',' '\n' > "$out/b.txt" && echo "$out/b.txt")" > "$out/new.txt"
  echo "$b" | tr ',' '\n' | grep -v -x -F -f "$(echo "$h" | tr ',' '\n' > "$out/h.txt" && echo "$out/h.txt")" > "$out/removed.txt"
  within "$h" "$b"
}

# passes_of BIN: the passes BIN's `run` names, comma-separated, as its
# refusal of a pass nobody has lists them. A base from before any flag
# that would print them says so this way too.
passes_of() {
  # shellcheck disable=SC2086
  "$1" run $common --passes no-such-pass --out "$out/plan-out" 2>&1 \
    | sed -n 's/^no pass named .*; the passes are \([a-z0-9,-]*\)$/\1/p'
}

# left_out HEAD BASE: `--without LIST` for the head's processes of a
# sitting, the passes the head names and the base does not; nothing where
# the base names every pass of the head's. The base runs its row as it
# always has and the head its row less those passes (`bench run
# --without`): never a list of names, which is not the row, since a list
# turns the threaded mixes on for every arm and the row's own off. A pass
# one build alone runs has no cell to pair, and it changes what stands
# before the phases both run: the head's `multi`, a store loaded and
# removed straight before `recover`, read as the recovery's loss against
# a base that had none. A pass the base alone names cannot be taken out
# of a base that has no such flag, and is refused. The passes left out go
# to OUT/left-out.txt, one a line, for the read to name.
left_out() {
  lo_h=$(passes_of "$1") lo_b=$(passes_of "$2")
  if [ -z "$lo_h" ] || [ -z "$lo_b" ]; then
    echo "quick-gate: a build does not say which passes it runs (head: '$lo_h', base: '$lo_b')" >&2
    return 2
  fi
  lo_gone=""
  for lo_p in $(echo "$lo_b" | tr ',' ' '); do
    echo ",$lo_h," | grep -q ",$lo_p," || lo_gone="$lo_gone $lo_p"
  done
  if [ -n "$lo_gone" ]; then
    echo "quick-gate: the base names passes the head does not ($lo_gone): a base cannot be told to leave a pass out, and a pairing with it in the base's rounds alone would judge the phases after it" >&2
    return 2
  fi
  : > "$out/left-out.txt"
  lo_list=""
  for lo_p in $(echo "$lo_h" | tr ',' ' '); do
    if ! echo ",$lo_b," | grep -q ",$lo_p,"; then
      lo_list="$lo_list,$lo_p"
      echo "$lo_p" >> "$out/left-out.txt"
    fi
  done
  [ -n "$lo_list" ] && echo "--without ${lo_list#,}"
  return 0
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
    arms=$(cat "$0.roster" 2>/dev/null || echo supdb-a,supdb-b,lmdb-c) top=300000 bottom=0 out="" plan=0 passes="" without=""
    while [ $# -gt 0 ]; do
      case $1 in
        --arms) arms=$2; shift ;;
        --top) top=$2; shift ;;
        --bottom) bottom=$2; shift ;;
        --out) out=$2; shift ;;
        --print-plan) plan=1 ;;
        --passes) passes=$2; shift ;;
        --without) without=$2; shift ;;
      esac
      shift
    done
    # As `bench run` does: a pass it does not name is refused with the
    # ones it does, and a row of some passes goes under passes/.
    mine=$(cat "$0.passes" 2>/dev/null || echo load,read)
    for p in $(echo "$passes,$without" | tr ',' ' '); do
      echo ",$mine," | grep -q ",$p," || { echo "no pass named \"$p\"; the passes are $mine" >&2; exit 2; }
    done
    under=""
    [ -n "$passes$without" ] && under=/passes
    # A list of names is not the row: it turns the threaded mixes on for
    # every arm, a cell of their own here. The row less some is the row's.
    ran=$mine
    [ -n "$passes" ] && ran="$passes,threads-all"
    for p in $(echo "$without" | tr ',' ' '); do
      ran=$(echo ",$ran," | sed "s/,$p,/,/" | sed 's/^,//; s/,$//')
    done
    # As `bench run` does: an arm's name has no space in it.
    case "$arms" in *" "*) echo "no arm named $arms" >&2; exit 2 ;; esac
    rungs=""
    for r in 10000 30000 100000 300000 1000000; do
      [ "$r" -ge "$bottom" ] && [ "$r" -le "$top" ] && rungs="$rungs,$r"
    done
    rungs=${rungs#,}
    if [ "$plan" = 1 ]; then
      # A binary from before the flag prints no plan; the test counts
      # whether the gate asked one.
      : > "$0.asked"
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
    # The red input's rows, which hold no slice's quirks.
    red=0
    case "$out" in */red/*) red=1 ;; esac
    # The liar: the head's rate, its engine arms' a tenth lower, unless it
    # is told to report as measured, by a file or as `bench` is
    # (`SUPDB_LIAR_HONEST`), and is not deaf to it.
    lie=0
    if [ "$(basename "$0")" = liar ]; then
      rate=$(cat "$(dirname "$0")/head.rate")
      lie=1
      [ -e "$0.honest" ] && lie=0
      [ -n "${SUPDB_LIAR_HONEST:-}" ] && [ ! -e "$0.deaf" ] && lie=0
    fi
    # A head whose rate swings a sixth either way, round by round, on
    # every arm but the red input's, or on the one arm its file names.
    swung=$rate swings=""
    if [ -e "$0.swing" ] && [ "$red" = 0 ]; then
      n=$(cat "$0.n" 2>/dev/null || echo 0)
      echo $((n + 1)) > "$0.n"
      swung=$((rate + (n % 2) * rate / 3 - rate / 6))
      swings=$(cat "$0.swing")
      [ -n "$swings" ] || rate=$swung
    fi
    out=$out$under
    mkdir -p "$out/quick" || exit 1
    # A head's self-pairing in the red input that does not run: its rows
    # there hold a pass the bound killed.
    killed=""
    case "$out" in */self-*) [ -e "$0.selfbad" ] && killed=', "killed": [{"arm": "supdb", "size": 10000, "rep": 1}]' ;; esac
    # Its moved suite's part that does not run: the honest liar's rows hold
    # a pass the bound killed.
    case "$out" in */moved-*) [ -e "$0.movedbad" ] && killed=', "killed": [{"arm": "supdb", "size": 10000, "rep": 1}]' ;; esac
    {
      printf '{"sha": "s"%s, "measurements": [{"workload": "mem-floor", "arm": "floor", "size": null, "quantity": "ops_per_s", "samples": [9.0]}' "$killed"
      # A cell the base measures and the head does not: a removal.
      [ -e "$0.gone" ] && printf ', {"workload": "load", "arm": "%s", "size": %s, "quantity": "commit_p50_us", "samples": [3.0]}' "${arms%%,*}" "${rungs%%,*}"
      # A phase that did no operation: its rate beside it reads as one
      # that did.
      [ -e "$0.idle" ] && [ "$red" = 0 ] && printf ', {"workload": "read", "arm": "%s", "size": %s, "quantity": "ops", "samples": [0.0]}' "${arms%%,*}" "${rungs%%,*}"
      # A rung no plan names.
      [ -e "$0.extra" ] && [ "$red" = 0 ] && printf ', {"workload": "read", "arm": "supdb-a", "size": 1000000, "quantity": "reads_per_s", "samples": [5.0]}'
      # A pass of its own, where the run takes it: a cell no build
      # without the pass has, and a slower read after it.
      lied=$rate
      case ${arms%%,*} in supdb*) [ "$lie" = 1 ] && lied=$((rate * 9 / 10)) ;; esac
      case ",$ran," in *,threads-all,*)
        printf ', {"workload": "threads-A", "arm": "%s", "size": %s, "quantity": "ops_per_s", "samples": [%s]}' "${arms%%,*}" "${rungs%%,*}" "$lied" ;;
      esac
      case ",$ran," in *,multi,*)
        printf ', {"workload": "multi", "arm": "%s", "size": %s, "quantity": "reads_per_s", "samples": [%s]}' "${arms%%,*}" "${rungs%%,*}" "$lied"
        rate=$((rate * 8 / 10)) ;;
      esac
      for a in $(echo "$arms" | tr ',' ' '); do
        for r in $(echo "$rungs" | tr ',' ' '); do
          # A comparator is one code in both builds: the base's rate,
          # whatever the head's is made, but where a swing takes it.
          v=$rate
          case $a in
            supdb*) ;;
            *)
              if [ ! -e "$0.swing" ] || { [ -n "$swings" ] && [ "$a" != "$swings" ]; }; then
                v=$(cat "$(dirname "$0")/base.rate")
              fi
              ;;
          esac
          # A sitting's lean at one rung (`PCT RUNG`), every arm of the
          # head's rows there alike, engine and comparator; and the
          # engine's arms there a percentage of the lean of their own.
          if [ -e "$0.lean" ] && [ "$red" = 0 ] && [ "$r" = "$(cut -d' ' -f2 "$0.lean")" ]; then
            v=$((v * $(cut -d' ' -f1 "$0.lean") / 100))
            case $a in supdb*) [ -e "$0.engine" ] && v=$((v * $(cat "$0.engine") / 100)) ;; esac
          fi
          case $a in supdb*) [ "$lie" = 1 ] && v=$((v * 9 / 10)) ;; esac
          [ "$a" = "$swings" ] && v=$swung
          printf ', {"workload": "read", "arm": "%s", "size": %s, "quantity": "reads_per_s", "samples": [%s]}' "$a" "$r" "$v"
        done
      done
      printf ']}\n'
    } > "$out/quick/20261208T000000Z-s.json"
    # A liar whose rows a sitting takes and the read cannot: each holds a
    # pass the bound killed, so its read dies with an empty table.
    if [ "$(basename "$0")" = liar ] && [ -e "$0.broken" ]; then
      sed 's/^{"sha": "s"/{"sha": "s", "killed": [{"arm": "supdb", "size": 10000, "rep": 1}]/' \
        "$out/quick/20261208T000000Z-s.json" > "$out/quick/k" && mv "$out/quick/k" "$out/quick/20261208T000000Z-s.json"
    fi
    ;;
  gate) echo "gate: a report"; exit "$(cat "$0.gate")" ;;
  figures) exit 0 ;;
esac
STUB
  cp "$t/stub" "$t/bin/base" && cp "$t/stub" "$t/bin/head" && cp "$t/stub" "$t/bin/liar" \
    && chmod +x "$t/bin/base" "$t/bin/head" "$t/bin/liar" || exit 2
  # Three builds are three contents: a sitting records each binary's, and
  # one binary paired with itself is no pairing.
  for b in base head liar; do
    echo "# the $b" >> "$t/bin/$b"
  done
  echo 1000 > "$t/bin/base.rate"
  echo 1 > "$t/bin/head.gate"
  echo yes > "$t/bin/base.plans"
  echo "same the base's suite is the head's, bench/ one tree at both" > "$t/bin/base.suite"
  printf 's1 10000 100000 supdb-a,lmdb-c\ns2 10000 100000 supdb-b\n# a comment\ns3 300000 300000 supdb-a,supdb-b,lmdb-c,zz\n' > "$t/slices"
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
  grep -q "^quick-gate: the base's binary: the base's suite is the head's" "$t/out-same/read.txt" \
    || { echo "quick-gate self-test: the read does not say which suite the base carries" >&2; fails=1; }
  # One suite in both builds: the comparators are one code, and a lean of
  # the sitting at a rung, every arm alike, is no loss of the engine's;
  # an engine past the lean is worse; and under two suites, where the
  # head's suite did not build over the base's engine, no lean holds.
  echo "96 300000" > "$t/bin/head.lean"
  echo 101 > "$t/bin/head.engine"
  check leaned 1000 "$t/slices" 0
  grep -q "leaned, no further than lmdb-c's read reads_per_s at 0.960x in its pass" "$t/out-leaned/read.txt" \
    && grep -q "; 2 within their pass's lean" "$t/out-leaned/read.txt" \
    || { echo "quick-gate self-test: a lean of the sitting was not held" >&2; sed 's/^/  /' "$t/out-leaned/read.txt" >&2; fails=1; }
  # A comparator of another slice, on machines of its own, holds nothing:
  # at ten thousand keys supdb-b's slice has none.
  echo "96 10000" > "$t/bin/head.lean"
  check other-slice 1000 "$t/slices" 1
  grep -q "^supdb-b .* 10000 .*WORSE" "$t/out-other-slice/read.txt" && grep -q "^supdb-a .* 10000 .*leaned" "$t/out-other-slice/read.txt" \
    || { echo "quick-gate self-test: a comparator of another slice held a cell" >&2; sed 's/^/  /' "$t/out-other-slice/read.txt" >&2; fails=1; }
  echo "96 300000" > "$t/bin/head.lean"
  echo 90 > "$t/bin/head.engine"
  check past-lean 1000 "$t/slices" 1
  echo 101 > "$t/bin/head.engine"
  echo "differ the base's own suite, since the head's does not build over the base's engine" > "$t/bin/base.suite"
  check two-suites 1000 "$t/slices" 1
  grep -q "^quick-gate: the base's binary: the base's own suite" "$t/out-two-suites/read.txt" && ! grep -q "leaned" "$t/out-two-suites/read.txt" \
    || { echo "quick-gate self-test: two suites were held to a lean" >&2; sed 's/^/  /' "$t/out-two-suites/read.txt" >&2; fails=1; }
  rm "$t/bin/head.lean" "$t/bin/head.engine"
  echo "same the base's suite is the head's, bench/ one tree at both" > "$t/bin/base.suite"
  # No word of the suite, or a word the read has none for, is no verdict.
  for word in none bogus; do
    cp -r "$t/out-same" "$t/out-suite-$word" || exit 2
    if [ "$word" = none ]; then rm "$t/out-suite-$word/bin/base.suite"; else echo "one suite" > "$t/out-suite-$word/bin/base.suite"; fi
    QUICK_SLICES="$t/slices" QUICK_OUT="$t/out-suite-$word" sh "$self" read > "$t/suite-$word.txt" 2>&1
    [ $? -eq 2 ] && grep -q "does not say which suite the base's binary carries" "$t/suite-$word.txt" \
      || { echo "quick-gate self-test: a read with $word word of the base's suite ran" >&2; sed 's/^/  /' "$t/suite-$word.txt" >&2; fails=1; }
  done
  # A pass the head alone names, which slows the read after it: the
  # head's rounds run its row less that pass, the base's its row, the
  # read says so, and the read after it is paired like for like. No
  # sitting names its passes, which would not be the row: no arm gets a
  # threaded mix the row does not give it. Where the base names the pass
  # too, both run it.
  # (The red input's liar is the head's source, and names what it names.)
  echo load,read,multi > "$t/bin/head.passes"
  echo load,read,multi > "$t/bin/liar.passes"
  check headpass 1000 "$t/slices" 0
  grep -q "^quick-gate: the pass multi is the head's alone: left out of the pairing" "$t/out-headpass/read.txt" \
    && grep -q "^head_args --without multi$" "$t/out-headpass/slices/s1-base-first/sitting.txt" \
    && ! grep -q -e "--passes" -e "--without" -e "mixes-threaded" "$t/out-headpass/slices/s1-base-first/1-base.out" "$t/out-headpass/slices/s1-base-first/1-base.err" \
    && ! grep -q "^process .*--passes" "$t"/out-headpass/slices/*/sitting.txt \
    && ! grep -q '"multi"' "$t"/out-headpass/slices/s1-base-first/1-head.row/passes/quick/*.json \
    && ! grep -q '"threads-A"' "$t"/out-headpass/slices/*/1-head.row/passes/quick/*.json "$t"/out-headpass/slices/*/1-base.row/quick/*.json \
    || { echo "quick-gate self-test: a pass the head alone names was not left out and said" >&2; sed 's/^/  /' "$t/out-headpass/read.txt" >&2; fails=1; }
  echo load,read,multi > "$t/bin/base.passes"
  check bothpass 1000 "$t/slices" 0
  ! grep -q "left out of the pairing" "$t/out-bothpass/read.txt" \
    && ! grep -q -e "--passes" -e "head_args" "$t/out-bothpass/slices/s1-base-first/sitting.txt" \
    && grep -q '"multi"' "$t"/out-bothpass/slices/s1-base-first/1-head.row/quick/*.json \
    || { echo "quick-gate self-test: a pass both builds name was not run" >&2; sed 's/^/  /' "$t/out-bothpass/read.txt" >&2; fails=1; }
  # Sittings whose head ran other passes than this read's builds call for
  # are no verdict: here the base has lost the pass since they ran.
  rm "$t/out-bothpass/bin/base.passes"
  QUICK_SLICES="$t/slices" QUICK_OUT="$t/out-bothpass" QUICK_ROUNDS=10 sh "$self" read > "$t/out-bothpass/read2.txt" 2>&1
  [ $? -eq 2 ] && grep -q "ran its head with 'the whole row', where this read's builds want '--without multi'" "$t/out-bothpass/read2.txt" \
    || { echo "quick-gate self-test: sittings of other passes were read" >&2; sed 's/^/  /' "$t/out-bothpass/read2.txt" >&2; fails=1; }
  # A pass the base alone names cannot be taken out of it: no sitting.
  rm "$t/bin/head.passes" "$t/bin/liar.passes"
  echo load,read,multi > "$t/bin/base.passes"
  o="$t/out-basepass"
  mkdir -p "$o" && cp -r "$t/bin" "$o/bin" && echo 1000 > "$o/bin/head.rate" || exit 2
  QUICK_SLICES="$t/slices" QUICK_OUT="$o" QUICK_ROUNDS=2 QUICK_SLICE=s2 sh "$self" slice > "$o/slice.txt" 2>&1
  [ $? -eq 2 ] && grep -q "the base names passes the head does not ( multi)" "$o/slice.txt" \
    || { echo "quick-gate self-test: a pass the base alone names ran" >&2; sed 's/^/  /' "$o/slice.txt" >&2; fails=1; }
  rm "$t/bin/base.passes"
  # A build that does not say its passes is no sitting.
  o="$t/out-mute"
  mkdir -p "$o" && cp -r "$t/bin" "$o/bin" && echo 1000 > "$o/bin/head.rate" || exit 2
  sed 's/the passes are/the passes were/' "$o/bin/base" > "$o/bin/b" && mv "$o/bin/b" "$o/bin/base" && chmod +x "$o/bin/base" || exit 2
  QUICK_SLICES="$t/slices" QUICK_OUT="$o" QUICK_ROUNDS=2 QUICK_SLICE=s2 sh "$self" slice > "$o/slice.txt" 2>&1
  [ $? -eq 2 ] && grep -q "does not say which passes it runs" "$o/slice.txt" \
    || { echo "quick-gate self-test: a build that names no pass ran" >&2; fails=1; }
  rm -f "$t/bin/head.passes" "$t/bin/base.passes" "$t/bin/liar.passes"
  # A head the rounds cannot resolve in one arm is printed and passes,
  # the line saying what the pass saw: the cells held within a tenth,
  # and the widths of the rest.
  echo supdb-b > "$t/bin/head.swing"
  check swing 1000 "$t/slices" 0
  grep -q " unresolved$" "$t/out-swing/read.txt" || { echo "quick-gate self-test: the unresolved cells not printed" >&2; fails=1; }
  grep -q "^8 engine cells: 0 worse; 4 held within a tenth, 0 better by more than a tenth; 4 unresolved, a loss under their half-widths not seen: median " "$t/out-swing/read.txt" \
    && grep -q "^no loss the rounds can see$" "$t/out-swing/read.txt" \
    || { echo "quick-gate self-test: the pass does not say what it saw" >&2; sed 's/^/  /' "$t/out-swing/read.txt" >&2; fails=1; }
  # A head the rounds resolve in no engine cell is not judged to a tenth:
  # no verdict, and no pass.
  : > "$t/bin/head.swing"
  check swing-all 1000 "$t/slices" 2
  grep -q "not judged to a tenth: not one of the 8 engine cells" "$t/out-swing-all/read.txt" && ! grep -q "^no loss the rounds can see$" "$t/out-swing-all/read.txt" \
    || { echo "quick-gate self-test: a read that saw a tenth nowhere passed" >&2; sed 's/^/  /' "$t/out-swing-all/read.txt" >&2; fails=1; }
  rm "$t/bin/head.swing"
  # An arm both plans name that one build fails to run did not run.
  echo supdb-b > "$t/bin/base.refuse"
  o="$t/out-refused"
  mkdir -p "$o" && cp -r "$t/bin" "$o/bin" && echo 1000 > "$o/bin/head.rate" || exit 2
  QUICK_SLICES="$t/slices" QUICK_OUT="$o" QUICK_ROUNDS=2 QUICK_SLICE=s2 sh "$self" slice > /dev/null 2>&1
  [ $? -eq 2 ] || { echo "quick-gate self-test: a base that failed an arm ran" >&2; fails=1; }
  # A base whose source has no `--print-plan` is never asked for one, and
  # runs the head's plan: the same refusal ends its sitting.
  : > "$t/bin/base.stale"
  echo no > "$t/bin/base.plans"
  o="$t/out-stale-base"
  mkdir -p "$o" && cp -r "$t/bin" "$o/bin" && echo 1000 > "$o/bin/head.rate" || exit 2
  QUICK_SLICES="$t/slices" QUICK_OUT="$o" QUICK_ROUNDS=2 QUICK_SLICE=s2 sh "$self" slice > /dev/null 2>&1
  [ $? -eq 2 ] || { echo "quick-gate self-test: a base with no plan skipped the head's arm" >&2; fails=1; }
  rm "$t/bin/base.refuse"
  check stale-plan 1000 "$t/slices" 0
  [ -e "$t/out-stale-plan/bin/base.asked" ] && { echo "quick-gate self-test: a base with no plan was run for one" >&2; fails=1; }
  rm "$t/bin/base.stale"
  echo yes > "$t/bin/base.plans"
  # No word of the base's plan is no verdict.
  cp -r "$t/out-same" "$t/out-unplanned" && rm "$t/out-unplanned/bin/base.plans" || exit 2
  QUICK_SLICES="$t/slices" QUICK_OUT="$t/out-unplanned" sh "$self" read > "$t/unplanned.txt" 2>&1
  [ $? -eq 2 ] && grep -q "does not say whether the base has a plan" "$t/unplanned.txt" \
    || { echo "quick-gate self-test: a base with no word of its plan was read" >&2; fails=1; }
  # An arm the base's plan lacks is new, and one the head's lacks removed:
  # each printed and judged by nothing, the rest paired as before.
  echo supdb-a,lmdb-c,zz > "$t/bin/base.roster"
  # An arm the base names and the head does not is declared removed with
  # its reason, or the read is no verdict.
  check new 1000 "$t/slices" 2
  grep -q "declared removed nowhere.* zz" "$t/out-new/read.txt" || { echo "quick-gate self-test: an undeclared removed arm was read" >&2; fails=1; }
  printf 'arm zz  # the change retires it\n' > "$t/removed-arm"
  QUICK_REMOVED="$t/removed-arm" QUICK_SLICES="$t/slices" QUICK_OUT="$t/out-new" sh "$self" read > "$t/out-new/read.txt" 2>&1
  [ $? -eq 0 ] || { echo "quick-gate self-test: a declared removed arm was refused" >&2; sed 's/^/  /' "$t/out-new/read.txt" >&2; fails=1; }
  grep -q "supdb-b is new" "$t/out-new/read.txt" && grep -q "zz is removed, declared" "$t/out-new/read.txt" \
    || { echo "quick-gate self-test: the new and removed arms not named" >&2; fails=1; }
  printf 'arm zz\n' > "$t/removed-arm"
  QUICK_REMOVED="$t/removed-arm" QUICK_SLICES="$t/slices" QUICK_OUT="$t/out-new" sh "$self" read > /dev/null 2>&1
  [ $? -eq 2 ] || { echo "quick-gate self-test: an arm declared removed with no reason was read" >&2; fails=1; }
  printf 'arm zz  # the change retires it\narm supdb-a  # a mistake\n' > "$t/removed-arm"
  QUICK_REMOVED="$t/removed-arm" QUICK_SLICES="$t/slices" QUICK_OUT="$t/out-new" sh "$self" read > "$t/kept.txt" 2>&1
  [ $? -eq 2 ] && grep -q "still named by the head: supdb-a" "$t/kept.txt" || { echo "quick-gate self-test: a declared arm the head names was read" >&2; fails=1; }
  grep -q "^supdb-b " "$t/out-new/read.txt" && { echo "quick-gate self-test: a new arm was judged" >&2; fails=1; }
  [ -d "$t/out-new/slices/s2-base-first" ] && { echo "quick-gate self-test: a new arm's slice ran" >&2; fails=1; }
  rm "$t/bin/base.roster"
  # Arms named by ARMS: the base's other arms are not of the row, and no
  # arm is removed.
  o="$t/out-armed"
  mkdir -p "$o" && cp -r "$t/bin" "$o/bin" && echo 1000 > "$o/bin/head.rate" || exit 2
  for name in s1 s3; do
    ARMS=supdb-a,lmdb-c QUICK_SLICES="$t/slices" QUICK_OUT="$o" QUICK_ROUNDS=10 QUICK_SLICE=$name sh "$self" slice > /dev/null 2>&1 || exit 2
  done
  ARMS=supdb-a,lmdb-c QUICK_SLICES="$t/slices" QUICK_OUT="$o" sh "$self" read > "$o/read.txt" 2>&1
  [ $? -eq 0 ] && ! grep -q "removed" "$o/read.txt" || { echo "quick-gate self-test: an arm outside ARMS read as removed" >&2; fails=1; }
  printf 's1 10000 100000 supdb-a,lmdb-c\ns3 300000 300000 supdb-a,supdb-b,lmdb-c\n' > "$t/missing"
  check missing 1000 "$t/missing" 2
  grep -q "in no slice: supdb-b 10000" "$t/out-missing/read.txt" || { echo "quick-gate self-test: the missing pair not named" >&2; fails=1; }
  printf 's1 10000 300000 supdb-a,lmdb-c\ns2 10000 100000 supdb-b\ns3 300000 300000 supdb-a,supdb-b,lmdb-c\n' > "$t/doubled"
  check doubled 1000 "$t/doubled" 2
  grep -q "in two: .*supdb-a 300000" "$t/out-doubled/read.txt" || { echo "quick-gate self-test: the doubled pair not named" >&2; fails=1; }
  check unrun 1000 "$t/slices" 2 s2
  # Each sitting on a machine of its own reads as both on one; a slice
  # whose second sitting never ran is no verdict, and a sitting the gate
  # has no name for runs nothing.
  o="$t/out-apart"
  mkdir -p "$o" && cp -r "$t/bin" "$o/bin" && echo 1000 > "$o/bin/head.rate" || exit 2
  for name in $(QUICK_SLICES="$t/slices" QUICK_OUT="$o" sh "$self" slices); do
    for first in head base; do
      QUICK_SLICES="$t/slices" QUICK_OUT="$o" QUICK_ROUNDS=10 QUICK_SLICE=$name QUICK_SITTING=$first sh "$self" slice > "$o/slice-$name-$first.txt" 2>&1 \
        || { echo "quick-gate self-test: the sitting $name, $first first, did not run" >&2; sed 's/^/  /' "$o/slice-$name-$first.txt" >&2; exit 2; }
      n=$(grep -c "^quick-gate: $name, .* first" "$o/slice-$name-$first.txt")
      [ "$n" = 1 ] && grep -q "^quick-gate: $name, $first first" "$o/slice-$name-$first.txt" \
        || { echo "quick-gate self-test: QUICK_SITTING=$first ran $n sittings of $name" >&2; fails=1; }
    done
  done
  QUICK_SLICES="$t/slices" QUICK_OUT="$o" QUICK_ROUNDS=10 sh "$self" read > "$o/read.txt" 2>&1
  [ $? -eq 0 ] || { echo "quick-gate self-test: sittings run apart were not read" >&2; sed 's/^/  /' "$o/read.txt" >&2; fails=1; }
  rm -rf "$o/slices/s2-head-first" || exit 2
  QUICK_SLICES="$t/slices" QUICK_OUT="$o" QUICK_ROUNDS=10 sh "$self" read > "$o/read2.txt" 2>&1
  [ $? -eq 2 ] && grep -q "the slice s2 has no sitting head first" "$o/read2.txt" \
    || { echo "quick-gate self-test: a slice short of a sitting run apart was read" >&2; sed 's/^/  /' "$o/read2.txt" >&2; fails=1; }
  QUICK_SLICES="$t/slices" QUICK_OUT="$o" QUICK_ROUNDS=2 QUICK_SLICE=s2 QUICK_SITTING=both sh "$self" slice > "$o/slice-bad.txt" 2>&1
  [ $? -eq 2 ] && grep -q "no sitting named 'both'" "$o/slice-bad.txt" && [ ! -d "$o/slices/s2-head-first" ] \
    || { echo "quick-gate self-test: a sitting with no name ran" >&2; fails=1; }
  grep -q "the slice s2 has no sitting" "$t/out-unrun/read.txt" || { echo "quick-gate self-test: the unrun slice not named" >&2; fails=1; }
  # A rung past the row's top is a pair outside the row.
  printf 's1 10000 100000 supdb-a,lmdb-c\ns2 10000 100000 supdb-b\ns3 300000 1000000 supdb-a,supdb-b,lmdb-c\n' > "$t/outside"
  check outside 1000 "$t/outside" 2
  grep -q "not of the row: .*supdb-a 1000000" "$t/out-outside/read.txt" || { echo "quick-gate self-test: the pair outside the row not named" >&2; fails=1; }
  echo 2 > "$t/bin/head.gate"
  check unread 1000 "$t/slices" 2
  # A gate that ended any other way, as a kill's 137 or a panic's 101, did
  # not run either.
  echo 137 > "$t/bin/head.gate"
  check killed-gate 1000 "$t/slices" 2
  grep -q "the series' gate exited 137" "$t/out-killed-gate/read.txt" || { echo "quick-gate self-test: a gate's 137 read" >&2; fails=1; }
  echo 1 > "$t/bin/head.gate"
  # The red input holds the read: a liar no slower than the head fails the
  # gate before any verdict, and no liar is no verdict.
  cp -r "$t/out-same" "$t/out-honest" && : > "$t/out-honest/bin/liar.honest" || exit 2
  QUICK_SLICES="$t/slices" QUICK_OUT="$t/out-honest" sh "$self" read > "$t/honest.txt" 2>&1
  [ $? -eq 1 ] && grep -q "a head a tenth slower by hand exited 0" "$t/honest.txt" && ! grep -q "^drift" "$t/honest.txt" \
    || { echo "quick-gate self-test: a liar no slower than the head passed the red input" >&2; sed 's/^/  /' "$t/honest.txt" >&2; fails=1; }
  # A liar whose read dies does not pass the red input.
  cp -r "$t/out-same" "$t/out-broken" && : > "$t/out-broken/bin/liar.broken" || exit 2
  QUICK_SLICES="$t/slices" QUICK_OUT="$t/out-broken" sh "$self" read > "$t/broken.txt" 2>&1
  st=$?
  [ "$st" -eq 2 ] && grep -q "quick-gate red: a head a tenth slower by hand exited 2 with 0 of 1 engine cells worse" "$t/broken.txt" && ! grep -q "^drift" "$t/broken.txt" \
    || { echo "quick-gate self-test: a liar whose read died passed the red input ($st)" >&2; sed 's/^/  /' "$t/broken.txt" >&2; fails=1; }
  cp -r "$t/out-same" "$t/out-noliar" && rm "$t/out-noliar/bin/liar" || exit 2
  QUICK_SLICES="$t/slices" QUICK_OUT="$t/out-noliar" sh "$self" read > "$t/noliar.txt" 2>&1
  [ $? -eq 2 ] && grep -q "no liar binary" "$t/noliar.txt" || { echo "quick-gate self-test: a read with no liar ran" >&2; fails=1; }
  grep -q "quick-gate red: 3 rounds a sitting; a tenth slower by hand under a moved suite reads 1 of 1 worse, 0 the rounds cannot tell from none; two builds of one engine under a moved suite pass; the head against itself passes; a sound gate fails each part of this input in at most 1 x 2^-6 = 1.56% of runs" "$t/out-same/read.txt" || { echo "quick-gate self-test: the red input's rounds not its family's" >&2; fails=1; }
  # Two builds of one engine under a moved suite that read worse are a
  # report and fail nothing (here a liar deaf to being told to report as
  # measured); a read of that part that did not run fails the red input.
  cp -r "$t/out-same" "$t/out-deaf" && : > "$t/out-deaf/bin/liar.deaf" || exit 2
  QUICK_SLICES="$t/slices" QUICK_OUT="$t/out-deaf" sh "$self" read > "$t/deaf.txt" 2>&1
  [ $? -eq 0 ] && grep -q "two builds of one engine under a moved suite read 1 of 1 engine cells worse: a report" "$t/deaf.txt" \
    && grep -q "two builds of one engine under a moved suite read 1 of 1 worse, a report;" "$t/deaf.txt" && grep -q "^drift" "$t/deaf.txt" \
    || { echo "quick-gate self-test: two builds of one engine read worse were not a report" >&2; sed 's/^/  /' "$t/deaf.txt" >&2; fails=1; }
  cp -r "$t/out-same" "$t/out-movedbad" && : > "$t/out-movedbad/bin/liar.movedbad" || exit 2
  QUICK_SLICES="$t/slices" QUICK_OUT="$t/out-movedbad" sh "$self" read > "$t/movedbad.txt" 2>&1
  [ $? -eq 2 ] && grep -q "two builds of one engine, the suite moved, exited 2: the read did not run" "$t/movedbad.txt" && ! grep -q "^drift" "$t/movedbad.txt" \
    || { echo "quick-gate self-test: a moved suite's part that did not run passed the red input" >&2; sed 's/^/  /' "$t/movedbad.txt" >&2; fails=1; }
  # The red input's liar is read as one suite, as the verdict's head is.
  grep -q "^one suite in both builds" "$t/out-same/red/liar.txt" \
    || { echo "quick-gate self-test: the red input's liar was not read as one suite" >&2; fails=1; }
  # The red input's self-pairing that does not run fails the red input.
  cp -r "$t/out-same" "$t/out-selfbad" && : > "$t/out-selfbad/bin/head.selfbad" || exit 2
  QUICK_SLICES="$t/slices" QUICK_OUT="$t/out-selfbad" sh "$self" read > "$t/selfbad.txt" 2>&1
  [ $? -eq 2 ] && grep -q "the head against itself exited 2" "$t/selfbad.txt" \
    || { echo "quick-gate self-test: a red input whose self-pairing did not run passed" >&2; sed 's/^/  /' "$t/selfbad.txt" >&2; fails=1; }
  # A quantity the base measures and the head does not: did not run, but
  # where the change declares it removed with its reason.
  : > "$t/bin/base.gone"
  check gone 1000 "$t/slices" 2
  grep -q "the head never did" "$t/out-gone/read.txt" || { echo "quick-gate self-test: a cell the head lost was read" >&2; fails=1; }
  printf 'load commit_p50_us  # folded into the p99\n' > "$t/removed"
  QUICK_REMOVED="$t/removed" QUICK_SLICES="$t/slices" QUICK_OUT="$t/out-gone" sh "$self" read > "$t/gone.txt" 2>&1
  [ $? -eq 0 ] || { echo "quick-gate self-test: a declared removal was refused" >&2; sed 's/^/  /' "$t/gone.txt" >&2; fails=1; }
  rm "$t/bin/base.gone"
  # A row beyond its slice's plan is no verdict.
  : > "$t/bin/head.extra"
  check extra 1000 "$t/slices" 2
  grep -q "is not the plan" "$t/out-extra/read.txt" || { echo "quick-gate self-test: a row beyond its plan was read" >&2; fails=1; }
  rm "$t/bin/head.extra"
  # A head whose row holds a phase that did no operation is no verdict,
  # though the series' gate, whose refusal it is, is a report here.
  : > "$t/bin/head.idle"
  check idle 1000 "$t/slices" 2
  grep -q "holds a phase that did no operation: read ops of supdb-a at 10000" "$t/out-idle/read.txt" || { echo "quick-gate self-test: a phase that did no operation was read" >&2; sed 's/^/  /' "$t/out-idle/read.txt" >&2; fails=1; }
  rm "$t/bin/head.idle"
  # A base that is the head, byte for byte, paired nothing: no verdict.
  o="$t/out-onebuild"
  mkdir -p "$o" && cp -r "$t/bin" "$o/bin" && cp "$o/bin/head" "$o/bin/base" && echo 1000 > "$o/bin/head.rate" || exit 2
  for name in $(QUICK_SLICES="$t/slices" QUICK_OUT="$o" sh "$self" slices); do
    QUICK_SLICES="$t/slices" QUICK_OUT="$o" QUICK_ROUNDS=10 QUICK_SLICE=$name sh "$self" slice > /dev/null 2>&1
  done
  QUICK_SLICES="$t/slices" QUICK_OUT="$o" sh "$self" read > "$o/read.txt" 2>&1
  [ $? -eq 2 ] && grep -q "paired one binary with itself" "$o/read.txt" || { echo "quick-gate self-test: one build paired with itself was read" >&2; sed 's/^/  /' "$o/read.txt" >&2; fails=1; }
  # A class short of its window is not judged (the gate's 3): a report
  # here, as its regression is, and no failure of the read.
  echo 3 > "$t/bin/head.gate"
  check unjudged 1000 "$t/slices" 0
  echo 1 > "$t/bin/head.gate"
  # A base that is the head's own commit is refused where the builds are
  # made, before anything is built.
  QUICK_BASE=$(git rev-parse HEAD) QUICK_OUT="$t/out-basehead" sh "$self" build > "$t/basehead.txt" 2>&1
  [ $? -eq 2 ] && grep -q "is the head: nothing to pair" "$t/basehead.txt" && [ ! -e "$t/out-basehead/bin" ] \
    || { echo "quick-gate self-test: a base that is the head was built" >&2; sed 's/^/  /' "$t/basehead.txt" >&2; fails=1; }
  # A red input's read that ended in no verdict of its own -- a kill, a
  # command not found -- did not run: 2, never the 1 of a liar read wrong.
  [ "$(red_exit 0)$(red_exit 1)$(red_exit 2)$(red_exit 137)$(red_exit 127)" = 11222 ] \
    || { echo "quick-gate self-test: a red input's read that did not run is not told from one read wrong" >&2; fails=1; }
  # A head built before `--print-plan` is no plan, and no verdict.
  check same-again 1000 "$t/slices" 0
  : > "$t/out-same-again/bin/head.stale"
  QUICK_SLICES="$t/slices" QUICK_OUT="$t/out-same-again" sh "$self" read > "$t/stale.txt" 2>&1
  [ $? -eq 2 ] && grep -q "printed no plan" "$t/stale.txt" || { echo "quick-gate self-test: a binary with no plan was read" >&2; fails=1; }
  [ -n "${QUICK_KEEP:-}" ] && echo "kept $t" >&2 || rm -rf "$t"
  [ "$fails" -eq 0 ] || exit 1
  echo "quick-gate self-test: ok"
  exit 0
fi

mkdir -p "$out" || exit 2
# A binary handed between CI's jobs as an artifact arrives without its
# mode.
for b in "$out/bin/base" "$out/bin/head" "$out/bin/liar"; do
  [ -f "$b" ] && chmod +x "$b"
done
case "${1:-}" in
  build)
    [ -n "${QUICK_BASE:-}" ] || { echo "quick-gate: build needs QUICK_BASE" >&2; exit 2; }
    # A base that is the head pairs one build with itself: every slice
    # would run and read green over nothing (a run on the branch the base
    # is taken from, whose merge-base with itself is its head).
    if [ "$(git rev-parse --verify --quiet "$QUICK_BASE^{commit}")" = "$(git rev-parse HEAD)" ]; then
      echo "quick-gate: the base $QUICK_BASE is the head: nothing to pair, and no verdict" >&2
      exit 2
    fi
    mkdir -p "$out/bin" || exit 2
    cargo build --release --bin bench || exit 2
    # The red input's build: the head's suite reporting its engine arms a
    # tenth slower (feature `liar`), in a target of its own.
    CARGO_TARGET_DIR="$(pwd -P)/target-liar" cargo build --release --bin bench --features liar || exit 2
    base=$(sh scripts/pair-gate.sh --build-base "$QUICK_BASE") || exit 2
    # Without their debug information, which nothing here reads: the
    # binaries travel between the jobs of CI, at a few hundred megabytes
    # each with it.
    t=$(sh scripts/target.sh) || exit 2
    objcopy --strip-debug "$t/release/bench" "$out/bin/head" || exit 2
    objcopy --strip-debug target-liar/release/bench "$out/bin/liar" || exit 2
    objcopy --strip-debug "$base" "$out/bin/base" || exit 2
    # Which suite the base's binary carries, as its build says: the head's
    # over the base's engine (`same`), or the base's own where the head's
    # does not build over it (`differ`). The read holds the comparators to
    # what it says.
    cp target-pair-base/suite.txt "$out/bin/base.suite" || exit 2
    # Whether the base can give its plan, read from the source of the suite
    # it carries and never by running it: a binary from before
    # `--print-plan` takes the flag for nothing and measures a whole row.
    from=$QUICK_BASE
    [ "$(suites_of "$out/bin/base.suite")" = same ] && from=HEAD
    src=$(git show "$from:bench/src/main.rs") || exit 2
    if printf '%s\n' "$src" | grep -q -- '--print-plan'; then
      echo yes > "$out/bin/base.plans"
    else
      echo no > "$out/bin/base.plans"
    fi
    echo "quick-gate: head $(git rev-parse HEAD), base $QUICK_BASE, base's plan: $(cat "$out/bin/base.plans"); the base's binary: $(cut -d' ' -f2- "$out/bin/base.suite")"
    ;;
  slices)
    sed -n 's/^\([a-z][a-z0-9-]*\) .*/\1/p' "$slices"
    ;;
  slice)
    name=${QUICK_SLICE:-}
    line=$(grep "^$name " "$slices") || { echo "quick-gate: no slice named '$name' in $slices" >&2; exit 2; }
    # Both sittings, or the one QUICK_SITTING names, on a machine of its
    # own: the read takes a slice's two sittings from wherever they ran.
    case "${QUICK_SITTING:-}" in
      '') sittings="base head" ;;
      base | head) sittings=$QUICK_SITTING ;;
      *)
        echo "quick-gate: no sitting named '$QUICK_SITTING' (base or head, first)" >&2
        exit 2
        ;;
    esac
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
    # The pairs every round's rows are held to: the slice's plan.
    mkdir -p "$out/plans" || exit 2
    plan "$out/bin/head" --top "$top" --bottom "$bottom" --arms "$arms" > "$out/plans/$name.txt" || exit 2
    # The head runs its row less the passes the base does not name
    # (`left_out`); the base runs its row.
    less=$(left_out "$out/bin/head" "$out/bin/base") || exit 2
    [ -n "$less" ] && echo "quick-gate: $name: the head runs $less, which the base does not name" >&2
    for first in $sittings; do
      echo "quick-gate: $name, $first first, $(date -u +%T)" >&2
      # shellcheck disable=SC2086
      python3 scripts/alternate.py run "$out/bin/base" "$out/bin/head" "$out/slices/$name-$first-first" \
        --first "$first" --rounds "$rounds" --plan "$out/plans/$name.txt" --head-args "$less" \
        -- run $common --top "$top" --bottom "$bottom" --arms "$arms" \
        || { echo "quick-gate: the sitting $name, $first first, did not run" >&2; exit 2; }
    done
    ;;
  red)
    # The red input, before the verdict as the pair group's is, at the
    # smallest rung over one engine arm, both builds held to one suite's
    # read (`--suites same`): the head's engine made a tenth slower by hand under a moved
    # suite (`liar`, whose suite is the head's and the liar's code) reads
    # worse with not one engine cell within a tenth; the same two builds of
    # one engine with the liar told to report as measured
    # (`SUPDB_LIAR_HONEST`), the suite moved and nothing else, are read as
    # a report of their worse cells, failing only where the read did not
    # run; and the head against itself passes. Its rounds are the fewest
    # its family can resolve at all (`alternate.py least`, over a probe of
    # the head's own row), so a red that passes is one the read's own
    # count let through.
    for b in head liar; do
      [ -x "$out/bin/$b" ] || { echo "quick-gate: no $b binary at $out/bin/$b (the build phase)" >&2; exit 2; }
    done
    red="$out/red"
    rm -rf "$red" && mkdir -p "$red" || exit 2
    # One arm and no comparator: the three parts fit the job's limit, and
    # the lean is held to firing by the self-test's stand-ins.
    opts="--top 10000 --bottom 10000 --arms supdb"
    # shellcheck disable=SC2086
    "$out/bin/head" run $common $opts --out "$red/probe.row" > "$red/probe.out" 2> "$red/probe.err" \
      || { echo "quick-gate red: the probe did not run; see $red/probe.err" >&2; exit 2; }
    n=$(python3 scripts/alternate.py least "$red/probe.row") || exit 2
    # The engine cells the red's plan has, from the probe's row: the
    # family its line counts the liar's verdicts over.
    m=$(python3 -c '
import glob, json, sys
sys.path.insert(0, "scripts")
import alternate as A
row = json.load(open(glob.glob(sys.argv[1] + "/*/*.json")[0]))
print(sum(1 for x in row["measurements"] if A.engine(x["arm"]) and A.higher_is_better(x["workload"] + " " + x["quantity"]) is not None))
' "$red/probe.row") || exit 2
    # shellcheck disable=SC2086
    plan "$out/bin/head" $opts > "$red/plan.txt" || exit 2
    for pair in liar moved self; do
      b="$out/bin/liar" set="" how="--suites same"
      # The liar told to report as measured: two builds of one engine, the
      # suite moved, read as a control (`--control`).
      [ "$pair" = moved ] && set="--set SUPDB_LIAR_HONEST=1" how="--suites same --control"
      # The head against itself is one binary on purpose, and read so.
      [ "$pair" = self ] && b="$out/bin/head" how="--itself"
      for first in base head; do
        # shellcheck disable=SC2086
        python3 scripts/alternate.py run "$out/bin/head" "$b" "$red/$pair-$first-first" --first "$first" \
          --rounds "$n" --plan "$red/plan.txt" $set -- run $common $opts \
          || { echo "quick-gate red: the $pair sitting, $first first, did not run" >&2; exit 2; }
      done
      # shellcheck disable=SC2086
      python3 scripts/alternate.py read $how "$red/$pair-base-first" "$red/$pair-head-first" > "$red/$pair.txt" 2> "$red/$pair.err"
      eval "${pair}_st=\$?"
      cat "$red/$pair.err" >&2
    done
    # Its table's engine cells, by their verdict, read from the table: a
    # read that died with 1 and printed nothing names no cell worse. At the
    # fewest rounds most cells are ones the rounds cannot tell from none,
    # and the line says how many. Counted by awk, whose number has no
    # padding on any platform, where BSD's `wc -l` pads its.
    worse=$(awk '$1 ~ /^supdb/ && $NF == "WORSE" {n++} END {print n + 0}' "$red/liar.txt")
    within=$(awk '$1 ~ /^supdb/ && ($NF == "within" || $NF == "TENTH") {n++} END {print n + 0}' "$red/liar.txt")
    open=$(awk '$1 ~ /^supdb/ && $NF == "unresolved" {n++} END {print n + 0}' "$red/liar.txt")
    # What a sound gate fails this input by chance, written down so that a
    # red here is read against it. At the fewest rounds a cell's interval
    # is the range of its 2n pooled ratios. The head against itself, and
    # two builds of one engine that differ in nothing the engine runs,
    # read a cell worse where all 2n lie under one, 2^-2n a cell; the liar
    # sits on the tenth itself, so a cell of its reads within where all 2n
    # lie above its own centre and not all under one, 2^-2n a cell at the
    # most. Over the m cells, at most m x 2^-2n each part. More rounds
    # would not lower it: past the fewest the interval spends its whole
    # level, a fortieth each part.
    half=$(python3 -c 'import sys; m, n = int(sys.argv[1]), int(sys.argv[2]); print(f"{m} x 2^-{2 * n} = {100 * m * 2.0 ** (-2 * n):.2f}%")' "$m" "$n") || exit 2
    # shellcheck disable=SC2154
    if [ "$liar_st" -ne 1 ] || [ "$within" -ne 0 ] || [ "$worse" -eq 0 ]; then
      if [ "$liar_st" -eq 1 ] && [ "$within" -ne 0 ] && [ "$worse" -ne 0 ]; then
        echo "quick-gate red: the liar's part: $within of its $m engine cells read within a tenth, which a sound gate does in at most $half of runs" >&2
      fi
      echo "quick-gate red: a head a tenth slower by hand exited $liar_st with $worse of $m engine cells worse and $within within a tenth or better, where it must exit 1 with some worse and none within" >&2
      sed 's/^/  /' "$red/liar.txt" >&2
      # A read that did not run is told from one that read the liar
      # wrong: both fail (`red_exit`).
      exit "$(red_exit "$liar_st")"
    fi
    # The moved suite's part is a report until two builds of one engine read
    # alike (ROADMAP.md, "Engine cells that move with a binary of one engine
    # source"): its worse cells are printed and counted, and fail nothing.
    # A read of it that did not run fails as ever.
    moved="pass"
    # shellcheck disable=SC2154
    case "$moved_st" in
      0) ;;
      1)
        mw=$(awk '$1 ~ /^supdb/ && $NF == "WORSE" {n++} END {print n + 0}' "$red/moved.txt")
        moved="read $mw of $m worse, a report"
        echo "quick-gate red: two builds of one engine under a moved suite read $mw of $m engine cells worse: a report, which fails nothing until the binary of one engine source reads alike" >&2
        awk '$1 ~ /^supdb/ && $NF == "WORSE"' "$red/moved.txt" | sed 's/^/  /' >&2
        ;;
      *)
        echo "quick-gate red: two builds of one engine, the suite moved, exited $moved_st: the read did not run" >&2
        sed 's/^/  /' "$red/moved.txt" >&2
        exit "$(red_exit "$moved_st")"
        ;;
    esac
    # shellcheck disable=SC2154
    if [ "$self_st" -ne 0 ]; then
      [ "$self_st" -eq 1 ] && echo "quick-gate red: the head's part: a cell of the head against itself read worse, which a sound gate does in at most $half of runs" >&2
      echo "quick-gate red: the head against itself exited $self_st, not 0" >&2
      sed 's/^/  /' "$red/self.txt" >&2
      exit "$(red_exit "$self_st")"
    fi
    echo "quick-gate red: $n rounds a sitting; a tenth slower by hand under a moved suite reads $worse of $m worse, $open the rounds cannot tell from none; two builds of one engine under a moved suite $moved; the head against itself passes; a sound gate fails each part of this input in at most $half of runs"
    ;;
  read)
    # The red input first: a verdict the gate has not been shown to give
    # where it must is one it has not earned.
    sh "$self" red || exit $?
    head="$out/bin/head"
    for b in base head; do
      [ -x "$out/bin/$b" ] || { echo "quick-gate: no $b binary at $out/bin/$b (the build phase)" >&2; exit 2; }
    done
    suites=$(suites_of "$out/bin/base.suite") || exit 2
    echo "quick-gate: the base's binary: $(cut -d' ' -f2- "$out/bin/base.suite")"
    all=$(paired "$head" "$out/bin/base") || exit 2
    while read -r a; do
      [ -n "$a" ] && echo "quick-gate: $a is new, with no base to pair it with: judged by nothing"
    done < "$out/new.txt"
    # An arm the head lost is a removal the change declares, with its
    # reason, or a check that did not run: a head built without a
    # comparator's feature, or a roster that lost an arm by mistake, reads
    # as a removal otherwise. A declared arm the head still names is no
    # removal.
    undeclared=""
    while read -r a; do
      [ -n "$a" ] || continue
      if grep -q "^arm $a[[:space:]][[:space:]]*#[[:space:]]*[^[:space:]]" "$removed" 2>/dev/null; then
        echo "quick-gate: $a is removed, declared in $removed: judged by nothing"
      else
        undeclared="$undeclared $a"
      fi
    done < "$out/removed.txt"
    if [ -n "$undeclared" ]; then
      echo "quick-gate: arms the base names and the head does not, declared removed nowhere ($removed, \`arm NAME  # why\`):$undeclared" >&2
      exit 2
    fi
    kept=""
    for a in $(sed -n 's/^arm \([^[:space:]#]*\).*/\1/p' "$removed" 2>/dev/null); do
      echo ",$all," | grep -q ",$a," && kept="$kept $a"
    done
    if [ -n "$kept" ]; then
      echo "quick-gate: declared removed and still named by the head:$kept" >&2
      exit 2
    fi
    [ -n "$all" ] || { echo "quick-gate: no arm of the row is in both builds" >&2; exit 2; }
    # The passes one build alone names: left out of every sitting, and
    # said here, since the pairing judges nothing of them.
    less=$(left_out "$head" "$out/bin/base") || exit 2
    while read -r p; do
      [ -n "$p" ] && echo "quick-gate: the pass $p is the head's alone: left out of the pairing, which runs what both builds run, and judged by nothing"
    done < "$out/left-out.txt"
    plan "$head" --arms "$all" > "$out/want-plan.txt" || exit 2
    sort "$out/want-plan.txt" > "$out/want.txt" || exit 2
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
        # The sitting ran the passes this read names, by its own record.
        ran=$(sed -n 's/^head_args //p' "$d/sitting.txt" 2>/dev/null)
        if [ "$ran" != "$less" ] || grep -q '^process .*--passes' "$d/sitting.txt"; then
          echo "quick-gate: the sitting $d ran its head with '${ran:-the whole row}', where this read's builds want '${less:-the whole row}', or named its passes" >&2
          exit 2
        fi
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
    python3 scripts/alternate.py read --suites "$suites" --removed "$removed" $dirs
    verdict=$?
    # The drift: the head's rounds as rows, one a machine, each against
    # the banked rows of its own class. The gate's 1 is its regression and
    # its 3 a class short of its window, not judged: each a report here;
    # its 2, or any other exit, is a gate that did not run.
    rm -rf "$out/drift" || exit 2
    # shellcheck disable=SC2086
    python3 scripts/alternate.py rows head "$out/drift" $dirs > "$out/drift.txt" || exit 2
    while read -r row; do
      echo
      echo "drift: the head's rounds on $(basename "$row") against the banked rows of its class, a report (bench gate)"
      "$head" gate "$row" --runs runs
      g=$?
      case $g in
        0 | 1 | 3) ;;
        *)
          echo "quick-gate: the series' gate exited $g on $row" >&2
          exit 2
          ;;
      esac
    done < "$out/drift.txt"
    "$head" figures --runs "$out/drift" --out "$out/figures" --scale quick > /dev/null || exit 2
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
    echo "usage: quick-gate.sh build|slices|slice|red|read|all" >&2
    exit 2
    ;;
esac
