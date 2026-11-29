#!/bin/sh
# usage: premise.sh MODE TAG [-- CMD...]
#
# The tests under a premise the environment can break, by MODE:
#
#   drop   the page cache dropped every DROP_SECS seconds (default 3),
#          `echo 3 > /proc/sys/vm/drop_caches`, for as long as the command
#          runs (root): the clean pages, as reclaim takes them. With
#          DROP_SYNC=1 each drop follows a `sync`, as the cost count's and
#          room.sh's drops do, which writes back every dirty page on the
#          machine: a premise of its own.
#   mem    the command in a memory cgroup of its own, a child of the one
#          this shell is in, bounded at MEM_BYTES (default 3 GiB): cgroup
#          v1's memory.limit_in_bytes, or v2's memory.max where the parent
#          hands the controller down (root, or a delegated group).
#   tmpfs  TMPDIR on a tmpfs mounted for the run (root).
#
# CMD is `sh scripts/check.sh test` by default: the whole `test` group.
# Before the default command the test binaries are built outside the
# mode, so that the compiler is neither bounded nor timed by it; a CMD
# given is run as it is. The run's TMPDIR is $HUNT_OUT/premise-TAG/tmp,
# its log $HUNT_OUT/premise-TAG/run.log, and its summary line, with what
# the mode's mechanism did (drops made; the bound read back, the
# group's peak and its failcnt or oom kills), goes to
# $HUNT_OUT/premise-summary.txt. Paths: ../flake-hunt-1/env.sh.
#
# Exits with the command's exit when the mode's mechanism fired (a drop
# made, the bound read back with the command in the group, the tmpfs
# mounted), and 3 when it did not, whatever the command said: a premise
# run whose premise was not applied is no result.
set -u
. "$(dirname "$0")/../flake-hunt-1/env.sh"
hunt_paths
[ $# -ge 2 ] || { echo "usage: premise.sh drop|mem|tmpfs TAG [-- CMD...]" >&2; exit 2; }
MODE=$1
TAG=$2
shift 2
if [ $# -gt 0 ]; then
  [ "$1" = "--" ] || { echo "premise: expected -- before the command" >&2; exit 2; }
  shift
  default=0
else
  set -- sh scripts/check.sh test
  default=1
fi
case $MODE in drop | mem | tmpfs) ;; *) echo "premise: no mode $MODE" >&2; exit 2 ;; esac
D=$HUNT_OUT/premise-$TAG
mkdir -p "$D/tmp"
cd "$TREE" || exit 2
if [ "$default" = 1 ]; then
  # The check's own builds, outside the mode: the `test` group's two
  # cargo invocations at its flags.
  cargo test --profile checked --no-run >"$D/build.log" 2>&1 &&
    cargo test --profile checked --test fuzz --no-run >>"$D/build.log" 2>&1 || {
    echo "premise: the build failed, $D/build.log" >&2
    exit 2
  }
fi
fired=0
what=""
helper=""
cleanup() {
  [ -n "$helper" ] && kill "$helper" 2>/dev/null
  [ -n "${mnt:-}" ] && umount "$mnt" 2>/dev/null
  [ -n "${grp:-}" ] && rmdir "$grp" 2>/dev/null
  return 0
}
trap cleanup EXIT
trap 'exit 130' INT TERM
TMPDIR=$(cd "$D/tmp" && pwd -P)
case $MODE in
  drop)
    [ -w /proc/sys/vm/drop_caches ] || { echo "premise: /proc/sys/vm/drop_caches is not writable (root)" >&2; exit 3; }
    : >"$D/drops"
    (
      while :; do
        sleep "${DROP_SECS:-3}"
        [ "${DROP_SYNC:-0}" = 1 ] && sync
        echo 3 >/proc/sys/vm/drop_caches && date -u +%T >>"$D/drops"
      done
    ) &
    helper=$!
    ;;
  tmpfs)
    mnt=$D/tmpfs
    mkdir -p "$mnt"
    mount -t tmpfs -o size="${TMPFS_SIZE:-8g}" premise "$mnt" || { mnt=""; echo "premise: tmpfs mount failed" >&2; exit 3; }
    mnt=$(cd "$mnt" && pwd -P)
    [ "$(stat -f -c %T "$mnt")" = tmpfs ] || { echo "premise: $mnt is not a tmpfs" >&2; exit 3; }
    TMPDIR=$mnt
    fired=1
    what="tmpfs=$mnt"
    ;;
  mem)
    bytes=${MEM_BYTES:-3221225472}
    v1=$(sed -n 's/^[0-9]*:memory:\(.*\)$/\1/p' /proc/self/cgroup)
    if [ -n "$v1" ] && [ -d /sys/fs/cgroup/memory ]; then
      grp=/sys/fs/cgroup/memory$v1/supdb-premise-$$
      limit=memory.limit_in_bytes
      procs=cgroup.procs
    else
      v2=$(sed -n 's/^0::\(.*\)$/\1/p' /proc/self/cgroup)
      grp=/sys/fs/cgroup$v2/supdb-premise-$$
      limit=memory.max
      procs=cgroup.procs
    fi
    mkdir "$grp" || { grp=""; echo "premise: could not make the group" >&2; exit 3; }
    echo "$bytes" >"$grp/$limit" || { echo "premise: could not write $grp/$limit" >&2; exit 3; }
    got=$(cat "$grp/$limit")
    [ "$got" = "$bytes" ] || { echo "premise: $grp/$limit reads $got, asked $bytes" >&2; exit 3; }
    ;;
esac
export TMPDIR
rm -rf "$TMPDIR"/supdb-* 2>/dev/null
start=$(date -u +%FT%TZ)
if [ "$MODE" = mem ]; then
  # The command joins the group before it runs anything, and says so.
  sh -c 'echo $$ >"$1/$2" && grep -q "^$$\$" "$1/$2" && echo in >"$3" && shift 3 && exec "$@"' \
    premise "$grp" "$procs" "$D/joined" "$@" >"$D/run.log" 2>&1
  rc=$?
  if [ "$(cat "$D/joined" 2>/dev/null)" = in ]; then
    fired=1
  fi
  if [ -f "$grp/memory.max_usage_in_bytes" ]; then
    what="bound=$got peak=$(cat "$grp/memory.max_usage_in_bytes") failcnt=$(cat "$grp/memory.failcnt") oom=$(sed -n 's/^oom_kill //p' "$grp/memory.oom_control")"
  else
    what="bound=$got peak=$(cat "$grp/memory.peak" 2>/dev/null) oom_kills=$(sed -n 's/^oom_kill //p' "$grp/memory.events")"
  fi
  rm -f "$D/joined"
else
  "$@" >"$D/run.log" 2>&1
  rc=$?
fi
end=$(date -u +%FT%TZ)
if [ "$MODE" = drop ]; then
  kill "$helper" 2>/dev/null
  helper=""
  n=$(grep -c . "$D/drops")
  [ "$n" -gt 0 ] && fired=1
  what="drops=$n every=${DROP_SECS:-3}s sync=${DROP_SYNC:-0}"
fi
rm -rf "$TMPDIR"/supdb-* 2>/dev/null
fails=$(grep -E '^test .* FAILED$|^---- |panicked at|test result: FAILED' "$D/run.log" | grep -c .)
echo "mode=$MODE tag=$TAG head=$(git rev-parse --short HEAD) start=$start end=$end rc=$rc fired=$fired $what fail_lines=$fails cmd=$*" \
  >>"$HUNT_OUT/premise-summary.txt"
tail -n 1 "$HUNT_OUT/premise-summary.txt"
[ "$fired" = 1 ] || { echo "premise: the $MODE premise was not applied" >&2; exit 3; }
exit $rc
