#!/bin/sh
# Rebuilds the stores of this directory with the engine at COMMIT (default:
# the commit in this directory's COMMIT file): a worktree of it with a
# target directory of its own, `gen.rs` copied in as an example and run
# once a store. Run from the repository's root:
#   sh tests/data/v4/make.sh [COMMIT]
# The kill falls where it falls, and a segment's hash seed is drawn at its
# writing, so a rebuild writes other bytes and the same kinds of state;
# `expected.txt` and, for a store of files, `segments.txt` are written
# beside each store.
set -eu
root=$(pwd -P)
here="$root/tests/data/v4"
commit=${1:-$(cat "$here/COMMIT")}
work="${TMPDIR:-/tmp}/supdb-v4-fixture-$$"
git worktree add -q --detach "$work" "$commit"
trap 'git worktree remove --force "$work"' EXIT
cp "$here/gen.rs" "$work/examples/v4_fixture.rs"
(cd "$work" && CARGO_TARGET_DIR="$work/target" cargo build -q --release --example v4_fixture)
bin="$work/target/release/examples/v4_fixture"
for kind in files onefile; do
    for state in clean crashed; do
        out="$here/$kind-$state"
        tmp="${TMPDIR:-/tmp}/supdb-v4-$kind-$state-$$"
        "$bin" "$tmp" "$kind" "$state"
        rm -rf "$out"
        mkdir -p "$out"
        rm -f "$tmp/store/LOCK.tmp"
        mv "$tmp/store" "$out/store"
        mv "$tmp/expected.txt" "$out/expected.txt"
        [ ! -f "$tmp/segments.txt" ] || mv "$tmp/segments.txt" "$out/segments.txt"
        rm -rf "$tmp"
    done
done
tmp="${TMPDIR:-/tmp}/supdb-v4-runs-$$"
"$bin" "$tmp" runs
for d in runs-unread runs-named runs-noted; do
    rm -rf "${here:?}/$d"
    mv "$tmp/$d" "$here/$d"
done
rm -rf "$tmp"
git -C "$work" rev-parse HEAD > "$here/COMMIT"
du -sh "$here"
