#!/bin/sh
# What a store in the clear pays an operation, counted by function: the
# bench probes built at BASE and at this tree, each run under callgrind
# with the toggle CLAUDE.md names, and every function's own instructions
# printed side by side (scripts/cost-diff.py). The probes' sources and the
# suite's build definition (bench/.cargo/config.toml) are the head's in both
# builds, so the two differ in the engine alone.
#
# Both sides are built in one directory, /tmp/supdb-cost/src, into one
# target, /tmp/supdb-cost/t, one after the other: a worktree of BASE there,
# built, its probes copied out to /tmp/supdb-cost/bin/base; then the head's
# tree synced over it -- each file that differs written, each file of
# BASE's the head lacks removed, .git and the targets left alone -- built
# again, its probes copied out to /tmp/supdb-cost/bin/head; and each side
# counted from its copies, with its stores under /tmp/supdb-cost too. Built
# at two paths, the two sides differed in more than the engine: the path is
# in every crate's metadata hash and in the paths the binaries carry, so
# their layout moved with it. Counted against itself from two checkouts,
# b3a043dc read libc's compare in scan_s at 19 instructions a scan on one
# side and 23 on the other. Built at one path under COST_DIR, the layout
# still followed COST_DIR, and with the path padded to one length the two
# builds' segments were still sixteen bytes apart, since the crate's hash,
# and with it how its code is cut and laid out, follows what the path says
# and not only its length; the target's path is in the binaries as well
# (bench/src/env.rs includes a file the build writes). So the paths are
# fixed: one tree builds to one layout on any machine and for anyone who
# counts it.
#
# Every probe runs under SUPDB_IDLE_SLEEP=off, on both sides: a store's
# threads then poll at their floors and never sleep without a deadline, as
# the base's always did. A sleep, and the read or commit that wakes it --
# one wake a sleep, 94 instructions in the point read's probe, a sleep at
# most every second quiet look -- fell inside a probe's toggle or outside
# it by the wall clock against valgrind's, so one tree counted twice moved
# (cost-red's step S). And its forms' looks at the memory, one a tenth of a
# second at most, are made at every ask, which the work alone sets. The suite
# reads the switch and opens its stores with
# `Options::idle_sleep` off, and under it each probe prints
# `supdb-idle off=1 sleeps=0` on stderr at its end (an engine from before
# the option read the switch itself and printed it at each store's close),
# which the run holds every head probe to (`run`).
#
# And under SUPDB_MEMORY_BUDGET, on both sides: every store a probe opens is
# sized by eight gibibytes stated (`Options::memory_budget`) and reads nothing
# of the platform's memory. Read, the room a store has follows what else the
# machine holds, and with it which buffers are kept and which forms are made,
# so a function nobody changed gained by the count's neighbours. No probe is
# there to count the platform's reading.
#
# The probes carry no RELRO segment: each is linked with -z norelro, on
# both sides alike. valgrind 3.22 reads no symbols of a binary lld laid out
# with its data segment beginning on the page where its RELRO segment ends,
# two writable segments back to back: the toggle never fires and the probe
# reads empty. lld pads RELRO's end to a page and places the data segment
# at that page plus RELRO's file offset within a page, so a tree lands
# there wherever RELRO's bytes end on a page in the file: shared_copy at
# 78c8d59d, where valgrind read the other eight probes. (scan_at_probe's
# loss, at one checkout's path, was recorded as its RELRO ending on a page,
# which every probe's does, so its layout is not known.) Without RELRO the
# writable data is one segment, and
# there is no such boundary for a layout to land on. The probes are
# measured and never shipped, and the flag reaches the link alone, not the
# code (`build`). scripts/cost-red.sh's step R builds the layout on
# purpose and holds it to reading no symbols without the flag and counting
# with it. One count at a time holds them,
# by a lock (/tmp/supdb-cost/lock) a second count is refused at; the target
# is kept from one count to the next, so RocksDB is built once, and
# `rm -rf /tmp/supdb-cost` takes it back.
#
#   sh scripts/cost.sh BASE [probe ...]
#   sh scripts/cost.sh --probe-link   (the flag the probes are linked with)
#   sh scripts/cost.sh --counted OUT TOGGLE BINARY [argument ...]
#       (one probe's run as the count makes it, for scripts/cost-red.sh)
#
# A head whose library has the `cipher` feature is counted a third time,
# its probes built with it (side `cipher`): a store in the clear pays
# nothing for a cipher it is built with, so each probe's whole operation --
# every instruction its toggle collected, or the program's where it has
# none -- is held to the head built without it, red past a hundredth of
# the operation (`== whole` lines).
#
# Exits 1 where a hot function gains past its slack on any probe, where the
# head built with the cipher costs a probe's whole operation more than a
# hundredth over the head built without it, or where
# a probe's toggle collected nothing, or valgrind read no symbols of a
# probe's binary (said so by name: it can name none of the binary's
# functions, so a toggle collects nothing and no hot line matches); 2 where
# BASE names no commit, a build or a probe failed, the suite's code a
# toggle counts differs between the two sides, the base's stores could not be
# given a stated memory, the page cache could not be dropped before a run
# that asks it, a store's threads were let sleep or no line says that they
# were not, or a load's count follows the segment writer's helper thread
# where it must not, or names none where it must. The verdict line is the last
# line: `cost: green` or `cost: RED`.
# What is hot and its slack are scripts/cost-diff.py's, the one definition:
# in a probe with a toggle, every function built from source that the
# toggle collected, held to a few instructions over the whole run, and
# libc's and the allocator's to a share of their own count; in a probe with
# none, every function of the engine, the suite and the probe, held to a
# hundredth of an instruction an operation; in both, every line of
# scripts/cost-hot.txt; a function a `~` line of that list names, to the
# bound the line gives it; and one a `+` line the base's list has not names,
# past the gain it declares. A function an `@` line names is held in the
# probes with a toggle alone, and in none of the probes the line names.
#
# The environment, all of it that the script reads:
#   COST_DIR     the working directory (default $TMPDIR/supdb-cost-PID),
#                emptied at the start, where the outputs stay
#                ($COST_DIR/out)
#   COST_HEAD    the tree counted as the head (default this one), read and
#                never written: its files as git lists them, tracked and
#                untracked but not ignored, or every file but .git and the
#                targets where it is no git work tree. A copy of this tree
#                with an edit is how scripts/cost-red.sh makes its red input
# COST_TARGET, COST_BASE_TARGET and COST_HEAD_TARGET, the targets of the
# layouts before this one, are refused: the target's path is in the
# binaries, so it is fixed with the build directory's.
#
# What a count still takes of the machine is the page cache: which pages of
# a store's files are resident, which its forms ask of the kernel. Each
# probe's run starts with it dropped where /proc/sys/vm/drop_caches is
# writable, as bench/scripts/room.sh drops it; where it is not, the count says
# so and each side meets the cache as the box leaves it. The drop is the whole
# machine's, so nothing else may run beside a count: no other check.sh, cargo
# test or test binary, since a zpages test that reads what the cache holds
# fails under a count's drops. The counts of the store's own clock-driven
# work move with the machine's load as well (scripts/cost-hot.txt).
set -eu
# The probes' link (the header says why), and the red step's way to read it.
PROBE_LINK=-Wl,-z,norelro
if [ "${1:-}" = --probe-link ]; then
    echo "$PROBE_LINK"
    exit 0
fi
# The build's paths, fixed (the header says why).
BUILD=/tmp/supdb-cost
SRC=$BUILD/src
T=$BUILD/t
BIN=$BUILD/bin
# One probe's run under callgrind, the one way a side is counted: OUT.out the
# counts, OUT.stdout and OUT.vg what the probe and valgrind said. Every run of
# either side has one environment, named here whole, one working directory and
# one path of its binary and of its store, all under $RUN. Its strings lie at
# the top of the stack and in the heap ahead of the store's own, so another
# shell's variables or a longer path move where the store's arrays fall, and
# with them the allocator's instructions and libc's.
RUN=$BUILD/run
counted() { # out (absolute) toggle binary [argument ...]
    c_out=$1 c_tog=$2 c_bin=$3
    shift 3
    rm -rf "$RUN"
    mkdir -p "$RUN/tmp"
    ln "$c_bin" "$RUN/probe"
    c_vg=$(command -v valgrind)
    if [ -n "$c_tog" ]; then
        set -- --collect-atstart=no "--toggle-collect=$c_tog" "$RUN/probe" "$@"
    else
        set -- "$RUN/probe" "$@"
    fi
    # `-v` for valgrind's line that it read the binary's symbols, and
    # nothing of the program's: valgrind's own messages go to the .vg file.
    # Every seed the head's stores draw pinned, so that each count walks
    # the same index (Options::hash_seed); a base from before seeds reads
    # no such variable.
    c_st=0
    (cd "$RUN" && env -i PATH=/usr/bin:/bin TMPDIR="$RUN/tmp" \
        SUPDB_IDLE_SLEEP=off SUPDB_HASH_SEED=1,2 SUPDB_MEMORY_BUDGET=8589934592 \
        "$c_vg" -v --tool=callgrind --callgrind-out-file="$c_out.out" "$@") >"$c_out.stdout" 2>"$c_out.vg" || c_st=$?
    rm -rf "$RUN"
    return "$c_st"
}
if [ "${1:-}" = --counted ]; then
    shift
    counted "$@"
    exit
fi
BASE=${1:?usage: cost.sh BASE [probe ...]}
shift
ROOT=$(git rev-parse --show-toplevel)
HEAD_TREE=${COST_HEAD:-$ROOT}
W=${COST_DIR:-${TMPDIR:-/tmp}/supdb-cost-$$}
if [ -n "${COST_TARGET:-}${COST_BASE_TARGET:-}${COST_HEAD_TARGET:-}" ]; then
    echo "cost: COST_TARGET, COST_BASE_TARGET and COST_HEAD_TARGET are gone: both sides build in $T, at a fixed path, since a target's path is in the binaries; nothing built"
    exit 2
fi
PROBES=${*:-read read_z read_s scan scan_long scan_z scan_long_z scan_zc scan_long_zc scan_s scan_long_s load_durable load_buffered commit_durable commit_buffered work merge land land_many seal scan_at shared_read shared_read_mixed shared_update shared_update_mixed shared_rmw shared_rmw_resized shared_rmw_appended shared_read_scanned}
WHOLE=0
[ $# -ne 0 ] || WHOLE=1
GET='<supdb_bench::engines::Supdb as supdb_bench::engines::Engine>::get'
SCAN='supdb_bench::engines::supdb_range'
# The keys of a buffered store counted, in the load and in the commits: `probe`
# says why so few, and `run` refuses a size at which the load meets the device.
BUFFERED=10000
WB='<supdb_bench::engines::Supdb as supdb_bench::engines::Engine>::write_batch'
probe() { # name -> "ops|toggle|binary|args"; the toggle one argument, spaces and all
    case $1 in
    read) echo "200000|$GET|read_only|supdb 100000 1 n-none" ;;
    read_z) echo "200000|$GET|read_only|supdb-nocachezpages 100000 1 n-none" ;;
    read_s) echo "200000|$GET|read_only|supdb-nocachezstride 100000 1 n-none" ;;
    scan) echo "1000|$SCAN|lag0_probe|supdb 100000 1" ;;
    scan_long) echo "1000|$SCAN|lag0_probe|supdb 100000 1 2000" ;;
    scan_z) echo "1000|$SCAN|lag0_probe|supdb-nocachezpages 100000 1" ;;
    scan_long_z) echo "1000|$SCAN|lag0_probe|supdb-nocachezpages 100000 1 2000" ;;
    # The compact form's scans under the block cache, the engine's own
    # shape once a store is past memory.
    scan_zc) echo "1000|$SCAN|lag0_probe|supdb-cache64tofitzpages 100000 1" ;;
    scan_long_zc) echo "1000|$SCAN|lag0_probe|supdb-cache64tofitzpages 100000 1 2000" ;;
    scan_s) echo "1000|$SCAN|lag0_probe|supdb-nocachezstride 100000 1" ;;
    scan_long_s) echo "1000|$SCAN|lag0_probe|supdb-nocachezstride 100000 1 2000" ;;
    load_durable) echo "100000||load_only|supdb 100000 1" ;;
    # A run whose commits are not synced is synced by the writer's helper
    # thread, which starts once so much of its file is written: 8 MiB
    # (`SegmentOptions::sync_ahead`), or two of the run's table's 2 MiB blocks
    # where the table gives each up behind its writeback. A block leaves
    # memory once the device has it, so past that the device says at which
    # commit each goes, which block the next takes and which records are read
    # from the file, and one tree counted against itself is red. So a store of
    # the buffered arm's takes `BUFFERED` keys, whose file stays under the
    # lower of the two to its close, and `run` refuses a count in which the
    # helper started. The load is of six such stores, for its slack; the
    # commits' is of one, whose count is the same to the instruction, where a
    # second store meets the heap the first one left. The durable arm syncs
    # every commit itself, and counts the blocks' leaving.
    load_buffered) echo "$((6 * BUFFERED))||load_only|supdb-ingest $BUFFERED 6" ;;
    commit_durable) echo "100000|$WB|load_only|supdb 100000 1" ;;
    commit_buffered) echo "$BUFFERED|$WB|load_only|supdb-ingest $BUFFERED 1" ;;
    work) echo "300000||work_probe|100000 whole" ;;
    # Two probes of keys behind a namespace of forty-eight bytes, whose
    # partitions' names carry fences past what a directory takes: the point
    # reads and counts of a settled store of them (`work_probe::reads`),
    # and the suite's round on the writer's thread with a store of them
    # opened beside it first, so that every call through the door is made
    # in a process that has met a long name (`vault::LONG_NAMES`,
    # `work_probe::round`). Each store of long keys is cut whole at its
    # first partitioning (`cut`), and each probe counts under a toggle,
    # since what the store's threads do around them follows the clock: of
    # the whole process, two counts of one build read 12 instructions an
    # operation apart. Named, never in the default set: a base from before
    # fences past sixteen bytes (#79) holds such keys in one partition and
    # makes no such names, so a count against it prices that change and
    # not the one counted, and they are counted against a base that cuts
    # such keys (`sh scripts/cost.sh a54478a work_long work_beside`).
    work_long) echo "150000|work_probe::reads|work_probe|100000 cut long" ;;
    work_beside) echo "300000|work_probe::round|work_probe|100000 whole beside" ;;
    merge) echo "200000||merge_walk|100000 4 1" ;;
    land) echo "100000|land_probe::rounds|land_probe|50000 8 4" ;;
    land_many) echo "25000|land_probe::rounds|land_probe|25000 4 4 8192" ;;
    seal) echo "100000|seal_probe::seal|seal_probe|25000 4" ;;
    scan_at) echo "1000|scan_at_probe::scans|scan_at_probe|100000 1000 100" ;;
    # A shared table's point read, which copies the value out under the
    # record's lock, and a handle's put over a value of its length, which
    # overwrites it in place under the lock (bench/examples/shared_copy.rs):
    # the suite's shape, sixteen-byte keys and hundred-byte values, and the
    # mixed one, values of 1 to 256 bytes at every alignment. A phase a
    # probe, each under the toggle on its own function, so that what the
    # two share (the pin, the hash, the record's search) is read in each.
    shared_read) echo "20000|shared_copy::reads|shared_copy|20000 fixed random wide 1" ;;
    shared_read_mixed) echo "20000|shared_copy::reads|shared_copy|20000 mixed random wide 1" ;;
    shared_update) echo "20000|shared_copy::updates|shared_copy|20000 fixed random wide 1" ;;
    shared_update_mixed) echo "20000|shared_copy::updates|shared_copy|20000 mixed random wide 1" ;;
    # A handle's read-modify-write of a key the shared table holds whole,
    # its closure run once the put is made, each kind a phase
    # of the same example and a probe: over a value of the length the key
    # holds, overwritten where it lies (MemTable::lean_overwrite); over one
    # of another length, which reads the key's one value and lays its own
    # down (MemTable::rmw_shared); and over keys appended to, a key's first
    # reading two values by the loop. The example holds each phase to its
    # path by the table's count of overwrites in place.
    shared_rmw) echo "20000|shared_copy::rmws|shared_copy|20000 fixed random wide 1" ;;
    shared_rmw_resized) echo "20000|shared_copy::rmws_resized|shared_copy|20000 fixed random wide 1" ;;
    shared_rmw_appended) echo "20000|shared_copy::rmws_appended|shared_copy|20000 fixed random wide 1" ;;
    # A handle's point read once it has scanned and keeps its list of the
    # unsealed keys, which its reads' ends look at (Reader::lists_stand).
    shared_read_scanned) echo "20000|shared_copy::reads_scanned|shared_copy|20000 fixed random wide 1" ;;
    *) echo "cost: no probe $1" >&2; return 2 ;;
    esac
}
# Every probe named before anything is built, and the binaries they run.
EX=""
for p in $PROBES; do
    spec=$(probe "$p") || exit 2
    bin=$(echo "$spec" | cut -d'|' -f3)
    case " $EX " in *" $bin "*) ;; *) EX="$EX $bin" ;; esac
done
if ! git -C "$ROOT" rev-parse --verify --quiet "$BASE^{commit}" >/dev/null; then
    echo "cost: BASE '$BASE' names no commit of this repository; nothing built"
    exit 2
fi
mkdir -p "$T" || { echo "cost: cannot make $T"; exit 2; }
# One count at a time on the build's fixed paths: a second is refused, and
# the lock goes with this process.
exec 9>"$BUILD/lock"
if ! flock -n 9; then
    echo "cost: another count holds $BUILD/lock; nothing built"
    exit 2
fi
rm -rf "$W"
mkdir -p "$W/out" || { echo "cost: cannot make $W/out"; exit 2; }
# Absolute, since the builds and the listings run from the build directory.
W=$(cd "$W" && pwd -P)
cleanup() {
    git -C "$ROOT" worktree remove --force "$SRC" 2>/dev/null || true
    rm -rf "$SRC" "$BIN" "$RUN"
}
# What a count killed before its end left on the fixed paths, its worktree
# among them.
cleanup
trap cleanup EXIT
# What a log says of its failure, since a hosted machine's files go with it.
said() {
    python3 "$ROOT/scripts/said.py" "$1"
}
if ! git -C "$ROOT" worktree add -f --detach "$SRC" "$BASE" >"$W/out/worktree.log" 2>&1; then
    echo "cost: the worktree of BASE '$BASE' could not be made; see $W/out/worktree.log"
    said "$W/out/worktree.log"
    exit 2
fi
# The suite's code a toggle counts through, the same text on both sides: a
# probe's toggle names the suite's function (`supdb_get`, `supdb_range`), the
# engine's read is inlined into it, and the suite's sources are each side's
# own -- only the probes' are copied, since the base's engine cannot build
# the head's suite -- so a step the head's suite took out would net a cost
# the head's engine put in. Compared, not copied, and checked only where a
# probe that counts through them runs.
SUITE=""
for p in $PROBES; do
    case $p in read | read_z | read_s | scan | scan_long | scan_z | scan_long_z | scan_zc | scan_long_zc | scan_s | scan_long_s | commit_durable | commit_buffered) SUITE=1 ;; esac
done
if [ -n "$SUITE" ] && ! python3 - "$SRC/bench/src/engines.rs" "$HEAD_TREE/bench/src/engines.rs" <<'PY'
import sys
# The suite's per-operation items: a toggle starts in one of them, or they
# are inlined into one. Each from its first line to its closing brace. What
# only a value of another size than the suite's reaches (`consume_any`, the
# thread's `SINK`) is none of them: no probe here has such a value.
ITEMS = ["static SINK_BUF:", "fn consume(", "fn supdb_get(", "fn supdb_range(",
         "impl Engine for Supdb {/fn get(", "impl Engine for Supdb {/fn range(",
         "impl Engine for Supdb {/fn write_batch("]
def item(text, spec):
    lines = text.split("\n")
    start = 0
    *outer, name = spec.split("/")
    for o in outer:
        start = next((i for i in range(start, len(lines)) if o in lines[i]), None)
        if start is None:
            return None
    at = next((i for i in range(start, len(lines)) if name in lines[i]), None)
    if at is None:
        return None
    while at > 0 and lines[at - 1].strip().startswith("#["):
        at -= 1
    depth, out = 0, []
    for line in lines[at:]:
        out.append(line)
        depth += line.count("{") - line.count("}")
        if depth <= 0 and not line.strip().startswith("#[") and ("{" in "".join(out) or line.rstrip().endswith(";")):
            return "\n".join(out)
    return None
base, head = (open(p).read() for p in sys.argv[1:3])
bad = 0
for spec in ITEMS:
    b, h = item(base, spec), item(head, spec)
    if b is None or h is None:
        print(f"cost: the suite's `{spec}` is not in bench/src/engines.rs on the {'base' if b is None else 'head'} side")
        bad = 1
    elif b != h:
        print(f"cost: the suite's `{spec}` differs between the base and the head: a count through it would be the suite's and the engine's together")
        bad = 1
sys.exit(bad)
PY
then
    echo "cost: the two sides do not run one suite; nothing counted"
    exit 2
fi
# The head's probe sources in the base, so the two builds run one probe.
for e in $EX; do
    cp "$HEAD_TREE/bench/examples/$e.rs" "$SRC/bench/examples/$e.rs" ||
        { echo "cost: the head's probe $e could not be copied into the base"; exit 2; }
done
mkdir -p "$SRC/bench/examples/probe_heap" && cp "$HEAD_TREE/bench/examples/probe_heap/mod.rs" "$SRC/bench/examples/probe_heap/mod.rs" ||
    { echo "cost: the probes' heap could not be copied into the base"; exit 2; }
# Where the base's suite has no way to state the memory, the head's lines of it
# (`memory_budget_env`) are written into the base's suite, so that both sides'
# stores are sized alike.
python3 - "$SRC/bench/src/engines.rs" "$HEAD_TREE/bench/src/engines.rs" <<'PY' ||
import sys
base, head = (open(p).read() for p in sys.argv[1:3])
if "fn memory_budget_env(" not in base:
    at = head.index("pub fn memory_budget_env(")
    fn = head[at : head.index("\n}\n", at) + 3]
    pin = "        opts.idle_sleep = idle_sleep_env();\n"
    if base.count(pin) != 1:
        sys.exit("cost: the base's suite pins no idle_sleep, where the memory is stated beside it")
    base = base.replace(pin, pin + "        opts.memory_budget = memory_budget_env().or(opts.memory_budget);\n")
    open(sys.argv[1], "w").write(base + "\n" + fn)
PY
    { echo "cost: the base's stores could not be given a stated memory; nothing counted"; exit 2; }
# The head's build in the base, so the two sides are compiled alike:
# bench/.cargo/config.toml is the machine level and the code-generation
# policy every engine of the suite is built with, read from the directory
# cargo runs in, and a base from before it -- or from before a change to
# it -- would be counted at another level than the head, every function's
# instructions the flags' as well as the engine's. A head without the file
# builds the base without it too.
if [ -f "$HEAD_TREE/bench/.cargo/config.toml" ]; then
    mkdir -p "$SRC/bench/.cargo"
    cp "$HEAD_TREE/bench/.cargo/config.toml" "$SRC/bench/.cargo/config.toml" ||
        { echo "cost: the head's build definition could not be copied into the base"; exit 2; }
else
    rm -f "$SRC/bench/.cargo/config.toml"
fi
# FASTER's sources, for a suite that builds the `faster` arm
# (bench/build.rs): they are fetched and never the repository's
# (bench/scripts/faster.sh), so a worktree of the base comes without them,
# and the suite's build stops there. Handed over from this tree where it
# holds the commit the build directory pins, before each side's build; git
# ignores them, so the head's sync leaves them where its pin is the base's.
# A pin they do not fit fails its own build, which says what to run.
faster_for() { # tree
    v="$1/bench/vendor/faster"
    [ -f "$v/PIN" ] || return 0
    pin=$(tr -d '[:space:]' <"$v/PIN")
    if [ "$(cat "$v/COMMIT" 2>/dev/null || true)" = "$pin" ] && [ -f "$v/src/core/faster.h" ]; then return 0; fi
    have="$ROOT/bench/vendor/faster"
    if [ "$(cat "$have/COMMIT" 2>/dev/null || true)" != "$pin" ]; then return 0; fi
    rm -rf "$v/src" "$v/COMMIT"
    cp -R "$have/src" "$v/src" && cp "$have/COMMIT" "$v/COMMIT"
}
# The head's tree over the build directory: each file the head lists that
# differs from the build directory's, or that it lacks, written there, which
# gives it a time after the base's build and so has cargo build it again;
# each file BASE tracks that the head lists not, removed; a file the two
# hold alike left as it is, so what only BASE built stays built. The head's
# files are the ones git lists in it, tracked and untracked but not ignored,
# or, where it is no git work tree, every file but .git and the targets.
sync_head() { # head-tree build-directory
    python3 - "$1" "$2" >"$W/out/sync.log" <<'PY' || { echo "cost: the head's tree could not be synced into $2; see $W/out/sync.log"; said "$W/out/sync.log"; exit 2; }
import filecmp, os, shutil, subprocess, sys

head, dest = sys.argv[1:3]


def git_files(tree):
    """The files git lists in `tree` where it is the top of a work tree."""
    top = subprocess.run(["git", "-C", tree, "rev-parse", "--show-toplevel"],
                         capture_output=True, text=True)
    if top.returncode != 0 or os.path.realpath(top.stdout.strip()) != os.path.realpath(tree):
        return None
    out = subprocess.run(["git", "-C", tree, "ls-files", "-z", "-co", "--exclude-standard"],
                         capture_output=True, check=True).stdout.decode()
    return [p for p in out.split("\0") if p]


def walked(tree):
    out = []
    for root, dirs, names in os.walk(tree):
        rel = os.path.relpath(root, tree)
        dirs[:] = [d for d in dirs
                   if d != ".git" and not (d == "target" and rel in (".", "bench"))]
        out += [os.path.normpath(os.path.join(rel, n)) for n in names]
    return out


files = git_files(head)
files = walked(head) if files is None else files
files = {f for f in files if os.path.lexists(os.path.join(head, f))}
written = removed = 0
for f in sorted(files):
    s, d = os.path.join(head, f), os.path.join(dest, f)
    if os.path.islink(s):
        if os.path.islink(d) and os.readlink(d) == os.readlink(s):
            continue
        if os.path.lexists(d):
            os.remove(d)
        os.makedirs(os.path.dirname(d), exist_ok=True)
        os.symlink(os.readlink(s), d)
    else:
        if (os.path.isfile(d) and not os.path.islink(d) and filecmp.cmp(s, d, shallow=False)
                and os.stat(s).st_mode & 0o111 == os.stat(d).st_mode & 0o111):
            continue
        if os.path.lexists(d):
            os.remove(d)
        os.makedirs(os.path.dirname(d), exist_ok=True)
        shutil.copyfile(s, d)
        shutil.copymode(s, d)
    written += 1
    print(f"written {f}")
tracked = subprocess.run(["git", "-C", dest, "ls-files", "-z"],
                         capture_output=True, check=True).stdout.decode()
for f in (p for p in tracked.split("\0") if p):
    if f not in files and os.path.lexists(os.path.join(dest, f)):
        os.remove(os.path.join(dest, f))
        removed += 1
        print(f"removed {f}")
print(f"the head's {len(files)} files: {written} written, {removed} of BASE's removed")
PY
}
build() { # side [cargo option ...]: the build directory built into the one target, its probes copied out
    # One probe at a time, its link given the probes' flag: arguments after
    # `--` reach the probe's own compile alone, so every crate under it is
    # built as `cargo build` builds it, and a RUSTFLAGS would replace the
    # suite's own flags, which its build refuses (bench/build.rs).
    side=$1
    shift
    : >"$W/out/build-$side.log"
    echo "cost: the $side side's probes built${*:+ with: $*}"
    for e in $EX; do
        if ! (cd "$SRC/bench" && CARGO_TARGET_DIR="$T" cargo rustc --release --example "$e" "$@" -- -C "link-arg=$PROBE_LINK") \
            >>"$W/out/build-$side.log" 2>&1; then
            echo "cost: the $side build failed; see $W/out/build-$side.log"
            said "$W/out/build-$side.log"
            exit 2
        fi
    done
    mkdir -p "$BIN/$side"
    for e in $EX; do
        cp "$T/release/examples/$e" "$BIN/$side/$e" ||
            { echo "cost: the $side build's $e could not be copied out of $T"; exit 2; }
    done
    (cd "$BIN/$side" && sha256sum $EX) >"$W/out/bin-$side.sha256"
}
run() { # side name
    side=$1 name=$2
    set --
    spec=$(probe "$name")
    tog=$(echo "$spec" | cut -d'|' -f2)
    bin=$(echo "$spec" | cut -d'|' -f3)
    args=$(echo "$spec" | cut -d'|' -f4)
    # Both sides' runs meet the memory group alike: the page cache dropped
    # first where that can be done (the header says why).
    if [ -n "$DROP" ]; then
        { sync && echo 1 >/proc/sys/vm/drop_caches; } 2>/dev/null ||
            { echo "cost: the page cache could not be dropped before $side $name"; exit 2; }
    fi
    # shellcheck disable=SC2086
    if ! counted "$W/out/$side.$name" "$tog" "$BIN/$side/$bin" $args; then
        echo "cost: $side $name exited non-zero; see $W/out/$side.$name.vg"
        said "$W/out/$side.$name.vg"
        exit 2
    fi
    # The store's threads kept from sleeping (the header says why), by the
    # engine's own count: under the switch every store's close prints the
    # process's sleeps on stderr (into the .vg file), and the head's every
    # probe closes one. A base older than the switch prints none. A line a
    # time: a probe run twice over (cost-red's step C) prints more than one.
    idle=$(grep '^supdb-idle ' "$W/out/$side.$name.vg" || true)
    slept=$(printf '%s\n' "$idle" | grep -v -x -e 'supdb-idle off=1 sleeps=0' -e '' | head -1 || true)
    if [ -n "$slept" ]; then
        echo "cost: $side $name ran with the store's threads let sleep ($slept): SUPDB_IDLE_SLEEP=off did not reach it"
        exit 2
    fi
    # The seal and scan_at probes open no store, only a segment's writer
    # and its reader, so no thread of a store's runs in them to sleep.
    case $name in seal | scan_at) idle=none ;; esac
    if [ "$side" != base ] && [ -z "$idle" ]; then
        echo "cost: head $name printed no supdb-idle line, so nothing says its store's threads were kept awake"
        exit 2
    fi
    # A binary valgrind read no symbols of has no function it can name: a
    # toggle never fires and a listing names nothing of it. Said so, and red.
    if ! grep -q "Reading syms from $RUN/probe\$" "$W/out/$side.$name.vg"; then
        echo "cost: valgrind read no symbols from $BIN/$side/$bin ($side $name), so it can name none of its functions; see $W/out/$side.$name.vg"
        said "$W/out/$side.$name.vg"
        echo "$side" >>"$W/out/$name.nosyms"
    fi
    # From the build directory: callgrind_annotate names a source under the
    # directory it runs in by its path from there, so both sides' listings
    # name the engine's, the suite's and the probes' sources by their place
    # in the tree (`src/db.rs`), which is how scripts/cost-diff.py tells the
    # workspace's from a library's.
    (cd "$SRC" && callgrind_annotate --auto=no --inclusive=no --threshold=100 "$W/out/$side.$name.out") \
        >"$W/out/$side.$name.self"
    # The writer's helper thread, by its start: none in the buffered load,
    # whose count is the device's from there on (`probe`), and one in the
    # durable load, or the name looked for here is no longer the thread's.
    helper=$(grep -c 'WriterHelper>::spawn' "$W/out/$side.$name.self" || true)
    if [ "$name" = load_buffered ] && [ "$helper" != 0 ]; then
        echo "cost: $side load_buffered started the segment writer's helper thread, so its count follows the device, and commit_buffered's with it: lower BUFFERED"
        exit 2
    fi
    if [ "$name" = load_durable ] && [ "$helper" = 0 ]; then
        echo "cost: $side load_durable names no start of the segment writer's helper thread (WriterHelper::spawn), by which load_buffered is held to none"
        exit 2
    fi
}
side() { # side [cargo option ...]: build the build directory, then count every probe on its copies
    faster_for "$SRC"
    build "$@"
    for p in $PROBES; do
        run "$1" "$p"
    done
}
DROP=""
if [ -w /proc/sys/vm/drop_caches ]; then
    DROP=1
    echo "cost: the page cache is dropped before each probe's run"
else
    echo "cost: the page cache cannot be dropped here (not root, or the sysctl is read-only): each side meets the memory group as the box leaves it"
fi
side base
sync_head "$HEAD_TREE" "$SRC"
side head
# The head again, its library built with the cipher (`cipher`, the suite's
# feature of that name): the store in the clear in a build that carries
# the cipher, counted against the build that does not. Only a head whose
# library has the feature is counted so.
CIPHER=""
if grep -q '^cipher = \[\]' "$HEAD_TREE/Cargo.toml"; then
    CIPHER=1
    side cipher --features cipher
fi
status=0
: >"$W/out/seen"
# The list's lines that bound a function or take it out, each of a function its
# probes' binaries have. One with no probe's name is of the probes counted
# whole together, and is asked for in a run of them all.
set --
for p in $PROBES; do
    spec=$(probe "$p")
    b=$(echo "$spec" | cut -d'|' -f3)
    [ -s "$W/out/syms.$b" ] || nm -C "$BIN/head/$b" >"$W/out/syms.$b" || exit 2
    mode=whole
    [ -z "$(echo "$spec" | cut -d'|' -f2)" ] && [ "$WHOLE" = 1 ] || mode=toggle
    set -- "$@" "$p=$mode=$W/out/syms.$b"
done
python3 "$ROOT/scripts/cost-diff.py" gone "$ROOT/scripts/cost-hot.txt" "$@" || status=1
# The list as the base has it, whose declared gains are in its count
# (scripts/cost-diff.py); empty where it had none.
: >"$W/out/base.hot"
if git -C "$ROOT" cat-file -e "$BASE:scripts/cost-hot.txt" 2>/dev/null; then
    git -C "$ROOT" show "$BASE:scripts/cost-hot.txt" >"$W/out/base.hot" || exit 2
fi
for p in $PROBES; do
    spec=$(probe "$p")
    ops=$(echo "$spec" | cut -d'|' -f1)
    # A probe with a toggle is counted as the operation alone, one without
    # as the whole program (scripts/cost-diff.py); the engine's, the suite's
    # and the probe's own crate's names are each one's.
    mode=whole
    [ -z "$(echo "$spec" | cut -d'|' -f2)" ] || mode=toggle
    own="supdb::,supdb_bench::,$(echo "$spec" | cut -d'|' -f3)::"
    SEEN="$W/out/seen" python3 "$ROOT/scripts/cost-diff.py" "$W/out/base.$p.self" "$W/out/head.$p.self" \
        "$ops" "$ROOT/scripts/cost-hot.txt" "$W/out/base.hot" "$p" "$mode" "$own" || status=1
    if [ -f "$W/out/$p.nosyms" ]; then
        echo "  NO SYMBOLS: valgrind read none from the probe's binary, side $(tr '\n' ' ' <"$W/out/$p.nosyms")"
        status=1
    fi
done
# A store in the clear pays nothing for a cipher it is built with: each
# probe's whole operation -- every instruction the toggle collected, or the
# whole program's where it has none -- in the head built with the cipher
# against the head built without it, red past a hundredth of the
# operation. Beside the count by function, which reads the base against
# the head, both without the cipher.
if [ -n "$CIPHER" ]; then
    for p in $PROBES; do
        spec=$(probe "$p")
        ops=$(echo "$spec" | cut -d'|' -f1)
        # A program counted whole is held by what its `@` lines leave: the
        # rest follows how long each run took.
        if [ -n "$(echo "$spec" | cut -d'|' -f2)" ]; then
            plain=$(awk '/^(totals|summary):/ { print $2; exit }' "$W/out/head.$p.out")
            cipher=$(awk '/^(totals|summary):/ { print $2; exit }' "$W/out/cipher.$p.out")
        else
            plain=$(python3 "$ROOT/scripts/cost-diff.py" held "$W/out/head.$p.self" "$ROOT/scripts/cost-hot.txt" "$p") || plain=
            cipher=$(python3 "$ROOT/scripts/cost-diff.py" held "$W/out/cipher.$p.self" "$ROOT/scripts/cost-hot.txt" "$p") || cipher=
        fi
        python3 - "$plain" "$cipher" "$ops" "$p" <<'PY' || status=1
import sys
if not (sys.argv[1].isdigit() and sys.argv[2].isdigit()):
    print(f"== whole {sys.argv[4]}: a side holds no total ({sys.argv[1]!r}, {sys.argv[2]!r}): RED")
    sys.exit(1)
plain, cipher = int(sys.argv[1]), int(sys.argv[2])
ops, name = int(sys.argv[3]), sys.argv[4]
p, c = plain / ops, cipher / ops
if plain == 0 or cipher == 0:
    print(f"== whole {name}: a side collected nothing (without {plain}, with the cipher {cipher}): RED")
    sys.exit(1)
red = c > p * 1.01
print(f"== whole {name}: {p:.2f} an operation without the cipher, {c:.2f} with it, "
      f"{(c - p) / p * 100:+.3f}%{': CIPHER GAINED, RED' if red else ''}")
sys.exit(1 if red else 0)
PY
    done
fi
# The hot lines no probe of a whole run counted under their own name: inlined
# into their callers on both sides today, whose counts hold theirs, or gone.
# Named, not failed: a probe that matched no
# line at all has failed above. A run of named probes reaches what those
# probes run, so it names nothing.
[ "$WHOLE" = 0 ] || python3 - "$ROOT/scripts/cost-hot.txt" "$W/out/seen" <<'PY'
import sys
sys.dont_write_bytecode = True
sys.path.insert(0, sys.argv[1].rsplit("/", 1)[0])
canon = __import__("importlib").import_module("cost-diff").canon
lines = [l.strip() for l in open(sys.argv[1]) if l.strip() and l[0] not in "#!~@+"]
seen = {l.strip() for l in open(sys.argv[2])}
for l in lines:
    if (l if l.endswith("::") else canon(l)) not in seen:
        print(f"== hot line under its own name in no probe of this run, inlined into its callers or gone: {l}")
PY
if [ "$status" -ne 0 ]; then
    echo "cost: RED"
    exit 1
fi
echo "cost: green"
