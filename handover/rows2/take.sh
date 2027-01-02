#!/bin/bash
# take.sh COMMIT: bring every pushed row of COMMIT (7 hex digits or more; a row's file name ends with 7) into the tree, byte for byte; commits nothing.
# Two machines that start in one second write one file name: a name that is here with other bytes is said, never skipped.
[ ${#1} -ge 7 ] || { echo 'take.sh COMMIT'; exit 2; }
s=${1:0:7}
cd /home/user/supdb || exit 1
git fetch -q origin '+refs/heads/claude/final2-row-*:refs/remotes/origin/claude/final2-row-*'
for b in $(git for-each-ref --format='%(refname:short)' 'refs/remotes/origin/claude/final2-row-*'); do
  while read -r m t h f; do
    if [ -e "$f" ]; then
      [ "$(git hash-object "$f")" = "$h" ] || echo "SAME NAME, OTHER ROW: $b $f"
      continue
    fi
    mkdir -p "$(dirname "$f")"; git show "$b:$f" > "$f" && [ "$(git hash-object "$f")" = "$h" ] && echo "$b $f"
  done < <(git ls-tree -r "$b" bench/runs | grep -E -- "-$s\.json")
done
ls bench/runs/*/*-$s.json bench/runs/*/*/*-$s.json > /dev/null 2>&1 || [ -n "$(git ls-files "bench/runs/*-$s.json")" ] || { echo "no row of $s on any branch"; exit 1; }
