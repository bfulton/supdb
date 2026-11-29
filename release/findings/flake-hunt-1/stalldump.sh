#!/bin/sh
# usage: stalldump.sh OUT SECS -- CMD...
#
# Runs CMD with its output in OUT.log. If it still runs after SECS
# seconds, every thread's name, state, wait channel and kernel stack go
# to OUT.threads, and, where gdb is installed, every thread's backtrace
# to OUT.gdb. Then waits for CMD, appends `rc=N` to OUT.log and exits
# with CMD's exit. OUT is a path prefix of the caller's choosing.
set -u
[ $# -ge 4 ] && [ "$3" = "--" ] || { echo "usage: stalldump.sh OUT SECS -- CMD..." >&2; exit 2; }
OUT=$1
SECS=$2
shift 3
mkdir -p "$(dirname "$OUT")" || exit 2
"$@" >"$OUT.log" 2>&1 &
pid=$!
i=0
while kill -0 "$pid" 2>/dev/null; do
  sleep 1
  i=$((i + 1))
  if [ "$i" -eq "$SECS" ]; then
    for t in /proc/"$pid"/task/*; do
      echo "== $(cat "$t/comm") $(cut -d' ' -f3 "$t/stat")"
      cat "$t/wchan" 2>/dev/null
      echo
      cat "$t/stack" 2>/dev/null
    done >"$OUT.threads"
    if command -v gdb >/dev/null; then
      gdb -p "$pid" -batch -ex 'thread apply all bt 25' >"$OUT.gdb" 2>&1
    fi
  fi
done
wait "$pid"
rc=$?
echo "rc=$rc" >>"$OUT.log"
exit $rc
