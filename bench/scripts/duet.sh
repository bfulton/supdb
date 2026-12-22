#!/bin/sh
# `scripts/check.sh perf 5m`: the engine as it stands against its base, one
# suite over both, run as duets (scripts/duet.py) for that long.
#
#   PERF_BASE=SHA sh scripts/duet.sh MINUTES
#
# The time is of measuring, the two builds aside. They are the shipped
# profile's, without the comparators. No faster build will do: at sixteen
# codegen units and no link-time optimisation a slowdown planted in the scan
# read as a gain, the two builds laid out apart. The base's is kept in
# target-duet by the commits it is made of, so an edit builds the head alone.
# Exit 1 where a test is slower, 2 where one did not run.
set -eu
cd "$(dirname "$0")/.."
minutes=$1
base=$(git rev-parse --verify "$PERF_BASE^{commit}")
bin=target-duet/bin
mkdir -p "$bin"

command -v taskset > /dev/null || {
  echo "perf: a duet holds both builds to one CPU with taskset, which this host lacks" >&2
  exit 2
}
# What the engine is built from. Where none of it moved the two builds are
# one engine, and there is nothing to measure.
if git -C .. diff --quiet "$base" -- src Cargo.toml Cargo.lock rust-toolchain.toml &&
  [ -z "$(git -C .. ls-files --others --exclude-standard -- src)" ]; then
  echo "perf: the engine is the base's ($base), so there is nothing to measure"
  exit 0
fi

key=$base-$(git rev-parse "HEAD:./")
before() {
  [ -x "$bin/base-$key" ] && return 0
  built=$(PAIR_FEATURES=--no-default-features sh scripts/pair-gate.sh --build-base "$base") || return 2
  rm -f "$bin"/base-*
  cp "$built" "$bin/base.new" && mv "$bin/base.new" "$bin/base-$key"
}
at=$(date +%s)
before &
pid=$!
head=0
CARGO_TARGET_DIR=target-duet cargo build --release --no-default-features --bin bench || head=2
wait "$pid" || head=2
[ "$head" = 0 ] || exit 2
cp target-duet/release/bench "$bin/head"
echo "perf: both builds in $(($(date +%s) - at)) s; the base is $base"
python3 scripts/duet.py run "$bin/base-$key" "$bin/head" --seconds "$((minutes * 60))"
