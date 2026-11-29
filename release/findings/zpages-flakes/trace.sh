#!/bin/sh
# trace.sh OUT CMD...: the page cache's adds and deletes on TRACE_DEV
# (s_dev as the kernel spells it) while CMD runs, with the task that made each.
OUT=$1; shift
T=/sys/kernel/tracing
echo 0 > $T/tracing_on
echo > $T/trace
echo 65536 > $T/buffer_size_kb
for e in mm_filemap_add_to_page_cache mm_filemap_delete_from_page_cache; do
  echo "s_dev == ${TRACE_DEV:-7340032}" > $T/events/filemap/$e/filter
  echo 1 > $T/events/filemap/$e/enable
done
echo 1 > $T/tracing_on
cat $T/trace_pipe > $OUT &
P=$!
"$@"; rc=$?
echo 0 > $T/tracing_on
sleep 1; kill $P
for e in mm_filemap_add_to_page_cache mm_filemap_delete_from_page_cache; do echo 0 > $T/events/filemap/$e/enable; done
exit $rc
