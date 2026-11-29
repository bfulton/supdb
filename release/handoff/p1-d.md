# Phase 1, track D: handoff

Track D covers the reviewer's groups PR22 to PR29. PR22 to PR27 are on
`claude/supdb-pretag-p1-d` up to `1f93efc`. Each of those groups was
gated with `sh scripts/check.sh` and counted with `sh scripts/cost.sh`
against the group's base.

PR28 and PR29 are below as patches on `1f93efc`, in
`release/handoff/p1-d-pr28-29/`. Apply them in order with `git am`.
**None of them is gated.** Neither `sh scripts/check.sh` nor
`sh scripts/cost.sh` ran on them. PR29's `sh scripts/deps.sh openssl`
and `enc` group did not run either.

Before each commit was written, it was built under `--profile checked`
with no warnings, and the test binaries it touches were run under that
profile, along with the suite's `engines::` tests and
`bench/scripts/policy_defaults.py`.

## 0001: PR28, manifest (not gated)

- `Options::manifest_slots` and `manifest_spare` are inlined on.
  - The rename publish shape goes, along with the rename shape's open and
    the queue stop at its failed publish.
  - Its seams go: `vault::sync_dir_as`, `DirSync`, `hook_dir_sync` and
    `Options::fail_open_alt_removal`.
- What stays:
  - an open of a store with one slot file still makes the other slot
    file, with a directory fsync before and after;
  - the open still sweeps `manifest.prev-*` spares;
  - a version-1 manifest still reads as sequence zero.
- `one_file` is now refused only beside `manifest_pending`.
- Arms deleted: `supdb-manifestrename`, `supdb-ingestmanifestrename`,
  `supdb-manifestfree` and `supdb-ingestmanifestfree`.
- Tests:
  - `tests/durable.rs` loses its rename-arm section and the tests that
    move a store between the shapes.
  - `an_open_makes_no_slot_file_it_does_not_find` is rewritten.
  - `a_crossing_slots_open_fsyncs_the_directory_around_the_slot_file_it_makes`
    is new. Its mutant, the open without the fsync before the file,
    fails both cases.
- Checks run: whole `db` and `durable` binaries, `onefile`, `runlog`,
  `source`, the suite's `engines::` tests and `policy_defaults`.

## 0002: PR29, merge-ahead (not gated)

- `Options::merge_read_ahead` is deleted, refuted. A plain store's merge
  asks nothing ahead; under a cipher it still asks, by
  `merge_read_ahead_cipher`.
- Arm deleted: `supdb-mergeahead`.
- Tests: `tests/db.rs`'s plain-store ask test is deleted. Its warm half,
  "asks nothing where its inputs are resident", is held by no test now.
- `cost-entries.txt`: the reason on `Blob::record_offset` is reworded.

## 0003: PR29, cipher-cache (not gated)

- `StoreCipher::cache_half_at_open` and `chunks_apart` are inlined off.
- `default_cache` goes, and with it two lines of `couplings.txt`. The
  wall probe's literals in `tests/source.rs` drop by one to match.
- `Pager::keep_apart` stays, `#[cfg(test)]`, as a unit test's control.
- `StoreCipher::drops_keep_plaintext` stays as a hidden seam, because
  `tests/zpages.rs` runs it as its control. Only its arm goes, along with
  `drops_keep_plaintext_set`.
- Arms deleted, with their `bench/DESIGN.md` lines: `supdb-cipherhalf`,
  `supdb-cipherzstridehalf`, `supdb-cipherzstrideapart` and
  `supdb-cipherautodropskeep`.

## 0004: PR29, crypt-envelope (not gated)

- `ReadOptions::populate` is inlined on and `huge_pages` is deleted.
- `examples/crypt_cost.rs` loses its `kept+populate` and `kept+huge`
  variants.

## Still held back

- `SegmentOptions::compact_records`. A store written with it off is still
  format 0007, and only the all-full-segment tests hold the reader of a
  full record that would have been compact.
- `BackgroundIo` and `seal_sync_every` stay; `options.csv` marks them
  keep-stable.

## Flakes seen

None of these reproduced alone at the head or the base:

- the cipher-cache tests in `cipher_looks` and `tests/cipher.rs`;
- `durable`'s `a_drain_names_its_runs_segment_durable_before_it_answers`
  and `a_runs_close_whose_fsync_failed_is_named_by_no_manifest`;
- `db`'s `a_merge_in_flight_at_a_crash_is_through_before_the_crash_returns`.
