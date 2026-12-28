#!/bin/sh
# The format gate. Nothing is exempt.
#
#   sh scripts/fmt.sh --check   # what CI runs
#   sh scripts/fmt.sh           # apply
#
# This is `cargo fmt --all` with one thing added, and that one thing is the
# reason the script exists rather than the command. Two different failures
# hide behind a nonzero status: "formatting differs", which prints `Diff in`
# lines, and "could not run" -- no toolchain, a parse error, a rustfmt crash --
# which prints none. An earlier form swallowed both with `|| true`, making the
# second a gate that reported green for never having run. They are told apart
# here and both fail.
set -eu
cd "$(dirname "$0")/.."

if [ "${1:-}" = "--check" ]; then
  # The engine's package, ships/, a package of its own (the ships
  # group), supdev/, another (the developer command), and
  # fuzz/, the guided group's; the suite's is
  # its own check's (bench/scripts/check.sh).
  status=0
  out=$(cargo fmt --all -- --check 2>&1 &&
    cargo fmt --all --manifest-path ships/Cargo.toml -- --check 2>&1 &&
    cargo fmt --all --manifest-path supdev/Cargo.toml -- --check 2>&1 &&
    cargo fmt --all --manifest-path fuzz/Cargo.toml -- --check 2>&1) && exit 0 || status=$?
  printf '%s\n' "$out"
  echo
  if printf '%s\n' "$out" | grep -q "^Diff in "; then
    echo "run 'sh scripts/fmt.sh' to fix"
  else
    echo "cargo fmt exited $status without reporting a diff: it did not run"
  fi
  exit "$status"
fi

cargo fmt --all
cargo fmt --all --manifest-path ships/Cargo.toml
cargo fmt --all --manifest-path supdev/Cargo.toml
cargo fmt --all --manifest-path fuzz/Cargo.toml
