#!/bin/bash
# san.sh KIND SECONDS [ONLY]: the programs of handover/tests against the tree this lies in, built under a sanitizer (KIND asan or tsan)
# or under none (plain), each job for about SECONDS, JOBS (3) at a time, seeds from SEED (1). ONLY is a pattern of job names.
# From a clean checkout: it copies the programs into tests/ for the build and takes them out again. Results in $W (/tmp/attack):
# KIND/NAME.log, and a line a job in KIND/progress: its name, its exit, the tests that passed, what a sanitizer reported.
set -u
R=$(cd "$(dirname "$0")/../.." && pwd -P); W=${W:-/tmp/attack}; K=$1; T=$2; ONLY=${3:-.}; J=${JOBS:-3}; N=${SEED:-1}
host=x86_64-unknown-linux-gnu; out=$W/$K; mkdir -p $out/log $out/tmp; cd $R || exit 1
progs=$(cd handover/tests && ls *.rs | sed 's/\.rs$//')
if [ ! -s $out/bins ]; then
  for p in $progs; do [ -e tests/$p.rs ] && { echo "tests/$p.rs is there already"; exit 1; }; done
  for p in $progs; do cp handover/tests/$p.rs tests/; done
  trap 'cd $R && for p in $progs; do rm -f tests/$p.rs; done' EXIT
  which=$(for p in $progs; do echo --test $p; done); NIGHTLY=$(sh scripts/tsan.sh --nightly)
  args="--profile checked --features cipher $which --no-run --message-format=json"
  export CARGO_TARGET_DIR=$out/target
  case $K in
    asan) RUSTFLAGS="-Zsanitizer=address -Cforce-frame-pointers=yes" cargo +$NIGHTLY test --target $host $args ;;
    tsan) RUSTFLAGS="-Zsanitizer=thread -Cforce-frame-pointers=yes --cfg supdb_tsan" cargo +$NIGHTLY test -Zbuild-std --target $host $args ;;
    plain) cargo test $args ;;
    *) echo "asan, tsan or plain"; exit 2 ;;
  esac > $out/build.json 2> $out/build.log || { echo "$K not built"; tail -20 $out/build.log; exit 1; }
  python3 - $out/build.json > $out/bins <<'PY'
import json, sys
for l in open(sys.argv[1]):
    if l.startswith('{'):
        m = json.loads(l)
        if m.get('executable') and 'test' in m['target']['kind']: print(m['target']['name'], m['executable'])
PY
fi
echo "built: $(wc -l < $out/bins) programs $(date -u +%T)"
export ASAN_OPTIONS="detect_leaks=0:allocator_may_return_null=1"
export TSAN_OPTIONS="halt_on_error=0 report_signal_unsafe=0 second_deadlock_stack=1 report_thread_leaks=0 allocator_may_return_null=1"
# NAME PROGRAM TEST SETTINGS...: a job. What counts its own lives runs until its time is over, whatever its range is.
list() {
  local far=$((N * 1000000)) s
  for s in clear: cipher:RV_CIPHER=1 onefile:RV_ONEFILE=1 both:RV_CIPHER=1,RV_ONEFILE=1; do
    local n=${s%%:*} e=${s#*:}; e=${e//,/ }
    echo "stress-$n rv_stress rv_stress RV_SECS=$T RV_SEED=$N $e"
    echo "model-$n rv_stress rv_model RV_MIX=1 RV_INSIDE=1 RV_SECS=$T RV_SEED=$far RV_SEEDS=900000 $e"
    echo "moments-$n rv_stress rv_model RV_MIX=1 RV_INSIDE=1 RV_MOMENTS=1 RV_SECS=$T RV_SEED=$((far + 500000)) RV_SEEDS=400000 $e"
    echo "large-$n rv_stress rv_large RV_SECS=$T RV_SEED=$N $e"
  done
  echo "stress-ownif rv_stress rv_stress RV_SECS=$T RV_SEED=$((N + 50)) RV_OWN_IF=1"
  for s in rv_c1_public rv_c2_public rv_c2_rounds rv_scan_then_read rv_scan_as_it_comes rv_drain kill::rv_kill; do echo "${s##*:} rv_stress $s RV_SECS=$T RV_SEED=$N"; done
  echo "cw cw cw CW_FROM=$((far + 1)) CW_TO=$((far + 1 + T / 9)) CW_LIVES=3"
  echo "cx cx cx CX_FROM=$((far + 1)) CX_TO=$((far + 1 + T / 7)) CX_LIVES=3"
  echo "hop zz_hopx hop ZZ_SEEDS=$far..$((far + 900000)) ZZ_SECS=$T"
  echo "beside zz_hopx a_beside ZZ_BESIDE=$far..$((far + 900000)) ZZ_SECS=$T"
  echo "wide zz_widex a_wide ZZ_WIDE=$far..$((far + 900000)) ZZ_SECS=$T"
  echo "faulty zz_fault a_faulty ZZ_FAULTY=$far..$((far + 90000))"
  echo "refused zz_refuse a_refused ZZ_REFUSED=$far..$((far + 900000))"
  for s in readers_that_stand_beside_a_writer scan_snapshots_kept a_walk_goes_on_past_what_the_writer_replaces; do echo "pins-${s%%_*} zz_pins $s ZSECS=$T ZSEED=$N"; done
  echo "tables zz_tables - ZZ_KEYS=50000"
}
one() { # NAME PROGRAM TEST SETTINGS...
  local n=$1 p=$2 t=$3 b l r; shift 3; b=$(awk -v p=$p '$1 == p {print $2}' $out/bins); l=$out/log/$n.log
  local d=$out/tmp/$n; rm -rf $d; mkdir -p $d
  [ $t = - ] && t="" || t="--exact $t"
  (cd $d && env TMPDIR=$d "$@" timeout -k 20 $((T * 4 + 900)) $b $t --nocapture --test-threads 1 > $l 2>&1); r=$?
  echo "$n exit $r $(grep -o 'test result: .* failed' $l | tail -1 | cut -c14-) reports $(grep -cE 'ERROR: AddressSanitizer|WARNING: ThreadSanitizer|Sanitizer: CHECK|Sanitizer:DEADLY' $l) $(date -u +%T)" >> $out/progress
  rm -rf $d
}
export -f one; export out T
list | grep -E "^($ONLY)" | shuf --random-source=<(yes $N) | xargs -d '\n' -P $J -I{} bash -c 'one {}'
echo "ALLDONE $(date -u +%T)" >> $out/progress; cat $out/progress
