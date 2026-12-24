#!/bin/sh
# lmdb-release.sh VERSION
#
# Builds `bench` with a release of LMDB in place of the development version
# `heed`'s bindings carry (ARMS.md, *Versions*), at
# `target-lmdb-VERSION/release/bench`: `lmdb-release.sh 1.0.0`. The bindings
# are the crate's own, whose calls and constants the release keeps; its C
# files are the release's, from LMDB's repository by tag. The two builds are
# of one binary's arms, so they are paired by alternating the binaries
# (`scripts/pair_builds.py`) and not within a process.
set -eu
[ $# -eq 1 ] || { echo "usage: lmdb-release.sh VERSION" >&2; exit 2; }
bench=$(cd "$(dirname "$0")/.." && pwd)
cd "$bench"
from=$(cargo metadata --format-version 1 --locked |
  python3 -c 'import json,sys,os
for p in json.load(sys.stdin)["packages"]:
    if p["name"] == "lmdb-master-sys": print(os.path.dirname(p["manifest_path"]))')
[ -d "$from" ] || { echo "lmdb-release: no lmdb-master-sys in the graph" >&2; exit 1; }
out=target-lmdb-$1
crate=$out/lmdb-master-sys
rm -rf "$crate"
mkdir -p "$out"
cp -R "$from" "$crate"
c=$crate/lmdb/libraries/liblmdb
for f in lmdb.h mdb.c midl.c midl.h; do
  curl -fsS --retry 3 -o "$c/$f" \
    "https://raw.githubusercontent.com/LMDB/lmdb/LMDB_$1/libraries/liblmdb/$f"
done
major=${1%%.*}
grep -Eq "define MDB_VERSION_MAJOR[[:space:]]+$major\$" "$c/lmdb.h" ||
  { echo "lmdb-release: the sources fetched are not $1" >&2; exit 1; }
# The lock file is the committed one again after: the patch is of this build.
cp Cargo.lock "$out/Cargo.lock"
trap 'cp "$out/Cargo.lock" Cargo.lock' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
cargo build --release --bin bench --target-dir "$out" \
  --config "patch.crates-io.lmdb-master-sys.path=\"$bench/$crate\""
"$out/release/bench" stamp | grep -Fx "LMDB $1"
echo "lmdb-release: $out/release/bench links LMDB $1"
