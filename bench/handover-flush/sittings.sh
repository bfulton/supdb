#!/bin/sh
# Four sittings in the order nobarrier, barrier, barrier, nobarrier. A sitting
# with its .done file stands; one cut short is set aside and taken again whole.
cd /home/user/supdb/bench || exit 2
note() { { echo "$1 $2 $(date -u +%FT%TZ)"; grep ' / ' /proc/mounts; echo "stat writes flushes flush_ms: $(awk '{print $5, $16, $17}' /sys/block/vda/stat)"; } >> handover-flush/mounts.txt; }
for s in 1-nobarrier 2-barrier 3-barrier 4-nobarrier; do
  [ -f handover-flush/$s.done ] && continue
  [ -e handover-flush/$s ] && mv handover-flush/$s handover-flush/cut-$s-$(date -u +%H%M%S)
  case $s in
    *-nobarrier) mount -o remount,nobarrier / || exit 1; grep ' / ' /proc/mounts | grep -q nobarrier || exit 1 ;;
    *) mount -o remount,barrier=1 / || exit 1; grep ' / ' /proc/mounts | grep -q nobarrier && exit 1 ;;
  esac
  python3 -I scripts/final_rows.py --machine >> handover-flush/mounts.txt
  note $s before
  ./target/release/bench run --scale full --bottom 10000 --top 1000000 --reps 2 --arms supdb,lmdb,rocksdb-tuned-memtable,rocksdb-tuned --passes load,mixes-scrambled,ycsb,recover --out handover-flush/$s > handover-flush/$s.log 2>&1
  rc=$?
  note $s "after exit=$rc"
  [ $rc -eq 0 ] || break
  touch handover-flush/$s.done
done
mount -o remount,nobarrier /
note end restored
touch handover-flush/ended
