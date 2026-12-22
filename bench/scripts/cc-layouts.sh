#!/bin/sh
# The linker of a duet's builds (scripts/duet.sh): the suite's binary is
# linked as it always is, and then LAYOUTS times over into LAYOUTS_DIR/0,
# /1, ..., the functions in another order each time, drawn from LAYOUTS_FROM
# on. Where a function lies decides what it shares a cache set and a
# predictor's entry with, so an edit that moves the rest of the binary by a
# few bytes moved every scan by three in a hundred, whatever the edit did.
# Runs over many orders read the edit and not the order.
set -eu
cc "$@"
prev= out=
for a in "$@"; do
  [ "$prev" != -o ] || out=$a
  prev=$a
done
case "${out##*/}" in
  bench | bench-*) ;;
  *) exit 0 ;;
esac
i=0
while [ "$i" -lt "$LAYOUTS" ]; do
  cc "$@" -Wl,--strip-debug -Wl,--shuffle-sections='.text*'="$((LAYOUTS_FROM + i))" -o "$LAYOUTS_DIR/$i"
  i=$((i + 1))
done
