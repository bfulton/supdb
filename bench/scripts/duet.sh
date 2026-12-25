#!/bin/sh
# `scripts/check.sh perf`, or `perf 5m`: the engine as it stands against its base, one
# suite over both (scripts/pair-gate.sh, `one_suite`), run as duets
# (scripts/duet.py), all of it or for that long.
#
#   PERF_BASE=SHA sh scripts/duet.sh MINUTES|all [TEST...]
#
# PERF_SHARD=I/N takes the Ith of N parts of it. A loss the change means is
# declared in scripts/slower.txt, whose lines the base has too are spent.
#
# The time is of measuring, the two builds aside. They are the shipped
# profile's, without the comparators, their functions aligned
# (scripts/duet.toml) and each linked in forty orders (scripts/cc-layouts.sh).
# No faster profile will do: at sixteen codegen units and no link-time
# optimisation a slowdown planted in the scan read as a gain. The base's
# build is kept in target-duet by the commits it is made of, so an edit
# builds the head alone. Exit 1 where a test is slower, 2 where one did not
# run, or where no one suite compiles over both engines: a duet has no
# comparator to tell a change of the suite's from one of the engine's. Linux
# on x86-64 alone: the order is an option of the linker rustc brings there.
set -eu
cd "$(dirname "$0")/.."
minutes=$1
shift
length=${PERF_SHARD:+--shard $PERF_SHARD}
[ "$minutes" = all ] || length="$length --seconds $((minutes * 60))"
base=$(git rev-parse --verify "$PERF_BASE^{commit}")
bin=target-duet/bin
mkdir -p "$bin"

# What the engine is built from. Where none of it moved the two builds are
# one engine, and there is nothing to measure, on any machine.
if git -C .. diff --quiet "$base" -- src Cargo.toml Cargo.lock rust-toolchain.toml &&
  [ -z "$(git -C .. ls-files --others --exclude-standard -- src)" ]; then
  echo "perf: the engine is the base's ($base), so there is nothing to measure"
  exit 0
fi
if [ "$(uname -sm)" != "Linux x86_64" ] || ! command -v taskset > /dev/null; then
  echo "perf: perf runs on Linux on x86-64, with taskset" >&2
  exit 2
fi

key=$base-$(git rev-parse "HEAD:./")
here=$(pwd -P)
LAYOUTS=40
CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=$here/scripts/cc-layouts.sh
export LAYOUTS CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER
options="--no-default-features --config $here/scripts/duet.toml"

# fresh NAME: an empty directory for a build's layouts, its path printed. The
# link is made again only where the build is, so a head built twice over is
# touched first.
fresh() {
  rm -rf "$here/$bin/$1" && mkdir "$here/$bin/$1" && echo "$here/$bin/$1"
}
# Which suite both run, asked every time: it refuses one with changes not
# committed, and is seconds where the two commits' suites differ.
suite=$(PAIR_CARGO=$options sh scripts/pair-gate.sh --suite "$base") || exit 2
if [ "$suite" = neither ]; then
  echo "perf: neither suite compiles over both engines, so there is none to time them with alike: keep what the base's suite calls ($base) in this change, and take it out in the next" >&2
  exit 2
fi
before() {
  [ -d "$bin/base-$key" ] && return 0
  rm -rf "$bin"/base-*
  LAYOUTS_DIR=$(fresh base.new) LAYOUTS_FROM=1 PAIR_CARGO=$options \
    sh scripts/pair-gate.sh --build-base "$base" "$suite" > /dev/null || return 2
  mv "$bin/base.new" "$bin/base-$key"
}
after() {
  if [ "$suite" = base ]; then
    LAYOUTS_DIR=$(fresh head) LAYOUTS_FROM=1001 PAIR_CARGO=$options \
      sh scripts/pair-gate.sh --build-head "$base" target-duet > /dev/null
  else
    touch src/main.rs
    # shellcheck disable=SC2086
    LAYOUTS_DIR=$(fresh head) LAYOUTS_FROM=1001 CARGO_TARGET_DIR=target-duet \
      cargo build --release $options --bin bench
  fi
}
at=$(date +%s)
before &
pid=$!
head=0
after || head=2
wait "$pid" || head=2
[ "$head" = 0 ] || exit 2
if [ "$suite" = base ]; then
  # Its passes, its arms and what it calls their rates are its own.
  mkdir -p "$bin/suite"
  for f in scripts/duet.py src/engines.rs; do
    git show "$base:./$f" > "$bin/suite/${f#*/}" || {
      echo "perf: the base has no $f to say what its suite times" >&2
      exit 2
    }
  done
  length="$length --suite $bin/suite"
fi
echo "perf: both builds in $(($(date +%s) - at)) s, under the $suite's suite; the base is $base"
# A loss can be one processor's.
echo "perf: on $(sed -n 's/^model name[^:]*: *//p' /proc/cpuinfo | sort -u | head -1)"
# The lines the base has: an ask git refuses is no empty file.
had=$(git ls-tree "$base" -- scripts/slower.txt)
: > "$bin/spent"
[ -z "$had" ] || git show "$base:./scripts/slower.txt" > "$bin/spent"
# shellcheck disable=SC2086
if [ -n "${LAY_PAIRS:-}" ]; then
  n=0
  LAY_DIRS=
  for c in ${LAY_COMMITS:-}; do
    n=$((n + 1))
    LAYOUTS_DIR=$(fresh "at$n") LAYOUTS_FROM=1 PAIR_CARGO=$options \
      sh scripts/pair-gate.sh --build-base "$c" "$suite" > /dev/null || exit 2
    LAY_DIRS="$LAY_DIRS $n=$here/$bin/at$n"
  done
  export LAY_DIRS
  exec ${DUET_AS:-} python3 scripts/lay.py "$bin/base-$key" "$bin/head" "${LAY_RUNS:-40}" $LAY_PAIRS
fi
${DUET_AS:-} python3 scripts/duet.py run $length --spent "$bin/spent" "$bin/base-$key" "$bin/head" "$@"
