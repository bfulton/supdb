#!/bin/sh
# check3.sh OURS THEIRS WORKTREE FILE...: hold git's merged text in WORKTREE
# to release/tools/merge3.py's three checks, for each FILE both sides edited.
ours=$1 theirs=$2 wt=$3; shift 3
base=$(git merge-base "$ours" "$theirs")
M=$(mktemp -d)
rc=0
for f in "$@"; do
  n=$(echo "$f" | tr / _)
  git show "$base:$f" > "$M/base.$n"; git show "$ours:$f" > "$M/ours.$n"; git show "$theirs:$f" > "$M/theirs.$n"
  cp "$wt/$f" "$M/git.$n"
  echo "== $f"
  python3 release/tools/merge3.py "$M/base.$n" "$M/ours.$n" "$M/theirs.$n" "$M/git.$n" "$M/out.$n" | tail -6
  if cmp -s "$M/out.$n" "$M/git.$n"; then echo "merge3's text is git's"; else echo "merge3's text DIFFERS from git's: $M/out.$n"; rc=1; fi
done
exit $rc
