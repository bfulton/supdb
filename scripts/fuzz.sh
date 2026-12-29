#!/bin/sh
# The differential fuzz (tests/fuzz.rs) past the gate's ranges, under one set
# of its switches, for a length of time: scripts/check.sh's `fuzz` group, and
# what .github/workflows/fuzz.yml runs after a merge and by hand, a job a set.
#
#   FUZZ_SET=cipher FUZZ_FROM=1000 FUZZ_MINUTES=10 sh scripts/check.sh fuzz
#   sh scripts/fuzz.sh sets                  # the sets, one a line
#
# The gate's groups run the seeds under 24 of the sets, and of some none (the
# plain store takes 0..4, the store under a cipher the same, the readers on
# threads 0..3 or 0..4, the flushes answered early 0..4). This runs range
# after range of FUZZ_CHUNK seeds, each
# a process of its own in a TMPDIR of its own under a timeout, until
# FUZZ_MINUTES have gone, and says which seeds it covered.
#
#   FUZZ_SET      the set (below). Unset, every set in turn.
#   FUZZ_FROM     the first seed. Or FUZZ_RUN=n, which starts at n million:
#                 the workflow passes its run's id, so successive runs cover
#                 new seeds and a run's seeds are named by its id.
#                 A start under 24 is refused: those seeds are the gate's.
#   FUZZ_MINUTES  no range starts after this long (default 10). A range in
#                 flight runs to its end, or to FUZZ_RANGE_MINUTES (default
#                 60), where it is a hang and a failure.
#   FUZZ_CHUNK    seeds a range (default 100, the length from which the
#                 fuzz holds a range to all but one of the counts it keeps). The readers
#                 on threads (`concurrent_range`), in the sets that run
#                 them, take a sixth as many seeds, as the gate's do.
#   FUZZ_OUT      where the run is banked (default target/fuzz).
#
# A set is the switches of one line of scripts/check.sh's test, stride and
# onefile groups, or the store under a cipher and the store in one file, each
# plain and with batches dropped under every sync policy; `early` and
# `early-vary` are the small stores read behind a flush answered early
# (`early_range`); and `modes` is every
# other switch and combination the fuzz has (`mode_of`), one a range, by the
# range's first seed: a run takes as many of them as it has ranges, and the
# runs after it, which begin at other seeds, the rest. The cargo line is the
# gate's for
# the set's switches (`build_of`), with the harness's `--nocapture`, so that
# a range's counts are in its log:
# a switch's green is the fuzz's own count that the switch's mechanism
# fired, which the range asserts (tests/fuzz.rs, `run_range`), and nothing
# here reads a verdict the fuzz did not give.
#
# What a failing range leaves under FUZZ_OUT/<set>/failed-<from>-<to>-<test>:
#   repro.txt   the commit, the switches, the range and the command that
#               runs it again
#   log.txt     the range's whole output, each failing seed named in it
#   stores.tgz  what the range left in its TMPDIR: the failing seeds' stores
# The run goes on to the next range, three failures at most, and ends red.
# FUZZ_OUT/<set>/covered.txt has one line a range: test, seeds, verdict.
set -eu
cd "$(dirname "$0")/.."

VARY="ZFUZZ_ROLLBACK=1 ZFUZZ_CACHE=all ZFUZZ_OPTVARY=1 ZFUZZ_SYNCVARY=1"
SETS="plain early early-vary share rollback stride convert onefile onefile-vary onefile-zpages onefile-rollback cipher cipher-rollback modes"
MODES="stride-vary zpages-vary cipher-zpages cipher-small cipher-share share-vary cipher-onefile keycheck onefile-keycheck sparse headsflip census scanevery nopower gather"

# A set's switches, then its tests after a colon.
set_of() {
  case "$1" in
    plain)            echo ": fuzz_range concurrent_range" ;;
    early)            echo ": early_range" ;;
    early-vary)       echo "ZFUZZ_CACHE=all ZFUZZ_OPTVARY=1: early_range" ;;
    share)            echo "ZFUZZ_SHARE=all ZFUZZ_CACHE=all: fuzz_range" ;;
    rollback)         echo "$VARY: fuzz_range" ;;
    stride)           echo "ZFUZZ_ZPAGES=1 ZFUZZ_STRIDE=1: fuzz_range concurrent_range" ;;
    convert)          echo "ZFUZZ_ZPAGES=1 ZFUZZ_STRIDE=1 ZFUZZ_CONVERT=1: fuzz_range concurrent_range" ;;
    onefile)          echo "ZFUZZ_ONEFILE=1: fuzz_range concurrent_range" ;;
    onefile-vary)     echo "ZFUZZ_ONEFILE=1 ZFUZZ_CACHE=all ZFUZZ_OPTVARY=1: fuzz_range" ;;
    onefile-zpages)   echo "ZFUZZ_ONEFILE=1 ZFUZZ_ZPAGES=1: fuzz_range" ;;
    onefile-rollback) echo "ZFUZZ_ONEFILE=1 $VARY: fuzz_range" ;;
    cipher)           echo "ZFUZZ_CIPHER=1: fuzz_range" ;;
    cipher-rollback)  echo "ZFUZZ_CIPHER=1 $VARY: fuzz_range" ;;
    modes)            echo "a mode a range, of $MODES: fuzz_range" ;;
    *) return 1 ;;
  esac
}

# The switches and tests of the set `modes`' ranges, one of its modes each.
mode_of() {
  case "$1" in
    stride-vary)      echo "ZFUZZ_ZPAGES=1 ZFUZZ_STRIDE=1 ZFUZZ_CACHE=all ZFUZZ_OPTVARY=1: fuzz_range" ;;
    zpages-vary)      echo "ZFUZZ_ZPAGES=1 ZFUZZ_CACHE=all ZFUZZ_OPTVARY=1: fuzz_range early_range" ;;
    cipher-zpages)    echo "ZFUZZ_CIPHER=1 ZFUZZ_ZPAGES=1 ZFUZZ_CACHE=all ZFUZZ_OPTVARY=1: fuzz_range concurrent_range" ;;
    cipher-small)     echo "ZFUZZ_CIPHER=1 ZFUZZ_CIPHERCACHE=16384 ZFUZZ_CACHE=all ZFUZZ_OPTVARY=1: fuzz_range" ;;
    cipher-share)     echo "ZFUZZ_CIPHER=1 ZFUZZ_SHARE=all ZFUZZ_CACHE=all: fuzz_range" ;;
    share-vary)       echo "ZFUZZ_SHARE=all ZFUZZ_CACHE=all ZFUZZ_OPTVARY=1 ZFUZZ_SYNCVARY=1: fuzz_range" ;;
    cipher-onefile)   echo "ZFUZZ_CIPHER=1 ZFUZZ_ONEFILE=1 ZFUZZ_CACHE=all ZFUZZ_OPTVARY=1: fuzz_range concurrent_range" ;;
    keycheck)         echo "ZFUZZ_KEYCHECK=1 ZFUZZ_CACHE=all ZFUZZ_OPTVARY=1: fuzz_range early_range" ;;
    onefile-keycheck) echo "ZFUZZ_ONEFILE=1 ZFUZZ_KEYCHECK=1 ZFUZZ_CACHE=all ZFUZZ_OPTVARY=1: fuzz_range" ;;
    sparse)           echo "ZFUZZ_ZPAGES=1 ZFUZZ_STRIDE=1 ZFUZZ_SPARSE=1: fuzz_range" ;;
    headsflip)        echo "ZFUZZ_ZPAGES=1 ZFUZZ_HEADSFLIP=1: fuzz_range concurrent_range" ;;
    census)           echo "ZFUZZ_CENSUS=1 ZFUZZ_CACHE=1: fuzz_range" ;;
    scanevery)        echo "ZFUZZ_SCANEVERY=1 ZFUZZ_CACHE=all ZFUZZ_OPTVARY=1: fuzz_range" ;;
    gather)           echo "ZFUZZ_GATHER=1 ZFUZZ_CACHE=all ZFUZZ_OPTVARY=1 ZFUZZ_SYNCVARY=1: fuzz_range concurrent_range" ;;
    nopower)          echo "ZFUZZ_POWER=0 ZFUZZ_CACHE=all ZFUZZ_OPTVARY=1 ZFUZZ_SYNCVARY=1: fuzz_range" ;;
    *) return 1 ;;
  esac
}

# A set's build, as the gate's line for its switches has it: the library
# with its cipher (`--features cipher`) in the stride and onefile groups'
# lines and in every line under ZFUZZ_CIPHER, which the fuzz refuses of a
# build without it, and the library as it ships in the test group's others.
build_of() {
  case "$1" in
    plain | early | early-vary | share | rollback) echo "" ;;
    *) echo "--features cipher" ;;
  esac
}

if [ "${1:-}" = sets ]; then
  for s in $SETS; do echo "$s"; done
  exit 0
fi

number() {
  case "$2" in
    '' | *[!0-9]*)
      echo "fuzz: $1 is not a number: '$2'" >&2
      exit 2
      ;;
  esac
}

if [ -n "${FUZZ_FROM:-}" ]; then
  number FUZZ_FROM "$FUZZ_FROM"
  from=$FUZZ_FROM
elif [ -n "${FUZZ_RUN:-}" ]; then
  number FUZZ_RUN "$FUZZ_RUN"
  from=$((FUZZ_RUN * 1000000))
else
  echo "fuzz: no first seed: set FUZZ_FROM, or FUZZ_RUN for a start at that many million" >&2
  exit 2
fi
[ "$from" -ge 24 ] || {
  echo "fuzz: seeds under 24 are the gate's (scripts/check.sh test): FUZZ_FROM=$from" >&2
  exit 2
}
minutes=${FUZZ_MINUTES:-10}
chunk=${FUZZ_CHUNK:-100}
range_minutes=${FUZZ_RANGE_MINUTES:-60}
number FUZZ_MINUTES "$minutes"
number FUZZ_CHUNK "$chunk"
number FUZZ_RANGE_MINUTES "$range_minutes"
[ "$chunk" -ge 6 ] || {
  echo "fuzz: FUZZ_CHUNK under 6 leaves the readers on threads no seed" >&2
  exit 2
}
out=${FUZZ_OUT:-target/fuzz}
commit=$(git rev-parse HEAD)
[ -z "$(git status --porcelain)" ] || commit="$commit-dirty"

sets=${FUZZ_SET:-$SETS}
for s in $sets; do
  set_of "$s" >/dev/null || {
    echo "fuzz: no set '$s'. The sets: $SETS" >&2
    exit 2
  }
done

# Each build the sets ask for once, by the gate's line, so that no range's
# time is a build's and a build that fails is no range's failure.
built=
for s in $sets; do
  build=$(build_of "$s")
  case "$built" in *"[$build]"*) continue ;; esac
  built="$built[$build]"
  # shellcheck disable=SC2086
  cargo test --profile checked $build --test fuzz --no-run
done

red=0
for s in $sets; do
  mode=
  spec=$(set_of "$s")
  switches=${spec%%:*}
  tests=${spec#*:}
  # shellcheck disable=SC2086
  set -- $MODES
  modes=$#
  build=$(build_of "$s")
  bank="$out/$s"
  rm -rf "$bank"
  mkdir -p "$bank"
  bank=$(cd "$bank" && pwd -P)
  printf '\n== fuzz %s: %s, seeds from %s, %s minutes, at %s ==\n' \
    "$s" "${switches:-no switch}" "$from" "$minutes" "$commit"
  end=$(($(date +%s) + minutes * 60))
  at=$from
  ranges=0
  failed=0
  while [ "$(date +%s)" -lt "$end" ] && [ "$failed" -lt 3 ]; do
    if [ "$s" = modes ]; then
      # shellcheck disable=SC2086
      mode=$(echo $MODES | cut -d' ' -f$((at / chunk % modes + 1)))
      spec=$(mode_of "$mode")
      switches=${spec%%:*}
      tests=${spec#*:}
      echo "fuzz modes: $mode"
    fi
    for t in $tests; do
      n=$chunk
      [ "$t" = concurrent_range ] && n=$((chunk / 6))
      to=$((at + n))
      # Spelled as the kernel resolves it: the tests that find a store's
      # mappings match /proc/self/maps by the store's directory.
      tmp=$(mktemp -d "${TMPDIR:-/tmp}/supdb-fuzz.XXXXXX")
      tmp=$(cd "$tmp" && pwd -P)
      line="$switches ZFUZZ_FROM=$at ZFUZZ_TO=$to cargo test --profile checked${build:+ $build} --test fuzz $t -- --exact --nocapture"
      status=0
      # shellcheck disable=SC2086
      env TMPDIR="$tmp" $switches ZFUZZ_FROM="$at" ZFUZZ_TO="$to" \
        timeout "$((range_minutes * 60))" \
        cargo test --profile checked $build --test fuzz "$t" -- --exact --nocapture \
        >"$bank/range.log" 2>&1 || status=$?
      # The verdict is the harness's own line that the one test asked for
      # ran and passed: an exit of 0 from a run that ran none is no pass.
      if [ "$status" -eq 0 ] && grep -q "^test result: ok\. 1 passed; 0 failed" "$bank/range.log"; then
        verdict=ok
        grep "^seeds $at\.\.$to: \|^concurrent seed " "$bank/range.log" | tail -n 40 || true
      else
        verdict=FAILED
        [ "$status" -eq 124 ] && verdict="FAILED (no end in $range_minutes minutes)"
        [ "$status" -eq 0 ] && verdict="FAILED (the test did not run)"
        failed=$((failed + 1))
        red=1
        keep="$bank/failed-$at-$to-$t"
        mkdir -p "$keep"
        cp "$bank/range.log" "$keep/log.txt"
        {
          echo "commit: $commit"
          echo "set: $s"
          echo "switches: ${switches:-none}"
          echo "test: $t"
          echo "seeds: $at..$to"
          echo "exit: $status"
          echo "again: $line"
        } >"$keep/repro.txt"
        tar -czf "$keep/stores.tgz" -C "$tmp" .
        grep "^FAIL: \|panicked at\|^test result" "$bank/range.log" | head -n 20 || true
        echo "fuzz $s: banked in $keep"
      fi
      rm -rf "$tmp"
      echo "$t $at..$to $verdict${mode:+ ($mode)}" >>"$bank/covered.txt"
      echo "fuzz $s: $t seeds $at..$to: $verdict"
      ranges=$((ranges + 1))
    done
    at=$((at + chunk))
  done
  rm -f "$bank/range.log"
  # A run that covered nothing has no verdict to give.
  [ "$ranges" -gt 0 ] || {
    echo "fuzz $s: no range ran" >&2
    exit 1
  }
  echo "fuzz $s: covered seeds $from..$at in $ranges ranges, $failed failed ($bank/covered.txt)"
done

if [ "$red" -ne 0 ]; then
  echo "fuzz: RED"
  exit 1
fi
echo "fuzz: green"
