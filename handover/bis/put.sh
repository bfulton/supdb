#!/bin/sh
# put.sh NAME...: lab/main.rs given to each version's package, $W/lab-NAME, made by hand over what vendor.sh makes; 0.1.0 (r010) has no
# Db::stats.
S=$(cd "$(dirname "$0")" && pwd); W=${W:-/tmp/supdb-lab}
for x in "$@"; do
  cp $S/lab/main.rs $W/lab-$x/src/main.rs
  [ $x = r010 ] && sed -i 's/format!("{:#?}", db.stats())/String::new()/' $W/lab-$x/src/main.rs
done
exit 0
