#!/bin/sh
# The tests' file layer held to a kernel's own answer (tests/kernel.rs).
#
#   sh scripts/kernel.sh [SIZE]
#
# Makes an ext4 with no journal in a file, through a loop device and a
# device-mapper table this script swaps, mounts it, and runs the test's
# phases: the history under the layer, then for each case the history on
# the device, with every write failed while the case's sync runs (dm-flakey
# `error_writes`), every write dropped from the cut (`drop_writes`), and the
# filesystem mounted again for the read. The test prints the layer's answer
# beside the kernel's and fails where they differ.
#
# No journal: a journal's failed commit takes the whole filesystem read
# only, which is a filesystem's choice and no part of what the layer models
# (the kernel's writeback error, errseq, and the pages it loses). With none,
# a failed write is answered to the sync as the page cache answers it.
#
# Runs as the user who builds the tests; asks sudo for the device and the
# mount. Needs the dm-flakey target: fails, saying so, where the kernel
# cannot load it.
set -u
size=${1:-256M}
work=$(mktemp -d)
img="$work/dev.img"
mnt="$work/mnt"
ctl="$work/ctl"
name="supdb-kernel-$$"
mkdir -p "$mnt" "$ctl"
loop=
up=

fail() { echo "kernel.sh: $*" >&2; exit 1; }

down() {
  [ -n "$up" ] && { sudo umount "$mnt" 2>/dev/null; sudo dmsetup remove "$name" 2>/dev/null; }
  [ -n "$loop" ] && sudo losetup -d "$loop" 2>/dev/null
  rm -rf "$work"
}
trap down EXIT

sudo modprobe dm-flakey || fail "the kernel has no dm-flakey: nothing held"
truncate -s "$size" "$img" || fail "no image"
loop=$(sudo losetup -f --show "$img") || fail "no loop device"
sectors=$(sudo blockdev --getsz "$loop") || fail "no size of $loop"

# The table for each state of the device: linear, writes failed, writes
# dropped. flakey with no up interval is down all the time.
table() {
  case $1 in
    linear) echo "0 $sectors linear $loop 0" ;;
    error) echo "0 $sectors flakey $loop 0 0 1 1 error_writes" ;;
    drop) echo "0 $sectors flakey $loop 0 0 1 1 drop_writes" ;;
  esac
}
swap() {
  table "$1" | sudo dmsetup load "$name" && sudo dmsetup resume "$name" ||
    fail "could not swap the table to $1"
}

table linear | sudo dmsetup create "$name" || fail "could not make the device"
up=1
dev="/dev/mapper/$name"
sudo mkfs.ext4 -q -F -O ^has_journal "$dev" || fail "no filesystem"
mount_it() {
  sudo mount -o errors=continue "$dev" "$mnt" && sudo chown "$(id -u):$(id -g)" "$mnt" ||
    fail "could not mount"
}
mount_it

run() {
  SUPDB_KERNEL_PHASE=$1 SUPDB_KERNEL_CTL=$ctl SUPDB_KERNEL_DIR=$mnt \
    cargo test --profile checked --test kernel -- --nocapture --test-threads=1
}

# Waits for the test's mark $1 while the phase runs as $2; false where the
# phase ended first.
await() {
  while [ ! -e "$ctl/$1" ]; do
    kill -0 "$2" 2>/dev/null || return 1
    sleep 0.05
  done
}

cargo test --profile checked --test kernel --no-run || fail "the test does not build"
run layer || fail "the layer's phase failed"
verdict=0
for case in wal seal; do
  run "write-$case" &
  pid=$!
  await "$case-fail" "$pid" || fail "the write of $case ended before its failure"
  sync
  swap error
  : >"$ctl/$case-failing"
  await "$case-heal" "$pid" || fail "the write of $case ended inside its failure"
  swap linear
  : >"$ctl/$case-healed"
  await "$case-cut" "$pid" || fail "the write of $case ended before its cut"
  swap drop
  : >"$ctl/$case-dropping"
  wait "$pid" || fail "the write of $case failed"
  sudo umount "$mnt" || fail "could not unmount after $case"
  swap linear
  mount_it
  run "read-$case" || verdict=1
done
exit $verdict
