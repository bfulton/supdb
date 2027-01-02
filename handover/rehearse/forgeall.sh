#!/bin/bash
# forgeall.sh TREE: a whole set of forged rows in TREE, named in its pages.
S=$(cd "$(dirname "$0")/.." && pwd); T=$(git -C "${1:?forgeall.sh TREE}" rev-parse --show-toplevel) || exit 2
T=$(realpath "$T"); case "$T" in /home/user/supdb|"$(realpath "$S/..")") echo "TREE is the repository itself: give a scratch copy"; exit 2;; esac
H=${HAND:-/tmp/supdb-hand}; H4=$H/04/handover-rehearse; H14=$H/14/handover-rehearse   # brought in by hand/folder.sh
f() { ls $1/runs/*/*.json $1/runs/*/*/*.json 2>/dev/null | head -1; }
git -C $T checkout -q -- . ; git -C $T status --short | grep '^??' | awk '{print $2}' | grep 'bench/runs/.*20270102T03' | while read p; do rm -f "$T/$p"; done
python3 $S/rehearse/forge.py $T memory-durable=$(f $H4/memory-to-1m-durable) memory-others=$(f $H4/memory-to-1m-others) memory-durable-ids=$(f $H4/memory-to-1m-durable-ids) memory-others-ids=$(f $H4/memory-to-1m-others-ids) held-out=$(f $H4/held-out) first-version=$(f $H4/first-version) limit-1gib-durable=$(f $H4/limit-1gib-3m-durable) limit-1gib-durable-ids=$(f $H14/limit-1gib-3m-durable-ids) limit-1gib-others=$(f $H14/limit-1gib-3m-others) limit-1gib-others-ids=$(f $H14/limit-1gib-3m-others-ids) limit-1.25gib-durable=$(f $H14/limit-1.25gib-3m-durable) limit-1.25gib-others=$(f $H14/limit-1.25gib-3m-others) limit-1.25gib-durable-ids=$(f $H14/limit-1.25gib-3m-durable-ids) limit-1.25gib-others-ids=$(f $H14/limit-1.25gib-3m-others-ids) | head -1
cd $T && python3 $S/rows2/name.py c3a1673 c3a1673 2>&1 | wc -l
