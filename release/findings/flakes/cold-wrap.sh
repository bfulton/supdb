#!/bin/sh
# Stands where the tests' `bench` stands: runs the real binary, keeps a copy
# of its stderr under $COLDLOG, and hands back its stdout, stderr and exit.
t=$(mktemp "${COLDLOG:-/tmp}/err.XXXXXX")
"$0.real" "$@" 2> "$t"; rc=$?
cat "$t" >&2
exit $rc
