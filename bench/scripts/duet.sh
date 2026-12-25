#!/bin/sh
# A measurement and not the duet: see marks2.py.
set -eu
cd "$(dirname "$0")/.."
here=$(pwd -P)
tmp=$(cd "${TMPDIR:-/tmp}" && pwd -P); export TMPDIR="$tmp"
base=$tmp/marks-base; rm -rf "$base"
git clone -q --shared --no-checkout "$(git rev-parse --git-common-dir)" "$base"
git -C "$base" checkout -q --detach "$PERF_BASE"
git -C "$base" apply "$here/scripts/base.patch"
# One suite over both, as the duet has it: its waits for the other side pair by count.
cp -r src Cargo.toml Cargo.lock "$base/bench/"
build() { # TREE NAME
  mkdir -p "$tmp/marks-$2"
  (cd "$1/bench" && LAYOUTS=12 LAYOUTS_DIR="$tmp/marks-$2" CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER="$here/scripts/cc-layouts.sh" \
    CARGO_TARGET_DIR="$tmp/marks-target-$2" cargo build --release --no-default-features --config "$here/scripts/duet.toml" --bin bench 2>&1 | tail -1)
}
build "$base" b
build "$(dirname "$here")" h
lscpu | grep "Model name"; grep " / " /proc/mounts
go() { python3 scripts/marks2.py "$tmp/marks-b" "$tmp/marks-h" "$@"; }
go 100000 "${MARKS_RUNS:-24}" as-is NORULE=1 PROTO=1 FLUSHWAIT=1
go 30000 "${MARKS_RUNS:-16}" as-is FLUSHWAIT=1
go 300000 "${MARKS_RUNS:-10}" as-is FLUSHWAIT=1
go 10000 "${MARKS_RUNS:-16}" as-is FLUSHWAIT=1
