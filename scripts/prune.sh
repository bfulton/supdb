#!/bin/sh
# The remote's stale branches, listed or deleted, run by hand
# (.github/workflows/prune.yml). A cloud session's git cannot delete a
# branch, its own included, so the branches its work leaves stand on the
# remote until this removes them.
#
#   sh scripts/prune.sh REMOTE OWNER/REPO DELETE
#
# DELETE is `false`, which only prints each branch it would delete and the
# rule that names it, or `true`, which deletes them. A branch is deleted
# when any one of these holds:
#
#   (a) its tip is an ancestor of main that main has gone on past;
#   (b) merging it into main changes nothing: `git merge-tree --write-tree`
#       exits 0 with main's tree (main is merged by squash, so ancestry
#       alone misses these);
#   (c) it is the head branch of a closed pull request of OWNER/REPO, merged
#       or not, and its tip is that request's head sha: the request's
#       "Restore branch" brings it back.
#
# Never deleted: main; a branch at main's own tip, which is what a branch
# just pushed for work to come is; a branch that is the head or the base of
# an open pull request; a branch with a commit past a closed request's head,
# unless (a) or (b) holds. Main and the branches are read from REMOTE into this
# clone (refs/prune/heads/*), and what is merged from this clone's history,
# so a shallow clone is refused. The requests are read with `gh api`, every
# page, and a list that cannot be read is refused: a request the run did not
# see would leave its branch unguarded. Each delete is leased on the tip
# that was read (`--force-with-lease`), so a branch pushed to between the
# read and the delete is kept with what that push brought.
#
# The red input is `--red`: a remote made for it with a branch for each rule
# and each refusal, which the script has to leave as its rules say. Exit 0
# where every branch the rules name is gone (or listed), 1 where a delete
# was refused, 2 where something could not be read and nothing was deleted.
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
    echo "$2" >"$1" && g add "$1" && g commit -q -m "$1 $2"
  }
  heads() {
    git ls-remote --heads "$d/remote.git" | sed 's|.*refs/heads/||' | sort | tr '\n' ' '
  }
  tip() {
    git rev-parse "$1"
  }
  # The run's lines of one kind, by branch name and rule, sorted.
  said() {
    sed -n "s/^prune: $1 \\([^ ]*\\) at [0-9a-f]*: \\(([abc])\\).*/\\1 \\2/p" "$d/out" |
      sort | tr '\n' ' '
  }
  g init -q --bare "$d/remote.git"
  g init -q "$d/work"
  cd "$d/work"
  g remote add origin "$d/remote.git"
  commit base 0
  commit shared 0
  shared=$(tip HEAD)
  # Behind main: merged by ancestry, and three more at the same commit that
  # a rule other than the merge keeps or that move after they are read.
  for b in ancestor open-head open-base moved; do g branch "red/$b"; done
  # Squash-merged: its change is on main as another commit, and main has
  # gone on past it.
  g checkout -q -b red/squash && commit squash 1 && commit squash 2
  g checkout -q main && commit squash 2 && commit later 1
  # Just pushed, at main's tip.
  g branch red/fresh
  # A closed request's head, unmerged; a closed request's branch pushed
  # past the head it closed at; a branch that shares its name and its tip
  # with a fork's closed request; one with no request; one that conflicts
  # with main.
  g checkout -q -b red/closed && commit closed 1
  g checkout -q main && g checkout -q -b red/closed-past && commit past 1
  past_head=$(tip HEAD) && commit past 2
  g checkout -q main && g checkout -q -b red/fork-named && commit fork 1
  g checkout -q main && g checkout -q -b red/unmerged && commit unmerged 1
  g checkout -q -b red/conflict "$shared" && commit later 2
  g checkout -q main
  all="main red/ancestor red/closed red/closed-past red/conflict red/fork-named red/fresh red/moved red/open-base red/open-head red/squash red/unmerged"
  # shellcheck disable=SC2086
  g push -q origin $all
  g checkout -q red/moved && commit moved 1 && g checkout -q main

  # The requests, in two pages and the empty one that ends them: the
  # closed ones first, the open ones on the second page alone, and none of
  # them open into main, which its own rule keeps.
  pr() {
    printf '{"number":%s,"state":"%s","head":{"ref":"%s","sha":"%s","repo":%s},"base":{"ref":"%s"}}' \
      "$1" "$2" "$3" "$4" "$5" "$6"
  }
  mkdir "$d/pulls"
  {
    printf '['
    pr 1 closed red/closed "$(tip red/closed)" '{"full_name":"o/r"}' main
    printf ','
    pr 2 closed red/closed-past "$past_head" '{"full_name":"o/r"}' main
    printf ','
    pr 3 closed red/fork-named "$(tip red/fork-named)" '{"full_name":"fork/r"}' main
    printf ','
    pr 4 closed red/squash "$(tip red/squash)" '{"full_name":"o/r"}' main
    printf ']'
  } >"$d/pulls/1.json"
  {
    printf '['
    pr 5 open red/open-head "$(tip red/open-head)" '{"full_name":"o/r"}' red/open-base
    printf ','
    pr 6 open red/x "$(tip red/unmerged)" null red/open-base
    printf ']'
  } >"$d/pulls/2.json"
  echo '[]' >"$d/pulls/3.json"
  want_all="$all "

  # A mode that is neither: refused.
  st=0
  PRUNE_RED_PULLS="$d/pulls" sh "$self" origin o/r yes >"$d/out" 2>&1 || st=$?
  [ "$st" = 2 ] || fail "a mode of yes exited $st: $(cat "$d/out")"

  # A shallow clone, which cannot say what is merged: refused, nothing gone.
  g clone -q --depth 1 "file://$d/remote.git" "$d/shallow"
  st=0
  (cd "$d/shallow" && PRUNE_RED_PULLS="$d/pulls" sh "$self" origin o/r true) \
    >"$d/out" 2>&1 || st=$?
  [ "$st" = 2 ] || fail "a shallow clone exited $st: $(cat "$d/out")"
  grep -q 'shallow' "$d/out" || fail "a shallow clone went unsaid: $(cat "$d/out")"
  [ "$(heads)" = "$want_all" ] || fail "a shallow clone's run left $(heads)"

  # A request list that cannot be read, whole: a page missing, and a page
  # that is no list (GitHub's answer to a bad token). Refused, nothing gone.
  mkdir "$d/short" "$d/bad"
  cp "$d/pulls/1.json" "$d/short/1.json"
  cp "$d/pulls/1.json" "$d/bad/1.json"
  echo '{"message":"Bad credentials"}' >"$d/bad/2.json"
  for p in short bad; do
    st=0
    PRUNE_RED_PULLS="$d/$p" sh "$self" origin o/r true >"$d/out" 2>&1 || st=$?
    [ "$st" = 2 ] || fail "the $p request list exited $st: $(cat "$d/out")"
    grep -q 'requests could not be read' "$d/out" ||
      fail "the $p request list went unsaid: $(cat "$d/out")"
    [ "$(heads)" = "$want_all" ] || fail "the $p request list's run left $(heads)"
  done

  # Listed and not deleted: each branch a rule names, with that rule, and
  # no other.
  want_named="red/ancestor (a) red/closed (c) red/moved (a) red/squash (b) "
  st=0
  PRUNE_RED_PULLS="$d/pulls" sh "$self" origin o/r false >"$d/out" 2>&1 || st=$?
  [ "$st" = 0 ] || fail "the listing exited $st: $(cat "$d/out")"
  [ "$(said 'would delete')" = "$want_named" ] ||
    fail "the listing named $(said 'would delete'), not $want_named: $(cat "$d/out")"
  [ "$(said deleted)" = "" ] || fail "the listing deleted: $(cat "$d/out")"
  [ "$(heads)" = "$want_all" ] || fail "the listing left $(heads)"

  # A remote that refuses deletes: red, and said, with the branches there.
  git -C "$d/remote.git" config receive.denyDeletes true
  st=0
  PRUNE_RED_PULLS="$d/pulls" sh "$self" origin o/r true >"$d/out" 2>&1 || st=$?
  [ "$st" = 1 ] || fail "a refused delete exited $st: $(cat "$d/out")"
  grep -q 'is not deleted: the remote refused' "$d/out" ||
    fail "a refused delete went unsaid: $(cat "$d/out")"
  [ "$(heads)" = "$want_all" ] || fail "a refused delete left $(heads)"
  git -C "$d/remote.git" config receive.denyDeletes false

  # The run: the three the rules name go; main, the open requests' head and
  # base, the one at main's tip, the branch past its closed request's head, the fork's namesake,
  # the unmerged and the conflicting stay; and the one pushed to after it
  # was read stays with the commit that push brought.
  st=0
  PRUNE_RED_AFTER_READ="git -c push.negotiate=false push -q origin red/moved" \
    PRUNE_RED_PULLS="$d/pulls" sh "$self" origin o/r true >"$d/out" 2>&1 || st=$?
  [ "$st" = 0 ] || fail "the run exited $st: $(cat "$d/out")"
  [ "$(said deleted)" = "red/ancestor (a) red/closed (c) red/squash (b) " ] ||
    fail "the run deleted $(said deleted): $(cat "$d/out")"
  want="main red/closed-past red/conflict red/fork-named red/fresh red/moved red/open-base red/open-head red/unmerged "
  [ "$(heads)" = "$want" ] || fail "the run left $(heads), not $want: $(cat "$d/out")"
  [ "$(git ls-remote origin refs/heads/red/moved | cut -f1)" = "$(tip red/moved)" ] ||
    fail "the branch pushed to lost that push"
  grep -q 'red/moved moved from' "$d/out" || fail "the moved branch went unsaid: $(cat "$d/out")"
  grep -q '3 deleted, 0 refused, 1 moved, 8 kept' "$d/out" ||
    fail "the run's count: $(cat "$d/out")"

  # Again, with nothing left to delete: green, and nothing gone.
  st=0
  PRUNE_RED_PULLS="$d/pulls" sh "$self" origin o/r true >"$d/out" 2>&1 || st=$?
  [ "$st" = 0 ] || fail "a second run exited $st: $(cat "$d/out")"
  [ "$(heads)" = "$want" ] || fail "a second run left $(heads)"
  grep -q '0 deleted, 0 refused, 0 moved, 9 kept' "$d/out" ||
    fail "a second run's count: $(cat "$d/out")"
  echo "prune red: ok"
  exit 0
fi

usage() {
  echo "usage: sh scripts/prune.sh REMOTE OWNER/REPO DELETE (true or false), or --red" >&2
  exit 2
}
[ $# = 3 ] || usage
remote=$1
repo=$2
case $3 in
  true | false) del=$3 ;;
  *) usage ;;
esac
if [ "$(git rev-parse --is-shallow-repository)" != false ]; then
  echo "prune: a shallow clone cannot say what main has merged (fetch-depth: 0)" >&2
  exit 2
fi
tmp=$(mktemp -d "${TMPDIR:-/tmp}/supdb-prune.XXXXXX")
trap 'rm -rf "$tmp"' EXIT

# The read: every branch of the remote at its tip, into a namespace of this
# clone's own, which the next read prunes.
ns=refs/prune/heads
git fetch -q --prune --no-tags "$remote" "+refs/heads/*:$ns/*" || {
  echo "prune: $remote's branches could not be read" >&2
  exit 2
}
main=$(git rev-parse --verify --quiet "$ns/main^{commit}") || {
  echo "prune: $remote has no main" >&2
  exit 2
}
main_tree=$(git rev-parse "$main^{tree}")

# The requests, every page, as rows: state, head ref, head sha, head repo,
# base ref, number. A page that does not read as a list is refused, and the
# list ends at the first empty page.
unreadable() {
  echo "prune: $repo's pull requests could not be read: $1" >&2
  exit 2
}
: >"$tmp/pulls"
n=1
while :; do
  [ "$n" -le 1000 ] || unreadable "more than 1000 pages"
  if [ -n "${PRUNE_RED_PULLS:-}" ]; then
    # A test's: the pages from files in place of the API.
    page=$(cat "$PRUNE_RED_PULLS/$n.json" 2>&1) || unreadable "page $n: $page"
  else
    page=$(gh api "repos/$repo/pulls?state=all&per_page=100&page=$n" 2>&1) ||
      unreadable "page $n: $page"
  fi
  st=0
  printf '%s' "$page" | python3 -I -c '
import json, sys
try:
    d = json.load(sys.stdin)
except ValueError:
    sys.exit(3)
if not isinstance(d, list):
    sys.exit(3)
if not d:
    sys.exit(4)
for p in d:
    try:
        h, b = p["head"], p["base"]
        row = [p["state"], h["ref"], h["sha"], (h.get("repo") or {}).get("full_name") or "",
               b["ref"], str(p["number"])]
    except (KeyError, TypeError, AttributeError):
        sys.exit(3)
    if any(not isinstance(x, str) or "\t" in x or "\n" in x for x in row):
        sys.exit(3)
    print("\t".join(row))
' >>"$tmp/pulls" || st=$?
  case $st in
    0) n=$((n + 1)) ;;
    4) break ;;
    *) unreadable "page $n is no list of requests: $(printf '%s' "$page" | head -c 200)" ;;
  esac
done

# A test's: a command run between the read above and the deletes below, the
# window a push can fall in.
if [ -n "${PRUNE_RED_AFTER_READ:-}" ]; then
  sh -c "$PRUNE_RED_AFTER_READ"
fi

git for-each-ref --format='%(objectname) %(refname)' "$ns/" >"$tmp/branches"
deleted=0
refused=0
moved=0
kept=0
keep() {
  echo "prune: kept $name: $1"
  kept=$((kept + 1))
}
while read -r tip ref <&3; do
  name=${ref#"$ns/"}
  if [ "$name" = main ]; then keep "main" && continue; fi
  open=$(awk -F '\t' -v b="$name" '$1 == "open" && ($2 == b || $5 == b) { print "#" $6; exit }' "$tmp/pulls")
  if [ -n "$open" ]; then keep "the head or the base of open request $open" && continue; fi
  if [ "$tip" = "$main" ]; then keep "at main's tip, with no commit of its own yet" && continue; fi
  rule=
  st=0
  git merge-base --is-ancestor "$tip" "$main" || st=$?
  case $st in
    0) rule="(a) its tip is an ancestor of main" ;;
    1) ;;
    *) echo "prune: whether $name is in main could not be read" >&2 && exit 2 ;;
  esac
  if [ -z "$rule" ] && git merge-base "$main" "$tip" >/dev/null 2>&1; then
    st=0
    tree=$(git merge-tree --write-tree "$main" "$tip" 2>/dev/null) || st=$?
    case $st in
      0) [ "$(echo "$tree" | head -n 1)" != "$main_tree" ] || rule="(b) merging it into main changes nothing" ;;
      1) ;;
      *) echo "prune: $name's merge into main could not be read" >&2 && exit 2 ;;
    esac
  fi
  if [ -z "$rule" ]; then
    closed=$(awk -F '\t' -v b="$name" -v t="$tip" -v r="$repo" '$1 == "closed" && $2 == b && $3 == t && $4 == r { print "#" $6; exit }' "$tmp/pulls")
    [ -z "$closed" ] || rule="(c) the head of closed request $closed, at its head"
  fi
  if [ -z "$rule" ]; then keep "not in main, and the head of no closed request at its tip" && continue; fi
  if [ "$del" = false ]; then
    echo "prune: would delete $name at $tip: $rule"
    continue
  fi
  if out=$(git -c push.negotiate=false push -q --force-with-lease="refs/heads/$name:$tip" \
    "$remote" ":refs/heads/$name" 2>&1); then
    echo "prune: deleted $name at $tip: $rule"
    deleted=$((deleted + 1))
    continue
  fi
  # Refused: by the lease, where the branch is no longer the tip read, or
  # by the remote.
  now=$(git ls-remote --heads "$remote" "refs/heads/$name" | cut -f1) || {
    echo "prune: $name could not be read again after its delete was refused" >&2
    exit 2
  }
  if [ "$now" = "$tip" ]; then
    echo "prune: $name at $tip is not deleted: the remote refused" >&2
    echo "$out" | sed 's/^/prune:   /' >&2
    refused=$((refused + 1))
  else
    echo "prune: $name moved from $tip after it was read: kept"
    moved=$((moved + 1))
  fi
done 3<"$tmp/branches"

if [ "$del" = false ]; then
  echo "prune: listed only, $kept kept, against main at $main"
  exit 0
fi
echo "prune: $deleted deleted, $refused refused, $moved moved, $kept kept, against main at $main"
[ "$refused" = 0 ] || exit 1
