#!/bin/sh
# The coverage-guided fuzzers of the engine's readers (fuzz/targets), run by
# the `guided` group of scripts/check.sh: libFuzzer under AddressSanitizer,
# debug assertions on, over a build in which every checksum matches
# (`supdb_guided`), so that a changed byte reaches the parser behind it.
#
#   sh scripts/guided.sh             # prints `guided: ok (...)`
#   sh scripts/guided.sh targets     # the targets, one a line
#   sh scripts/guided.sh --install   # cargo-fuzz, for the nightly it runs on
#
#   segment   one segment file, read by the whole reader over bytes it is lent
#             and bytes it copies and by the reader by ranges, each held to the
#             others' answers
#   store     a whole store's files, in five shapes, with edits laid over them:
#             opened, read, written, merged, closed or crashed, opened again
#   parts     the parsers and decoders in memory: LZ4 blocks, compact pages,
#             manifest slots, the one-file table, ordered indexes, fences
#
#   GUIDED_TARGET    the target. Unset, every one in turn.
#   GUIDED_MINUTES   how long each runs (default 10).
#
# The red input first: a copy of the tree with a check a target rests on taken
# out of each (below), in which each input kept under fuzz/red has to crash
# with its words, or the group has shown nothing about the tree; and the
# tree itself has to take those inputs and the corpus (fuzz/corpus) well.
#
# It fails on a crash, an input past the bounds below in time or in memory, a
# run of no input, and one whose coverage never moved past its corpus's own.
# What a run finds is under target/guided/out/<target>: a crash's input, which
# goes to a test of tests/hostile.rs or tests/forged.rs with its cure, and the
# corpus it grew, which is added to fuzz/corpus by hand where it is wanted.
# An input of `store` is edits to the stores under target/guided/out/stores,
# and is run again over them, by GUIDED_STORES: another build of them differs.
#
# The nightly is scripts/tsan.sh's, whose one definition it is.
set -u
root="$(cd "$(dirname "$0")/.." && pwd -P)"
CARGO_FUZZ=0.13.2
TARGETS="segment store parts"
fail() {
  echo "guided: $*" >&2
  exit 1
}
# What a log says of its failure, since a hosted machine's files go with it.
show() { python3 "$root/scripts/said.py" "$@" >&2; }
if [ "${1:-}" = targets ]; then
  for t in $TARGETS; do echo "$t"; done
  exit 0
fi
NIGHTLY=$(sh "$root/scripts/tsan.sh" --nightly) || exit 1
unset RUSTUP_TOOLCHAIN
if [ "${1:-}" = --install ]; then
  cargo +"$NIGHTLY" install cargo-fuzz --version "$CARGO_FUZZ" --locked ||
    fail "cargo-fuzz $CARGO_FUZZ did not install"
  exit 0
fi
[ $# -eq 0 ] || fail "usage: sh scripts/guided.sh [targets | --install]"
export RUSTUP_AUTO_INSTALL=0
[ "$(cargo +"$NIGHTLY" fuzz --version 2>/dev/null)" = "cargo-fuzz $CARGO_FUZZ" ] ||
  fail "did not run: no cargo-fuzz $CARGO_FUZZ (sh scripts/deps.sh guided)"
minutes=${GUIDED_MINUTES:-10}
case "$minutes" in
  '' | *[!0-9]* | 0) fail "GUIDED_MINUTES is not a number of minutes: '$minutes'" ;;
esac
targets=${GUIDED_TARGET:-$TARGETS}
for t in $targets; do
  case " $TARGETS " in
    *" $t "*) ;;
    *) fail "no target $t: $TARGETS" ;;
  esac
done
host=$(rustc -vV | sed -n 's/^host: //p')
work="$root/target/guided"
out="$work/out"
rm -rf "$out" "$work/red"
mkdir -p "$out" "$work/red" || fail "no target/guided"
# The stores of a run, in memory where the host has room there.
shm=$(mktemp -d /dev/shm/supdb-guided-XXXXXX 2>/dev/null || mktemp -d "$work/tmp-XXXXXX") ||
  fail "no directory for the stores"
trap 'rm -rf "$shm" "$work/red"' EXIT
trap 'exit 1' HUP INT TERM
export TMPDIR="$shm" RUST_BACKTRACE=0
export RUSTFLAGS="--cfg supdb_guided -D warnings"
# A store's threads outlive a crash the target makes, and what they hold.
export ASAN_OPTIONS=detect_leaks=0:detect_odr_violation=0

# Every target of $targets, of the tree at $1 into the directory $2.
build() {
  for t in $targets; do
    (cd "$1" && cargo +"$NIGHTLY" fuzz build --target-dir "$2" "$t") >"$2.log" 2>&1 || {
      show "$2.log"
      fail "did not run: $t does not build ($2.log)"
    }
  done
}

# 1. The red inputs, over a copy of the tree with a check gone for each.
(cd "$root" && git ls-files -z --cached --others --exclude-standard |
  tar --null --files-from=- --ignore-failed-read -cf - 2>/dev/null) |
  tar -xf - -C "$work/red" || fail "the tree does not copy"
python3 - "$work/red" <<'EOF' || fail "did not run: a check the red inputs are for is not where it was"
import os, sys
for path, check, gone in (
    # segment: the extension's copy of the header held to the section's, at
    # the open and as the section's first piece is read.
    ("src/blob.rs", "    if head != Some(&x.header[..]) {", "    if false && head != Some(&x.header[..]) {"),
    ("src/blob.rs", "                if held[..n] != head[..n] {", "                if false && held[..n] != head[..n] {"),
    # segment-blocks: two rows of the block table that name the same bytes.
    ("src/blob.rs", "        if (shared.get(id as usize / 64)).is_some_and(", "        if false && (shared.get(id as usize / 64)).is_some_and("),
    # store and parts: the rows a one-file table's count makes room for.
    ("src/db/onefile.rs", "(count as usize).min(body.len() / 22)", "count as usize"),
):
    path = os.path.join(sys.argv[1], path)
    text = open(path).read()
    if text.count(check) != 1:
        sys.exit("%s: %d of `%s`" % (path, text.count(check), check.strip()))
    open(path, "w").write(text.replace(check, gone))
EOF
build "$work/red" "$work/red-build"
words_of() {
  case "$1" in
    segment) echo "sparse and whole" ;;
    segment-blocks) echo "a scan hands out" ;;
    *) echo "AddressSanitizer: out of memory" ;;
  esac
}
for t in $targets; do
  for red in "$root/fuzz/red/$t" "$root/fuzz/red/$t"-*; do
    [ -f "$red" ] || continue
    r=${red##*/}
    log="$out/red-$r.log"
    if "$work/red-build/$host/release/$t" -rss_limit_mb=3000 "$red" >"$log" 2>&1; then
      fail "the red input: $r passes with its check gone"
    fi
    grep -q "$(words_of "$r")" "$log" || {
      show "$log" "ERROR: "
      fail "the red input: $r ends some other way ($log)"
    }
  done
done
echo "guided: the red input of each target crashes it: $targets"

# 2. The tree.
export GUIDED_STORES="$out/stores"
build "$root" "$work/build"
said=
for t in $targets; do
  bin="$work/build/$host/release/$t"
  log="$out/$t.log"
  mkdir -p "$out/$t"
  for red in "$root/fuzz/red/$t" "$root/fuzz/red/$t"-*; do
    [ -f "$red" ] || continue
    "$bin" -rss_limit_mb=3000 "$red" >"$log" 2>&1 || {
      show "$log" "ERROR: "
      fail "$t: the red input ${red##*/}, over the tree ($log)"
    }
  done
  # A life of a store is a few hundred bytes of edits, and says so from the
  # start. `Db::crash` never frees the store it ends, which comes to
  # gigabytes over a long run, so a process makes so many runs and the next
  # goes on from its corpus, whose files it runs first and counts as runs.
  end=$(($(date +%s) + minutes * 60))
  runs=0 from=
  while left=$((end - $(date +%s))) && [ "$left" -gt 0 ]; do
    more=
    if [ "$t" = store ]; then
      kept=$(find "$out/$t" "$root/fuzz/corpus/$t" -type f | wc -l)
      more="-len_control=0 -max_len=400 -runs=$((kept + 4000))"
    fi
    # shellcheck disable=SC2086
    "$bin" "$out/$t" "$root/fuzz/corpus/$t" $more -max_total_time="$left" \
      -rss_limit_mb=3000 -timeout=60 -print_final_stats=1 -artifact_prefix="$out/$t-" >"$log" 2>&1 || {
      show "$log" "ERROR: "
      # The input is printed too, as far as a log takes one: whole, it is in
      # the hosted run's artifact.
      red=
      for f in "$out/$t"-*; do
        [ -f "$f" ] || continue
        red=1
        size=$(wc -c <"$f")
        cut=
        [ "$size" -le 22500 ] || cut=", the first 22500 alone"
        echo "guided: ${f##*/}, $size bytes, sha256 $(sha256sum <"$f" | cut -d' ' -f1), in base64$cut: $(head -c 22500 "$f" | base64 -w0)" >&2
      done
      if [ -z "$red" ] && ! grep -q "ERROR: " "$log"; then
        show "$log"
        fail "$t: did not run: it ended with no input and no report ($log)"
      fi
      fail "$t: red ($log; its input, where it left one, is beside it)"
    }
    # The runs past those of the kept files.
    made=$(sed -n 's/^stat::number_of_executed_units: *//p' "$log")
    made=$((${made:-0} - $(sed -n 's/^#\([0-9]*\)[[:space:]]*INITED.*/\1/p' "$log" | grep . || echo 0)))
    if [ "$made" -le 0 ]; then
      # The time may end among the kept files, and nothing else may.
      [ "$(date +%s)" -ge "$end" ] && break
      show "$log"
      fail "$t: did not run: a round of no new input ($log)"
    fi
    runs=$((runs + made))
    from=${from:-$(sed -n 's/.*INITED cov: \([0-9]*\) .*/\1/p' "$log")}
    to=$(sed -n 's/.*DONE  *cov: \([0-9]*\) .*/\1/p' "$log")
  done
  [ "$runs" -gt 0 ] || {
    show "$log"
    fail "$t: did not run: no input ($log)"
  }
  [ -n "$from" ] && [ "${to:-0}" -gt "$from" ] || {
    show "$log"
    fail "$t: coverage did not move past the corpus's own: ${from:-none} to ${to:-none} ($log)"
  }
  said="$said$t $runs runs, coverage $from to $to; "
  echo "guided: $t: $runs runs, coverage $from to $to"
done
echo "guided: ok (${said%; })"
