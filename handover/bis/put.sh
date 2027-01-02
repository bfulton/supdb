#!/bin/sh
# put.sh NAME...: the program's source given to each version's package; 0.1.0 has no Db::stats.
S=/tmp/claude-0/s/421441576544/scratchpad/bis
for x in "$@"; do
  cp $S/lab/main.rs $S/lab-$x/src/main.rs
  [ $x = r010 ] && sed -i 's/format!("{:#?}", db.stats())/String::new()/' $S/lab-$x/src/main.rs
done
exit 0
