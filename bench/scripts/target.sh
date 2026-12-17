#!/bin/sh
# The directory cargo builds a workspace's targets into, as cargo itself
# answers it (`cargo metadata`, its `target_directory`): `target/` beside
# the manifest, or wherever `CARGO_TARGET_DIR` or a cargo config moved it.
# Every script that runs a binary cargo built finds it through this, since a
# path written as `./target/release/...` names nothing once the target has
# moved, and the red it leaves names no cause.
#
#   sh scripts/target.sh [DIR]    # DIR holds the Cargo.toml; the suite's by default
#
# Prints the directory, or says why not and exits 2.
here=$(cd "$(dirname "$0")/.." && pwd -P) || exit 2
if [ "${1:-}" = "--self-test" ]; then
  # The answer follows the variable, and no script of either workspace
  # names a target directory of cargo's by its default path: only one a
  # line moves there itself (`CARGO_TARGET_DIR=`, `--target-dir`).
  got=$(CARGO_TARGET_DIR=/nonexistent/supdb-target sh "$0") || exit 1
  [ "$got" = /nonexistent/supdb-target ] || { echo "target.sh: CARGO_TARGET_DIR gave $got" >&2; exit 1; }
  # Both of the environment's names for it unset: cargo reads
  # CARGO_BUILD_TARGET_DIR as it reads the other.
  got=$(CARGO_BUILD_TARGET_DIR=/nonexistent/supdb-build-target env -u CARGO_TARGET_DIR sh "$0") || exit 1
  [ "$got" = /nonexistent/supdb-build-target ] || { echo "target.sh: CARGO_BUILD_TARGET_DIR gave $got" >&2; exit 1; }
  got=$(env -u CARGO_TARGET_DIR -u CARGO_BUILD_TARGET_DIR sh "$0") || exit 1
  [ "$got" = "$here/target" ] || { echo "target.sh: the default gave $got, not $here/target" >&2; exit 1; }
  named=$(grep -nE '(^|[^-[:alnum:]_])target/(release|checked|debug)' \
      "$here"/scripts/*.sh "$here"/scripts/*.py "$here"/../scripts/*.sh "$here"/../scripts/*.py 2>/dev/null \
    | grep -vE ':[0-9]+:[[:space:]]*#' | grep -vE 'CARGO_TARGET_DIR=|--target-dir|target-[a-z-]+/target/')
  if [ -n "$named" ]; then
    echo "target.sh: a script names cargo's default target directory:" >&2
    printf '%s\n' "$named" >&2
    exit 1
  fi
  echo "target.sh self-test: ok"
  exit 0
fi
dir=${1:-$here}
[ -f "$dir/Cargo.toml" ] || { echo "target.sh: no Cargo.toml in $dir" >&2; exit 2; }
meta=$(cargo metadata --format-version 1 --no-deps --manifest-path "$dir/Cargo.toml") || {
  echo "target.sh: cargo metadata failed in $dir" >&2
  exit 2
}
printf '%s' "$meta" | python3 -I -c '
import json, sys
t = json.load(sys.stdin).get("target_directory")
if not t:
    sys.exit("target.sh: cargo metadata named no target_directory")
print(t)
' || exit 2
