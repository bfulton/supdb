#!/bin/sh
# run.sh NAME DIR COMMAND...: one timing run, detached by the caller.
# TMPDIR of its own, the two SUPDB_AWS_* variables unset, the sheet's
# environment check, both streams kept, start/end/exit stamped.
name=$1; dir=$2; shift 2
B=/home/user/base
T="$B/tmp/$name"; mkdir -p "$T"; TMPDIR="$(cd "$T" && pwd -P)"; export TMPDIR
unset SUPDB_AWS_ACCESS_KEY SUPDB_AWS_SECRET_KEY
S="$B/logs/$name.status"
{
  echo "name $name"; echo "dir $dir"; echo "cmd $*"
  echo "tmpdir $TMPDIR"; df -h "$TMPDIR" | tail -1
  echo "env-check: $(env | grep -E '^(SUPDB_|GLIBC_TUNABLES|MALLOC_ARENA_MAX|RUSTUP_TOOLCHAIN)' | cut -d= -f1 | tr '\n' ' ')(end)"
  echo "start $(date -u +%FT%TZ)"
} > "$S"
cd "$dir" || exit 2
"$@" > "$B/logs/$name.out" 2> "$B/logs/$name.err"
rc=$?
echo "end $(date -u +%FT%TZ)" >> "$S"
echo "exit $rc" >> "$S"
