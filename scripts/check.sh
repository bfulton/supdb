#!/bin/sh
# Everything this project checks, in one place.
#
#   sh scripts/check.sh          # the default groups, which main runs after a merge
#   sh scripts/check.sh lint     # one group
#   sh scripts/check.sh test wasm
#
#   sh scripts/check.sh dev      # a tier: the edit loop; perf in it on Linux on
#                                # x86-64 alone, and elsewhere named as left out
#   sh scripts/check.sh ci       # a tier: what gates a merge
#   sh scripts/check.sh ci lint  # some of a tier's groups, under its time limit
#   sh scripts/check.sh main     # a tier: what main runs after a merge
#
# CI calls the same groups, and nothing else: every other step of
# .github/workflows/ci.yml (a request's tier, ci) and
# .github/workflows/main.yml (main's) installs or prepares, and
# tests/source.rs holds every group below to a job of theirs or to a reason.
# A check defined in one place cannot be running in one of them and not the
# other.
#
# A limit is a check: a part of the unit tests over a minute, a `ci` job over
# 20 and the timing job over 30, 20 of them measuring (scripts/tier.py), fail,
# and are made to fit by making something faster, moving it to `main` or
# deleting it, never by a longer limit. The whole of `ci` on one machine is
# longer than its limit, which is each CI job's, so there it is timed and not
# limited.
#
# Groups:
#   build    the crate, release, and the developer command (supdev/, a
#            package of its own)
#   test     cargo test (unit and integration, every target) on the library
#            as it ships, its cipher off, optimized
#            with overflow and invariant checks on, and a bounded seed
#            range of the differential fuzz with handles that write
#            (ZFUZZ_SHARE), failing a range whose stores never went to the
#            shared table and back, and one with batches dropped by a
#            rollback, a failed commit and a refused write, and steps of
#            the segment work failed and answered (ZFUZZ_ROLLBACK), in the
#            clear and under a cipher, failing a range that dropped none
#            out of a table or failed no step of a kind (the cipher's range
#            on the build with it, `cipher`), and one with the
#            `z` store's key sections checked as they are read
#            (ZFUZZ_KEYCHECK), failing a range whose reopens left no
#            segment on its checks or returned none to the plain mapping,
#            and one whose pieces are merged with each other
#            (ZFUZZ_GATHER), failing a range with fewer than one a seed;
#            and the developer command's tests (supdev/), each verb held to
#            its child's verdict by stand-in children
#   unit, unit-two
#            the library's unit tests but its litmus tests, which wait
#            for a race to show and take minutes: the `dev` tier. In two
#            parts, for CI to run on two machines at once: the families
#            UNIT_TWO names, and every other test, one added included
#   test-sync, test-power, test-durable, test-rest, test-fuzz
#            the test group in parts, each a CI job's worth: every sync
#            failed in turn; the power cuts; the crash and store tests;
#            every other target but the unit tests, one added included; and
#            the fuzz's ranges
#   unit-cipher
#            the tests of both on the library built with its cipher,
#            some of which only that build has
#   modes    the tests of each other shape a store is kept in, once: under
#            a cipher, with the stride form forced and in one file, and a
#            range of the fuzz in each, and a store's lives with the calls
#            its filesystem or kernel may refuse refused. The stride,
#            onefile and cipher groups run everything in each, after a merge
#   stride   on the library built with its cipher (`cipher`), where with
#            onefile the tests of a store under a cipher run, each group
#            held to having run three of tests/cipher.rs's by name: the
#            tests again with the stride form forced (an EXPERIMENT,
#            `Options::zpages_stride`): every test that forces the compact
#            form or names no form, under SUPDB_TEST_STRIDE (tests/common),
#            and bounded seed ranges of the differential fuzz and of its
#            readers on threads with the form forced on the store
#            (ZFUZZ_STRIDE), each failing a range no stride read reached,
#            the first again with the block cache on and the options
#            varied, and the first two with the store's partitions asked to change
#            form as they run (ZFUZZ_CONVERT), each failing a range in
#            which none left the stride form. Its binaries are onefile's,
#            built by whichever of the two runs first. Its
#            own group because a switch that only a hand ran checked nothing
#            between two hand runs: the adaptations it made of other tests,
#            and the stride form under threads and under a checkpoint, ran
#            in no gate
#   onefile  on the library built with its cipher, as stride is: the
#            tests again with their stores kept in one file (an
#            EXPERIMENT, `Options::one_file`): every test that takes its
#            options from tests/common, under SUPDB_TEST_ONEFILE, so that
#            its seals, merges, form builds and opens go through the
#            store's data file, but the tests of a directory's own files,
#            which say so (`common::files`); and bounded seed ranges of
#            the differential fuzz and of its readers on threads with the
#            `z` store in one file beside `r` in files (ZFUZZ_ONEFILE),
#            in the clear, with the block cache's paths, with the compact
#            form forced, and with the key sections checked as they are
#            read (ZFUZZ_KEYCHECK), each failing a range in which no store
#            kept a file in its data file, the last also one that left no
#            segment on its checks. The stride group's binaries. Its
#            own group for the stride group's reason: a switch only a
#            hand ran holds nothing between two hand runs
#   firstread
#            on the library built with its cipher, as stride is: the tests
#            again with their stores' key sections checked as they are read
#            (`KeyCheck::AtFirstRead`): every test that takes its options
#            from tests/common, under SUPDB_TEST_FIRST_READ, but the tests
#            of a check made at the open, which say so; held to a count that
#            a store of tests/db.rs's and one of tests/durable.rs's opened on
#            its checks; and bounded seed ranges of the differential fuzz
#            with the `z` store checked so (ZFUZZ_KEYCHECK), in the block
#            form, in the stride form and as the shapes are drawn, each
#            failing a range whose reopens left no segment on its checks or
#            returned none to the plain mapping. The test group's binaries. Not in the
#            default set: it runs after a merge
#   lint     clippy at -D warnings, for this host and for the macOS target,
#            each with the cipher and without, for the library over musl, and
#            for the library as it ships, without the tests' seams and
#            reading no environment (scripts/shipped/clippy.toml), with its
#            cipher and without;
#            and for the developer command (supdev/), both targets;
#            rustdoc both ways; the format
#            gate, on Linux the door (scripts/door: the
#            library's file, mapping and advice calls by symbol) with its
#            red input, and the seal's red input (scripts/seal-red.sh: the
#            whole borrows of the read path refused by the compiler outside
#            their readers)
#   wasm     the browser reader and its floor, built for wasm32-unknown-unknown
#            by web/build.sh, the browser's decrypter held under Node to
#            the envelope the Rust tests hold the writer to, and the browser
#            reader held to the segments of tests/data/v4
#   ships    what ships is tested: ships/, a crate of its own that links the
#            library as a dependant does -- its default features, the
#            release profile with its assertions and overflow checks off,
#            and none of the tests' seams, which the engine's own targets
#            all link through its self dev-dependency -- held to the last
#            by the feature
#            graph (`cargo tree`, red on the graph with `testing` asked
#            for), and a workload through the public API alone, batches
#            committed and rolled back, read through the writer, a handle
#            and a snapshot, flushed, checkpointed, closed and opened,
#            against a model, over a fixed range of seeds, failing a range
#            that never partitioned or left a piece at level 0; on Linux
#            again with the library's cipher, the store under a cipher of
#            the workload's own. Its red input first: a model that loses an
#            append in fifty fails the run
#   cache-suite
#            the suite's build, which the ci tier's jobs restore from main's
#            cache: made and not run
#   bench-lint, bench-figures, bench-test-lib, bench-test-runs
#            the bench group in four, each a CI job's worth where no cache
#            stands: its lint, which compiles no RocksDB, its release build
#            with the figures, and its tests in two
#   bench    the benchmark suite in bench/: its build, tests and lint, through
#            its own scripts/check.sh. Builds the comparators, which is a
#            ten-minute C++ build the first time and cached after
#   perf     the engine as it stands against the base scripts/base.sh
#            decides, PERF_BASE the explicit override: the two builds run as
#            duets on one CPU, the tests that failed most recently first,
#            each to its end before the next, but one that cannot come to it
#            before the clock's (bench/scripts/duet.sh).
#            `perf 5m` is that many minutes of measuring, the builds aside:
#            the dev tier takes five and ci twenty. With no length it is
#            every test, hours of them on one machine, which main.yml shares
#            among several (PERF_SHARD). Linux on x86-64 alone, not in the
#            default set, and a timing run: it needs the machine to itself
#   lists    the lists that only go down (tests/data's and
#            what scripts/cost-hot.txt lets off, registered in
#            scripts/ratchet.py) held against the commit the change is made
#            on: scripts/ratchet-red.sh (the check shown red and green on
#            scratch repositories), then scripts/ratchet.sh, which fails a
#            list grown past what scripts/raises.txt declares; then
#            scripts/signed.sh, its red input first (every commit after the
#            base carries a signature), and the red input of scripts/prune.sh,
#            which the prune workflow runs by hand: on a remote made for it,
#            a branch for each of its rules and refusals, and exactly the
#            branches its rules name deleted; every note, path, arm and
#            script a document cites at a commit in that commit's tree
#            (scripts/cited.py); every link in the tracked Markdown
#            resolving to a file of the tree, and to a heading where it
#            names one (scripts/links.py); and the glossary's and the
#            design's names held to the source (scripts/named.py), and the
#            design's cost figures to a row and the source
#            (scripts/costs.py); and the
#            checked-in stores in the clear, of every format an open reads,
#            read by a second reader written from docs/layout.md alone (scripts/layout.py). Needs the
#            history back to the base (no shallow clone), the pull
#            requests' refs (git fetch origin
#            '+refs/pull/*/head:refs/remotes/pull/*') and python3
#   cost     what a store in the clear pays an operation, by function:
#            scripts/cost-red.sh (the count shown red on a known-red input,
#            green on the tree against itself and on a probe-only change),
#            then scripts/cost.sh against the base scripts/base.sh decides,
#            COST_BASE the explicit override (default the merge-base of HEAD
#            and origin/main), over the probes COST_PROBES names (default all of them), which
#            fails where a hot function gains past its slack: in a probe
#            with a toggle, more than 64 instructions over the probe's whole
#            run in any function built from source (libc's: more than 2 an
#            operation and 5% of its own count, or its `~` line's bound),
#            and in a probe with none,
#            more than a hundredth of an instruction an operation in any
#            function of the engine, and a function a `~` line of
#            scripts/cost-hot.txt names past the bound the line gives it,
#            or past the gain a `+` line new since the base declares
#            (one an `@` line names follows the machine's speed and is held
#            under a toggle alone, or not in the probes the line names)
#            (scripts/cost-diff.py). Not in the
#            default set: it builds the suite's probes twice more and runs
#            them under callgrind, more than an hour, and needs valgrind
#   cost-red, cost-count
#            the cost group in its halves, which CI runs side by side
#            (.github/workflows/cost.yml): the red input, or the steps of it
#            COST_RED_STEPS names, and the count, which says where its red
#            input runs. The count's green stands only where every step of
#            the red input passed too
#   pair     the suite at HEAD against the suite at the base scripts/base.sh
#            decides, PAIR_BASE the explicit override: two builds of the
#            bench alternated a process at a time, two sittings with the
#            order flipped, PAIR_ROUNDS rounds a sitting read once, the
#            engine arms' cells one family (bench/scripts/pair-gate.sh,
#            bench/scripts/alternate.py): exit 1 for a cell whose interval
#            lies wholly on the worse side, every cell printed with its
#            interval, its rounds and its half-width, and 2 for a sitting
#            that did not run. Its red input first: a build that reports its engine
#            arms a tenth slower (feature `liar`) fails, and the head
#            against itself passes. What it pairs is PAIR_AB (`bench ab`'s
#            options: arms, passes, --bound), PAIR_SIZES and PAIR_SETS
#            (variables given to both builds). PAIR_DUETS names tests of
#            `perf` to make in its place, each as its run there makes it
#            and by itself: whether a loss one machine read is there on
#            another. Not in the default set: it is
#            a timing run and needs the machine to itself, and the series'
#            own gate (`bench gate`) catches drift
#   fscrypt  a store under a key, on a filesystem that can encrypt: the
#            ignored half of tests/dirkey.rs, each test named and required
#            to have run. Not in the default set: it needs that filesystem,
#            which scripts/fscrypt.sh makes, with root, and names in
#            SUPDB_FSCRYPT_DIR and SUPDB_FSCRYPT_IMAGE
#   cross-arm  the library's unit tests built for aarch64 Linux and run
#            under qemu-user, with a linker, a runner and `--cfg
#            supdb_emulated` (qemu-user answers `madvise` advice with
#            success and passes it to no kernel, so the unit tests that read
#            the kernel's answer are compiled out; the native ARM leg runs
#            them), and with backtraces off: qemu-user 8.2 fakes
#            /proc/self/maps from its own record of the guest's mappings
#            and dies reading it ("QEMU internal SIGSEGV") while another
#            thread maps or unmaps, and a panic's backtrace is symbolized
#            by reading that file, so under RUST_BACKTRACE every panic --
#            a test's on purpose or a real failure's -- beside the other
#            tests' mappings killed the run (tests/source.rs holds the
#            library's own code to reading no such file and making no
#            backtrace); the run is held to having filtered no test out,
#            since a word after `--lib` is a filter and a run of none is
#            green. Not in the default set: it needs the aarch64 target,
#            aarch64-linux-gnu-gcc and qemu-aarch64-static, which
#            `rustup target add aarch64-unknown-linux-gnu` and `apt-get
#            install gcc-aarch64-linux-gnu qemu-user-static` give
#   enc      the encrypted comparators (bench/Cargo.toml, feature `enc`):
#            the suite built with LMDB's 1.0 line behind its page hook and
#            RocksDB on its encrypted Env, which stand beside `supdb-cipher`
#            as what a user who needs a store encrypted would otherwise
#            pick; linted, their tests each required by name, and every arm
#            of the encrypted roster run once at the smallest rung, through
#            bench/scripts/check.sh. Not in the default set: it is a second
#            build of the comparators, ten minutes of C++ the first time,
#            and needs OpenSSL's headers (`sh scripts/deps.sh openssl`)
#   tsan     the engine's tests under ThreadSanitizer (scripts/tsan.sh):
#            every test binary but the ones it names with their reasons,
#            with the standard library rebuilt under the sanitizer, failing
#            every report but a thread left running, a failed test and a
#            binary that ran none, its two red inputs (in a copy of the
#            tree, the lean read's copy made plain again and a read of a
#            freed box) first. The sequence lock's copies
#            are a race no other check sees: a torn copy is thrown away and
#            every test passes. SAN_LEG names the part of it one machine
#            runs (scripts/sanbins.py), as CI's legs do (main.yml). Not in the
#            default set: it needs a nightly toolchain with rust-src, where
#            alone the sanitizer is, and builds the standard library twice over
#   asan     the same tests under AddressSanitizer (scripts/asan.sh): every
#            test binary but the ones it names with their reasons, failing a
#            report (a read of freed memory, or past an allocation's end), a
#            failed test and a binary that ran none, its red input (a read
#            of a freed box) first. SAN_LEG is as the tsan group's. Not in the
#            default set: it needs that group's nightly
#   miri     the tests of the key index, of the block decoder and of a
#            segment's reads under Miri (scripts/miri.sh): those of each
#            module in which one has a case for it, a process a test, failing
#            what Miri stops, a test that fails and one past its minutes, its
#            red input (a read past an end) first. Not in the default set: it needs Miri for the tsan
#            group's nightly, and runs each test hundreds of times slower
#   loom     the lock-free protocols under the model checker
#            (scripts/loom.sh): the lib built with `--cfg loom`, under which
#            the atomics of the reader table's pins, the retire lists, the
#            state pointer's publish and a shared table's stripes are
#            loom's (src/sync.rs), and the models of src/db/loom_models.rs
#            -- the pin, the publish, a stripe's hold, the store-buffering
#            pairs of the quiet thread, the retire lists' sweeps, a close
#            and the upkeep's look -- and the cache's two pairs of
#            src/db/pager.rs, each required by name to pass; then each
#            model's red input, a copy of the tree with the mutant that
#            breaks what it holds, in which the model has to fail with its
#            words. Not in the default set: it builds the lib once for the
#            tree and once for each red input
#   machine  the suite's machine capture on an Apple Silicon host: `bench
#            machine` read its line size and read 128. Not in the default
#            set: it is that host's alone, and refuses any other. `main.yml`'s
#            `machine` job runs it on a macOS runner
#   cipher   every test on the library built with its cipher: the test
#            group's whole run on the other build, then three of
#            tests/cipher.rs's asked for by name. Not in the default set:
#            the default set's stride and onefile groups run on that build
#            already, and this is the plain run beside them, which CI runs
#            as a job of its own on each Linux architecture
#   msrv     the crates built with the oldest toolchain they say they
#            support, the manifests' `rust-version`: the library with its
#            binaries, tests and examples, the library for the browser
#            (wasm32-unknown-unknown), and the suite with its tests and
#            examples, each from the lock file as it stands (`--locked`).
#            Clippy holds the code to that floor by the standard library's
#            own record of what each version has (`incompatible_msrv`),
#            which is no build: it reads no dependency and no build script.
#            The group installs the toolchain it builds with, through
#            scripts/toolchain.sh (`--oldest`), beside the pinned one, and
#            builds into target directories of its own. Not in the default
#            set: it is a second toolchain and a second build of the
#            comparators, ten minutes of C++ the first time
#   cover    the engine's lines no test reaches (scripts/cover.sh): the test
#            group's cargo lines, but tests/source.rs, with the library's
#            cipher, built with rustc's coverage instrumentation in a target
#            directory of its own, the counts every process left merged and
#            read against every test binary, and the lines counted zero written
#            by file and function to target/cover/unreached.txt and held to
#            tests/data/unreached.txt: a function with more lines unreached
#            than its row, or with some and no row, fails. Its verdict tells a
#            run that did not run (a failed test, a binary cargo did not start
#            or that ran no test) and counts it could not read (none left, one
#            that does not merge, a binary's missing, counts of another build)
#            from lines unreached, and each fails by its own words. Not in the
#            default set: it is the test group again, built a second time and
#            run at the instrumentation's price, and needs the toolchain's
#            llvm-tools (`sh scripts/deps.sh cover`).
#            .github/workflows/cover.yml runs it by hand, and no change's job
#            does: its rows of kind `race` are branches only some schedules
#            reach, and a run that meets a new one is red on a tree nothing
#            changed (the list's head says what brings it back)
#   fuzz     the differential fuzz past the gate's seeds (scripts/fuzz.sh):
#            range after range of one set of the fuzz's switches (FUZZ_SET,
#            or every set in turn) from the seed FUZZ_FROM names for
#            FUZZ_MINUTES, each range a process in a TMPDIR of its own under
#            a timeout, held by the fuzz's own counts that the switch's
#            mechanism fired; a failing range's seeds, switches, commit, log
#            and stores are kept under target/fuzz and the group is red. Not
#            in the default set: it runs for as long as it is given.
#            .github/workflows/fuzz.yml runs it after a merge and by hand, a job a set
#   guided   the coverage-guided fuzzers of the readers (scripts/guided.sh,
#            fuzz/targets), over a build in which every checksum matches:
#            GUIDED_TARGET, or every one in turn, for GUIDED_MINUTES each,
#            its red inputs (a copy of the tree with a check gone) first.
#            Not in the default set: it runs for as long as it is given and
#            needs the tsan group's nightly and cargo-fuzz (`sh
#            scripts/deps.sh guided`). .github/workflows/guided.yml runs it
#            after a merge and by hand, a job a target
#
# A check that compares the tree with the commit the change is made on (the
# lists, the cost) takes that commit from scripts/base.sh alone, which
# decides it from an override and the event's values CI passes, the same
# way on a contributor's clone.
#
# Every group runs under the toolchain rust-toolchain.toml names, which
# scripts/deps.sh installs here and scripts/toolchain.sh in CI.
set -eu
cd "$(dirname "$0")/.."

ALL="build test stride onefile lint wasm ships bench lists"
# The tiers (scripts/tier.py runs one, with its limit in minutes).
DEV="unit unit-two perf=5m"
UNIT_SECONDS=60
UNIT_BUT="--skip db::quiet_litmus:: --skip db::room_order::"
UNIT_TWO="db::blocks:: db::held_part:: db::segment_walks:: db::shared_table:: db::shared_tables:: db::snapshot_ends:: db::wakes:: db::zfile:: db::zselect::"
CI="unit unit-two lint wasm ships lists test-sync test-power test-durable test-rest test-fuzz unit-cipher modes bench-lint bench-figures bench-test-lib bench-test-runs perf=20m"
MAIN="build test stride onefile firstread cipher lint wasm ships bench lists loom tsan asan miri msrv cost perf"
tier() { # name minutes its-groups [group...]
  name=$1 limit=$2 has=$3
  shift 3
  picked=
  for g in "$@"; do
    got=
    for h in $has; do
      [ "${h%%=*}" != "$g" ] || got=$h
    done
    [ -n "$got" ] || {
      echo "$g is no group of the tier $name: $has" >&2
      exit 2
    }
    picked="$picked $got"
  done
  # A length of perf is of measuring: its builds have ten minutes beside it.
  case "$picked" in
    " perf="*) limit=${picked#*=} limit=$((${limit%m} + 10)) ;;
  esac
  # shellcheck disable=SC2086
  set -- ${picked:-$has}
  exec python3 scripts/tier.py "$name" "$limit" "$@"
}
case "${1:-}" in
  dev)
    shift
    # perf times two builds on Linux on x86-64 alone (bench/scripts/duet.sh):
    # elsewhere the tier is the rest, and its verdict says what it left out.
    if [ $# -eq 0 ] && [ "$(uname -sm)" != "Linux x86_64" ]; then
      SUPDB_TIER_LEFT="perf, which runs on Linux on x86-64 alone and is left to the request's ci"
      export SUPDB_TIER_LEFT
      for g in $DEV; do
        case "$g" in perf=*) ;; *) set -- "$@" "$g" ;; esac
      done
    fi
    tier dev 0 "$DEV" "$@"
    ;;
  ci) shift && if [ $# -gt 0 ]; then tier ci 20 "$CI" "$@"; else tier ci 0 "$CI"; fi ;;
  main) shift && tier main 0 "$MAIN" "$@" ;;
esac
# Lowercase because `GROUPS` is a built-in bash variable holding the current
# user's group ids. Assigning to it does not take, so on any host where
# /bin/sh is bash -- macOS ships bash 3.2 as /bin/sh -- this loop would have
# iterated over group ids instead of over check groups. dash, which is
# /bin/sh on the Linux runners, has no such variable and hid it.
groups="${*:-$ALL}"
# `perf 5m` is a length of perf, and `perf=5m` the same in a tier's list.
PERF_MINUTES=
picked=
for g in $groups; do
  case "$picked/$g" in
    */perf=[1-9]*m) picked="$picked perf" ;;
    *" perf/"[1-9]*m) ;;
    */perf=* | */[0-9]*)
      echo "$g: a length is minutes and follows perf, as in: perf 5m" >&2
      exit 2
      ;;
    *)
      picked="$picked $g"
      continue
      ;;
  esac
  PERF_MINUTES=${g#perf=} PERF_MINUTES=${PERF_MINUTES%m}
  case "$PERF_MINUTES" in
    *[!0-9]*) echo "$g: not a number of minutes" >&2 && exit 2 ;;
  esac
done
groups=$picked

say() { printf '\n=== %s ===\n' "$1"; }

# One part of the unit tests, `$1`, of the tests `$2` picks: a minute at most,
# of the tests and not of the build before them.
unit_tests() {
  cargo test --profile checked --lib --no-run
  # Not the clock `date` reads, which can be set while the tests run.
  seconds="import time; print(int(time.monotonic()))"
  began=$(python3 -c "$seconds")
  # shellcheck disable=SC2086
  cargo test --profile checked --lib -- $UNIT_BUT $2
  took=$(($(python3 -c "$seconds") - began))
  echo "$1: $took s of $UNIT_SECONDS"
  [ "$took" -le "$UNIT_SECONDS" ] || {
    echo "$1: past its limit. Make a test faster, move it out of the library's" >&2
    echo "unit tests or delete it; the limit does not move." >&2
    exit 1
  }
}

# The count that a group on the library built with its cipher ran the
# tests of a store under one, under the group's own switches (its second
# argument, as `env` takes them): three of tests/cipher.rs's, which make a
# store under a cipher and read it back, each asked for by name, since a
# test renamed is a test the group stopped running and a run of none is
# green. Off Linux no store under a cipher is made, and none is asked for.
CIPHER_NAMED="a_store_under_a_cipher_reads_as_itself_and_is_ciphertext_in_its_directory
a_store_under_a_cipher_opens_under_no_other
a_snapshot_under_a_cipher_holds_its_state_and_none_of_the_cache"
cipher_ran() {
  [ "$(uname -s)" = Linux ] || return 0
  # shellcheck disable=SC2086
  out=$(env $2 cargo test --profile checked --features cipher --test cipher -- --exact \
    $CIPHER_NAMED 2>&1) || {
    printf '%s\n' "$out"
    exit 1
  }
  for t in $CIPHER_NAMED; do
    printf '%s\n' "$out" | grep -q "^test $t \.\.\. ok" || {
      echo "$1: the cipher's test $t did not run" >&2
      exit 1
    }
  done
}

# Every integration test but tests/source.rs, as cargo's options: that one
# reads the tree's text, which no switch and no feature of the library moves,
# so the groups that run the tests again in another shape leave it out. Names
# after the function's are left out too.
targets_but() { # name...
  for f in tests/*.rs; do
    n=$(basename "$f" .rs)
    case " source $* " in
      *" $n "*) ;;
      *) printf ' --test %s' "$n" ;;
    esac
  done
}
# A range of the differential fuzz: the test, the build's features (or
# nothing), then the switches and the seeds as `env` takes them. The range is
# held to having run, since a test renamed is a run of none, which is green.
fuzz_seeds() { # test features [NAME=VALUE...]
  t=$1 features=$2
  shift 2
  out=$(env "$@" cargo test --profile checked ${features:+--features "$features"} \
    --test fuzz "$t" -- --exact 2>&1) || {
    printf '%s\n' "$out"
    exit 1
  }
  printf '%s\n' "$out"
  printf '%s\n' "$out" | grep -q "^test $t \.\.\. ok" || {
    echo "fuzz: the range $t did not run" >&2
    exit 1
  }
}
fuzz_ranges() {
  # The differential fuzz with handles that write, every seed's log
  # held with no frames: the live table goes to the shared one and
  # back many times a seed, the block cache on in every seed, and a
  # range that reached no flip, or no close of a table by its scans,
  # fails.
  fuzz_seeds fuzz_range "" ZFUZZ_SHARE=all ZFUZZ_CACHE=all ZFUZZ_FROM=0 \
    ZFUZZ_TO=24
  # The differential fuzz with batches dropped: by a rollback, by a
  # commit whose log write fails, and by a commit of a batch with a
  # write refused for its size, under every sync policy, with the
  # block cache on and the log held in the seeds that hold it; and
  # with a step of the segment work failed, answered and the stores
  # reopened. A range that dropped no batch out of a table, never came
  # one of the three ways, or failed no step of a kind, fails.
  fuzz_seeds fuzz_range "" ZFUZZ_ROLLBACK=1 ZFUZZ_CACHE=all ZFUZZ_OPTVARY=1 \
    ZFUZZ_SYNCVARY=1 ZFUZZ_FROM=0 ZFUZZ_TO=24
  # The same, the store under a cipher: its sealed log and runs fail
  # and put back as a store in the clear does, each way counted. On
  # Linux, the one platform a store under a cipher is made on (its
  # plaintext is in memory files), as the fuzz's own ranges under a
  # cipher are.
  # The library built with its cipher (`cipher`), the stride and
  # onefile groups' build, so that the gate builds the fuzz once more
  # and no more.
  if [ "$(uname -s)" = Linux ]; then
    fuzz_seeds fuzz_range cipher ZFUZZ_CIPHER=1 ZFUZZ_ROLLBACK=1 ZFUZZ_CACHE=all \
      ZFUZZ_OPTVARY=1 ZFUZZ_SYNCVARY=1 ZFUZZ_FROM=0 ZFUZZ_TO=24
  fi
  # The differential fuzz with the `z` store's key sections checked as
  # they are read (`KeyCheck::AtFirstRead`) against `r` checking them
  # at its open, with the block cache on and the options varied. A
  # range whose reopens left no segment on its checks, or returned
  # none to the plain mapping, fails.
  fuzz_seeds fuzz_range "" ZFUZZ_KEYCHECK=1 ZFUZZ_CACHE=all ZFUZZ_OPTVARY=1 \
    ZFUZZ_FROM=0 ZFUZZ_TO=24
  # The differential fuzz with the pieces over a range merged with each
  # other until they hold as much as its partition, the options varied. A
  # range with fewer than one such merge a seed fails.
  fuzz_seeds fuzz_range "" ZFUZZ_GATHER=1 ZFUZZ_CACHE=all ZFUZZ_OPTVARY=1 \
    ZFUZZ_FROM=0 ZFUZZ_TO=24
}
supdev_tests() {
  # The developer command's tests (supdev/): its verbs against
  # stand-in children, and its reading of this script's groups.
  cargo test --profile checked --no-fail-fast --manifest-path supdev/Cargo.toml \
    --target-dir target/supdev
}
cost_count() {
  # What a store in the clear pays, counted against the base.
  base=$(SUPDB_BASE="${COST_BASE:-${SUPDB_BASE:-}}" sh scripts/base.sh) || exit 1
  echo "cost: the base is $base"
  # shellcheck disable=SC2086
  sh scripts/cost.sh "$base" ${COST_PROBES:-} || exit 1
}

for g in $groups; do
  case "$g" in
    build)
      say "build"
      cargo build --release
      # The developer command, a package of its own, as `cargo supdev`
      # builds it (.cargo/config.toml).
      cargo build --release --manifest-path supdev/Cargo.toml --target-dir target/supdev
      ;;
    test)
      say "test"
      # Every binary, whichever fails: a red one stops a plain `cargo
      # test` there, and the macOS leg's first run of this branch's tests
      # showed one binary's failures and nothing of the binaries after it.
      cargo test --profile checked --no-fail-fast
      fuzz_ranges
      supdev_tests
      ;;
    unit)
      say "unit"
      # shellcheck disable=SC2086
      unit_tests unit "$(printf -- ' --skip %s' $UNIT_TWO)"
      ;;
    unit-two)
      say "unit-two"
      unit_tests unit-two "$UNIT_TWO"
      ;;
    test-sync)
      say "test-sync"
      cargo test --profile checked --no-fail-fast --test everysync
      ;;
    test-power)
      say "test-power"
      cargo test --profile checked --no-fail-fast --test power
      ;;
    test-durable)
      say "test-durable"
      cargo test --profile checked --no-fail-fast --test durable --test db
      ;;
    test-rest)
      say "test-rest"
      # shellcheck disable=SC2046
      cargo test --profile checked --no-fail-fast --bins --examples --test source \
        $(targets_but everysync power durable db)
      cargo test --profile checked --doc
      supdev_tests
      ;;
    test-fuzz)
      say "test-fuzz"
      fuzz_ranges
      ;;
    unit-cipher)
      say "unit-cipher"
      # shellcheck disable=SC2086
      cargo test --profile checked --features cipher --lib -- $UNIT_BUT
      ;;
    modes)
      say "modes"
      cargo test --profile checked --features cipher --no-fail-fast \
        --test cipher --test cipher_fds --test cipher_panics --test crypt --test dirkey \
        --test refused --test room_readings
      # docs/encryption.md's examples, which need the feature.
      cargo test --profile checked --features cipher --doc
      cipher_ran modes ""
      SUPDB_TEST_STRIDE=1 cargo test --profile checked --features cipher --no-fail-fast \
        --test db --test zpages
      SUPDB_TEST_ONEFILE=1 cargo test --profile checked --features cipher --no-fail-fast \
        --test db --test onefile
      fuzz_seeds fuzz_range cipher ZFUZZ_ZPAGES=1 ZFUZZ_STRIDE=1 ZFUZZ_CONVERT=1 \
        ZFUZZ_FROM=0 ZFUZZ_TO=24
      fuzz_seeds fuzz_range cipher ZFUZZ_ONEFILE=1 ZFUZZ_CACHE=all \
        ZFUZZ_OPTVARY=1 ZFUZZ_FROM=0 ZFUZZ_TO=24
      ;;
    stride)
      say "stride"
      # On the library built with its cipher (`cipher`): the test group runs
      # every test on the library as it ships, and this group and onefile
      # are where the tests of a store under a cipher run, each held to
      # having run (`cipher_ran`). The library's own tests take no option
      # from the switch: they are here for macOS, where no other group runs
      # them on that build.
      # shellcheck disable=SC2046
      SUPDB_TEST_STRIDE=1 cargo test --profile checked --features cipher --no-fail-fast \
        --lib $(targets_but)
      fuzz_seeds fuzz_range cipher ZFUZZ_ZPAGES=1 ZFUZZ_STRIDE=1 ZFUZZ_FROM=0 \
        ZFUZZ_TO=24
      fuzz_seeds concurrent_range cipher ZFUZZ_ZPAGES=1 ZFUZZ_STRIDE=1 \
        ZFUZZ_FROM=0 ZFUZZ_TO=4
      # A copy's block forms beside the stride files, and the point read's
      # and the cursor's steps through the form's options drawn either way.
      fuzz_seeds fuzz_range cipher ZFUZZ_ZPAGES=1 ZFUZZ_STRIDE=1 ZFUZZ_CACHE=all \
        ZFUZZ_OPTVARY=1 ZFUZZ_FROM=0 ZFUZZ_TO=24
      fuzz_seeds fuzz_range cipher ZFUZZ_ZPAGES=1 ZFUZZ_STRIDE=1 ZFUZZ_CONVERT=1 \
        ZFUZZ_FROM=0 ZFUZZ_TO=24
      fuzz_seeds concurrent_range cipher ZFUZZ_ZPAGES=1 ZFUZZ_STRIDE=1 \
        ZFUZZ_CONVERT=1 ZFUZZ_FROM=0 ZFUZZ_TO=4
      cipher_ran stride SUPDB_TEST_STRIDE=1
      ;;
    onefile)
      say "onefile"
      # On the library built with its cipher, as the stride group is.
      # The group's stores in a temp directory of its own, removed where
      # the group passes. A store in one file reserves its data file's
      # growth from the device, so a test's store of a few hundred
      # kilobytes holds a megabyte or three where a store of files holds
      # what it wrote: the group's stores take 4.4 GiB at the most, by `du`
      # of the directory each second of a run. Spelled as the kernel resolves
      # it, since the tests that find a store's mappings match /proc/self/maps by the
      # store's directory. A group that fails leaves its stores to be read.
      one_tmp=$(mktemp -d "${TMPDIR:-/tmp}/supdb-onefile.XXXXXX")
      one_tmp=$(cd "$one_tmp" && pwd -P)
      # The library's own tests take no option from the switch.
      # shellcheck disable=SC2046
      TMPDIR="$one_tmp" SUPDB_TEST_ONEFILE=1 \
        cargo test --profile checked --features cipher --no-fail-fast $(targets_but)
      # The fault binary builds on a helper of its own (tests/durable.rs,
      # `base`), its one link to the switch: its count that a store it
      # builds is in one file, asked for by name, so a helper gone back to
      # the default fails here and not by holding nothing.
      out=$(TMPDIR="$one_tmp" SUPDB_TEST_ONEFILE=1 cargo test --profile checked --features cipher \
        --test durable the_stores_here_are_kept_in_one_file_under_the_switch -- --exact 2>&1) || {
        printf '%s\n' "$out"
        exit 1
      }
      printf '%s\n' "$out" |
        grep -q "^test the_stores_here_are_kept_in_one_file_under_the_switch \.\.\. ok" || {
        echo "onefile: the fault binary's count of its stores in one file did not run" >&2
        exit 1
      }
      fuzz_seeds fuzz_range cipher TMPDIR="$one_tmp" ZFUZZ_ONEFILE=1 \
        ZFUZZ_FROM=0 ZFUZZ_TO=24
      fuzz_seeds concurrent_range cipher TMPDIR="$one_tmp" ZFUZZ_ONEFILE=1 \
        ZFUZZ_FROM=0 ZFUZZ_TO=4
      fuzz_seeds fuzz_range cipher TMPDIR="$one_tmp" ZFUZZ_ONEFILE=1 \
        ZFUZZ_CACHE=all ZFUZZ_OPTVARY=1 ZFUZZ_FROM=0 ZFUZZ_TO=24
      fuzz_seeds fuzz_range cipher TMPDIR="$one_tmp" ZFUZZ_ONEFILE=1 \
        ZFUZZ_ZPAGES=1 ZFUZZ_FROM=0 ZFUZZ_TO=24
      fuzz_seeds fuzz_range cipher TMPDIR="$one_tmp" ZFUZZ_ONEFILE=1 \
        ZFUZZ_KEYCHECK=1 ZFUZZ_FROM=0 ZFUZZ_TO=24
      cipher_ran onefile "TMPDIR=$one_tmp SUPDB_TEST_ONEFILE=1"
      rm -rf "$one_tmp"
      ;;
    firstread)
      say "firstread"
      # On the library built with its cipher, as the stride group is.
      # The library's own tests take no option from the switch.
      # shellcheck disable=SC2046
      SUPDB_TEST_FIRST_READ=1 cargo test --profile checked --features cipher --no-fail-fast \
        $(targets_but fuzz)
      # The count that the switch reached the two helpers the tests build
      # their stores on (tests/common, and tests/durable.rs's `base`), asked
      # for by name, so a helper gone back to the default fails here and not
      # by holding nothing.
      out=$(SUPDB_TEST_FIRST_READ=1 cargo test --profile checked --features cipher \
        --test db --test durable the_stores_here_are_checked_as_they_are_read_under_the_switch \
        -- --exact 2>&1) || {
        printf '%s\n' "$out"
        exit 1
      }
      [ "$(printf '%s\n' "$out" |
        grep -c "^test the_stores_here_are_checked_as_they_are_read_under_the_switch \.\.\. ok")" = 2 ] || {
        echo "firstread: the two counts of stores opened on their checks did not run" >&2
        exit 1
      }
      fuzz_seeds fuzz_range cipher ZFUZZ_KEYCHECK=1 ZFUZZ_FROM=0 ZFUZZ_TO=24
      fuzz_seeds fuzz_range cipher ZFUZZ_KEYCHECK=1 ZFUZZ_ZPAGES=1 \
        ZFUZZ_FROM=0 ZFUZZ_TO=24
      fuzz_seeds fuzz_range cipher ZFUZZ_KEYCHECK=1 ZFUZZ_ZPAGES=1 ZFUZZ_STRIDE=1 \
        ZFUZZ_FROM=0 ZFUZZ_TO=24
      cipher_ran firstread SUPDB_TEST_FIRST_READ=1
      ;;
    lint)
      say "lint"
      cargo clippy --locked --release --all-targets -- -D warnings
      # And built with its cipher (`cipher`), every target: the stand-ins of
      # the build without it are the other side of every guard.
      cargo clippy --locked --release --all-targets --features cipher -- -D warnings
      # The library as it ships: no tests' seams (the `testing` feature,
      # which every target above turns on through the crate's dev-dependency
      # on itself), and no read of its environment, by clippy's disallowed
      # methods under a configuration of its own (scripts/shipped).
      say "lint: the library as it ships"
      CLIPPY_CONF_DIR="$PWD/scripts/shipped" cargo clippy --locked --release --lib -- -D warnings
      CLIPPY_CONF_DIR="$PWD/scripts/shipped" cargo clippy --locked --release --lib --features cipher -- -D warnings
      # The workload that links it so (ships/, the ships group), both ways.
      say "lint: ships/"
      cargo clippy --locked --release --manifest-path ships/Cargo.toml --target-dir target/ships -- -D warnings
      cargo clippy --locked --release --manifest-path ships/Cargo.toml --target-dir target/ships-cipher \
        --features cipher -- -D warnings
      # The developer command (supdev/), every target.
      say "lint: supdev/"
      cargo clippy --locked --release --all-targets --manifest-path supdev/Cargo.toml \
        --target-dir target/supdev -- -D warnings
      # The library as the coverage-guided fuzzers build it (fuzz/, the
      # guided group): a cfg no other build sets. And their three targets
      # type-checked over it, which nothing else before main's tier builds.
      say "lint: the fuzzers' build"
      RUSTFLAGS="${RUSTFLAGS:-} --cfg supdb_guided" cargo clippy --locked --release --lib \
        --features testing,cipher --target-dir target/guided/lint -- -D warnings
      (cd fuzz && RUSTFLAGS="${RUSTFLAGS:-} --cfg supdb_guided" cargo check --locked \
        --target-dir ../target/guided/lint)
      # A target the engine does not run on is refused by its words, asked
      # of this host's compiler with the target's own cfg set.
      say "lint: the targets refused"
      mkdir -p target
      for t in 'target_endian="big"' 'target_pointer_width="32"'; do
        rustc --edition 2021 --crate-type lib --emit metadata -o target/refused.rmeta \
          -A explicit_builtin_cfgs_in_flags --cfg "$t" src/lib.rs 2>&1 |
          grep -q "^error: supdb's engine runs on" || {
          echo "lint: a build for $t is not refused" >&2
          exit 1
        }
      done
      # The macOS side of the tree's cfg guards, type-checked: every target
      # -- the library, its binaries, its unit and integration tests, its
      # examples -- as the macOS leg of CI lints them, which no Linux lint
      # can stand in for. Clippy links nothing, so the target's rust-std,
      # which rust-toolchain.toml lists, is what Rust needs; the tests' and
      # the examples' cipher (`ring`, a dev-dependency) compiles C in its
      # build script, which clang builds for the target here against
      # stand-ins for the four headers it reads of Apple's and the C
      # library's (scripts/macos-headers), freestanding, its objects never
      # linked. The library and its binaries alone were checked here for a
      # while, and the pull request's first macOS legs failed on what that
      # left out: two test seams in `vault` under `cfg(test)` alone that
      # call a module only Linux compiles, then an example's and two test
      # files' Linux calls (`posix_fadvise`, `syncfs`, `kcmp`, a thread's
      # rusage) with no guard. Skipped where the host is that target and
      # the line above was this one.
      mac=aarch64-apple-darwin
      if [ "$(rustc -vV | sed -n 's/^host: //p')" != "$mac" ]; then
        cc_mac=$(command -v clang || ls -d /usr/lib/llvm-*/bin/clang 2>/dev/null | sort -V | tail -1)
        [ -n "$cc_mac" ] || {
          echo "lint: no clang to build the macOS target's C with (apt: clang)" >&2
          exit 1
        }
        CC_aarch64_apple_darwin="$cc_mac" \
          CFLAGS_aarch64_apple_darwin="-ffreestanding -I$PWD/scripts/macos-headers" \
          cargo clippy --locked --release --all-targets --target "$mac" -- -D warnings
        CC_aarch64_apple_darwin="$cc_mac" \
          CFLAGS_aarch64_apple_darwin="-ffreestanding -I$PWD/scripts/macos-headers" \
          cargo clippy --locked --release --all-targets --features cipher --target "$mac" -- -D warnings
        cargo clippy --locked --release --all-targets --manifest-path supdev/Cargo.toml \
          --target-dir target/supdev --target "$mac" -- -D warnings
      fi
      # The library over musl, whose calls and constants in the `libc` crate
      # are fewer than glibc's: no other check compiles it so.
      say "lint: musl"
      cargo clippy --locked --release --lib --target x86_64-unknown-linux-musl -- -D warnings
      cargo clippy --locked --release --lib --features cipher --target x86_64-unknown-linux-musl -- -D warnings
      sh scripts/fmt.sh --check
      # The crate's docs, built with rustdoc's warnings denied: a link from
      # a public item's doc to a private one, or to a name that is gone,
      # is refused here. Clippy and the format read no doc link.
      say "rustdoc"
      RUSTDOCFLAGS="-D warnings" cargo doc --no-deps
      RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --features cipher
      # The door, by symbol, and its red input (scripts/door/run.sh).
      say "door"
      sh scripts/door/run.sh || exit 1
      # The seal: the read path's whole borrows take tokens only their
      # readers make, and the compiler refuses them elsewhere
      # (scripts/seal-red.sh, the red input that shows it does).
      say "seal"
      sh scripts/seal-red.sh || exit 1
      # ... and the red input of that red input: each of its checks made to
      # fail by a line of its own (scripts/seal-red-red.sh).
      sh scripts/seal-red-red.sh || exit 1
      # The cost group's red input edits the tree at named text; that each
      # text is still there is read here, in a second, since the group
      # itself runs where CI runs it and nowhere a change is gated before
      # it is pushed (scripts/cost-red.sh, COST_RED_ANCHORS).
      say "cost-red anchors"
      COST_RED_ANCHORS=1 sh scripts/cost-red.sh || exit 1
      ;;
    wasm)
      say "wasm"
      # Builds the module and the floor under -D warnings and prints their
      # sizes; the check is that the module still links, and builds clean.
      # Its red input first: a build that leaves no artifact fails it.
      sh web/build-red.sh || exit 1
      # The module whose checksums all match, for web/forged.test.mjs below,
      # in a target directory of its own; and then the one that ships, which
      # takes its place at web/supdb.wasm.
      CARGO_TARGET_DIR="$PWD/target/guided/web" \
        RUSTFLAGS="${RUSTFLAGS:-} --cfg supdb_guided" sh web/build.sh || exit 1
      mv web/supdb.wasm target/guided/web/guided.wasm || exit 1
      sh web/build.sh
      # The envelope's layout is written down in src/crypt.rs and again in
      # web/crypt.mjs; tests/data/crypt-v2.bin is what holds the two to one
      # answer, and this is the half of that the test group does not run.
      node web/crypt.test.mjs
      # The range cache held to its own contract over an OPFS whose worker
      # is killed at every storage call: a read answers with the object's
      # bytes or throws.
      node web/cache.test.mjs
      # The browser reader held to the hostile-input cases the segment
      # readers are held to (tests/hostile.rs writes them, the module reads
      # them): a trap, a misread or an open of a case every reader refuses
      # fails, and so does a dump with no cases in it.
      hd=$(mktemp -d)
      SUPDB_HOSTILE_DUMP="$hd" cargo test --profile checked --test hostile || exit 1
      [ -s "$hd/cases.tsv" ] || {
        echo "wasm: tests/hostile.rs wrote no cases" >&2
        exit 1
      }
      node web/hostile.test.mjs web/supdb.wasm "$hd" || exit 1
      rm -rf "$hd"
      # And to files whose bytes were changed and whose checksums match.
      node web/forged.test.mjs target/guided/web/guided.wasm fuzz/corpus/segment || exit 1
      # The browser reader held to the stores of this release's formats
      # checked in under tests/data/v4: every segment of a store of files
      # read against the list the engine's reader made of it.
      node web/fixture.test.mjs web/supdb.wasm || exit 1
      # What the browser library makes of a caller's arguments, a full cache
      # and a failure, and what its worker answers.
      node web/reader.test.mjs web/supdb.wasm || exit 1
      ;;
    ships)
      say "ships"
      # The library's builds in target directories of their own, one for
      # each set of its features: the red model's build changes the
      # workload's crate alone, and shares the plain build's.
      ships() { # target-dir [cargo option...]
        d=$1
        shift
        cargo build --release --manifest-path ships/Cargo.toml --target-dir "target/$d" "$@" ||
          exit 1
      }
      # The library as ships/ links it has no `testing`: the feature graph,
      # its red input (the graph with `testing` asked for) first.
      seams() { # cargo option...: whether the graph turns `testing` on
        cargo tree --manifest-path ships/Cargo.toml -e features -i supdb "$@" |
          grep -q 'supdb feature "testing"'
      }
      seams --features red-testing || {
        echo "ships: the feature graph's check did not see \`testing\` asked for" >&2
        exit 1
      }
      for f in "" "--features cipher"; do
        # shellcheck disable=SC2086
        if seams $f; then
          echo "ships: the library ships/ links has its tests' seams ($f)" >&2
          exit 1
        fi
      done
      st=$(mkdir -p target/ships-tmp && cd target/ships-tmp && pwd -P)
      # The red input: a model that loses an append in fifty, which the
      # run answers with the read that disagreed.
      ships ships --features red-model
      if TMPDIR=$st target/ships/release/supdb-ships 0 4 600 2>"$st/red.err"; then
        echo "ships: a model that loses appends was not refused" >&2
        exit 1
      fi
      grep -q '^ships: seed ' "$st/red.err" || {
        cat "$st/red.err" >&2
        echo "ships: the red run failed without naming a seed" >&2
        exit 1
      }
      ships ships
      TMPDIR=$st target/ships/release/supdb-ships 0 16 600 || exit 1
      if [ "$(uname -s)" = Linux ]; then
        ships ships-cipher --features cipher
        TMPDIR=$st target/ships-cipher/release/supdb-ships 0 16 600 || exit 1
      fi
      rm -rf "$st"
      ;;
    bench)
      say "bench"
      sh bench/scripts/check.sh build test lint figures
      ;;
    cache-suite)
      say "cache-suite"
      sh bench/scripts/check.sh build test-build
      ;;
    bench-lint)
      say "bench-lint"
      sh bench/scripts/check.sh lint
      ;;
    bench-figures)
      say "bench-figures"
      sh bench/scripts/check.sh build figures
      ;;
    bench-test-lib)
      say "bench-test-lib"
      sh bench/scripts/check.sh test-lib
      ;;
    bench-test-runs)
      say "bench-test-runs"
      sh bench/scripts/check.sh test-runs
      ;;
    perf)
      say "perf"
      # The base the head is run against, decided here as the cost and pair
      # groups' is; a row (PERF_PHASE=row) has none.
      if [ "${PERF_PHASE:-}" != row ]; then
        PERF_BASE=$(SUPDB_BASE="${PERF_BASE:-${SUPDB_BASE:-}}" sh scripts/base.sh) || exit 2
        echo "perf: ${PERF_MINUTES:+$PERF_MINUTES minutes of measuring, }the base is $PERF_BASE"
        export PERF_BASE PERF_MINUTES
      fi
      sh bench/scripts/check.sh perf || exit $?
      ;;
    enc)
      say "enc"
      sh bench/scripts/check.sh enc
      ;;
    cost)
      say "cost"
      # The red input first: a count that has not failed where it must
      # has earned no verdict on the head.
      sh scripts/cost-red.sh || exit 1
      cost_count
      ;;
    cost-red)
      say "cost-red"
      sh scripts/cost-red.sh || exit 1
      ;;
    cost-count)
      say "cost-count"
      echo "cost: the red input is not run here: it is the group cost-red," \
        "whose steps CI runs in the jobs beside this one (.github/workflows/cost.yml)"
      cost_count
      ;;
    pair)
      say "pair"
      base=$(SUPDB_BASE="${PAIR_BASE:-${SUPDB_BASE:-}}" sh scripts/base.sh) || exit 1
      echo "pair: the base is $base"
      # Worse (1) and did-not-run (2) are told apart by each of the three.
      if [ -n "${PAIR_DUETS:-}" ]; then
        # shellcheck disable=SC2086
        PERF_BASE=$base sh bench/scripts/duet.sh all $PAIR_DUETS || exit $?
      else
        # The red input first, as the cost group's: a gate that has not
        # failed a tenth made by hand has earned no verdict on the head.
        sh bench/scripts/pair-gate.sh --red || exit $?
        sh bench/scripts/pair-gate.sh "$base" || exit $?
      fi
      ;;
    lists)
      say "lists"
      # What holds a tier to its limit, and a merge to main's verdict.
      python3 scripts/tier.py --self-test || exit 1
      python3 scripts/said.py --self-test || exit 1
      sh scripts/main-green.sh --self-test || exit 1
      # The red input first, as the cost group's: a check that has not
      # failed where it must has earned no verdict on the tree.
      sh scripts/ratchet-red.sh || exit 1
      sh scripts/ratchet.sh || exit 1
      # Every commit after the same base carries a signature
      # (scripts/signed.sh), its red input first.
      sh scripts/signed.sh --red || exit 1
      sh scripts/signed.sh || exit 1
      # Every note, path, arm and script cited at a commit is in that
      # commit's tree (scripts/cited.py), its red inputs first. Needs the pull requests' refs, and exits 2 without.
      python3 scripts/cited.py --red || exit $?
      python3 scripts/cited.py || exit $?
      # Every link in the tracked Markdown names a file of the tree, and
      # a heading of it where it names one (scripts/links.py).
      python3 scripts/links.py --red || exit 1
      python3 scripts/links.py || exit 1
      # The glossary and the design name what the source holds, by path
      # and by item, and the design keeps its length and its table of the
      # source (scripts/named.py).
      python3 scripts/named.py --red || exit 1
      python3 scripts/named.py || exit 1
      # The design's cost figures are the row's and the source's
      # (scripts/costs.py).
      python3 scripts/costs.py --red || exit 1
      python3 scripts/costs.py || exit 1
      # The second reader, written from docs/layout.md alone, reads each
      # checked-in store in the clear that has an expected.txt to what that
      # says, its red inputs (a segment's key section, or its extension,
      # damaged) first (scripts/layout.py).
      for f in tests/data/v4/*/ tests/data/v0.1.0/*-clear/; do
        python3 scripts/layout.py --red "$f" || exit 1
        python3 scripts/layout.py "$f" || exit 1
      done
      # The script the prune workflow runs (.github/workflows/prune.yml)
      # deletes branches, and no change's check runs it: its red input, a
      # remote with a branch for each rule and each refusal, is its only
      # run before a person's.
      sh scripts/prune.sh --red || exit 1
      ;;
    cover)
      say "cover"
      sh scripts/cover.sh || exit 1
      ;;
    fuzz)
      say "fuzz"
      sh scripts/fuzz.sh || exit 1
      ;;
    guided)
      say "guided"
      sh scripts/guided.sh || exit 1
      ;;
    cipher)
      say "cipher"
      # Every test on the library built with its cipher (`cipher`): the
      # test group's whole run on the other build, so that a test the
      # feature reaches into, a store in the clear's among them, is run on
      # both. Then the count that the build's own tests ran.
      # shellcheck disable=SC2046
      cargo test --profile checked --features cipher --no-fail-fast --lib $(targets_but)
      cipher_ran cipher ""
      ;;
    msrv)
      say "msrv"
      # The manifests' `rust-version`, installed beside the pinned toolchain
      # by `sh scripts/deps.sh oldest` and never here, as the tsan group's
      # nightly is by its own install: a group that installs what it checks
      # with has checked the install. Where it is missing, the group did not
      # run (exit 2), which is no pass. The script refuses manifests that
      # name two versions or none.
      old=$(sh scripts/toolchain.sh --oldest-name) || exit 1
      RUSTUP_AUTO_INSTALL=0 rustc +"$old" --version >/dev/null 2>&1 || {
        echo "msrv: no toolchain $old, the manifests' rust-version: sh scripts/deps.sh oldest" >&2
        exit 2
      }
      # `cargo +NAME` and not the environment: a `+` rustup has no
      # toolchain for installs one unasked, so the builds below would be
      # of whatever that fetched, and this is the one the script held to
      # its version.
      have=$(RUSTUP_AUTO_INSTALL=0 cargo +"$old" --version) || exit 1
      case "$have" in
        "cargo $old."* | "cargo $old "*) ;;
        *)
          echo "msrv: the manifests name $old and cargo +$old is: $have" >&2
          exit 1
          ;;
      esac
      echo "msrv: building with $have"
      RUSTUP_AUTO_INSTALL=0 cargo +"$old" build --locked --all-targets \
        --target-dir target/msrv
      RUSTUP_AUTO_INSTALL=0 cargo +"$old" build --locked --lib \
        --target wasm32-unknown-unknown --target-dir target/msrv
      # The suite's tests need the engine's seams (`testing`), as its own
      # check builds them.
      (cd bench && RUSTUP_AUTO_INSTALL=0 cargo +"$old" build --locked \
        --features testing --all-targets --target-dir target/msrv)
      ;;
    tsan)
      say "tsan"
      sh scripts/tsan.sh || exit 1
      ;;
    asan)
      say "asan"
      sh scripts/asan.sh || exit 1
      ;;
    miri)
      say "miri"
      sh scripts/miri.sh || exit 1
      ;;
    loom)
      say "loom"
      sh scripts/loom.sh || exit 1
      ;;
    cross-arm)
      say "cross-arm"
      for t in aarch64-linux-gnu-gcc qemu-aarch64-static; do
        command -v "$t" >/dev/null 2>&1 || {
          echo "cross-arm: no $t: apt-get install gcc-aarch64-linux-gnu qemu-user-static" >&2
          exit 2
        }
      done
      out=$(CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc \
        CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUNNER="qemu-aarch64-static -L /usr/aarch64-linux-gnu" \
        CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS="--cfg supdb_emulated" \
        RUST_BACKTRACE=0 \
        cargo test --profile checked --target aarch64-unknown-linux-gnu --lib 2>&1) || {
        printf '%s\n' "$out"
        exit 1
      }
      printf '%s\n' "$out"
      # A word after `--lib` is a filter, and a run that filtered every
      # test out is green by its exit status: the run has to have run some
      # and filtered none.
      printf '%s\n' "$out" | grep -q '^test result: ok\. [1-9][0-9]* passed; 0 failed; [0-9]* ignored; 0 measured; 0 filtered out' || {
        echo "cross-arm: the run did not run every test it compiled" >&2
        exit 1
      }
      ;;
    machine)
      say "machine"
      # The suite's machine capture, read on an Apple Silicon host: the
      # detector once read a /sys path macOS does not have and defaulted to
      # a 64-byte line where the lines are 128. `bench machine` exits
      # non-zero where it defaulted the line size, and the capture has to
      # say it read 128.
      [ "$(uname -s) $(uname -m)" = "Darwin arm64" ] || {
        echo "machine: an Apple Silicon host's check, and this is $(uname -s) $(uname -m)" >&2
        exit 2
      }
      (cd bench && cargo build --release --bin bench) || exit 1
      t=$(sh bench/scripts/target.sh bench) || exit 2
      m=$("$t/release/bench" machine) || {
        printf '%s\n' "$m"
        exit 1
      }
      printf '%s\n' "$m"
      for want in '"cache_line_detected": true' '"cache_line": 128'; do
        printf '%s\n' "$m" | grep -qF "$want" || {
          echo "machine: the capture does not say $want" >&2
          exit 1
        }
      done
      ;;
    fscrypt)
      say "fscrypt"
      if [ -z "${SUPDB_FSCRYPT_DIR:-}" ] || [ -z "${SUPDB_FSCRYPT_IMAGE:-}" ]; then
        echo "fscrypt: SUPDB_FSCRYPT_DIR and SUPDB_FSCRYPT_IMAGE are not set. Make them with" >&2
        echo "  sudo sh scripts/fscrypt.sh up /mnt/supdb-fscrypt \"\$(id -u):\$(id -g)\"" >&2
        echo "and export the two lines it prints." >&2
        exit 2
      fi
      # The build with the cipher: one of the tests is of a store under it.
      out=$(cargo test --profile checked --features cipher --test dirkey -- --ignored 2>&1) || {
        printf '%s\n' "$out"
        exit 1
      }
      printf '%s\n' "$out"
      # A test renamed or no longer ignored is a test this group stopped
      # running, and a run of none is green: each is asked for by name.
      for t in \
        a_store_under_a_key_is_ciphertext_on_the_device_and_reads_as_itself \
        a_locked_store_is_refused_by_name_and_opens_under_its_key \
        a_policy_that_may_not_be_asked_for_is_told_by_the_directorys_attributes \
        a_directory_under_one_key_refuses_a_store_under_another \
        a_wrong_key_refused_leaves_the_store_open_under_it_alone \
        a_store_kept_one_way_is_refused_the_other \
        a_store_under_a_key_left_by_a_crash_reopens_with_every_acknowledged_commit \
        a_creation_over_a_store_under_a_key_is_refused_and_changes_nothing; do
        printf '%s\n' "$out" | grep -q "^test $t \.\.\. ok" || {
          echo "fscrypt: $t did not run" >&2
          exit 1
        }
      done
      ;;
    *)
      echo "unknown group: $g" >&2
      echo "groups: $ALL (the default), unit unit-two test-sync test-power test-durable test-rest test-fuzz unit-cipher modes bench-lint bench-figures bench-test-lib bench-test-runs cache-suite perf cost cost-red cost-count fscrypt cross-arm tsan asan miri loom machine enc cover fuzz guided msrv cipher" >&2
      exit 2
      ;;
  esac
done

printf '\nall checks passed: %s\n' "$groups"
