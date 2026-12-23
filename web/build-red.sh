#!/bin/sh
# web/build.sh's red input: a build that answers 0 and leaves no module, or
# no floor, where cargo says its target directory is fails the script, and
# one that leaves both passes it, in a directory `CARGO_TARGET_DIR` names
# for the two and in one each. In a copy, under a stand-in for cargo, so
# nothing is compiled. Exit 0 where every case holds, 1 at one that does not.
#
#   sh web/build-red.sh
set -u
here=$(cd "$(dirname "$0")" && pwd)
d=$(mktemp -d) || exit 1
trap 'rm -rf "$d"' EXIT
mkdir -p "$d/bin" "$d/tree/web/floor" || exit 1
cp "$here/build.sh" "$d/tree/web/" || exit 1
cat > "$d/bin/cargo" <<'C' || exit 1
#!/bin/sh
case "$*" in
  *floor*) own=$PWD/web/floor/target name=supdb_wasm_floor ;;
  *) own=$PWD/target name=supdb ;;
esac
t=${CARGO_TARGET_DIR:-$own}
case $1 in
  metadata) printf '{"packages":[],"target_directory":"%s","version":1}\n' "$t" ;;
  build | rustc)
    [ "$name" = "$MISSING" ] && exit 0
    mkdir -p "$t/wasm32-unknown-unknown/release" || exit 1
    echo module > "$t/wasm32-unknown-unknown/release/$name.wasm"
    ;;
esac
C
chmod +x "$d/bin/cargo" || exit 1
unset CARGO_TARGET_DIR
bad=0
for shared in "" "$d/shared"; do
  for missing in none supdb supdb_wasm_floor; do
    rm -rf "$d/shared" "$d/tree/target" "$d/tree/web/floor/target"
    (
      [ -z "$shared" ] || export CARGO_TARGET_DIR="$shared"
      MISSING=$missing PATH="$d/bin:$PATH" sh "$d/tree/web/build.sh"
    ) > "$d/out" 2>&1
    got=$?
    want=0 said='^floor_bytes 7$'
    [ "$missing" = none ] || want=1 said="the build left no module at .*/$missing.wasm\$"
    if [ $got != $want ] || ! grep -q "$said" "$d/out"; then
      echo "build-red: with \"$missing\" missing and CARGO_TARGET_DIR \"$shared\": exit $got, not $want" >&2
      cat "$d/out" >&2
      bad=1
    fi
  done
done
[ $bad = 0 ] && echo "build-red: ok"
exit $bad
