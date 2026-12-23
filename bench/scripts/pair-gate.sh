#!/bin/sh
# The pairing gate: the suite at HEAD against the suite at BASE, two
# builds alternated a process at a time, two sittings with the order
# flipped, every engine cell read for a loss the rounds can see
# (`scripts/alternate.py`). Called as
# `scripts/check.sh pair`, which decides the base; nothing else defines it.
#
#   sh bench/scripts/pair-gate.sh BASE
#   sh bench/scripts/pair-gate.sh --red     # the gate held to its red input
#   sh bench/scripts/pair-gate.sh --suite BASE        # the one suite both builds run
#   sh bench/scripts/pair-gate.sh --build-base BASE [SUITE]  # BASE's binary, its path printed
#   sh bench/scripts/pair-gate.sh --build-head BASE TARGET   # the head's engine under BASE's suite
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
#               read holds the comparators to it. Builds made here say
#               (`one_suite`), and this is not read
#   PAIR_CARGO  cargo's options for the builds made here (scripts/duet.sh)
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
# What the engine is built from, in the repository's root, and the suite, here.
ENGINE="src Cargo.toml Cargo.lock rust-toolchain.toml"
SUITE=".cargo Cargo.lock Cargo.toml build.rs shim src vendor"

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

# tree_at NAME: where the tree of a build goes, `base` or `head`, outside
# the head's tree; its path on stdout, or said why not and 2.
tree_at() {
  top=$(cd "$(git rev-parse --show-toplevel)" && pwd -P) || return 2
  tmp=$(cd "${TMPDIR:-/tmp}" && pwd -P) || { echo "pair-gate: no temp directory at ${TMPDIR:-/tmp}" >&2; return 2; }
  wt="$tmp/supdb-pair-$1-$(id -u)/tree"
  if ! clear_of "$top" "$wt"; then
    echo "pair-gate: the $1's tree at $wt would lie under the head's tree ($top), and be built with the head's cargo configuration; name a TMPDIR outside it" >&2
    return 2
  fi
  echo "$wt"
}

# one_suite BASE: the suite both builds run, on stdout, and why on stderr. A
# pass is timed by the suite around it, so two builds under two suites differ
# in more than the engine: what one suite did around a load, outside the
# clock, read as a load thirteen in a hundred slower, over one engine.
#
#   head     the head's, its committed `bench/` over the base's engine, so
#            that what the change measures anew is measured
#   base     the base's, over the head's engine as its tree stands, where the
#            head's does not compile over the base's: it calls what only the
#            head's engine has
#   neither  each compiles over its own engine alone, so there is no one suite
#
# A head with changes not committed to what the suite is built from is
# refused: its suite is then no commit's, and cannot be built twice.
one_suite() {
  b=$(git rev-parse --verify --quiet "$1^{commit}") || { echo "pair-gate: no commit at $1" >&2; return 2; }
  # shellcheck disable=SC2086
  if [ -n "$(git status --porcelain --untracked-files=no -- $SUITE)" ]; then
    echo "pair-gate: the head's suite has changes not committed: it is no commit's, and cannot be built over the base's engine" >&2
    return 2
  fi
  if [ "$(git rev-parse "$b:bench")" = "$(git rev-parse HEAD:bench)" ]; then
    echo "pair-gate: one suite at both, bench/ one tree" >&2
    echo head
    return 0
  fi
  wt=$(tree_at base) || return 2
  tree "$wt" "$b" HEAD || return 2
  if said=$(suite_cargo check "$wt" "$here/target-pair-base" 2>&1); then
    which=head
    echo "pair-gate: both builds run the head's suite" >&2
  else
    tree "$wt" HEAD "$b" || return 2
    if suite_cargo check "$wt" "$here/target-pair-base" >/dev/null 2>&1; then
      which=base
      echo "pair-gate: both builds run the base's suite, since the head's does not compile over the base's engine:" >&2
    else
      which=neither
      echo "pair-gate: neither suite compiles over the other's engine, the head's over the base's for this:" >&2
    fi
    echo "$said" | grep '^error' | head -5 >&2
  fi
  untree "$wt"
  echo "$which"
}

# build_base BASE [SUITE]: BASE's engine under the one suite, `one_suite`'s
# answer where SUITE is not given, or under its own where there is none. Built
# in a tree of its own outside the head's (`tree_at`) with a target
# of its own (CLAUDE.md), the head's tree and target untouched; the binary's
# path on stdout. One definition, the duet's as well (scripts/duet.sh).
build_base() {
  b=$(git rev-parse --verify --quiet "$1^{commit}") || { echo "pair-gate: no commit at $1" >&2; return 2; }
  of=${2:-}
  [ -n "$of" ] || of=$(one_suite "$1") || return 2
  case "$of" in
    head) under=HEAD ;;
    base | neither) under=$b ;;
    *) echo "pair-gate: no suite is called '$of'" >&2; return 2 ;;
  esac
  wt=$(tree_at base) || return 2
  tree "$wt" "$b" "$under" && suite_cargo build "$wt" "$here/target-pair-base" >&2 || return 2
  untree "$wt"
  echo "$here/target-pair-base/release/bench"
}

# build_head BASE TARGET: the head's engine as its tree stands under BASE's
# suite, for where that is the one suite (`one_suite`); the binary's path on
# stdout. In a tree of its own, as the base's is.
build_head() {
  b=$(git rev-parse --verify --quiet "$1^{commit}") || { echo "pair-gate: no commit at $1" >&2; return 2; }
  wt=$(tree_at head) || return 2
  mkdir -p "$2" && into=$(cd "$2" && pwd -P) || return 2
  tree "$wt" HEAD "$b" && suite_cargo build "$wt" "$into" >&2 || return 2
  untree "$wt"
  echo "$into/release/bench"
}

# tree WT AT FROM: a tree in WT at the commit AT, its `bench/` the commit
# FROM's. At `HEAD` its engine is the head's as the tree here stands, what is
# not committed with it. FASTER's sources are fetched, not committed: a build
# needs them where this tree has them.
#
# It is a repository of its own that borrows this one's objects, and no
# worktree of it: two builds make their trees at once (scripts/duet.sh), and
# two `git worktree` commands at once in one repository fail, each reading
# the entry the other is part way through writing or taking away. Nothing here
# writes into this repository.
tree() {
  untree "$1"
  of_engine=$(git rev-parse "$2^{commit}") && of_suite=$(git rev-parse "$3^{commit}") \
    && objects=$(cd "$(git rev-parse --git-common-dir)/objects" && pwd -P) || return 2
  # git answers 0 to a checkout that found no object for a file and left it
  # out, so the tree is held to its index as well.
  words=$({ mkdir -p "$1" && git init -q "$1" && echo "$objects" > "$1/.git/objects/info/alternates" \
    && git -C "$1" checkout -q --detach "$of_engine" \
    && { [ "$of_engine" = "$of_suite" ] \
      || { git -C "$1" rm -r -q --cached bench && rm -rf "$1/bench" && git -C "$1" checkout "$of_suite" -- bench; }; } \
    && git -C "$1" diff --quiet; } 2>&1) || {
    echo "$words" | head -5 >&2
    echo "pair-gate: no whole tree at $2 with the bench/ of $3; a clone made with --filter lacks files of it, which git fetch --refetch --no-filter brings" >&2
    return 2
  }
  if [ "$2" = HEAD ]; then
    top=$(git rev-parse --show-toplevel) || return 2
    for f in $ENGINE; do
      [ -e "$top/$f" ] || continue
      rm -rf "${1:?}/$f" && cp -R "$top/$f" "$1/$f" \
        || { echo "pair-gate: the engine as it stands would not go into $1" >&2; return 2; }
    done
  fi
  if [ -d vendor/faster/src ]; then
    cp -r vendor/faster/src vendor/faster/COMMIT vendor/faster/LICENSE "$1/bench/vendor/faster/" 2>/dev/null
  fi
  return 0
}

# untree WT: that tree gone, whatever a run before left of it.
untree() {
  rm -rf "$(dirname "${1:?}")"
}

# suite_cargo build|check WT TARGET: the suite in WT, into TARGET, with
# PAIR_CARGO's options where it is set. A check's words are read, so they
# are in no colour.
suite_cargo() {
  plain=""
  [ "$1" = check ] && plain="--color never"
  # shellcheck disable=SC2086
  (cd "$2/bench" && CARGO_TARGET_DIR="$3" cargo "$1" --release $plain ${PAIR_CARGO:-} --bin bench)
}

case "${1:-}" in
  --suite | --build-base | --build-head)
    [ -n "${2:-}" ] && { [ "$1" != --build-head ] || [ -n "${3:-}" ]; } || {
      echo "usage: pair-gate.sh --suite BASE | --build-base BASE [SUITE] | --build-head BASE TARGET" >&2
      exit 2
    }
    case "$1" in
      --suite) one_suite "$2" ;;
      --build-base) build_base "$2" "${3:-}" ;;
      --build-head) build_head "$2" "$3" ;;
    esac
    exit $?
    ;;
esac

if [ "${1:-}" = "--self-test" ]; then
  # The base's tree lies outside the head's tree, and the check that
  # says so fires: a place under the tree is refused, the tree itself is,
  # a sibling whose name the tree's begins is not, and the place the
  # build takes is clear.
  fails=0
  top=$(cd "$(git rev-parse --show-toplevel)" && pwd -P) || exit 2
  clear_of "$top" "$here/target-pair-base" && { echo "pair-gate self-test: a tree under the head's bench/ read clear" >&2; fails=1; }
  clear_of "$top" "$top" && { echo "pair-gate self-test: the head's tree read clear of itself" >&2; fails=1; }
  clear_of "$top" "$top-base/tree" || { echo "pair-gate self-test: a sibling of the head's tree was refused" >&2; fails=1; }
  wt=$(tree_at base) || { echo "pair-gate self-test: no place for the base's tree" >&2; exit 1; }
  clear_of "$top" "$wt" || { echo "pair-gate self-test: the base's tree at $wt is under the head's tree" >&2; fails=1; }
  got=$(TMPDIR="$here" tree_at base 2>&1)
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
  # Both builds run one suite: the head's where it compiles over the base's
  # engine, the base's over the head's engine as it stands where it does not,
  # and where neither does, that is said and the base has its own. A build
  # of nothing is no binary, and a head whose suite is no commit's is
  # refused. Over a scratch repository and a stand-in for cargo whose binary
  # is the engine and the suite it was built from.
  r=$(mktemp -d) && st=$(mktemp -d) || exit 2
  R="$r/repo"
  mkdir -p "$R/src" "$R/bench/scripts" "$R/bench/src" "$r/bin" || exit 2
  cat > "$r/bin/cargo" <<'CARGO'
#!/bin/sh
[ -n "${FAKE_CARGO_FAIL:-}" ] && exit 101
for of in base head; do
  [ -e "needs-$of" ] && ! grep -q "engine $of" ../src/lib.rs && { echo "error: no such API" >&2; exit 101; }
done
[ "$1" = check ] && exit 0
mkdir -p "$CARGO_TARGET_DIR/release" || exit 1
{ cat ../src/lib.rs src/suite.txt; ls; } > "$CARGO_TARGET_DIR/release/bench"
CARGO
  chmod +x "$r/bin/cargo" || exit 2
  ci() { git -C "$R" add -A && git -C "$R" -c user.name=r -c user.email=r@r -c commit.gpgsign=false commit -q -m "$1"; }
  git init -q "$R" || exit 2
  # The gate's own copy and its target are no part of either suite.
  printf 'bench/scripts/\nbench/target-pair-base/\n' > "$R/.gitignore"
  cp "$self" "$R/bench/scripts/pair-gate.sh" || exit 2
  gate() { (cd "$R" && PATH="$r/bin:$PATH" TMPDIR="$st" sh bench/scripts/pair-gate.sh "$@" 2>"$r/err"); }
  # built NAME BINARY ENGINE SUITE: that binary is of that engine and suite.
  built() {
    [ -n "$2" ] && grep -qx "engine $3" "$2" && grep -qx "suite $4" "$2" && return 0
    echo "pair-gate self-test: $1 was not the $3 engine's under the $4 suite" >&2
    cat "$r/err" >&2
    fails=1
  }
  # said NAME SUITE BASE: the suite both builds of the head and BASE run.
  said() {
    got=$(gate --suite "$3")
    [ "$got" = "$2" ] && return 0
    echo "pair-gate self-test: $1: both builds were to run '$2' and not '$got'" >&2
    cat "$r/err" >&2
    fails=1
  }
  echo "engine base" > "$R/src/lib.rs" && echo "suite base" > "$R/bench/src/suite.txt" && : > "$R/bench/only-base" && ci base || exit 2
  A=$(git -C "$R" rev-parse HEAD)
  echo "engine head" > "$R/src/lib.rs" && echo "suite head" > "$R/bench/src/suite.txt" && rm "$R/bench/only-base" && ci head || exit 2
  said "a moved suite" head "$A"
  bin=$(gate --build-base "$A")
  built "a moved suite's base" "$bin" base head
  grep -q only-base "$bin" && { echo "pair-gate self-test: a file only the base's suite has was built with the head's" >&2; fails=1; }
  # One suite at both: the base's tree as it is.
  B=$(git -C "$R" rev-parse HEAD)
  echo "engine moved" > "$R/src/lib.rs" && ci engine || exit 2
  said "one suite at both" head "$B"
  built "one suite's base" "$(gate --build-base "$B")" head head
  # A suite that calls what only the head's engine has, that engine as it
  # stands and not as it was committed.
  echo "engine head" > "$R/src/lib.rs" && : > "$R/bench/needs-head" && ci needs || exit 2
  said "a suite that needs the head's engine" base "$A"
  grep -q "error: no such API" "$r/err" || { echo "pair-gate self-test: why the head's suite did not compile was not said" >&2; fails=1; }
  built "its base" "$(gate --build-base "$A")" base base
  echo "engine edited" > "$R/src/lib.rs"
  built "its head" "$(gate --build-head "$A" "$r/head")" edited base
  echo "engine head" > "$R/src/lib.rs"
  # A base whose suite calls what the head's engine no longer has, too.
  rm "$R/bench/needs-head" && : > "$R/bench/needs-base" && echo "engine base" > "$R/src/lib.rs" && echo "suite old" > "$R/bench/src/suite.txt" && ci old || exit 2
  O=$(git -C "$R" rev-parse HEAD)
  rm "$R/bench/needs-base" && : > "$R/bench/needs-head" && echo "engine head" > "$R/src/lib.rs" && echo "suite head" > "$R/bench/src/suite.txt" && ci both || exit 2
  said "two suites that each need their own engine" neither "$O"
  built "their base" "$(gate --build-base "$O")" base old
  # Nothing builds: no binary.
  got=$(FAKE_CARGO_FAIL=1 gate --build-base "$A")
  [ $? -eq 2 ] && [ -z "$got" ] \
    || { echo "pair-gate self-test: a base that did not build gave a binary ($got)" >&2; fails=1; }
  # A head whose suite has changes not committed is refused, whether or not
  # the commits' suites are one, and one whose notes have is not.
  for of in "$A" "$(git -C "$R" rev-parse HEAD)"; do
    echo "suite edited" > "$R/bench/src/suite.txt"
    got=$(gate --suite "$of")
    [ $? -eq 2 ] && [ -z "$got" ] && grep -q "has changes not committed" "$r/err" \
      || { echo "pair-gate self-test: a suite not committed was taken for the head's ($got)" >&2; fails=1; }
  done
  git -C "$R" checkout -q -- bench && echo "a note" >> "$R/bench/needs-head"
  said "notes not committed" base "$A"
  # Two builds at once, as a duet makes them: neither meets the other in the
  # repository, whose files they leave as they were. The git in front of the
  # real one refuses a worktree command begun while another runs, which real
  # ones lose to each other now and then.
  held() { find "$R/.git" -type f -exec cksum {} + | sort; }
  cat > "$r/bin/git" <<'GIT'
#!/bin/sh
real=$(PATH=${PATH#*:} command -v git)
case " $* " in
  *" worktree "*)
    mkdir "$ONE" 2>/dev/null || { echo "git: two worktree commands at once" | tee -a "$ONE.met" >&2; exit 128; }
    sleep 1
    "$real" "$@"
    st=$?
    rmdir "$ONE"
    exit $st
    ;;
esac
exec "$real" "$@"
GIT
  chmod +x "$r/bin/git" || exit 2
  was=$(held)
  ONE="$r/one"
  export ONE
  (gate --build-base "$A" base > "$r/base.at"; cp "$r/err" "$r/base.err") &
  beside=$!
  (cd "$R" && PATH="$r/bin:$PATH" TMPDIR="$st" sh bench/scripts/pair-gate.sh --build-head "$A" "$r/beside" > "$r/head.at" 2>"$r/head.err")
  wait "$beside"
  built "the base beside the head" "$(cat "$r/base.at")" base base
  built "the head beside the base" "$(cat "$r/head.at")" head base
  [ ! -e "$ONE.met" ] || { echo "pair-gate self-test: two builds at once met in the repository" >&2; cat "$r/head.err" >&2; fails=1; }
  [ "$(held)" = "$was" ] || { echo "pair-gate self-test: a build wrote into the repository" >&2; fails=1; }
  # What git says of a tree it does not make is printed.
  real=$(command -v git)
  printf '#!/bin/sh\ncase " $* " in *" checkout "* | *" worktree "*) echo "git: its reason" >&2; exit 128 ;; esac\nexec "%s" "$@"\n' \
    "$real" > "$r/bin/git"
  got=$(gate --build-base "$A" base)
  [ $? -eq 2 ] && [ -z "$got" ] && grep -q "git: its reason" "$r/err" && grep -q "no .*tree at" "$r/err" \
    || { echo "pair-gate self-test: why git made no tree was not said ($got)" >&2; fails=1; }
  # A checkout that left files out and answered 0 is no tree, whichever of
  # the two it was.
  for left in src/lib.rs bench/src/suite.txt; do
    printf '#!/bin/sh\n"%s" "$@"\nst=$?\ncase " $* " in *" checkout "*) rm -f "$2/%s" ;; esac\nexit $st\n' \
      "$real" "$left" > "$r/bin/git"
    got=$(gate --build-base "$A" head)
    [ $? -eq 2 ] && [ -z "$got" ] && grep -q "no whole tree at" "$r/err" \
      || { echo "pair-gate self-test: a tree without its $left was built ($got)" >&2; fails=1; }
  done
  rm "$r/bin/git"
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
# What the two builds carry, for the read: `one_suite` says, where the base is
# built here, and PAIR_SUITES of binaries named. A head's binary named carries
# the head's own suite, so where the one suite is the base's there is none.
suites=${PAIR_SUITES:-}
which=""
if [ -z "$basebin" ]; then
  which=$(one_suite "$base") || exit 2
  [ -z "$headbin" ] || [ "$which" != base ] || which=neither
  suites=same
  [ "$which" != neither ] || suites=differ
fi
if [ -z "$headbin" ] && [ "$which" = base ]; then
  # Moved aside, since the base is built into the same target.
  headbin="$here/target-pair-base/head"
  mv -f "$(build_head "$base" "$here/target-pair-base")" "$headbin" || exit 2
elif [ -z "$headbin" ]; then
  cargo build --release --bin bench || exit 2
  t=$(sh "$here/scripts/target.sh" "$here") || exit 2
  headbin="$t/release/bench"
fi
[ -n "$basebin" ] || basebin=$(build_base "$base" "$which") || exit 2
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
