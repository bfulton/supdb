#!/bin/sh
# Build the first engine that reads back what it wrote, for the suite's
# `supdb-v0` arms: the engine's own sources at the commit
# `vendor/v0/PIN` names, its own release profile, and the compiler
# `vendor/v0/rust-toolchain.toml` names, behind the C interface of
# `vendor/v0/src/lib.rs`. Every workflow that runs the suite's tests calls
# this, and `scripts/deps.sh` does.
#
#   sh bench/scripts/v0.sh
#
# The commit is this repository's, in the history of its first pull request
# (`refs/pull/1/head`), and is fetched by its name from `origin` where the
# clone lacks it. Its manifest and sources go to `vendor/v0-engine`, which
# git ignores, beside the shim and not in it, since the engine's manifest
# names a workspace of its own; the commit is recorded beside them in
# `v0-engine/COMMIT`. It carried no lockfile, so
# its dependencies are the ones `vendor/v0/Cargo.lock` pins, the versions of
# the first lockfile the repository committed (`2d1b3acd`, seven days on).
# The compiler is installed beside the repository's own and is the one in
# force in that directory alone, by the file there; the build is refused
# where another is active there (RUSTUP_TOOLCHAIN or an override outranks
# the file). The library lands at `vendor/v0/target/release/libsupdb_v0.so`,
# where the suite opens it (`v0::library`). Needs git and the network, once a
# host.
set -eu
bench=$(cd "$(dirname "$0")/.." && pwd)
dest=$bench/vendor/v0
pin=$(tr -d '[:space:]' < "$dest/PIN")

if [ -n "${RUSTUP_TOOLCHAIN:-}" ]; then
  echo "v0: RUSTUP_TOOLCHAIN=$RUSTUP_TOOLCHAIN outranks vendor/v0/rust-toolchain.toml; unset it" >&2
  exit 1
fi

if [ "$(cat "$bench/vendor/v0-engine/COMMIT" 2>/dev/null || true)" != "$pin" ] || [ ! -f "$bench/vendor/v0-engine/src/lib.rs" ]; then
  if ! git -C "$bench" cat-file -e "$pin^{commit}" 2>/dev/null; then
    sh "$bench/scripts/fetch.sh" "$bench" origin "$pin"
  fi
  got=$(git -C "$bench" rev-parse "$pin^{commit}")
  if [ "$got" != "$pin" ]; then
    echo "v0: asked for $pin and got $got" >&2
    exit 1
  fi
  rm -rf "$bench/vendor/v0-engine"
  mkdir -p "$bench/vendor/v0-engine"
  # The engine's manifest and its sources: the library and the binaries
  # the manifest names, which cargo reads and never builds as a dependency.
  git -C "$(git -C "$bench" rev-parse --show-toplevel)" archive "$pin" Cargo.toml src | tar -x -C "$bench/vendor/v0-engine"
  echo "$pin" > "$bench/vendor/v0-engine/COMMIT"
  echo "v0: sources at $pin, taken"
else
  echo "v0: sources at $pin"
fi

want=$(sed -n 's/^channel *= *"\(.*\)"/\1/p' "$dest/rust-toolchain.toml")
if [ -z "$want" ]; then
  echo "v0: vendor/v0/rust-toolchain.toml names no channel" >&2
  exit 1
fi
cd "$dest"
# With no argument rustup installs the toolchain the directory's file names.
rustup toolchain install >&2 || rustup show active-toolchain >&2
have=$(rustc --version)
case "$have" in
  "rustc $want "*) ;;
  *)
    echo "v0: vendor/v0/rust-toolchain.toml names $want and the rustc in force there is: $have" >&2
    exit 1
    ;;
esac
# Its own target directory, whatever the caller's CARGO_TARGET_DIR says, so
# the suite finds the library where it looks.
out=$dest/target
CARGO_TARGET_DIR=$out cargo build --release --locked >&2
case "$(uname -s)" in
  Darwin) lib=$out/release/libsupdb_v0.dylib ;;
  *) lib=$out/release/libsupdb_v0.so ;;
esac
[ -f "$lib" ] || {
  echo "v0: the build left no $lib" >&2
  exit 1
}
echo "v0: $lib, $have"
