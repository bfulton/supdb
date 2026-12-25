#!/bin/sh
# One `git fetch` of sources held to a pin (`faster.sh`, `v0.sh`), tried
# again where it fails:
#
#   sh bench/scripts/fetch.sh DIR REMOTE COMMIT
#   sh bench/scripts/fetch.sh --self-test
#
# A host now and then refuses one ask of many. The fetch is tried up to four
# times, 2, 4 and 8 seconds between, each failed try said on stderr with
# git's own words, and after the fourth this exits as git did. A second try
# hides nothing of the tree: the caller holds what came to its pin.
set -eu

if [ "${1:-}" = "--self-test" ]; then
  self=$(cd "$(dirname "$0")" && pwd)/fetch.sh
  t=$(mktemp -d)
  trap 'rm -rf "$t"' EXIT
  mkdir "$t/bin"
  # A git that fails its first $FAILS asks, before the real one, and a sleep
  # that is written down and not slept.
  cat > "$t/bin/git" <<'EOF'
#!/bin/sh
echo "$*" >> "$T/asked"
n=$(($(wc -l < "$T/asked")))
[ "$n" -gt "$FAILS" ] && PATH=$REAL exec git "$@"
echo "fatal: refused, ask $n: error 403" >&2
exit 128
EOF
  printf '#!/bin/sh\necho "$1" >> "$T/slept"\n' > "$t/bin/sleep"
  chmod +x "$t/bin/git" "$t/bin/sleep"
  git init -q "$t/from"
  git -C "$t/from" -c user.name=t -c user.email=t@localhost -c commit.gpgsign=false \
    commit -q --allow-empty -m one
  pin=$(git -C "$t/from" rev-parse HEAD)
  bad() { echo "fetch.sh self-test: $1" >&2; cat "$t/err" >&2; exit 1; }
  # FAILS, the exit, the waits; the words of every failed ask are said.
  for row in "0|0|" "3|0|2 4 8 " "4|128|2 4 8 "; do
    fails=${row%%|*} rest=${row#*|}
    want=${rest%%|*} waits=${rest#*|}
    rm -rf "$t/to" "$t/asked" "$t/slept"
    : > "$t/slept"
    git init -q "$t/to"
    got=0
    T=$t FAILS=$fails REAL=$PATH PATH=$t/bin:$PATH sh "$self" "$t/to" "$t/from" "$pin" 2> "$t/err" || got=$?
    [ "$got" = "$want" ] || bad "$fails refusals ended $got, not $want"
    [ "$(tr '\n' ' ' < "$t/slept")" = "$waits" ] || bad "$fails refusals waited '$(tr '\n' ' ' < "$t/slept")', not '$waits'"
    [ "$(grep -c "fatal: refused, ask" "$t/err" || true)" = "$fails" ] || bad "$fails refusals were not each said"
    there=no
    [ "$(git -C "$t/to" rev-parse -q --verify FETCH_HEAD || true)" != "$pin" ] || there=yes
    [ "$there/$want" = yes/0 ] || [ "$there/$want" = no/128 ] || bad "$fails refusals: the commit fetched: $there"
  done
  echo "fetch.sh self-test: ok"
  exit 0
fi

[ $# -eq 3 ] || { echo "usage: fetch.sh DIR REMOTE COMMIT | --self-test" >&2; exit 2; }
try=1
wait=2
while :; do
  code=0
  said=$(git -C "$1" fetch -q --depth 1 "$2" "$3" 2>&1) || code=$?
  [ "$code" -ne 0 ] || exit 0
  echo "fetch: try $try of 4 for $3 from $2 failed ($code): $said" >&2
  [ "$try" -lt 4 ] || exit "$code"
  sleep "$wait"
  try=$((try + 1))
  wait=$((wait * 2))
done
