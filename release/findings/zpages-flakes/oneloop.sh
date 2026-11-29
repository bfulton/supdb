#!/bin/sh
# oneloop.sh BIN ROUNDS OUT TEST...: each round runs every TEST twice at once, in one file on the
# loop ext4, traced; keeps a failing round's trace and logs.
B=$1; R=$2; O=$3; shift 3
mkdir -p $O; r=0; fails=0
while [ $r -lt $R ]; do r=$((r+1)); rd=$O/r$r; mkdir -p $rd
  cat > $rd/run.sh <<EOS
#!/bin/sh
k=0
for t in $*; do for j in 1 2; do k=\$((k+1)); d=/home/user/hunt-ext4/t\$k; rm -rf \$d; mkdir -p \$d
 (cd \$d; env TMPDIR=\$d PROBE_ENV=1 SUPDB_TEST_ONEFILE=1 RUST_BACKTRACE=0 $B --exact \$t --nocapture > $rd/log\$k 2>&1; echo \$? > $rd/rc\$k) &
done; done; wait
EOS
  sh /home/user/hunt/trace.sh $rd/trace sh $rd/run.sh
  bad=0; for f in $rd/rc*; do [ "$(cat $f)" = 0 ] || bad=1; done
  if [ $bad = 1 ]; then fails=$((fails+1)); echo "FAIL round $r"; else rm -rf $rd; fi
done
echo "done fails=$fails of $R rounds"
