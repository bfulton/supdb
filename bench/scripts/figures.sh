#!/bin/sh
# The committed figures: `docs/figures/` holds the figures the documents
# embed (`scripts/embeds.py --list`) and no other, each as `bench figures`
# draws it from `runs/`, where `latest/` is a path that survives a change of
# host. A figure is a function of the rows and of the renderer, so the
# committed set is held to both by `--check`, which draws the set again into
# a scratch directory and fails where the committed one differs or where a
# document embeds a figure the rows do not draw; a row's banking commit
# redraws it. `bench figures` draws every other figure of the rows on
# request, into a directory that is not committed.
#
#   sh scripts/figures.sh            # draw into ../docs/figures, replacing what is there
#   sh scripts/figures.sh --check    # fail where ../docs/figures is not what runs/ draws
#
# Gated on explicit tests and never on `set -e`, which this environment's
# shell walks past (CLAUDE.md).
cd "$(dirname "$0")/.." || exit 2
t=$(sh scripts/target.sh) || exit 2
bin=$t/release/bench
# Built whether or not it is there: a binary of an earlier tree draws that
# tree's figures.
cargo build --release --bin bench || exit 2
out=../docs/figures
tmp=$(mktemp -d) || exit 2
trap 'rm -rf "$tmp"' EXIT
named=$(python3 scripts/embeds.py --list ..) || exit 2
[ -n "$named" ] || {
  echo "figures: no document embeds a figure" >&2
  exit 2
}
all=$tmp/all
kept=$tmp/kept
mkdir -p "$all" "$kept"
for scale in full ooc; do
  [ -d "runs/$scale" ] || continue
  "$bin" figures --runs runs --out "$all/$scale" --scale "$scale" >/dev/null || {
    echo "figures: drawing the $scale figures failed" >&2
    exit 1
  }
done
for f in $named; do
  case "$f" in
    docs/figures/*) f=${f#docs/figures/} ;;
    *) continue ;;
  esac
  [ -f "$all/$f" ] || {
    echo "figures: a document embeds docs/figures/$f, which the rows do not draw" >&2
    exit 1
  }
  mkdir -p "$kept/$(dirname "$f")" && cp "$all/$f" "$kept/$f" || exit 2
done
if [ "${1:-}" = "--check" ]; then
  if [ ! -d "$out" ]; then
    echo "figures: $out is missing; run sh bench/scripts/figures.sh" >&2
    exit 1
  fi
  if diff -r "$kept" "$out" >"$tmp/diff" 2>&1; then
    echo "figures: docs/figures is what runs/ draws"
    python3 scripts/embeds.py ..
    exit $?
  fi
  echo "figures: docs/figures is not what runs/ draws; run sh bench/scripts/figures.sh and commit" >&2
  head -n 20 "$tmp/diff" >&2
  exit 1
fi
rm -rf "$out" && mkdir -p "$out" && cp -R "$kept"/. "$out"/ || exit 2
echo "figures: drawn into $out ($(find "$out" -name '*.svg' | wc -l | tr -d ' ') figures)"
python3 scripts/embeds.py ..
exit $?
