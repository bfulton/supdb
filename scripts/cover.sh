#!/bin/sh
# The engine's lines no test reaches: scripts/check.sh's `cover` group.
#
#   sh scripts/check.sh cover
#   sh scripts/cover.sh report DIR    # the report alone, over a run's DIR
#
# The test group's three cargo lines (scripts/check.sh test: every test
# binary, then the fuzz's two bounded ranges), built with rustc's coverage
# instrumentation into a target directory of the group's own (target/cover,
# COVER_TARGET), so that the gate's build is neither read nor disturbed;
# then the counts each process left are merged (llvm-profdata) and read
# against every test binary (llvm-cov), and scripts/cover.py writes the
# engine's lines counted zero, by file and function, to
# COVER_TARGET/unreached.txt. The tools are the pinned toolchain's own
# `llvm-tools` component, which `sh scripts/deps.sh cover` installs: a
# profile is read only by the LLVM that wrote it.
#
# The test group's binaries and not the stride and onefile groups' runs of
# them: those run the same binaries under a switch, twice the group's time
# again, and a line only a switch reaches is a line the tests as written do
# not. COVER_SWITCH names one (SUPDB_TEST_STRIDE or SUPDB_TEST_ONEFILE) for
# a run with it set, whose report is that run's.
#
# The verdict is the last line, and the exit:
#   0  `cover: N lines unreached of M, in F functions (FILE)`
#   1  `cover: did not run: ...`: a test failed, a binary ran no test, or
#      the instrumented build did not build; the tools are missing (2)
#   1  `cover: could not read the profile: ...`: no counts were left, a
#      process's counts do not merge, the counts are not those of the
#      binaries read, or the report cannot place them in the tree
# Lines unreached are the report, and no failure of the run.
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
# are of (objects.txt), and the tree. Apart from the run, so that the red
# inputs (scripts/cover-red.sh) hand it counts that are missing or wrong.
report() {
  dir=$1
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
  "$bin/llvm-cov" export -format=lcov -instr-profile "$dir/cover.profdata" "$@" \
    >"$dir/cover.lcov" 2>"$err" || {
    cat "$err"
    echo "cover: could not read the profile: llvm-cov read no counts for the binaries"
    return 1
  }
  # One warning is the run's own: a function of the library that one
  # binary calls and another does not has counts in the first's profile
  # and a record of no counts in the second ("N functions have mismatched
  # data"), and the line counts are the first's. With the build IDs held
  # equal above it can be nothing else; any other word from llvm-cov fails.
  if grep -qv '^warning: [0-9]* functions have mismatched data$' "$err"; then
    cat "$err"
    echo "cover: could not read the profile: llvm-cov warned of the counts"
    return 1
  fi
  rm -f "$err"
  python3 scripts/cover.py . "$dir/cover.lcov" "$dir/unreached.txt" || return 1
}

if [ "${1:-}" = report ]; then
  report "$2"
  exit $?
fi

target=${COVER_TARGET:-target/cover}
mkdir -p "$target"
target=$(cd "$target" && pwd -P)
rm -rf "$target/raw" "$target/build-raw" "$target/objects.txt" "$target/cover.profdata" "$target/cover.lcov" "$target/unreached.txt"
mkdir -p "$target/raw"

case "${COVER_SWITCH:-}" in
  '') ;;
  SUPDB_TEST_STRIDE | SUPDB_TEST_ONEFILE)
    export "$COVER_SWITCH=1"
    echo "cover: under $COVER_SWITCH=1"
    ;;
  *)
    echo "cover: did not run: COVER_SWITCH is SUPDB_TEST_STRIDE or SUPDB_TEST_ONEFILE, not '$COVER_SWITCH'"
    exit 2
    ;;
esac

export CARGO_TARGET_DIR="$target"
# The flags the tree's own configuration gives a build, kept: RUSTFLAGS in
# the environment replaces them.
export RUSTFLAGS="${RUSTFLAGS:-} -C instrument-coverage"
# A file a process (%p) of a binary (%m): the tests that start a process
# of their own leave its counts beside theirs.
profile="$target/raw/%m-%p.profraw"

# The binaries the run is of, from cargo's own account of what it built.
# The dependencies' build scripts are instrumented too and run here: their
# counts go where nothing reads them.
LLVM_PROFILE_FILE="$target/build-raw/%m-%p.profraw" cargo test --profile checked --no-run --message-format=json >"$target/build.json" || {
  echo "cover: did not run: the instrumented tests did not build"
  exit 1
}
python3 - "$target/build.json" >"$target/objects.txt" <<'EOF'
import json, sys
for line in open(sys.argv[1], encoding="utf-8"):
    if not line.startswith("{"):
        continue
    m = json.loads(line)
    if m.get("reason") == "compiler-artifact" and m.get("profile", {}).get("test") and m.get("executable"):
        print(m["executable"])
EOF
nobj=$(wc -l <"$target/objects.txt")
[ "$nobj" -gt 0 ] || {
  echo "cover: did not run: cargo built no test binary"
  exit 1
}

run() {
  echo "cover: $*"
  LLVM_PROFILE_FILE="$profile" "$@" >"$target/run.log" 2>&1 || {
    tail -n 60 "$target/run.log"
    echo "cover: did not run: a test failed (above; $target/run.log)"
    exit 1
  }
  grep "^test result" "$target/run.log" | sort | uniq -c
}
run cargo test --profile checked --no-fail-fast
# Every binary of the list ran: cargo names each as it starts it, and a
# binary's tests may all be ignored ones (tests/alloc_peaks.rs).
ran=$(grep -c "^     Running " "$target/run.log" || true)
[ "$ran" -eq "$nobj" ] || {
  echo "cover: did not run: cargo built $nobj test binaries and ran $ran"
  exit 1
}
ZFUZZ_SHARE=all ZFUZZ_CACHE=all ZFUZZ_FROM=0 ZFUZZ_TO=24 \
  run cargo test --profile checked --test fuzz fuzz_range -- --exact
ZFUZZ_ROLLBACK=1 ZFUZZ_CACHE=all ZFUZZ_OPTVARY=1 ZFUZZ_SYNCVARY=1 \
  ZFUZZ_FROM=0 ZFUZZ_TO=24 \
  run cargo test --profile checked --test fuzz fuzz_range -- --exact

# The red inputs first: a report that has not failed where it must has
# earned no verdict on the run.
sh scripts/cover-red.sh "$target" || exit 1
report "$target"
