#!/bin/sh
# What a change can move, for `ci` to choose its jobs by.
#
#   sh bench/scripts/ci_scope.sh EVENT [BEFORE]   prints scope=rows or scope=code
#   sh bench/scripts/ci_scope.sh --self-test
#
# `rows` is a change whose every path is a banked row or a drawn figure: a
# bank's merge. Nothing in it reaches the engine, so the engine's jobs and
# the `quick` measurement say of it what they said of its base, an hour
# later, and `ci` runs the suite's own checks alone, which are the ones
# that read rows and figures. `code` is everything else, and every change
# this script cannot read: an event it does not know, a range git cannot
# name, an empty list. A doubt runs the whole of `ci`.
#
# EVENT is the workflow's event name. A pull request is read at the merge
# commit GitHub checks out, against its first parent, the base it was
# merged onto; a push from BEFORE, the commit the branch stood at, to HEAD.
# Both need those commits in the checkout (`fetch-depth: 0`). A rename is
# listed under both its names, since a source file moved under `runs/` is
# no row.
#
# The two prefixes are `bank-row`'s `paths-ignore`, and the self-test holds
# them to that file: a path that starts a bank's run is a path `ci` runs
# whole for.
set -eu

ROWS='bench/runs/ docs/figures/'

# Reads paths, one a line; answers by its exit whether every one is a row
# or a figure, and there is one.
all_rows() {
  n=0
  while IFS= read -r path; do
    [ -n "$path" ] || continue
    n=$((n + 1))
    hit=0
    for prefix in $ROWS; do
      case "$path" in "$prefix"?*) hit=1 ;; esac
    done
    [ "$hit" -eq 1 ] || return 1
  done
  [ "$n" -gt 0 ]
}

scope() {
  event=$1
  before=${2:-}
  case "$event" in
    pull_request)
      # The merge commit has two parents; anything else is not the
      # checkout this rule was written for.
      git rev-parse -q --verify 'HEAD^2^{commit}' >/dev/null 2>&1 || { echo code; return; }
      from='HEAD^1'
      ;;
    push)
      case "$before" in '' | *[!0-9a-f]* | 0000000000000000000000000000000000000000) echo code; return ;; esac
      git rev-parse -q --verify "$before^{commit}" >/dev/null 2>&1 || { echo code; return; }
      from=$before
      ;;
    *)
      echo code
      return
      ;;
  esac
  names=$(git diff --no-renames --name-only "$from" HEAD 2>/dev/null) || { echo code; return; }
  if printf '%s\n' "$names" | all_rows; then echo rows; else echo code; fi
}

self_test() {
  here=$(cd "$(dirname "$0")" && pwd)
  fail=0
  want() {
    got=$3
    if [ "$got" != "$2" ]; then
      echo "ci_scope self-test: $1: wanted $2, got $got" >&2
      fail=1
    fi
  }
  lists() { if printf '%s' "$1" | all_rows; then echo rows; else echo code; fi; }
  want 'a row and a figure' rows "$(lists 'bench/runs/quick/a.json
docs/figures/latest/read.svg
')"
  want 'a row beside a source file' code "$(lists 'bench/runs/quick/a.json
src/db.rs
')"
  want 'nothing' code "$(lists '')"
  want 'a directory that only begins like the rows' code "$(lists 'bench/runs-ci/quick/a.json
')"
  want 'a file that only begins like the figures' code "$(lists 'docs/figures.md
')"
  want 'the roadmap' code "$(lists 'ROADMAP.md
')"

  # The prefixes are bank-row's.
  wf="$here/../../.github/workflows/bank-row.yml"
  theirs=$(sed -n "s/^[[:space:]]*-[[:space:]]*'\(.*\)\*\*'[[:space:]]*$/\1/p" "$wf" | tr '\n' ' ')
  if [ "$theirs" != "$ROWS " ]; then
    echo "ci_scope self-test: bank-row ignores '$theirs' and this script reads '$ROWS ' as rows" >&2
    fail=1
  fi

  # And the ranges, over a repository made for it.
  work=$(mktemp -d)
  trap 'rm -rf "$work"' EXIT
  (
    cd "$work"
    g() { git -c user.name=t -c user.email=t@example.invalid -c commit.gpgsign=false "$@"; }
    g init -q -b main .
    mkdir -p bench/runs/quick docs/figures src
    echo 1 > src/db.rs
    echo 1 > bench/runs/quick/a.json
    g add . && g commit -q -m base
    base=$(git rev-parse HEAD)

    # A bank's branch, merged as GitHub merges a pull request to test it.
    g checkout -q -b bank
    echo 2 > bench/runs/quick/b.json
    echo 2 > docs/figures/read.svg
    g add . && g commit -q -m rows
    rows=$(git rev-parse HEAD)
    g checkout -q --detach "$base"
    g merge -q --no-ff -m merge "$rows"
    echo "pr-rows $(scope pull_request)"
    echo "push-rows $(scope push "$base")"
    echo "push-new-ref $(scope push 0000000000000000000000000000000000000000)"
    echo "push-unknown $(scope push 1111111111111111111111111111111111111111)"
    echo "push-no-before $(scope push)"
    echo "dispatch $(scope workflow_dispatch)"
    g checkout -q --detach "$rows"
    echo "pr-no-merge $(scope pull_request)"

    # A source file moved under the rows is no row.
    g checkout -q -b moved "$base"
    g mv src/db.rs bench/runs/quick/db.rs
    g commit -q -m moved
    moved=$(git rev-parse HEAD)
    g checkout -q --detach "$base"
    g merge -q --no-ff -m merge "$moved"
    echo "pr-moved $(scope pull_request)"
    echo "push-moved $(scope push "$base")"

    # And a change of code beside rows.
    g checkout -q -b both "$rows"
    echo 3 > src/db.rs
    g add . && g commit -q -m code
    echo "push-both $(scope push "$base")"
  ) > "$work.out" 2>&1 || { echo "ci_scope self-test: the scratch repository failed" >&2; cat "$work.out" >&2; fail=1; }
  expect='pr-rows rows
push-rows rows
push-new-ref code
push-unknown code
push-no-before code
dispatch code
pr-no-merge code
pr-moved code
push-moved code
push-both code'
  if [ "$(cat "$work.out")" != "$expect" ]; then
    echo "ci_scope self-test: the ranges read" >&2
    cat "$work.out" >&2
    echo "and were wanted as" >&2
    echo "$expect" >&2
    fail=1
  fi
  rm -f "$work.out"
  [ "$fail" -eq 0 ] || exit 1
  echo "ci_scope self-test: ok"
}

case "${1:-}" in
  --self-test) self_test ;;
  '') echo "usage: ci_scope.sh EVENT [BEFORE] | --self-test" >&2; exit 2 ;;
  *) echo "scope=$(scope "$@")" ;;
esac
