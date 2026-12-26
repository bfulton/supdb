#!/bin/sh
# Rebuilds the stores of this directory with the released v0.1.0: a
# worktree of the tag with a target directory of its own, `gen.rs` copied
# in as an example and run once a store. Run from the repository's root:
#   sh tests/data/v0.1.0/make.sh
# The kill falls where it falls, so a rebuild writes other bytes and the
# same kinds of state; `expected.txt` is written beside each store.
set -eu
root=$(pwd -P)
here="$root/tests/data/v0.1.0"
work="${TMPDIR:-/tmp}/supdb-v010-fixture-$$"
git fetch -q origin 'refs/tags/v0.1.0:refs/tags/v0.1.0' 2>/dev/null || true
git worktree add -q --detach "$work" v0.1.0
trap 'git worktree remove --force "$work"' EXIT
cp "$here/gen.rs" "$work/examples/v010_fixture.rs"
(cd "$work" && CARGO_TARGET_DIR="$work/target" cargo build -q --release --example v010_fixture)
bin="$work/target/release/examples/v010_fixture"
for kind in files onefile; do
    for c in clear cipher; do
        out="$here/$kind-$c"
        tmp="${TMPDIR:-/tmp}/supdb-v010-$kind-$c-$$"
        "$bin" "$tmp" "$kind" "$c"
        rm -rf "$out"
        mkdir -p "$out"
        mv "$tmp/store" "$out/store"
        mv "$tmp/expected.txt" "$out/expected.txt"
        rm -rf "$tmp"
    done
done
# The program ends itself by abort, so its exit is no word on it.
for c in clear cipher; do
    out="$here/pending/$c"
    tmp="${TMPDIR:-/tmp}/supdb-v010-pending-$c-$$"
    "$bin" "$tmp" pending "$c" || true
    test -e "$tmp/store/wal-00000001"
    rm -rf "$out"
    mkdir -p "$here/pending"
    mv "$tmp/store" "$out"
    rm -rf "$tmp"
done
for s in merging sealed merged; do
    for c in clear cipher; do
        out="$here/$s/$c"
        tmp="${TMPDIR:-/tmp}/supdb-v010-$s-$c-$$"
        "$bin" "$tmp" "$s" "$c"
        rm -rf "$out"
        mkdir -p "$here/$s"
        mv "$tmp/store" "$out"
        rm -rf "$tmp"
    done
done
du -sh "$here"
