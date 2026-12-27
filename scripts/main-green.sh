#!/bin/sh
# Whether main is green, which a merge waits on, and the commit a change to
# main is measured against.
#
#   sh scripts/main-green.sh post       # the `main-green` status on every open request,
#                                       # or on the one REQUEST numbers
#   sh scripts/main-green.sh base       # SUPDB_BASE=... for $GITHUB_ENV, or nothing
#   sh scripts/main-green.sh --self-test
#
# Main is as green as the last `main` run on it that ended with a verdict: a
# run under way is not waited for, but one run again is red until it ends,
# since it may be a red one; and one cancelled for a newer merge before
# it began gave none. One cancelled after a job of it began is red, since that
# is how GitHub ends a run with a job past its limit (`timeout-minutes`), its
# other jobs red or not; a run a person stops is run again. One a person
# started against a base of their choosing gave none: against the head itself
# a regression reads level. A request labelled `fixes-main` (a fix, a revert,
# a noisy check fixed or deleted) merges over a red main, or main could never
# turn green. A status is posted as a request moves or a run ends, so one posted
# before a run is run again stands until the next of either.
#
# `base` is the commit of the last green run, never the merge before: against
# the merge before, a regression is red once and is then what the next merge
# is measured against, and main turns green with it in place. A dispatch's own
# base (INPUT_BASE) comes first. With no green run yet nothing is printed and
# scripts/base.sh decides from the push.
set -eu

LABEL=fixes-main
# main.yml names a run after the base a person gave it (`run-name`).
OWN='.event != "pull_request" and (.event != "workflow_dispatch" or ((.display_title // "") | startswith("against ") | not))'
# The runs, in a variable: a pipe would take a refused ask for no runs, and
# no runs is green. A repository without the workflow yet has none.
runs() {
  if [ "$(gh api "repos/$GITHUB_REPOSITORY/actions/workflows?per_page=100" \
    --jq 'any(.workflows[]; .path == ".github/workflows/main.yml")')" = true ]; then
    gh api "repos/$GITHUB_REPOSITORY/actions/workflows/main.yml/runs?branch=main&per_page=100"
  else
    echo '{"workflow_runs":[]}'
  fi
}
asked() {
  all=$(runs) || exit 2
  printf '%s' "$all" | jq -e '.workflow_runs | type == "array"' >/dev/null || exit 2
}
# A run that gave a verdict by its conclusion alone, or, under way with no
# conclusion, by being run again.
SAID='(if .conclusion then .conclusion != "cancelled" and .conclusion != "skipped" else (.run_attempt // 1) > 1 end)'
# The cancelled runs newer than the last such verdict, by id.
cancelled() {
  jq -r '[.workflow_runs[] | select('"$OWN"')]
    | ([.[] | select('"$SAID"') | .created_at] | max // "") as $said
    | .[] | select(.conclusion == "cancelled" and .created_at > $said) | .id'
}
# Takes each of those of which a job began for a failure, in `all`.
began() {
  ids=$(printf '%s' "$all" | cancelled)
  for id in $ids; do
    began=$(gh api "repos/$GITHUB_REPOSITORY/actions/runs/$id/jobs?per_page=100" \
      --jq 'any(.jobs[]; (.steps | length) > 0)') || exit 2
    [ "$began" = true ] || continue
    echo "main-green: run $id was cancelled after it began, which is red"
    all=$(printf '%s' "$all" | jq --arg id "$id" \
      '(.workflow_runs[] | select("\(.id)" == $id)).conclusion = "failure"')
  done
}
# The last verdict, `success` or `failure`; empty where no run gave one.
verdict() {
  jq -r '[.workflow_runs[] | select('"$OWN"' and '"$SAID"')]
    | sort_by(.created_at) | last | if . == null then "" elif .conclusion == "success" then "success" else "failure" end'
}
green_sha() {
  jq -r '[.workflow_runs[] | select('"$OWN"' and .conclusion == "success")]
    | sort_by(.created_at) | last | .head_sha // ""'
}
# A request's status, from main's verdict and whether it has the label.
state() { # verdict labelled
  case "$1/$2" in
    success/*) echo "success main's last run is green" ;;
    /*) echo "success main has no run yet" ;;
    */true) echo "success main is red, and this request is labelled $LABEL" ;;
    *) echo "failure main's last run is red: only a request labelled $LABEL merges" ;;
  esac
}

case "${1:-}" in
  post)
    asked
    began
    v=$(printf '%s' "$all" | verdict)
    echo "main-green: the last verdict is ${v:-none}"
    open=$(gh api "repos/$GITHUB_REPOSITORY/pulls?state=open&per_page=100")
    printf '%s' "$open" |
      jq -r --arg l "$LABEL" --arg n "${REQUEST:-}" '.[] | select($n == "" or $n == "\(.number)") | "\(.number) \(.head.sha) \(any(.labels[]; .name == $l))"' |
      while read -r n sha labelled; do
        s=$(state "$v" "$labelled")
        echo "#$n $s"
        gh api -X POST "repos/$GITHUB_REPOSITORY/statuses/$sha" -f context=main-green \
          -f state="${s%% *}" -f description="${s#* }" >/dev/null
      done
    ;;
  base)
    if [ -n "${INPUT_BASE:-}" ]; then
      sha=$INPUT_BASE
    elif [ "${GITHUB_REF:-}" = refs/heads/main ]; then
      asked
      sha=$(printf '%s' "$all" | green_sha)
    else
      sha=
    fi
    echo "main-green: the base is ${sha:-left to scripts/base.sh}" >&2
    [ -z "$sha" ] || echo "SUPDB_BASE=$sha"
    ;;
  --self-test)
    r() { printf '{"workflow_runs":[%s]}' "$1"; }
    run() { printf '{"event":"push","conclusion":"%s","head_sha":"%s","created_at":"%s"}' "$1" "$2" "$3"; }
    is() { [ "$1" = "$2" ] || { echo "main-green self-test: $3: got '$1', not '$2'" >&2; exit 1; }; }
    is "$(r "" | verdict)" "" "no run"
    is "$(r "" | green_sha)" "" "no green run"
    red=$(run failure b 2026-01-02)
    old=$(run success a 2026-01-01)
    cut=$(run cancelled c 2026-01-03)
    is "$(r "$cut,$red,$old" | verdict)" failure "a run cancelled before it began is no verdict"
    is "$(r "$cut,$red,$old" | green_sha)" a "the base stays at the last green"
    is "$(r "$(run timed_out d 2026-01-04),$old" | verdict)" failure "a run out of time is red"
    under=$(run X f 2026-01-06 | sed 's/"X"/null/')
    is "$(r "$under,$old" | verdict)" success "a run under way is not waited for"
    under=$(printf '%s' "$under" | sed 's/^{/{"run_attempt":2,/')
    is "$(r "$under,$old" | verdict)" failure "one run again is red until it ends"
    is "$(r "$under,$old" | green_sha)" a "and moves no base"
    is "$(r "$(run success g 2026-01-07),$under" | verdict)" success "a verdict newer than it stands"
    is "$(r "$old,$red,$(run success e 2026-01-05)" | verdict)" success "the newest verdict"
    look='{"event":"workflow_dispatch","display_title":"against f","conclusion":"success","head_sha":"f","created_at":"2026-01-06"}'
    is "$(r "$look,$red,$old" | verdict)" failure "a run against a base of a person's is no verdict"
    is "$(r "$look,$red,$old" | green_sha)" a "nor the next base"
    is "$(r "$(printf '%s' "$look" | sed 's/against f/main/'),$red" | verdict)" success "a plain run by hand is one"
    is "$(state failure false | cut -d' ' -f1)" failure "red blocks"
    is "$(state failure true | cut -d' ' -f1)" success "the label passes"
    is "$(state "" false | cut -d' ' -f1)" success "the first merge passes"
    is "$(INPUT_BASE=x sh "$0" base 2>/dev/null)" SUPDB_BASE=x "a dispatch's base"
    # Asked of a GitHub that answers from files, and refuses where there is none.
    d=$(mktemp -d)
    cat >"$d/gh" <<GH
#!/bin/sh
case "\$*" in
  *status=*) exit 1 ;; # one that leaves out the runs under way
  *main.yml/runs*) cat "$d/runs" 2>/dev/null || exit 1 ;;
  */jobs*) for a; do f=\$a; done; jq -r "\$f" "$d/jobs" 2>/dev/null || exit 1 ;;
  */pulls*) echo '[]' ;;
  *) echo true ;;
esac
GH
    chmod +x "$d/gh"
    ask() {
      st=0
      out=$(PATH=$d:$PATH GITHUB_REPOSITORY=o/r GITHUB_REF=refs/heads/main INPUT_BASE='' sh "$0" "$1" 2>/dev/null) || st=$?
    }
    ask base
    is "$st" 2 "a refused ask"
    # A run with a job past its limit, as GitHub gives it, over a green one.
    r "$(run cancelled c 2026-01-03 | sed 's/^{/{"id":7,/'),$old" >"$d/runs"
    ask post
    is "$st" 2 "a cancelled run whose jobs GitHub does not give"
    echo '{"jobs":[{"steps":[]},{"steps":[{"name":"x"}]}]}' >"$d/jobs"
    ask post
    is "$(printf '%s\n' "$out" | tail -n 1)" "main-green: the last verdict is failure" "a run cancelled after it began is red"
    echo '{"jobs":[{"steps":[]}]}' >"$d/jobs"
    ask post
    is "$out" "main-green: the last verdict is success" "one cancelled before it began is none"
    r "$old,$(run cancelled c 2025-12-31 | sed 's/^{/{"id":7,/')" >"$d/runs"
    echo '{"jobs":[{"steps":[{"name":"x"}]}]}' >"$d/jobs"
    ask post
    is "$out" "main-green: the last verdict is success" "one older than the last verdict is not asked about"
    rm -rf "$d"
    echo "main-green: self-test passed"
    ;;
  *)
    echo "usage: sh scripts/main-green.sh post|base|--self-test" >&2
    exit 2
    ;;
esac
