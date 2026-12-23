#!/bin/sh
# The pairing gate: the suite at HEAD against the suite at BASE, two
# builds alternated a process at a time, two sittings with the order
# flipped, every engine cell read for a loss the rounds can see
# (`scripts/alternate.py`). Called as
# `scripts/check.sh pair`, which decides the base; nothing else defines it.
#
#   sh bench/scripts/pair-gate.sh BASE
#   sh bench/scripts/pair-gate.sh --red     # the gate held to its red input
#   sh bench/scripts/pair-gate.sh --build-base BASE   # BASE's binary, its path printed
#   sh bench/scripts/pair-gate.sh --build-head BASE   # the head's engine under BASE's suite
#   sh bench/scripts/pair-gate.sh --self-test         # where the base is built, held to firing
#
# What it pairs, from the environment, the same for both builds:
#   PAIR_RUN    `bench run` options: where set, a round's process is a row
#               of the series (`--scale quick --reps 1`), every arm and
#               rung it runs in the pairing, and PAIR_AB and PAIR_SIZES are
#               not read
#   PAIR_AB     `bench ab` options: the arms, the passes, the bound, the
#               reps a process (default: --arms supdb,lmdb --passes
#               load,read,scan,mixes --reps 1). Where the two builds' default
#               passes differ, name the passes both have: the engine's
#               counters sum over the whole pass
#   PAIR_SIZES  the rungs of an `ab` pairing, a pair of sittings each
#               (default 10000 100000)
#   PAIR_SETS   VAR=VALUE words given to both builds' processes, as a
#               count a pairing reads needs (`SUPDB_LOAD_PHASES=1`); every
#               other SUPDB_ variable is scrubbed from both
#   PAIR_ROUNDS the rounds a sitting runs (default 12), fixed before the
#               first: no verdict is read before the last
#   PAIR_OUT    where the sittings' tables go (default bench/pair-gate)
#   PAIR_HEAD_BIN, PAIR_BASE_BIN  binaries to pair instead of building
#               HEAD's and BASE's; the red input names its liar so
#   PAIR_SUITES same|differ, whether binaries named carry one suite: the
#               read holds the comparators to it. A base built here says
#               (`build_base`), and this is not read
#   PAIR_ITSELF the two binaries are one on purpose (the red input's
#               control): the read holds them to it, and refuses one
#               binary paired with itself otherwise
#
# The verdict is one read of every sitting, every rung's engine cells one
# family (`scripts/alternate.py`): 1 an engine cell whose interval lies
# wholly on the worse side; 0 none the rounds can see, every cell printed
# with its interval, its rounds and its half-width, and the last line
# counting the cells held within a tenth and the widths of the rest; 2 a
# sitting that did not run, a base that is the head, or a read no engine
# cell of which is narrower than a tenth. A sitting under a bound makes room above it first
# (`scripts/room.sh`), as `pair.sh` does. Gated on explicit tests and
# never on `set -e` (CLAUDE.md).
#
# Itself by a path that holds after the `cd`: the red input calls it again.
self="$(cd "$(dirname "$0")" && pwd -P)/$(basename "$0")"
cd "$(dirname "$0")/.." || exit 2
here=$(pwd -P)

# red_exit ST: what the red input answers for a pairing or a read that
# ended ST where another answer was wanted: 1 where it gave a verdict (0
# or 1), the wrong one, and 2 for anything else, which did not run.
red_exit() {
  case "$1" in
    0 | 1) echo 1 ;;
    *) echo 2 ;;
  esac
}

# clear_of TOP DIR: whether DIR lies outside the tree at TOP. Cargo reads
# the `.cargo/config.toml` of every directory above the one it builds in
# and merges them, so a base built anywhere under the head's tree is built
# with the head's build definition (`bench/.cargo/config.toml`: its flags
# and its `[env]`) laid over its own, and a change there would be paired
# against a base that carries it. Both paths as the kernel resolves them.
clear_of() {
  case "$2/" in
    "$1"/*) return 1 ;;
  esac
  return 0
}

# base_tree: where the base's worktree goes, outside the head's tree; its
# path on stdout, or said why not and 2.
base_tree() {
  top=$(cd "$(git rev-parse --show-toplevel)" && pwd -P) || return 2
  tmp=$(cd "${TMPDIR:-/tmp}" && pwd -P) || { echo "pair-gate: no temp directory at ${TMPDIR:-/tmp}" >&2; return 2; }
  wt="$tmp/supdb-pair-base-$(id -u)/tree"
  if ! clear_of "$top" "$wt"; then
    echo "pair-gate: the base's worktree at $wt would lie under the head's tree ($top), and be built with the head's cargo configuration; name a TMPDIR outside it" >&2
    return 2
  fi
  echo "$wt"
}

# build_base BASE: BASE's engine built in a worktree of its own, outside
# the head's tree (`base_tree`), with a target of its own (CLAUDE.md), the
# head's tree and target untouched; the binary's path on stdout. One
# definition, the duet's as well (`pair-gate.sh --build-base BASE`).
#
# The suite over it is the head's: where `bench/` differs between BASE and
# the head, the head's committed `bench/` takes the place of the base's in
# the worktree, so the two builds run one suite and differ in the engine
# alone, and a change to the suite is not read as the engine's. A head
# whose `bench/` has changes not committed is refused, since its suite is
# then no commit's. Where the head's suite does not build over the base's
# engine -- a suite that calls an API only the head's engine has -- the
# base's own suite is built over it instead, said in words on stderr, and
# the read holds the pairing to two suites. Which it was goes to
# target-pair-base/suite.txt: `same` and why, the two builds one suite,
# or `differ` and why.
build_base() {
  wt=$(base_tree) || return 2
  suite="$here/target-pair-base/suite.txt"
  git worktree remove --force "$wt" >/dev/null 2>&1
  rm -rf "$(dirname "$wt")" "$here/target-pair-base/tree" "$suite" && mkdir -p "$(dirname "$wt")" "$here/target-pair-base" || return 2
  git worktree prune >/dev/null 2>&1
  b=$(git rev-parse --verify --quiet "$1^{commit}") || { echo "pair-gate: no commit at $1" >&2; return 2; }
  h=$(git rev-parse HEAD) || return 2
  carry=0
  if [ "$(git rev-parse "$b:bench")" = "$(git rev-parse "$h:bench")" ]; then
    words="same the base's suite is the head's, bench/ one tree at both"
  else
    if [ -n "$(git status --porcelain --untracked-files=no -- "$here")" ]; then
      echo "pair-gate: the head's bench/ has changes not committed: its suite is no commit's, and cannot be built over the base's engine" >&2
      return 2
    fi
    carry=1
    words="same the head's suite over the base's engine, bench/ taken from the head at $(git rev-parse --short=8 "$h")"
  fi
  base_worktree "$wt" "$b" "$carry" "$h" || return 2
  if ! base_cargo "$wt"; then
    [ "$carry" = 1 ] || return 2
    echo "pair-gate: the head's suite does not build over the base's engine at $1; the base's own suite is built over it instead, and the pairing read as two suites" >&2
    words="differ the base's own suite, since the head's does not build over the base's engine"
    base_worktree "$wt" "$b" 0 "$h" || return 2
    base_cargo "$wt" || return 2
  fi
  git worktree remove --force "$wt" >/dev/null 2>&1
  echo "$words" > "$suite" || return 2
  echo "pair-gate: the base's binary: ${words#* }" >&2
  echo "$here/target-pair-base/target/release/bench"
}

# build_head BASE: the head's engine as its tree stands, edits not committed
# included, under BASE's suite: what the duet runs against a base whose suite
# is its own (`build_base`), so that one suite is over both engines there
# too. Built into CARGO_TARGET_DIR; the binary's path on stdout. 2 where
# BASE's suite does not build over the head's engine.
build_head() {
  into=$(mkdir -p "${CARGO_TARGET_DIR:?}" && cd "$CARGO_TARGET_DIR" && pwd -P) || return 2
  wt=$(base_tree) || return 2
  wt="$(dirname "$wt")/head"
  b=$(git rev-parse --verify --quiet "$1^{commit}") || { echo "pair-gate: no commit at $1" >&2; return 2; }
  mkdir -p "$(dirname "$wt")" && base_worktree "$wt" "$b" 0 || return 2
  # Every file but the suite's is the head's. Its time is the copy's:
  # cargo tells an edit by it, and takes an older file for the one it built.
  find "$wt" -mindepth 1 -maxdepth 1 ! -name .git ! -name bench -exec rm -rf {} + || return 2
  (
    cd "$(git rev-parse --show-toplevel)" || exit 2
    git ls-files -z --cached --others --exclude-standard -- . ':(exclude)bench' \
      | xargs -0 sh -c 'for f; do [ ! -e "$f" ] || printf "%s\0" "$f"; done' sh \
      | tar --null -T - -cf -
  ) | tar -xmf - -C "$wt" || return 2
  base_cargo "$wt" "$into" || return 2
  git worktree remove --force "$wt" >/dev/null 2>&1
  echo "$into/release/bench"
}

# base_worktree WT BASE CARRY HEAD: a worktree at BASE in WT, its `bench/`
# HEAD's where CARRY is 1. FASTER's sources are fetched, not committed: the
# base's build needs them where its own tree has them.
base_worktree() {
  git worktree remove --force "$1" >/dev/null 2>&1
  rm -rf "$1"
  git worktree prune >/dev/null 2>&1
  git worktree add --detach -f "$1" "$2" >/dev/null 2>&1 || { echo "pair-gate: no worktree at $2" >&2; return 2; }
  if [ "$3" = 1 ]; then
    (cd "$1" && git rm -r -q --cached bench && rm -rf bench && git checkout "$4" -- bench) >&2 \
      || { echo "pair-gate: the head's bench/ would not take the base's place" >&2; return 2; }
  fi
  if [ -d vendor/faster/src ]; then
    cp -r vendor/faster/src vendor/faster/COMMIT vendor/faster/LICENSE "$1/bench/vendor/faster/" 2>/dev/null
  fi
  return 0
}

# base_cargo WT [TARGET]: the suite in WT built, into the base's target or
# TARGET, with PAIR_CARGO's options where it is set (scripts/duet.sh).
base_cargo() {
  (cd "$1/bench" && CARGO_TARGET_DIR="${2:-$here/target-pair-base/target}" cargo build --release ${PAIR_CARGO:-} --bin bench) >&2
}

if [ "${1:-}" = "--build-base" ]; then
  [ -n "${2:-}" ] || { echo "usage: pair-gate.sh --build-base BASE" >&2; exit 2; }
  build_base "$2"
  exit $?
fi

if [ "${1:-}" = "--build-head" ]; then
  [ -n "${2:-}" ] || { echo "usage: CARGO_TARGET_DIR=DIR pair-gate.sh --build-head BASE" >&2; exit 2; }
  build_head "$2"
  exit $?
fi

if [ "${1:-}" = "--self-test" ]; then
  # The base's worktree lies outside the head's tree, and the check that
  # says so fires: a place under the tree is refused, the tree itself is,
  # a sibling whose name the tree's begins is not, and the place the
  # build takes is clear.
  fails=0
  top=$(cd "$(git rev-parse --show-toplevel)" && pwd -P) || exit 2
  clear_of "$top" "$here/target-pair-base/tree" && { echo "pair-gate self-test: a worktree under the head's bench/ read clear" >&2; fails=1; }
  clear_of "$top" "$top" && { echo "pair-gate self-test: the head's tree read clear of itself" >&2; fails=1; }
  clear_of "$top" "$top-base/tree" || { echo "pair-gate self-test: a sibling of the head's tree was refused" >&2; fails=1; }
  wt=$(base_tree) || { echo "pair-gate self-test: no place for the base's worktree" >&2; exit 1; }
  clear_of "$top" "$wt" || { echo "pair-gate self-test: the base's worktree at $wt is under the head's tree" >&2; fails=1; }
  got=$(TMPDIR="$here" base_tree 2>&1)
  [ $? -eq 2 ] && echo "$got" | grep -q "would lie under the head's tree" \
    || { echo "pair-gate self-test: a TMPDIR inside the head's tree was taken ($got)" >&2; fails=1; }
  [ "$(red_exit 0)$(red_exit 1)$(red_exit 2)$(red_exit 137)$(red_exit 127)" = 11222 ] \
    || { echo "pair-gate self-test: a red input that did not run is not told from one read wrong" >&2; fails=1; }
  # A base that is the head's own commit is refused before a build.
  # (The head's binary is named, and is nowhere: a gate that did not
  # refuse the base stops there and builds nothing.)
  got=$(PAIR_OUT=$(mktemp -d) PAIR_HEAD_BIN=/nonexistent/supdb-head sh "$self" "$(git rev-parse HEAD)" 2>&1)
  [ $? -eq 2 ] && echo "$got" | grep -q "is the head: nothing to pair" \
    || { echo "pair-gate self-test: a base that is the head was paired ($got)" >&2; fails=1; }
  # The base's binary carries the head's suite over the base's engine
  # where the suites differ, the base's own where the head's does not
  # build over it, and says which; a build of neither is no binary, and a
  # head whose suite is no commit's is refused. Over a scratch repository
  # and a stand-in for cargo whose binary is the engine and the suite it
  # was built from.
  r=$(mktemp -d) && st=$(mktemp -d) || exit 2
  R="$r/repo"
  mkdir -p "$R/src" "$R/bench/scripts" "$r/bin" || exit 2
  cat > "$r/bin/cargo" <<'CARGO'
#!/bin/sh
[ -n "${FAKE_CARGO_FAIL:-}" ] && exit 101
[ -e needs-new-engine ] && ! grep -q "engine head" ../src/lib.rs && { echo "error: no such API" >&2; exit 101; }
grep -q "suite base" suite.txt && grep -q "took it out" ../src/lib.rs && { echo "error: no such API" >&2; exit 101; }
mkdir -p "$CARGO_TARGET_DIR/release" || exit 1
{ cat ../src/lib.rs suite.txt; ls; } > "$CARGO_TARGET_DIR/release/bench"
CARGO
  chmod +x "$r/bin/cargo" || exit 2
  ci() { git -C "$R" add -A && git -C "$R" -c user.name=r -c user.email=r@r -c commit.gpgsign=false commit -q -m "$1"; }
  git init -q "$R" || exit 2
  # The gate's own copy and its target are no part of either suite.
  printf 'bench/scripts/\nbench/target-pair-base/\n' > "$R/.gitignore"
  echo "engine base" > "$R/src/lib.rs" && echo z > "$R/src/gone.rs" && echo "suite base" > "$R/bench/suite.txt" && echo x > "$R/bench/only-base.txt"
  ci base || exit 2
  A=$(git -C "$R" rev-parse HEAD)
  echo "engine head" > "$R/src/lib.rs" && echo "suite head" > "$R/bench/suite.txt" && rm "$R/bench/only-base.txt"
  ci head || exit 2
  cp "$self" "$R/bench/scripts/pair-gate.sh" || exit 2
  bb() { (cd "$R" && PATH="$r/bin:$PATH" TMPDIR="$st" sh bench/scripts/pair-gate.sh --build-base "$1"); }
  got=$(bb "$A" 2>"$r/err") && bin=$got
  if [ -z "${bin:-}" ] || ! grep -q "^engine base$" "$bin" || ! grep -q "^suite head$" "$bin" || grep -q only-base "$bin" \
    || ! grep -q "^same the head's suite over the base's engine" "$R/bench/target-pair-base/suite.txt"; then
    echo "pair-gate self-test: a moved suite was not the head's over the base's engine" >&2; cat "$r/err" >&2; fails=1
  fi
  # One suite at both: the base's tree as it is.
  echo "engine head, again" > "$R/src/lib.rs" && ci engine || exit 2
  B=$(git -C "$R" rev-parse HEAD~1)
  bin=$(bb "$B" 2>"$r/err") && grep -q "^engine head$" "$bin" && grep -q "^suite head$" "$bin" \
    && grep -q "^same the base's suite is the head's" "$R/bench/target-pair-base/suite.txt" \
    || { echo "pair-gate self-test: one suite at both was not the base's tree" >&2; cat "$r/err" >&2; fails=1; }
  # A head's suite that needs the head's engine: the base's own suite,
  # said, and read as two.
  echo "engine head" > "$R/src/lib.rs" && : > "$R/bench/needs-new-engine" && ci needs || exit 2
  bin=$(bb "$A" 2>"$r/err") && grep -q "^engine base$" "$bin" && grep -q "^suite base$" "$bin" \
    && grep -q "^differ the base's own suite" "$R/bench/target-pair-base/suite.txt" \
    && grep -q "does not build over the base's engine" "$r/err" \
    || { echo "pair-gate self-test: a suite that needs the head's engine was not the base's own, said" >&2; cat "$r/err" >&2; fails=1; }
  # The head's engine under that suite, as the tree stands: an edit and a
  # file of it not committed, one deleted, each file's time the copy's, and
  # nothing of the head's suite.
  bh() { (cd "$R" && PATH="$r/bin:$PATH" TMPDIR="$st" CARGO_TARGET_DIR="$r/duet" sh bench/scripts/pair-gate.sh --build-head "$1"); }
  # Written beside and copied over: `sed -i` takes a suffix on macOS.
  sed 's|^{ cat|{ ls ../src; find ../src -newer "$0" -name lib.rs; cat|' "$r/bin/cargo" > "$r/cargo" && cat "$r/cargo" > "$r/bin/cargo" || exit 2
  echo "engine head, edited" > "$R/src/lib.rs" && touch -t 200101010000 "$R/src/lib.rs" && echo y > "$R/src/fresh.rs" && rm "$R/src/gone.rs" || exit 2
  bin=$(bh "$A" 2>"$r/err") && [ "$bin" = "$(cd "$r/duet" && pwd -P)/release/bench" ] \
    && grep -q "^engine head, edited$" "$bin" && grep -q "^suite base$" "$bin" && grep -q "^fresh.rs$" "$bin" \
    && grep -q "^../src/lib.rs$" "$bin" \
    && ! grep -q "gone.rs\|needs-new-engine" "$bin" && [ "$(git -C "$R" worktree list | wc -l)" -eq 1 ] \
    || { echo "pair-gate self-test: the head's engine was not built as it stands under the base's suite" >&2; cat "$r/err" >&2; fails=1; }
  # Nor does the base's suite build over the head's engine: no binary.
  echo "engine head, took it out" > "$R/src/lib.rs" && rm -rf "$r/duet"
  got=$(bh "$A" 2>"$r/err")
  [ $? -eq 2 ] && [ -z "$got" ] && [ ! -e "$r/duet/release/bench" ] \
    || { echo "pair-gate self-test: a base's suite that does not build over the head's engine gave a binary ($got)" >&2; fails=1; }
  # Neither builds: no binary and no word of a suite.
  got=$(FAKE_CARGO_FAIL=1 bb "$A" 2>"$r/err")
  [ $? -eq 2 ] && [ -z "$got" ] && [ ! -e "$R/bench/target-pair-base/suite.txt" ] \
    || { echo "pair-gate self-test: a base that did not build gave a binary ($got)" >&2; fails=1; }
  # A head whose suite has changes not committed is refused.
  echo "suite edited" > "$R/bench/suite.txt"
  got=$(bb "$A" 2>"$r/err")
  [ $? -eq 2 ] && grep -q "has changes not committed" "$r/err" \
    || { echo "pair-gate self-test: a suite not committed was built over the base ($got)" >&2; fails=1; }
  git -C "$R" worktree prune >/dev/null 2>&1
  rm -rf "$r" "$st"
  # A pairing of binaries named says what they carry, or is no verdict.
  # (A binary of its own, since `true` lives in /bin on one platform and
  # /usr/bin on another.)
  nb=$(mktemp -d) || exit 2
  printf '#!/bin/sh\nexit 0\n' > "$nb/bench" && chmod +x "$nb/bench" || exit 2
  got=$(PAIR_OUT=$(mktemp -d) PAIR_BASE_BIN="$nb/bench" PAIR_HEAD_BIN="$nb/bench" PAIR_RUN="--scale quick" sh "$self" BASE 2>&1)
  [ $? -eq 2 ] && echo "$got" | grep -q "no word of whether the two builds carry one suite" \
    || { echo "pair-gate self-test: binaries named with no word of their suites were paired ($got)" >&2; fails=1; }
  rm -rf "$nb"
  [ "$fails" -eq 0 ] || exit 1
  echo "pair-gate self-test: ok"
  exit 0
fi

if [ "${1:-}" = "--red" ]; then
  # The red input: a build that reports its engine arms a tenth slower
  # (feature `liar`, `run::LIAR_SCALE`) against the head fails, worse,
  # with not one of its engine cells within a tenth, and the head against
  # itself passes, at a hundred thousand keys over the point reads. Not
  # over the loads: the p99 of a load's hundred commits there is its second
  # slowest, and the head against itself read it at [0.85, 1.04] after a
  # hundred rounds, a cell no count here resolves.
  cargo build --release --bin bench >/dev/null 2>&1 || { echo "pair-gate red: the head would not build" >&2; exit 2; }
  CARGO_TARGET_DIR="$here/target-liar" cargo build --release --bin bench --features liar >/dev/null 2>&1 \
    || { echo "pair-gate red: the liar would not build" >&2; exit 2; }
  t=$(sh "$here/scripts/target.sh" "$here") || exit 2
  head="$t/release/bench"
  liar="$here/target-liar/release/bench"
  ab=${PAIR_RED_AB:---arms supdb,lmdb --passes read --reps 1}
  PAIR_AB="$ab" PAIR_SIZES=100000 PAIR_OUT="${PAIR_OUT:-pair-gate}/red-liar" PAIR_SUITES=same \
    PAIR_BASE_BIN="$head" PAIR_HEAD_BIN="$liar" sh "$self" red-liar
  st=$?
  if [ "$st" -ne 1 ]; then
    echo "pair-gate red: a head a tenth slower by hand exited $st, not 1 (worse)" >&2
    # A pairing that did not run is told from one that read the liar
    # wrong: both fail (`red_exit`).
    exit "$(red_exit "$st")"
  fi
  d="${PAIR_OUT:-pair-gate}/red-liar"
  # The table read again for its cells, its own exit kept: a read that
  # did not end worse this time printed no table to count in.
  python3 scripts/alternate.py read --suites same "$d/100000-base-first" "$d/100000-head-first" > "$d/read.txt"
  rst=$?
  if [ "$rst" -ne 1 ]; then
    echo "pair-gate red: the liar's table read again exited $rst, not 1" >&2
    exit "$(red_exit "$rst")"
  fi
  passed=$(awk '$1 ~ /^supdb/ && $NF == "within" {n++} END {print n + 0}' "$d/read.txt")
  if [ "$passed" -ne 0 ]; then
    echo "pair-gate red: $passed of the liar's engine cells read within a tenth" >&2
    exit 1
  fi
  PAIR_AB="$ab" PAIR_SIZES=100000 PAIR_OUT="${PAIR_OUT:-pair-gate}/red-self" PAIR_SUITES=same \
    PAIR_BASE_BIN="$head" PAIR_HEAD_BIN="$head" PAIR_ITSELF=1 sh "$self" red-self
  st=$?
  if [ "$st" -ne 0 ]; then
    echo "pair-gate red: the head against itself exited $st, not 0" >&2
    exit "$(red_exit "$st")"
  fi
  echo "pair-gate red: a tenth slower by hand is worse, the head against itself within"
  exit 0
fi

base=${1:-}
[ -n "$base" ] || { echo "usage: pair-gate.sh BASE | --red | --build-base BASE | --self-test" >&2; exit 2; }
# A base that is the head pairs one build with itself and reads green over
# nothing: no verdict. The red input's control names its one binary
# (`PAIR_ITSELF`), and the read holds it to being one.
if [ -z "${PAIR_BASE_BIN:-}" ] && [ "$(git rev-parse --verify --quiet "$base^{commit}")" = "$(git rev-parse HEAD)" ]; then
  echo "pair-gate: the base $base is the head: nothing to pair, and no verdict" >&2
  exit 2
fi
out=${PAIR_OUT:-pair-gate}
mkdir -p "$out" || exit 2
headbin=${PAIR_HEAD_BIN:-}
basebin=${PAIR_BASE_BIN:-}
# A binary named and not there is refused before anything is built.
for b in $headbin $basebin; do
  [ -x "$b" ] || { echo "pair-gate: no binary at $b" >&2; exit 2; }
done
if [ -z "$headbin" ]; then
  cargo build --release --bin bench || exit 2
  t=$(sh "$here/scripts/target.sh" "$here") || exit 2
  headbin="$t/release/bench"
fi
# What the two builds carry, for the read: the base's build says
# (`build_base`); binaries named are said by PAIR_SUITES.
suites=${PAIR_SUITES:-}
if [ -z "$basebin" ]; then
  basebin=$(build_base "$base") || exit 2
  suites=$(sed -n '1s/ .*//p' "$here/target-pair-base/suite.txt")
fi
case "$suites" in
  same | differ) ;;
  *)
    echo "pair-gate: no word of whether the two builds carry one suite ('$suites'): PAIR_SUITES=same|differ for binaries named" >&2
    exit 2
    ;;
esac
for b in "$headbin" "$basebin"; do
  [ -x "$b" ] || { echo "pair-gate: no binary at $b" >&2; exit 2; }
done

sets=""
for s in ${PAIR_SETS:-}; do
  sets="$sets --set $s"
done
# sitting NAME BOUNDED PROCESS...: one sitting in each order, under OUT/NAME.
dirs=""
sitting() {
  name=$1 bounded=$2
  shift 2
  for first in base head; do
    d="$out/$name-$first-first"
    [ "$bounded" = 1 ] && sh scripts/room.sh "$headbin" >&2
    echo "pair-gate: $name, $first first, $(date -u +%T)" >&2
    # shellcheck disable=SC2086
    python3 scripts/alternate.py run "$basebin" "$headbin" "$d" --first "$first" \
      --rounds "${PAIR_ROUNDS:-12}" $sets -- "$@"
    if [ $? -ne 0 ]; then
      echo "pair-gate: the sitting $name, $first first, did not run" >&2
      exit 2
    fi
    dirs="$dirs $d"
  done
}
if [ -n "${PAIR_RUN:-}" ]; then
  bounded=0
  case " $PAIR_RUN " in *" --bound "*) bounded=1 ;; esac
  # shellcheck disable=SC2086
  sitting row "$bounded" run $PAIR_RUN
else
  ab=${PAIR_AB:---arms supdb,lmdb --passes load,read,scan,mixes --reps 1}
  bounded=0
  case " $ab " in *" --bound "*) bounded=1 ;; esac
  for size in ${PAIR_SIZES:-10000 100000}; do
    # shellcheck disable=SC2086
    sitting "$size" "$bounded" ab $ab --size "$size"
  done
fi
itself=""
[ -n "${PAIR_ITSELF:-}" ] && itself="--itself"
# shellcheck disable=SC2086
python3 scripts/alternate.py read --suites "$suites" $itself $dirs
