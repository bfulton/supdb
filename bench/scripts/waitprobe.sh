#!/bin/sh
# waitprobe.sh N: main's build and this one's variants, a load beside main's on
# one processor, each long commit with where every thread stood. A probe, not to be joined.
set -eu
cpu=$(sed -n 's/^model name.*: //p' /proc/cpuinfo | head -n 1)
echo "$cpu, $(uname -r), $(nproc) processors"
case $cpu in *697[0-9]P*) ;; *) [ "$1" -le 2 ] || { echo "not the processor asked for"; exit 0; } ;; esac
for q in /sys/block/*/queue; do [ -s "$q/wbt_lat_usec" ] || continue; echo "$q $(cat "$q/scheduler") wbt $(cat "$q/wbt_lat_usec") requests $(cat "$q/nr_requests") most $(cat "$q/max_sectors_kb") KiB"; done
df -T . /tmp; grep -E "PREEMPT|CONFIG_HZ=|BLK_WBT" "/boot/config-$(uname -r)" || true
root=$PWD
sh scripts/toolchain.sh
git worktree add --detach /tmp/base eee5b8bca264be4cebb3c6843946b0854943921d
cp bench/examples/wait_probe.rs /tmp/base/bench/examples/
export CARGO_TERM_COLOR=never
build() { (cd "$1/bench" && cargo build --release --no-default-features --features lmdb --example wait_probe) > "/tmp/build-$2.txt" 2>&1 || { tail -n 40 "/tmp/build-$2.txt"; exit 1; }; cp "$1/bench/target/release/examples/wait_probe" "/tmp/$2"; }
build /tmp/base main & a=$!
build "$root" head & b=$!
wait $a; wait $b
C=$(($(nproc) - 1))
duo() { # SIZE NAME ENV...: main beside a variant on one processor
  z=$1; n=$2; shift 2
  mkdir -p /tmp/da /tmp/db
  sudo env TMPDIR=/tmp/da taskset -c $C /tmp/main main put 60 "$z" > /tmp/oa.txt & p=$!
  sudo env TMPDIR=/tmp/db "$@" taskset -c $C /tmp/head "$n" put 60 "$z" > /tmp/ob.txt
  wait $p
  echo "== $n beside main, $z keys"; cat /tmp/ob.txt; cat /tmp/oa.txt
}
for z in 60000 100000; do
  duo $z head A=1
  duo $z no-wait X_NOWAIT=1
  duo $z no-stock X_NOSTOCK=1
  duo $z no-writeback X_NOWRITE=1
  duo $z no-helper X_NOHELP=1
done
echo "== alone, on one processor and on all"
sudo env TMPDIR=/tmp/db taskset -c $C /tmp/head alone put 60 60000 | head -n 2
sudo env TMPDIR=/tmp/db taskset -c 0-$((C - 1)) /tmp/head three put 60 60000 | head -n 2
for q in /sys/block/*/queue/wbt_lat_usec; do echo 0 | sudo tee "$q" > /dev/null || true; done
duo 60000 head-wbt-off A=1
