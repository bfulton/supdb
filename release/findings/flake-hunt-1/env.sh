# Sourced by the hunts' scripts: the paths every one of them takes.
#
#   HUNT_OUT  where logs, summaries and each run's TMPDIR go (required:
#             nothing is written to a place the caller did not name).
#   TREE      the checkout whose checks run (default: the one holding the
#             script that sources this).
#
# Both are resolved as the kernel resolves them (`pwd -P`), since a glob
# over a TMPDIR spelled through a link takes other runs' stores
# (CLAUDE.md, Disk).
hunt_paths() {
  [ -n "${HUNT_OUT:-}" ] || {
    echo "$(basename "$0"): set HUNT_OUT to the directory for logs and stores" >&2
    exit 2
  }
  mkdir -p "$HUNT_OUT" || exit 2
  HUNT_OUT=$(cd "$HUNT_OUT" && pwd -P) || exit 2
  here=$(cd "$(dirname "$0")" && pwd -P) || exit 2
  TREE=$(cd "${TREE:-$here/../../..}" && pwd -P) || exit 2
  [ -f "$TREE/scripts/check.sh" ] || {
    echo "$(basename "$0"): TREE=$TREE holds no scripts/check.sh" >&2
    exit 2
  }
  export HUNT_OUT TREE
}
