#!/bin/sh
# The checks. CI calls this script with these names, so a green run here is
# a green run there.
#
#   sh scripts/check.sh              # every group
#   sh scripts/check.sh lint perf    # some groups
#
# build  the crate, release
# test   unit tests, under the release profile with the arithmetic and the
#        invariants checked -- see [profile.checked] in Cargo.toml. In two
#        halves: test-lib, the library's, the binary's and tests/plan.rs,
#        and test-runs, every other file of tests/; test-build is the
#        build they share, for a cache
# lint   clippy -D warnings, for this host and for macOS, rustfmt --check,
#        the shell inside the workflows
# figures the committed figures under docs/figures/ are what `bench figures`
#        draws from runs/ (scripts/figures.sh --check), and every figure
#        in the README's results is what `bench cells` counts of the rows
#        it names, a damaged copy of it refused first (`bench readme`)
# perf   the engine as it stands against its base (PERF_BASE, or the commit
#        ../scripts/base.sh names where it is not set), every test of
#        the duet's order (scripts/duet.sh), or PERF_MINUTES of them, or
#        the share PERF_SHARD=I/N names. A timing run: nothing else may be
#        running on the machine
#        PERF_PHASE=row is the other measurement, apart from that:
#        one quick-scale run of every arm on this host, written under
#        runs-ci/ (ignored) as the row the series takes from a hosted run
#        (scripts/hosted_rows.py), then the gate against runs/ as a report
#        and the figures; ARMS=a,b says so in runs-ci/partial, since a row
#        of some arms is a look and never the series'
# enc    the encrypted comparators (Cargo.toml, feature `enc`): the binary
#        built with LMDB's 1.0 line and RocksDB's encrypted Env in the
#        released LMDB's place, linted, the arms' own tests run and each
#        required by name, and every arm of the encrypted roster opened and
#        run once at the smallest rung. Not in the default set: it is a
#        second build of RocksDB, in a target directory of its own
#        (target-enc) so that the default binary is not replaced under a
#        measurement, and it needs OpenSSL's headers
#
# Every gate this repository has broken has broken the same way: a check
# that was not running, or one reporting a verdict it had not earned. This
# script is the definition of the suite's checks; the engine's scripts/check.sh
# calls it by group name and adds nothing.
set -eu
cd "$(dirname "$0")/.."

groups="${*:-build test lint figures perf}"
say() { printf '\n== %s ==\n' "$1"; }

# cargo, with the C++ compiled for its ordinary objects alone. The tests link
# no others (`build.rs`, `whole`), and to compile each file of RocksDB for
# both takes a cold build past the half of a ci job.
plain_cargo() {
  var=CXXFLAGS_$(rustc -vV | sed -n 's/^host: //p' | tr - _)
  flags=$(sed -n "s/^$var *= *\"\(.*\)\"\$/\1/p" .cargo/config.toml)
  [ -n "$flags" ] || { echo "check: .cargo/config.toml has no $var" >&2; return 2; }
  flags=$(printf '%s\n' "$flags" | sed 's/ -flto=auto -ffat-lto-objects / /')
  case "$flags" in *-flto*) echo "check: $var still asks -flto: $flags" >&2; return 2 ;; esac
  env "$var=$flags" cargo "$@"
}

# clippy, with no RocksDB compiled: it links nothing, and the crate's build
# script compiles nothing where it is told of a directory with the library.
# In a target directory of its own, or the next build would compile RocksDB
# again.
clippy() { ROCKSDB_LIB_DIR=/nonexistent cargo clippy --locked --target-dir target/lint "$@"; }

# The suite under clippy, every way it is built, for the host or for the
# target the arguments name.
lint_suite() {
  clippy "$@" --release --features testing --all-targets -- -D warnings
  clippy "$@" --release --features testing,cipher --all-targets -- -D warnings
  # And the suite as it is timed: the library and the binary on the
  # engine as it ships, without its seams.
  clippy "$@" --release --lib --bins -- -D warnings
  # Without a comparator, with each alone and with none.
  for with in "" lmdb rocksdb faster lmdb,faster; do
    clippy "$@" --release --no-default-features --features "$with" --lib --bins -- -D warnings
  done
  # And the tests and the examples, with none.
  clippy "$@" --release --no-default-features --features testing --all-targets -- -D warnings
}

for g in $groups; do
  case "$g" in
    build)
      say build
      cargo build --release
      ;;
    test)
      # The two halves below, which the ci tier gives a machine each.
      sh scripts/check.sh test-lib test-runs
      ;;
    test-build)
      say test-build
      plain_cargo test --profile checked --features testing --lib --no-run
      ;;
    test-runs)
      say test-runs
      # Every file of tests/ but plan.rs, the longest, which test-lib runs.
      set --
      for f in tests/*.rs; do
        [ "$f" = tests/plan.rs ] || set -- "$@" --test "$(basename "$f" .rs)"
      done
      plain_cargo test --profile checked --features testing --no-fail-fast "$@"
      ;;
    test-lib)
      say test-lib
      # The library, the binary and the test targets: the examples hold no
      # tests, and each links RocksDB into a binary of a third of a
      # gigabyte, twenty of them, which filled this host's disk allowance;
      # `lint` compiles every one of them under clippy (`--all-targets`).
      # Under `testing`, the engine's seams: a test here holds a merge
      # (`Db::hold_merge_start`), and the library refuses its tests without
      # the feature.
      # A binary that fails keeps none behind it from running.
      plain_cargo test --profile checked --features testing --no-fail-fast --lib --bins --test plan
      # And on the engine built with its cipher (`cipher`), the tests that
      # open the suite's cipher arms, which the default build refuses by
      # name: each asked for by name, since a test renamed is a test this
      # group stopped running and a run of none is green. Linux alone makes
      # a store under a cipher; elsewhere the build is compiled and none run.
      out=$(plain_cargo test --profile checked --features testing,cipher --lib -- --exact \
        engines::tests::the_dirkey_arm_asks_the_kernel_and_the_cipher_arms_a_cipher \
        engines::tests::the_cipher_arms_differ_from_supdb_cipher_in_their_one_option \
        engines::tests::the_memory_arms_differ_from_supdb_in_their_option_alone 2>&1) || {
        printf '%s\n' "$out"
        exit 1
      }
      printf '%s\n' "$out"
      if [ "$(uname -s)" = Linux ]; then
        for t in \
          the_dirkey_arm_asks_the_kernel_and_the_cipher_arms_a_cipher \
          the_cipher_arms_differ_from_supdb_cipher_in_their_one_option \
          the_memory_arms_differ_from_supdb_in_their_option_alone; do
          printf '%s\n' "$out" | grep -q "^test engines::tests::$t \.\.\. ok" || {
            echo "test: the cipher build's $t did not run" >&2
            exit 1
          }
        done
      fi
      ;;
    lint)
      say lint
      lint_suite
      # And for macOS, type-checked from here: a guard's other side, a test's
      # Linux call or a constant that only a Linux test reads was red in the
      # hosted macOS job alone, hours behind the request. Skipped where the
      # host is that target and the line above was this one.
      mac=aarch64-apple-darwin
      if [ "$(rustc -vV | sed -n 's/^host: //p')" != "$mac" ]; then
        say "lint: $mac"
        ls "$(rustc --print sysroot)/lib/rustlib/$mac/lib"/libstd-*.rlib >/dev/null 2>&1 || {
          echo "lint: no std for $mac: sh ../scripts/toolchain.sh installs it" >&2
          exit 1
        }
        [ -x scripts/no-cc.sh ] || {
          echo "lint: no scripts/no-cc.sh to stand in for the target's C compiler" >&2
          exit 1
        }
        (
          export CC_aarch64_apple_darwin="$PWD/scripts/no-cc.sh"
          export CXX_aarch64_apple_darwin="$PWD/scripts/no-cc.sh"
          export AR_aarch64_apple_darwin="$PWD/scripts/no-cc.sh"
          # RocksDB's C header, bound with clang's own headers alone.
          export BINDGEN_EXTRA_CLANG_ARGS_aarch64_apple_darwin=-ffreestanding
          lint_suite --target "$mac"
        )
      fi
      # The first engine's shim (vendor/v0), with the compiler the suite
      # is linted with: its own build is the compiler its directory names
      # (scripts/v0.sh), which installs no clippy. A target of its own,
      # since it is a workspace of its own.
      cargo clippy --locked --release --manifest-path vendor/v0/Cargo.toml --target-dir target/v0-lint -- -D warnings
      sh scripts/fmt.sh --check
      sh scripts/workflows.sh
      python3 scripts/policy_defaults.py
      python3 scripts/hosted_rows.py --self-test
      python3 scripts/embeds.py --self-test
      python3 scripts/band_depth.py --self-test
      python3 scripts/alternate.py --self-test
      python3 scripts/duet.py --self-test
      python3 scripts/comparators.py --self-test
      python3 scripts/final_rows.py --self-test
      sh scripts/pair-gate.sh --self-test
      sh scripts/target.sh --self-test
      sh scripts/whole.sh --self-test
      sh scripts/fetch.sh --self-test
      python3 scripts/rocksdb_platform.py
      ;;
    figures)
      say figures
      cargo build --release --bin bench
      sh scripts/figures.sh --check
      t=$(sh scripts/target.sh) || exit 2
      sh scripts/whole.sh "$t/release/bench"
      "$t/release/bench" readme --red ../README.md
      "$t/release/bench" readme ../README.md
      ;;
    enc)
      say enc
      # A target directory of its own: the two builds differ in their
      # features, and one written over the other is `lmdb` refused, or the
      # encrypted arms refused, in the middle of somebody's pairing. With
      # the engine's cipher (`cipher`): the roster's `supdb-cipher` is the
      # engine under one, which a build without it refuses.
      cargo build --release --no-default-features --features enc,cipher --target-dir target-enc --bin bench
      cargo clippy --locked --release --no-default-features --features enc,cipher --target-dir target-enc --lib --bins -- -D warnings
      out=$(cargo test --profile checked --no-default-features --features enc,cipher,testing --target-dir target-enc --lib enc:: 2>&1) || {
        printf '%s\n' "$out"
        exit 1
      }
      printf '%s\n' "$out"
      # A test renamed is a test this group stopped running, and a run of
      # none is green: each is asked for by name.
      for t in \
        the_encrypted_comparators_keep_their_keys_from_the_device \
        the_encrypted_rocksdb_reads_its_table_files \
        the_streams_counter_is_the_iv_plus_the_block \
        the_lmdb_hook_is_aes_256_gcm_written_from_the_input \
        reader_threads_over_an_encrypted_lmdb_read_what_was_written; do
        printf '%s\n' "$out" | grep -q "^test engines::enc::tests::$t \.\.\. ok" || {
          echo "enc: $t did not run" >&2
          exit 1
        }
      done
      # Every arm of the encrypted roster opened and run through every pass
      # once, at the smallest rung: a check that each runs, not a timing --
      # no rate of it is read or kept.
      smoke=$(mktemp -d)
      ./target-enc/release/bench run --scale quick --top 10000 --bottom 10000 --reps 1 --arms enc --out "$smoke" || {
        rm -rf "$smoke"
        exit 1
      }
      rm -rf "$smoke"
      ;;
    perf)
      say perf
      if [ "${PERF_PHASE:-}" = row ]; then
        # One row of every arm on this host, the series' measurement
        # (`main.yml`'s `perf-record` legs), apart from the pairing's verdict.
        cargo build --release --bin bench
        bin="$(sh scripts/target.sh)/release/bench"
        rm -rf runs-ci
        # `ARMS`, where set, names the arms to run (`main.yml`'s `arms` input): a
        # reader reproducing a row runs two arms in a fraction of the time.
        # `KEYS`, where set, names the keys' shape (`main.yml`'s `keys` input,
        # `bench run --keys`): `ids` takes the row of random ids, a series
        # of its own beside the numbered keys'. The loop above runs over
        # `$groups`, so the positional parameters are free to hold the
        # run's options.
        arms="${ARMS:-}"
        keys="${KEYS:-}"
        set -- --scale quick --out runs-ci
        if [ -n "$arms" ]; then
          set -- "$@" --arms "$arms"
        fi
        if [ -n "$keys" ]; then
          set -- "$@" --keys "$keys"
        fi
        # A row of some arms is a look: the run says so beside it, before
        # its first pass, where whoever takes a run's rows for the series
        # reads it (scripts/hosted_rows.py).
        if [ -n "$arms" ]; then
          mkdir -p runs-ci
          printf '%s\n' "$arms" > runs-ci/partial
        fi
        "$bin" run "$@"
        # Then the gate against the committed series, a report of drift as
        # it is no pairing: its 1, a regression, and
        # its 3, a class short of its window, are read and fail nothing;
        # its 4 is a row that is no whole measurement, and its 2, or any
        # other exit, a gate that did not run. A row a kill
        # cut is not under runs-ci/quick/, and the gate reads none.
        st=0
        # A run of some arms is not asked for the others' cells.
        "$bin" gate runs-ci/quick/*.json --runs runs ${arms:+--cut} || st=$?
        case $st in
          0 | 1 | 3) ;;
          4)
            echo "perf: the row is no whole measurement, by the gate's words above" >&2
            exit 1
            ;;
          *)
            echo "perf: the series' gate exited $st" >&2
            exit 2
            ;;
        esac
        # And the figures, from the row just written, so the renderer is
        # exercised on every host the checks run on.
        "$bin" figures --runs runs-ci --out runs-ci/figures --scale quick
      else
        # The engine against its base, PERF_BASE, as duets.
        [ -n "${PERF_BASE:-}" ] || PERF_BASE=$(sh ../scripts/base.sh) || exit 2
        export PERF_BASE
        sh scripts/duet.sh "${PERF_MINUTES:-all}"
      fi
      ;;
    *)
      echo "unknown group: $g (build test lint figures perf)" >&2
      exit 2
      ;;
  esac
done
echo
echo "all checks passed: $groups"
