#!/bin/bash
# What a killed process and a full disk leave of an ordered load, in 0.1.0 and in this tree, side by side. About two minutes.
#   kill/run.sh WORK [TREE]    WORK: a folder of its own, off the tree; TREE: the repository, by default the one this stands in, or the one
#                              it is called from
# kill.rs: 200,000 ordered keys under SyncPolicy::Explicit, no sync; the directory is copied while the store stands, as a kill
#   leaves it, and the copy is opened: how many keys are there.
# full.rs: an ordered load whose disk fills and then has room again (needs root, for a small ext4 on a loop device), and a
#   close behind a refused write that waits for its answer.
set -eu
H=$(cd "$(dirname "$0")" && pwd)
T=${2:-$(git -C "$H" rev-parse --show-toplevel 2>/dev/null || git rev-parse --show-toplevel)}; T=$(cd "$T" && pwd)
W=$(realpath -m "${1:?run.sh WORK [TREE]}"); case "$W/" in "$T"/*) echo "WORK is inside the repository: $W"; exit 2;; esac
mkdir -p "$W"; cd "$W"
git -C "$T" rev-parse -q --verify "v0.1.0^{commit}" > /dev/null || git -C "$T" fetch -q --no-tags origin tag v0.1.0
[ -d lib010 ] || { rm -rf lib010.new; mkdir lib010.new; git -C "$T" archive v0.1.0 | tar -x -C lib010.new; mv lib010.new lib010; }
for v in old new; do
  for p in kill full; do
    d=$v-$p; lib=$W/lib010; [ $v = new ] && lib=$T
    mkdir -p $d/src; cp "$H/$p.rs" $d/src/main.rs
    printf '[package]\nname = "%s"\nversion = "0.0.0"\nedition = "2021"\n[workspace]\n[dependencies]\nsupdb = { path = "%s" }\n' "$d" "$lib" > $d/Cargo.toml
    (cd $d && CARGO_TARGET_DIR="$W/target-$v" cargo build --release --quiet)
  done
done
for v in old new; do echo "== $v: a kill"; "$W/target-$v/release/$v-kill" "$W/st-$v"; rm -rf "$W/st-$v"; done
[ "$(id -u)" = 0 ] || { echo "the full disk needs root"; exit 0; }
mkdir -p small; truncate -s 96M small.img; mkfs.ext4 -q -F small.img; mount -o loop small.img small
trap 'umount "$W/small"' EXIT
for v in old new; do
  for p in always every explicit; do
    for n in 10 1000; do echo "== $v: a full disk"; "$W/target-$v/release/$v-full" full "$W/small" $p ordered $n; done
    echo "== $v: a close"; "$W/target-$v/release/$v-full" close "$W/small" $p 2>/dev/null
  done
done
