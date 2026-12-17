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
# filesystem mounted again for the read; and the writeback case, a dirty
# page written back by a syncfs while the device fails every write, the
# caches dropped once its descriptions are closed. The test prints the
# layer's answer beside the kernel's and fails where they differ.
#
# No journal: a journal's failed commit takes the whole filesystem read
# only, which is a filesystem's choice and no part of what the layer models
# (the kernel's writeback error, errseq, and the pages it loses). With none,
# a failed write is answered to the sync as the page cache answers it.
# A filesystem with no journal comes back by its check, as a boot would
# bring it: after each cut the script runs e2fsck before it mounts again,
# so the read sees what a crashed machine reads after its check. A check
# that cannot correct the filesystem fails the script.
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

# What the device says where a phase or the script fails, once a failing
# phase: the filesystem's room in blocks and inodes, its own header, and
# the kernel's lines about it after the failed and dropped writes. The mark
# is a file, since a write phase runs in a subshell and the script fails
# after it; each phase clears it as it starts.
device_says() {
  [ -e "$work/told" ] && return
  : >"$work/told"
  echo "kernel.sh: what the device says" >&2
  df -h "$mnt" >&2
  df -i "$mnt" >&2
  [ -n "${dev:-}" ] && sudo dumpe2fs -h "$dev" 2>/dev/null |
    grep -iE 'state|errors|free|features' >&2
  sudo dmesg | tail -n 80 >&2
}

fail() { echo "kernel.sh: $*" >&2; device_says; exit 1; }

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
# A swap suspends the device with no freeze of the filesystem (--nolockfs).
# A suspend freezes by default, and the freeze syncs the filesystem through
# the table being replaced: under error_writes that sync fails and so does
# the swap, and under a healthy table it writes back what the case leaves
# dirty for the failure or the cut to take.
swap() {
  table "$1" | sudo dmsetup load "$name" &&
    sudo dmsetup suspend --nolockfs "$name" &&
    sudo dmsetup resume "$name" ||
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

# Whether phase $1's output holds the test's line $2. The line ends a line
# and need not begin one: under --nocapture the harness prints `test NAME
# ... ` with no newline before the test runs, so the first line a phase
# prints stands after that on the same line.
said() { grep -q -- "$2\$" "$work/$1.out"; }

# Runs phase $1, its output kept in $work/$1.out and printed. Its status is
# the test's, and a phase that exits 0 without the line the test prints at
# its end did not run: that fails here, apart from any verdict.
run() {
  rm -f "$work/told"
  SUPDB_KERNEL_PHASE=$1 SUPDB_KERNEL_CTL=$ctl SUPDB_KERNEL_DIR=$mnt \
    cargo test --profile checked --test kernel -- --nocapture --test-threads=1 \
    >"$work/$1.out" 2>&1
  st=$?
  cat "$work/$1.out"
  [ "$st" -ne 0 ] && { device_says; return "$st"; }
  said "$1" "kernel phase $1: ran" || fail "phase $1 did not run"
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
  # The check a boot runs: 0 clean, 1 and 2 corrected, 4 or more not.
  sudo e2fsck -fy "$dev"
  checked=$?
  echo "kernel.sh: the check after $case: exit $checked"
  [ "$checked" -lt 4 ] || fail "the check after $case could not correct the filesystem"
  mount_it
  # The read's verdict: agrees, differs, or neither, which is a phase that
  # did not run and fails as one.
  if run "read-$case"; then
    said "read-$case" "case $case: the layer agrees" ||
      fail "read-$case ran and said nothing of $case"
  elif grep -q "case $case: the layer and the kernel differ" "$work/read-$case.out"; then
    echo "kernel.sh: $case: the layer and the kernel differ" >&2
    verdict=1
  else
    fail "read-$case did not run"
  fi
done
# The writeback case: a dirty page written back by a syncfs while the
# device fails every write, so that the error is recorded on the file and
# told to no description by the call; then the healed device, and the
# kernel's caches dropped once the test has closed every description. No
# sync before the swap: it would write the page back healthy.
run "write-wb" &
pid=$!
await wb-fail "$pid" || fail "the writeback case ended before its failure"
swap error
: >"$ctl/wb-failing"
await wb-heal "$pid" || fail "the writeback case ended inside its failure"
swap linear
: >"$ctl/wb-healed"
await wb-drop "$pid" || fail "the writeback case ended before its caches were dropped"
sync
echo 3 | sudo tee /proc/sys/vm/drop_caches >/dev/null || fail "could not drop the caches"
: >"$ctl/wb-dropped"
wait "$pid" || fail "the writeback case failed"
if run "read-wb"; then
  said read-wb "case wb: the layer agrees" ||
    fail "read-wb ran and said nothing of wb"
elif grep -q "case wb: the layer and the kernel differ" "$work/read-wb.out"; then
  echo "kernel.sh: wb: the layer and the kernel differ" >&2
  verdict=1
else
  fail "read-wb did not run"
fi
[ "$verdict" -eq 0 ] && echo "kernel.sh: every case agrees"
exit $verdict
