#!/bin/sh
# whole.sh BENCH
#
# Whether the timed binary BENCH has RocksDB and FASTER optimised
# across their files, where `.cargo/config.toml` asks it of this host's target.
# The objects are ordinary ones as well, so a link that did not do it is a
# link that works: only the binary says, by the suffix (`lto_priv`) GCC gives
# a file's own symbol that it shares out among the parts of the program.
#
#   whole.sh --self-test
set -eu
engines="rocksdb:: FASTER::"
# The engines the symbols on stdin do not show it of.
without() {
  marked=$(grep lto_priv || true)
  for e in $engines; do
    printf '%s\n' "$marked" | grep -qF "$e" || printf '%s ' "$e"
  done
}
if [ "${1:-}" = --self-test ]; then
  all='rocksdb::Get(int) [clone .lto_priv.0]
FASTER::core::Read() [clone .lto_priv.1]'
  [ -z "$(printf '%s\n' "$all" | without)" ]
  for e in $engines; do
    # Its symbols are there, and none is marked.
    left=$(printf '%s\n' "$all" | sed "/$e/s/lto_priv/plain/" | without)
    [ "$left" = "$e " ] || { echo "whole.sh: of $e it said '$left'" >&2; exit 1; }
  done
  echo "whole.sh: self-test passed"
  exit 0
fi
[ $# -eq 1 ] || { echo "usage: whole.sh BENCH" >&2; exit 2; }
host=$(rustc -vV | sed -n 's/^host: //p' | tr - _)
config=$(dirname "$0")/../.cargo/config.toml
if ! grep -q "^CXXFLAGS_$host = .*-flto" "$config"; then
  echo "whole: nothing is asked of $host"
  exit 0
fi
left=$(nm -C "$1" | without)
[ -z "$left" ] || { echo "whole: $1 has not been optimised across the files of: $left" >&2; exit 1; }
echo "whole: $1 has RocksDB and FASTER optimised across their files"
