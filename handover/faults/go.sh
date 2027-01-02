#!/bin/bash
# go.sh COMMIT K/N|N,N,...: the planted faults of this folder in a worktree of COMMIT ($W/tree), its test programs built once with every
# fault behind a switch, and the Kth of N parts of the faults run, or the numbers given (run.py), with nothing else on the machine. Output in $W/out.
set -u
H=$(cd "$(dirname "$0")" && pwd); R=${R:-/home/user/supdb}; W=${W:-/tmp/faults}; mkdir -p "$W/out"; W=$(cd "$W" && pwd -P); export W
say() { echo "$(date -u +%T) $*" | tee -a "$W/progress"; }
lists="faults7 faults-cut4 faults-pins3 faults-table faults5 faults-old faults9 faults10"
[ -d "$W/tree" ] || git -C "$R" worktree add --detach "$W/tree" "$1" > "$W/out/tree.log" 2>&1 || { say "no worktree"; exit 2; }
git -C "$W/tree" checkout -q --force "$1" || { say "no commit"; exit 2; }
for l in $lists; do python3 -I "$H/plant.py" "$W/tree" "$H/$l.py" > "$W/out/plant-$l.txt" 2>&1 || { say "$l does not apply: $(tail -3 "$W/out/plant-$l.txt" | tr '\n' ' ')"; exit 2; }; done
say "planted: $(cat "$W"/out/plant-*.txt | tr '\n' ' ')"
cd "$W/tree" || exit 2
cargo test --locked --profile checked --features cipher,testing --no-run --lib --test share --test maps --test durable --test power \
    --test ords_behind --test db --test lock --test zpages > "$W/out/build.log" 2>&1 || { say "the build failed"; grep -E '^error' -A8 "$W/out/build.log" | head -40; exit 2; }
say "built"
case "$2" in */*) part="-p $2" only=;; *) part= only="-- $(echo "$2" | tr , ' ')";; esac
python3 -I "$H/run.py" "$W/tree" -j 3 -t 150 $part $(for l in $lists; do echo "$H/$l.py"; done) $only > "$W/out/run.txt" 2>&1
say "run exit $?: $(tail -1 "$W/out/run.txt")"
say ALLDONE
