#!/bin/sh
# The branches a line of work has merged, deleted from the remote: a session
# that handed pieces of its work to other sessions gave each a branch
# (`claude/roadmap-<item>`) and merged it when the piece was done, and each
# such branch stood on the remote after its merge, for a person to delete
# (.github/workflows/prune.yml, which runs this and says when it goes).
#
#   sh scripts/prune.sh REMOTE INTO PATTERN
#
# Every branch of REMOTE whose name matches PATTERN and whose tip is INTO or
# an ancestor of it is deleted; a branch with a commit INTO lacks is kept.
# Merged is read from this clone's history of INTO, so the clone has to hold
# all of it: a shallow one is refused, since a tip past its depth would read
# as unmerged and the run as having had nothing to do. A delete is leased on
# the tip that was read (`--force-with-lease`), so a branch its session pushed
# to between the read and the delete is kept with the commits that push
# brought, and is counted as moved. Deleting a merged branch loses no commit:
# every one is in INTO's history, and a session that pushes the name again
# makes it again.
#
# The red input is `--red`: a remote made for it with a branch of each kind,
# which the script has to leave as its rules say. Exit 0 where every merged
# branch is gone, 1 where a delete was refused, 2 where it could not read.
set -eu

if [ "${1:-}" = --red ]; then
  self=$(cd "$(dirname "$0")" && pwd)/$(basename "$0")
  d=$(mktemp -d "${TMPDIR:-/tmp}/supdb-prune-red.XXXXXX")
  trap 'rm -rf "$d"' EXIT
  fail() {
    echo "prune red: $*" >&2
    exit 1
  }
  g() {
    git -c user.name=red -c user.email=red@invalid -c commit.gpgsign=false \
      -c init.defaultBranch=main -c advice.detachedHead=false \
      -c push.negotiate=false "$@"
  }
  commit() {
    echo "$1" >"$1" && g add "$1" && g commit -q -m "$1"
  }
  heads() {
    git ls-remote --heads "$d/remote.git" | sed 's|.*refs/heads/||' | sort | tr '\n' ' '
  }
  g init -q --bare "$d/remote.git"
  g init -q "$d/work"
  cd "$d/work"
  g remote add origin "$d/remote.git"
  commit base
  # Merged by a merge commit, merged by being the line's own tip, merged
  # under another name, and two with a commit the line lacks: one that
  # stays so, one that is merged when read and pushed to before its delete.
  g checkout -q -b claude/roadmap-merged && commit merged
  g checkout -q main && g checkout -q -b claude/other-merged && commit other
  g checkout -q main && g checkout -q -b claude/roadmap-open && commit open
  g checkout -q main
  g merge -q --no-ff -m merge claude/roadmap-merged
  g merge -q --no-ff -m merge claude/other-merged
  g branch claude/roadmap-tip
  g branch claude/roadmap-moved
  g push -q origin main claude/roadmap-merged claude/other-merged \
    claude/roadmap-open claude/roadmap-tip claude/roadmap-moved
  into=$(git rev-parse HEAD)
  g checkout -q claude/roadmap-moved && commit moved && g checkout -q main

  # A shallow clone, which cannot say what is merged: refused, nothing gone.
  g clone -q --depth 1 "file://$d/remote.git" "$d/shallow"
  st=0
  (cd "$d/shallow" && sh "$self" origin HEAD 'claude/roadmap-*') >"$d/out" 2>&1 || st=$?
  [ "$st" = 2 ] || fail "a shallow clone exited $st: $(cat "$d/out")"
  want="claude/other-merged claude/roadmap-merged claude/roadmap-moved claude/roadmap-open claude/roadmap-tip main "
  [ "$(heads)" = "$want" ] || fail "a shallow clone's run left $(heads)"

  # A commit this clone does not have: refused.
  st=0
  sh "$self" origin 0123456789012345678901234567890123456789 'claude/roadmap-*' \
    >"$d/out" 2>&1 || st=$?
  [ "$st" = 2 ] || fail "an unknown commit exited $st: $(cat "$d/out")"
  grep -q 'is no commit of this clone' "$d/out" || fail "an unknown commit: $(cat "$d/out")"
  [ "$(heads)" = "$want" ] || fail "an unknown commit's run left $(heads)"

  # A remote that refuses deletes: red, and said, with the branches there.
  git -C "$d/remote.git" config receive.denyDeletes true
  st=0
  sh "$self" origin "$into" 'claude/roadmap-*' >"$d/out" 2>&1 || st=$?
  [ "$st" = 1 ] || fail "a refused delete exited $st: $(cat "$d/out")"
  grep -q 'not deleted' "$d/out" || fail "a refused delete went unsaid: $(cat "$d/out")"
  [ "$(heads)" = "$want" ] || fail "a refused delete left $(heads)"
  git -C "$d/remote.git" config receive.denyDeletes false

  # The run: the two merged under the pattern go; the open one, the one
  # under another name and the line itself stay; and the one pushed to
  # after it was read stays with the commit that push brought.
  st=0
  PRUNE_RED_AFTER_READ="git -c push.negotiate=false push -q origin claude/roadmap-moved" \
    sh "$self" origin "$into" 'claude/roadmap-*' >"$d/out" 2>&1 || st=$?
  [ "$st" = 0 ] || fail "the run exited $st: $(cat "$d/out")"
  want="claude/other-merged claude/roadmap-moved claude/roadmap-open main "
  [ "$(heads)" = "$want" ] || fail "the run left $(heads), not $want: $(cat "$d/out")"
  [ "$(git ls-remote origin refs/heads/claude/roadmap-moved | cut -f1)" = \
    "$(git rev-parse claude/roadmap-moved)" ] || fail "the branch pushed to lost that push"
  grep -q '2 deleted, 1 not merged, 1 moved' "$d/out" || fail "the run's count: $(cat "$d/out")"

  # Again, with nothing merged left: green, and nothing gone.
  st=0
  sh "$self" origin "$into" 'claude/roadmap-*' >"$d/out" 2>&1 || st=$?
  [ "$st" = 0 ] || fail "a second run exited $st: $(cat "$d/out")"
  [ "$(heads)" = "$want" ] || fail "a second run left $(heads)"
  echo "prune red: ok"
  exit 0
fi

[ $# = 3 ] || {
  echo "usage: sh scripts/prune.sh REMOTE INTO PATTERN" >&2
  exit 2
}
remote=$1
pattern=$3
into=$(git rev-parse --verify --quiet "$2^{commit}") || {
  echo "prune: $2 is no commit of this clone" >&2
  exit 2
}
refs=$(git ls-remote --heads "$remote" "refs/heads/$pattern") || {
  echo "prune: $remote's branches could not be listed" >&2
  exit 2
}
if [ -z "$refs" ]; then
  echo "prune: no branch of $remote matches $pattern"
  exit 0
fi
if [ "$(git rev-parse --is-shallow-repository)" != false ]; then
  echo "prune: a shallow clone cannot say what $into has merged (fetch-depth: 0)" >&2
  exit 2
fi
# A test's: a command run between the read above and the deletes below, the
# window a session's push can fall in.
if [ -n "${PRUNE_RED_AFTER_READ:-}" ]; then
  sh -c "$PRUNE_RED_AFTER_READ"
fi

tab=$(printf '\t')
deleted=0
open=0
moved=0
failed=0
while IFS="$tab" read -r tip ref; do
  [ -n "$ref" ] || continue
  name=${ref#refs/heads/}
  merged=1
  if git cat-file -e "$tip^{commit}" 2>/dev/null; then
    st=0
    git merge-base --is-ancestor "$tip" "$into" || st=$?
    case $st in
      0) merged=0 ;;
      1) ;;
      *)
        echo "prune: whether $name is merged could not be read" >&2
        exit 2
        ;;
    esac
  fi
  if [ "$merged" != 0 ]; then
    echo "prune: $name has commits $into lacks: kept"
    open=$((open + 1))
    continue
  fi
  if said=$(git -c push.negotiate=false push -q --force-with-lease="$ref:$tip" \
    "$remote" ":$ref" 2>&1); then
    echo "prune: $name was merged at $tip: deleted"
    deleted=$((deleted + 1))
    continue
  fi
  # Refused: by the lease, where the branch is no longer the tip read, or
  # by the remote.
  now=$(git ls-remote --heads "$remote" "$ref" | cut -f1) || {
    echo "prune: $name could not be read again after its delete was refused" >&2
    exit 2
  }
  if [ "$now" = "$tip" ]; then
    echo "prune: $name was merged at $tip and is not deleted: the remote refused" >&2
    echo "$said" | sed 's/^/prune:   /' >&2
    failed=$((failed + 1))
  else
    echo "prune: $name moved from $tip after it was read: kept"
    moved=$((moved + 1))
  fi
done <<EOF
$refs
EOF

echo "prune: of $remote's branches matching $pattern, $deleted deleted, $open not merged, $moved moved, into $into"
if [ "$failed" != 0 ]; then
  echo "prune: $failed merged and not deleted" >&2
  exit 1
fi
