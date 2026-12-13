#!/bin/sh
# The checks. CI calls this script with these names, so a green run here is
# a green run there.
#
#   sh scripts/check.sh              # every group
#   sh scripts/check.sh lint quick   # some groups
#
# build  the crate, release
# test   unit tests, under the release profile with the arithmetic and the
#        invariants checked -- see [profile.checked] in Cargo.toml
# lint   clippy -D warnings, rustfmt --check, the shell inside the workflows
# figures the committed figures under docs/figures/ are what `bench figures`
#        draws from runs/ (scripts/figures.sh --check)
# quick  the suite at the head against the suite at its base (QUICK_BASE),
#        a quick row of one rep from each build a round, alternated a
#        process at a time in two sittings with the order flipped, the row
#        split into slices read as one family (scripts/quick-gate.sh, which
#        says what it fails); then the head's rounds as one row against
#        runs/, a report of drift, and the figures from it. A timing run:
#        nothing else may be running on the machine. QUICK_PHASE,
#        QUICK_SLICE and QUICK_SITTING run one phase, as CI's jobs do; ARMS=a,b runs those
#        arms alone, and KEYS=ids the row over random ids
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

groups="${*:-build test lint figures quick}"
say() { printf '\n== %s ==\n' "$1"; }

for g in $groups; do
  case "$g" in
    build)
      say build
      cargo build --release
      ;;
    test)
      say test
      # The library, the binary and the test targets: the examples hold no
      # tests, and each links RocksDB into a binary of a third of a
      # gigabyte, twenty of them, which filled this host's disk allowance;
      # `lint` compiles every one of them under clippy (`--all-targets`).
      # Under `testing`, the engine's seams: a test here holds a merge
      # (`Db::hold_merge_start`), and the library refuses its tests without
      # the feature.
      cargo test --profile checked --features testing --lib --bins --tests
      # And on the engine built with its cipher (`cipher`), the tests that
      # open the suite's cipher arms, which the default build refuses by
      # name: each asked for by name, since a test renamed is a test this
      # group stopped running and a run of none is green. Linux alone makes
      # a store under a cipher; elsewhere the build is compiled and none run.
      out=$(cargo test --profile checked --features testing,cipher --lib -- --exact \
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
      cargo clippy --release --features testing --all-targets -- -D warnings
      cargo clippy --release --features testing,cipher --all-targets -- -D warnings
      # And the suite as it is timed: the library and the binary on the
      # engine as it ships, without its seams.
      cargo clippy --release --lib --bins -- -D warnings
      sh scripts/fmt.sh --check
      sh scripts/workflows.sh
      python3 scripts/policy_defaults.py
      python3 scripts/bank_commit.py --self-test
      python3 scripts/alternate.py --self-test
      sh scripts/quick-gate.sh --self-test
      sh scripts/pair-gate.sh --self-test
      sh scripts/target.sh --self-test
      python3 scripts/rocksdb_platform.py
      ;;
    figures)
      say figures
      cargo build --release --bin bench
      sh scripts/figures.sh --check
      ;;
    enc)
      say enc
      # A target directory of its own: the two builds differ in their
      # features, and one written over the other is `lmdb` refused, or the
      # encrypted arms refused, in the middle of somebody's pairing. With
      # the engine's cipher (`cipher`): the roster's `supdb-cipher` is the
      # engine under one, which a build without it refuses.
      cargo build --release --no-default-features --features enc,cipher --target-dir target-enc --bin bench
      cargo clippy --release --no-default-features --features enc,cipher --target-dir target-enc --lib --bins -- -D warnings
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
    quick)
      say quick
      # The head against its base, every arm of the quick row, its slices
      # read as one family (scripts/quick-gate.sh); the phase and the slice
      # from CI's jobs, every phase where none is named. The base is the
      # engine's scripts/check.sh's to decide (QUICK_BASE).
      sh scripts/quick-gate.sh "${QUICK_PHASE:-all}"
      ;;
    *)
      echo "unknown group: $g (build test lint figures quick)" >&2
      exit 2
      ;;
  esac
done
echo
echo "all checks passed: $groups"
