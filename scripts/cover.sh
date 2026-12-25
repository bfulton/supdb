#!/bin/sh
# The engine's lines no test reaches: scripts/check.sh's `cover` group.
#
#   sh scripts/check.sh cover
#   COVER_RELIST=1 sh scripts/check.sh cover   # and the list made again
#   sh scripts/cover.sh report DIR [LIST]      # the report alone, over a run's DIR
#   sh scripts/cover.sh failed LOG             # the tests a run's log says failed
#   sh scripts/cover.sh empty LOG              # the binaries it says ran no test
#
# The test group's cargo lines (scripts/check.sh test: the library's unit
# tests and the integration tests, then the fuzz's bounded ranges), every one
# with the library's cipher (`--features cipher`), without which the cipher's
# tests are no tests and its lines read unreached; built with rustc's coverage instrumentation into a target directory of
# the group's own (target/cover, COVER_TARGET), so that the gate's build is
# neither read nor disturbed; then the counts each process left are merged
# (llvm-profdata) and read against every test binary (llvm-cov), and
# scripts/cover.py writes the engine's lines counted zero, by file and
# function, to COVER_TARGET/unreached.txt and holds them to
# tests/data/unreached.txt: a function with more unreached lines than its
# row, or with some and no row, fails the group, and every row of kind
# `race` is printed with the run's count beside it. The tools are the pinned
# toolchain's own `llvm-tools` component, which `sh scripts/deps.sh cover`
# installs: a profile is read only by the LLVM that wrote it.
#
# Every test binary the test group runs but tests/source.rs, which reads
# the tree's text and reaches no line of the engine, and builds copies of
# the tree to do it, instrumented here as the rest is: a fifth of the
# group's time for no count. Its binary is built, since cargo builds every
# target, and is left out of the run and of the binaries read.
#
# The test group's binaries and not the stride, onefile and found groups'
# runs of them: those run the same binaries under a switch, three times the
# group's time again. A line only a switch's group reaches is a row of the
# list that says so. COVER_SWITCH names one (SUPDB_TEST_STRIDE,
# SUPDB_TEST_ONEFILE or SUPDB_TEST_FOUND)
# for a run with it set, whose report is that run's and is held to no list.
#
# The verdict is the last line, and the exit:
#   0  `cover: green: N lines unreached of M ..., every one in a row of
#      tests/data/unreached.txt` (under COVER_SWITCH or COVER_RELIST,
#      `cover: N lines unreached ...`)
#   1  `cover: RED: ...`: lines unreached that the list does not hold
#   1  `cover: did not run: ...`: a test failed, a binary cargo did not
#      start or that ran no test, or the instrumented build did not build; the tools are
#      missing (2)
#   1  `cover: could not read the profile: ...`: no counts were left, a
#      process's counts do not merge, a binary left none, the counts are
#      not those of the binaries read, a function the profile counts reads
#      as never entered, or the report cannot place them in
#      the tree
set -eu
cd "$(dirname "$0")/.."

host=$(rustc -vV | sed -n 's/^host: //p')
bin="$(rustc --print sysroot)/lib/rustlib/$host/bin"
for t in llvm-profdata llvm-cov; do
  [ -x "$bin/$t" ] || {
    echo "cover: did not run: no $t beside the pinned rustc: sh scripts/deps.sh cover"
    exit 2
  }
done
command -v python3 >/dev/null || {
  echo "cover: did not run: no python3"
  exit 2
}

# The report over a run's directory: its counts (raw/), the binaries they
# are of (objects.txt), what the tests said (runs.log), and the tree, held to the list where one is given.
# Apart from the run, so that the red inputs (scripts/cover-red.sh) hand it
# counts that are missing or wrong.
report() {
  dir=$1
  held=${2:-}
  [ -s "$dir/objects.txt" ] || {
    echo "cover: could not read the profile: $dir/objects.txt names no binary"
    return 1
  }
  set --
  for f in "$dir"/raw/*.profraw; do
    [ -e "$f" ] && set -- "$@" "$f"
  done
  [ $# -gt 0 ] || {
    echo "cover: could not read the profile: no process left its counts in $dir/raw"
    return 1
  }
  none=$(empty "$dir/runs.log") || {
    echo "cover: could not read the profile: $dir/runs.log, what the tests said, does not read"
    return 1
  }
  [ -z "$none" ] || {
    echo "$none"
    echo "cover: could not read the profile: no test of the binaries above passed"
    return 1
  }
  nraw=$#
  err="$dir/tool.err"
  "$bin/llvm-profdata" merge -sparse -o "$dir/cover.profdata" "$@" 2>"$err" || {
    cat "$err"
    echo "cover: could not read the profile: llvm-profdata merged no whole profile of $nraw files"
    return 1
  }
  # A file that does not merge is a warning to llvm-profdata, and the
  # merge of the rest a success.
  [ ! -s "$err" ] || {
    cat "$err"
    echo "cover: could not read the profile: llvm-profdata did not take every one of $nraw files"
    return 1
  }
  # The counts are these binaries' own, and every binary's are there: a
  # profile names the build ID of each binary that wrote into it, and the
  # two sets are held equal. A binary with none ran no test to its end, or
  # its counts went elsewhere; an ID of no binary is another build's.
  "$bin/llvm-profdata" show --binary-ids "$dir/cover.profdata" 2>"$err" |
    sed -n '/^Binary IDs:/,$p' | grep -E '^[0-9a-f]+$' | sort -u >"$dir/ids.profile" || true
  : >"$dir/ids.objects"
  set --
  first=1
  while IFS= read -r o; do
    [ -x "$o" ] || {
      echo "cover: could not read the profile: $o, a binary the run names, is gone"
      return 1
    }
    id=$("$bin/llvm-readobj" --notes "$o" 2>/dev/null | sed -n 's/^ *Build ID: *//p' | head -n 1)
    [ -n "$id" ] || {
      echo "cover: could not read the profile: $o has no build ID to know its counts by"
      return 1
    }
    echo "$id" >>"$dir/ids.objects"
    grep -qx "$id" "$dir/ids.profile" || {
      echo "cover: could not read the profile: $o left no counts"
      return 1
    }
    if [ $first = 1 ]; then set -- "$o"; else set -- "$@" -object "$o"; fi
    first=0
  done <"$dir/objects.txt"
  other=$(grep -vxF -f "$dir/ids.objects" "$dir/ids.profile" | head -n 1 || true)
  [ -z "$other" ] || {
    echo "cover: could not read the profile: it holds the counts of a binary the run does not name (build ID $other)"
    return 1
  }
  exported "$dir/cover.profdata" "$dir/objects.txt" "$dir/cover.lcov" || return 1
  "$bin/llvm-profdata" show --all-functions "$dir/cover.profdata" >"$dir/functions.txt" 2>&1 || {
    tail -n 5 "$dir/functions.txt"
    echo "cover: could not read the profile: llvm-profdata named no functions"
    return 1
  }
  python3 scripts/cover.py --entered "$dir/functions.txt" "$dir/cover.lcov" || return 1
  # shellcheck disable=SC2086
  python3 scripts/cover.py ${COVER_RELIST:+--relist} . "$dir/cover.lcov" "$dir/unreached.txt" $held || return 1
}

# PROFDATA read against each binary OBJECTS names, one at a time, into LCOV, a
# record of every source for each. Of several binaries together llvm-cov takes
# the first's record of a function and no other: a small function of the
# library is compiled where it is called, a binary that calls it nowhere has a
# record of it with no counts, and with that one first its lines can read as
# unreached. A line or a function is reached where it is in any (cover.py).
exported() {
  : >"$3"
  n=0
  while IFS= read -r o; do
    # A binary with nothing of the library in it has no record to read.
    if "$bin/llvm-cov" export -format=lcov -instr-profile "$1" "$o" >"$3.one" 2>"$3.err"; then
      n=$((n + 1))
    elif ! grep -q ': no coverage data found$' "$3.err"; then
      cat "$3.err"
      echo "cover: could not read the profile: llvm-cov read no counts of $o"
      return 1
    fi
    # A binary that has a function's record and calls it nowhere is warned of
    # ("N functions have mismatched data"). That no count was dropped is what
    # `cover.py --entered` holds; any other warning fails.
    if grep '^warning: ' "$3.err" | grep -qv '^warning: [0-9]* functions have mismatched data$'; then
      cat "$3.err"
      echo "cover: could not read the profile: llvm-cov warned of the counts of $o"
      return 1
    fi
    cat "$3.one" >>"$3"
  done <"$2"
  rm -f "$3.one" "$3.err"
  [ "$n" -gt 0 ] || {
    echo "cover: could not read the profile: llvm-cov read no counts for the binaries"
    return 1
  }
}
if [ "${1:-}" = exported ]; then
  exported "$2" "$3" "$4"
  exit $?
fi

# What a run's log says of each test that failed, in every binary of it: the
# end of the log is of the last one alone.
failed() {
  awk '/^     Running / || /^   Doc-tests / { bin = $0 }
    /^---- .* ----$/ { on = 1; if (bin != "") print bin; bin = "" }
    /^failures:$/ || /^test result/ { on = 0 }
    on && NF { print substr($0, 1, 2000) }' "$1"
}

if [ "${1:-}" = failed ]; then
  failed "${2:?a run log}"
  exit 0
fi
# The binaries of a run's log in which no test passed: one whose every test is
# compiled out, or ignored, is green to cargo and reaches nothing.
empty() {
  awk '/^     Running / { if (bin != "") print bin; bin = $0 }
    /^test result: .* [1-9][0-9]* passed;/ { bin = "" }
    END { if (bin != "") print bin }' "$1"
}
if [ "${1:-}" = empty ]; then
  empty "${2:?a run log}"
  exit 0
fi

if [ "${1:-}" = report ]; then
  report "$2" "${3:-}"
  exit $?
fi

target=${COVER_TARGET:-target/cover}
mkdir -p "$target"
target=$(cd "$target" && pwd -P)
rm -rf "$target/raw" "$target/build-raw" "$target/objects.txt" "$target/cover.profdata" "$target/cover.lcov" "$target/unreached.txt" "$target/runs.log"
mkdir -p "$target/raw"

list=tests/data/unreached.txt
case "${COVER_SWITCH:-}" in
  '') ;;
  SUPDB_TEST_STRIDE | SUPDB_TEST_ONEFILE | SUPDB_TEST_FOUND)
    export "$COVER_SWITCH=1"
    echo "cover: under $COVER_SWITCH=1, held to no list"
    list=
    [ -z "${COVER_RELIST:-}" ] || {
      echo "cover: did not run: the list is the test group's run's, and COVER_SWITCH is set"
      exit 2
    }
    ;;
  *)
    echo "cover: did not run: COVER_SWITCH is SUPDB_TEST_STRIDE, SUPDB_TEST_ONEFILE or SUPDB_TEST_FOUND, not '$COVER_SWITCH'"
    exit 2
    ;;
esac

export CARGO_TARGET_DIR="$target"
# What the script reads of cargo's output it reads in the shape it sets
# here, whatever the caller's environment or configuration says: no colour
# (CARGO_TERM_COLOR=always, as the workflows set it, puts an escape before
# the `     Running ` line the count below is anchored at), no progress bar
# (whose erasure is written on the line of the status after it), no
# hyperlinks, neither quiet (which drops the `Running` lines) nor verbose
# (which adds one of the same words for every rustc it starts). The
# variables, not flags: they reach every cargo below, and outrank a config
# file's `[term]`.
export CARGO_TERM_COLOR=never CARGO_TERM_PROGRESS_WHEN=never CARGO_TERM_HYPERLINKS=false \
  CARGO_TERM_QUIET=false CARGO_TERM_VERBOSE=false
# The flags the tree's own configuration gives a build, kept: RUSTFLAGS in
# the environment replaces them. `supdb_cover` tells the tests the build is
# this one (Cargo.toml): the profiler runtime's own writes of its profile,
# and the litmus outcomes its counters hide.
export RUSTFLAGS="${RUSTFLAGS:-} -C instrument-coverage --cfg supdb_cover"
# A file a process (%p) of a binary (%m): the tests that start a process
# of their own leave its counts beside theirs.
profile="$target/raw/%m-%p.profraw"

# The binaries the run is of, from cargo's own account of what it built.
# The dependencies' build scripts are instrumented too and run here: their
# counts go where nothing reads them.
LLVM_PROFILE_FILE="$target/build-raw/%m-%p.profraw" cargo test --profile checked --features cipher --no-run --message-format=json >"$target/build.json" || {
  echo "cover: did not run: the instrumented tests did not build"
  exit 1
}
python3 - "$target/build.json" >"$target/objects.txt" <<'EOF'
import json, sys
for line in open(sys.argv[1], encoding="utf-8"):
    if not line.startswith("{"):
        continue
    m = json.loads(line)
    if (
        m.get("reason") == "compiler-artifact"
        and m.get("profile", {}).get("test")
        and m.get("executable")
        and m.get("target", {}).get("name") != "source"
    ):
        print(m["executable"])
EOF
# The targets run: the library's unit tests and every integration test but
# tests/source.rs, by the files cargo finds them by.
targets="--lib"
for f in tests/*.rs; do
  t=$(basename "$f" .rs)
  [ "$t" = source ] || targets="$targets --test $t"
done
nobj=$(wc -l <"$target/objects.txt")
[ "$nobj" -gt 0 ] || {
  echo "cover: did not run: cargo built no test binary"
  exit 1
}

run() {
  echo "cover: $*"
  LLVM_PROFILE_FILE="$profile" "$@" >"$target/run.log" 2>&1 || {
    failed "$target/run.log"
    python3 scripts/said.py "$target/run.log"
    echo "cover: did not run: a test failed (above; $target/run.log)"
    exit 1
  }
  cat "$target/run.log" >>"$target/runs.log"
  grep "^test result" "$target/run.log" | sort | uniq -c
}
# A range of the fuzz, held to having run: libtest answers 0 to a name no
# test has.
range() {
  run env "$@" cargo test --profile checked --features cipher --test fuzz fuzz_range -- --exact --color never
  grep -q "^test fuzz_range \.\.\. ok" "$target/run.log" || {
    echo "cover: did not run: the fuzz has no fuzz_range"
    exit 1
  }
}
# shellcheck disable=SC2086
run cargo test --profile checked --features cipher --no-fail-fast $targets -- --color never
# Every binary of the list ran, as cargo names each it starts. That each ran a
# test is the report's to hold.
ran=$(grep -c "^     Running " "$target/run.log" || true)
[ "$ran" -eq "$nobj" ] || {
  echo "cover: did not run: cargo built $nobj test binaries and ran $ran"
  exit 1
}
# The test group's ranges (scripts/check.sh, `fuzz_ranges`; tests/source.rs
# holds the two alike).
range ZFUZZ_SHARE=all ZFUZZ_CACHE=all ZFUZZ_FROM=0 ZFUZZ_TO=24
range ZFUZZ_ROLLBACK=1 ZFUZZ_CACHE=all ZFUZZ_OPTVARY=1 ZFUZZ_SYNCVARY=1 \
  ZFUZZ_FROM=0 ZFUZZ_TO=24
range ZFUZZ_CIPHER=1 ZFUZZ_ROLLBACK=1 ZFUZZ_CACHE=all ZFUZZ_OPTVARY=1 \
  ZFUZZ_SYNCVARY=1 ZFUZZ_FROM=0 ZFUZZ_TO=24
range ZFUZZ_KEYCHECK=1 ZFUZZ_CACHE=all ZFUZZ_OPTVARY=1 ZFUZZ_FROM=0 ZFUZZ_TO=24
range ZFUZZ_FOUND=1 ZFUZZ_CACHE=all ZFUZZ_OPTVARY=1 ZFUZZ_SYNCVARY=1 \
  ZFUZZ_FROM=0 ZFUZZ_TO=24

# The red inputs first: a report that has not failed where it must has
# earned no verdict on the run.
sh scripts/cover-red.sh "$target" || exit 1
report "$target" "$list"
