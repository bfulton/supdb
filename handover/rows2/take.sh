#!/bin/bash
# take.sh SHORT: bring every pushed row of commit SHORT (7 hex digits, as a row's file name ends) into the tree, byte for byte; commits nothing.
# Two machines that start in one second write one file name: a name that is here with other bytes is said, never skipped.
[ -n "$1" ] || { echo 'take.sh SHORT'; exit 2; }
cd /home/user/supdb || exit 1
git fetch -q origin '+refs/heads/claude/final2-row-*:refs/remotes/origin/claude/final2-row-*'
for b in $(git for-each-ref --format='%(refname:short)' 'refs/remotes/origin/claude/final2-row-*'); do
  while read -r m t h f; do
    if [ -e "$f" ]; then
      [ "$(git hash-object "$f")" = "$h" ] || echo "SAME NAME, OTHER ROW: $b $f"
      continue
    fi
    mkdir -p "$(dirname "$f")"; git show "$b:$f" > "$f" && [ "$(git hash-object "$f")" = "$h" ] && echo "$b $f"
  done < <(git ls-tree -r "$b" bench/runs | grep -E -- "-$1\.json")
done
