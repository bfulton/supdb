#!/bin/sh
# A C compiler and an archiver that make nothing, for a type-check of the
# suite for a target this host has no C library of (`check.sh lint`): the
# comparators' build scripts must end well for clippy to reach the suite,
# and clippy links nothing. Each output named is written empty.
set -eu
case "${1:-}" in
  # `ar cq LIB.a OBJECTS...`, and the index of it, `ar s LIB.a`.
  c* | s | *D*)
    for a in "$@"; do
      case "$a" in *.a) printf '!<arch>\n' > "$a" ;; esac
    done
    ;;
  *)
    while [ $# -gt 0 ]; do
      if [ "$1" = -o ]; then
        : > "$2"
        shift
      fi
      shift
    done
    ;;
esac
