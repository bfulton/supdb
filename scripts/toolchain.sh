#!/bin/sh
# Install the toolchain rust-toolchain.toml names, with its components and
# targets, and any further targets given as arguments. The file is the one
# definition of the version; scripts/deps.sh and every workflow call this,
# so none of them names a version or a channel of its own.
#
#   sh scripts/toolchain.sh                              # what the file names
#   sh scripts/toolchain.sh aarch64-unknown-linux-gnu    # and a target for one job
#   sh scripts/toolchain.sh --oldest                     # and the oldest supported
#   sh scripts/toolchain.sh --oldest-name                # its name, nothing installed
#
# The oldest supported toolchain is the manifests' `rust-version`, the one
# definition of it, which the msrv group of scripts/check.sh builds the
# crates with (`cargo +NAME`). `--oldest` installs it beside the pinned
# one, with the wasm32 target the library's browser build needs, and
# `--oldest-name` prints the name a `+` takes; both refuse manifests that
# name two versions or none. Neither makes it the active toolchain: every
# other group runs under the file's.
#
# It ends by holding the active rustc to the file's channel, since "rustup
# ran" is not "the pinned toolchain is the one cargo will use": a
# RUSTUP_TOOLCHAIN in the environment or a directory override outranks the
# file, and says nothing.
set -eu
cd "$(dirname "$0")/.."

if ! command -v rustup >/dev/null; then
  echo "no rustup; install it from https://rustup.rs" >&2
  exit 1
fi
if [ "${1:-}" = --oldest ] || [ "${1:-}" = --oldest-name ]; then
  [ $# -eq 1 ] || {
    echo "usage: sh scripts/toolchain.sh [--oldest | --oldest-name | target ...]" >&2
    exit 1
  }
  old=
  for m in Cargo.toml bench/Cargo.toml; do
    v=$(sed -n 's/^rust-version *= *"\(.*\)"/\1/p' "$m")
    if [ -z "$v" ]; then
      echo "$m names no rust-version" >&2
      exit 1
    fi
    if [ -n "$old" ] && [ "$v" != "$old" ]; then
      echo "the manifests name two rust-versions: $old and $v ($m)" >&2
      exit 1
    fi
    old=$v
  done
  if [ "$1" = --oldest ]; then
    rustup toolchain install "$old" --profile minimal --no-self-update --target wasm32-unknown-unknown >&2
    have=$(rustc +"$old" --version)
    case "$have" in
      "rustc $old."* | "rustc $old "*) ;;
      *)
        echo "the manifests name $old and rustc +$old is: $have" >&2
        exit 1
        ;;
    esac
    echo "$have" >&2
  fi
  echo "$old"
  exit 0
fi
want=$(sed -n 's/^channel *= *"\(.*\)"/\1/p' rust-toolchain.toml)
if [ -z "$want" ]; then
  echo "rust-toolchain.toml names no channel" >&2
  exit 1
fi
# With no argument rustup installs the active toolchain, the file's, with
# the components and targets the file lists. A rustup from before that form
# installs it on first use instead, which the second command is.
rustup toolchain install || rustup show active-toolchain
[ $# -eq 0 ] || rustup target add "$@"

have=$(rustc --version)
case "$have" in
  "rustc $want "*) ;;
  *)
    echo "rust-toolchain.toml names $want and the active rustc is: $have" >&2
    echo "(RUSTUP_TOOLCHAIN or a rustup override outranks the file)" >&2
    exit 1
    ;;
esac
echo "$have"
cargo clippy --version
cargo fmt --version
