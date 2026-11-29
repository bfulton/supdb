# Flake hunt 1: the `test` and `stride` groups, and the CI history

The tree is `abeecbdd`. Every time is UTC. No timing run was made. A probe
is a patch under `release/findings/flake-hunt-1/` that applies to
`abeecbdd`. It adds a seam behind an environment variable, and it is never
committed to `src/` or `tests/`.

Read with `release/findings/flakes.md` on `claude/supdb-pretag-flakes`,
which owns the cipher cache tests, `cipher_looks`, the room-following pager
test, the durable run-close, drain and fsync-failed-close tests, and the
two `tests/settle.rs` copy tests. Those are not taken up here.

## The table

| Test | Where seen | Cause | Evidence (a command) | State |
|---|---|---|---|---|
| `tests/db.rs` `a_commit_that_freezes_leaves_the_carry_to_the_upkeep_thread`: "the thread made the pass" | CI run 45910250515, `test (ubuntu-24.04)`, `stride`, main `3706d2bf`, 2026-11-26 23:36 | **The test's premise.** The upkeep thread counts a pass (`lend.passes.fetch_add`, `src/db.rs` `keep_upkeep`) after `upkeep_pass` returns, and the pass has published `forms_at` before it returns. The test waited for `forms_position() != usize::MAX` and then read `upkeep_counts()[0]` once, which can fall between the publish and the count. | On `316c29aa`, `git apply release/findings/flake-hunt-1/late-pass-count.diff` (for the old test, `git revert --no-commit 6adbdc2c` first and `late-pass-count-old.diff`), then `SUPDB_TEST_STRIDE=1 PROBE_HOLD_TAKE=$TMPDIR/hold PROBE_LATE_PASS_COUNT=$TMPDIR/go $B --exact a_commit_that_freezes_leaves_the_carry_to_the_upkeep_thread` (B = `cargo test --profile checked --test db --no-run`) | **Fixed** in `6adbdc2c`; the seam `316c29aa`. Forced: the old test red 4 of 4 with the hosted message, the new one green 4 of 4; the mutant (the thread's count removed) fails the new one at its bound |
| `tests/zpages.rs` `a_merges_outputs_are_built_in_the_block_form_where_the_room_is_short`: `NotFound` at the read of a listed form file | CI run 45987518586, `test (ubuntu-24.04)`, `stride`, `0b2699d5`, 2026-11-27 11:20 | **The test's premise (named from the code, not yet forced).** `form_files` lists every `zpg-*` name, `zpg-dead-*` included, and then reads each one. The segment work renames a retired partition's form file to a dead name and unlinks its spares at its idle tick (`Maint::sweep_spares`). Both happen on its own schedule, after `merges_in_flight() == 0`. | Hunt 2 forced it red 4 of 4 and fixed it (`live_form_files`) | **Fixed on `claude/supdb-pretag-flake-hunt-2`** at `2648e8d`, with its stride sibling |
| `tests/zpages.rs` `a_merges_outputs_have_their_form_files_when_it_lands`: `sample_refreshed 0` with `sel_installs 1` (zpages.rs:10329) | From @parent: phase 1 track A, 2 of 6 instances beside a whole gate run | **The test's premise, forced.** A sample in flight when the builds end is taken in after them, finds every file on disk, and the selector installs from it at the partitions' generation; no refresh is asked for. Failing counts: `samples: 2`, `sample_refreshed: 0`, `sel_installs: 1`, the second sample `on_disk 3` | `release/findings/zpages-flakes/sample-probe.diff` on `fcf1842f`, `PROBE_SAMPLE_UNTIL_BUILDS=2`, four at once: old test red 8 of 8, the mutant (the wait removed) red 8 of 8, the fix green 8 of 8 (`release/findings/zpages-flakes.md`, 1) | **Fixed** in the test (`fcf1842f`): every sample taken in before the builds are let go, by the new count `ZCounts::samples_collected`, and none started after |
| `tests/db.rs` `a_merge_in_flight_at_a_crash_is_through_before_the_crash_returns`: "the merge's outputs" (none written) | From @parent: phase 1 track D's gate at `dd711a8`, `stride`, once | **The engine's test machinery.** No invariant broke: when the crash returned, nothing of the store was running. A counted thread waiting under a test's hold read the hold, then asked `Life::held` whether the store was dead, and took the hold as standing for good if so. The test lifted the hold and crashed between those two reads, so the merge it had let go parked with its outputs unwritten. | On `abeecbdd`, `git apply release/findings/flake-hunt-1/hold-gap-old.diff`, then `PROBE_HOLD_GAP=1 $B --exact a_merge_in_flight_at_a_crash_is_through_before_the_crash_returns` (B = `--test db`): red 4 of 4. On `ecaea0a9`, `hold-gap.diff`: green 4 of 4. | **Fixed** in `ecaea0a9`: `Life::held_while` reads the hold again once the store is dead, for the four waits on a test's hold bit, which only `#[doc(hidden)]` seams set. Green 2 of 2 plain and 2 of 2 under `SUPDB_TEST_STRIDE`. The mutant without the re-read is red 4 of 4 at the forced phase |
| `tests/db.rs` `readers_on_threads_keep_answering_beside_three_frozen_tables`: watchdog "a freeze waited for a held seal: the list had no room", `stride` | From @parent: phase 1 track A at `fac7f89`. Here: 9 of 2,730 at `fac7f89` and 8 of 2,778 at `abeecbdd`, six at a time beside a gate | **The test's premise.** A commit's own threshold seal took the fourth place. The test set `seal_bytes: 1 << 30` so that only its seals would freeze, but `seal_max_pct` (10) caps a commit's seal at a tenth of the store, floored at 1 MB. Each release loop commits until the landings are done, so under load the live table reached 1 MB, and a commit in the next held round froze a table of its own. A trace (`freeze-trace.diff`, `PROBE_FREEZE=1`) shows `commit → seal → seal_live → land_seal` waiting with three frozen, after a freeze at `mem_bytes 1048750`. | `git apply release/findings/flake-hunt-1/full-table-old.diff` (on the test before) or `full-table.diff` (on the fix), then `PROBE_FULL_TABLE=1 $B --exact readers_on_threads_keep_answering_beside_three_frozen_tables` | **Fixed** in `fbf78f9f`, `seal_max_pct: 0`. Old red 8 of 8, plain and stride; new green 8 of 8; the mutant (pct 0 taken as 10) red 4 of 4 |
| `tests/settle.rs` `a_look_that_lands_inside_a_freeze_asks_the_upkeep_to_give_nothing_up`, `between_the_reads = true`: "the look moved inside the window" (settle.rs:2912), after the writer's one-minute wait for the look | From @parent: whole binary, 2 of 36 at `5862b46e`, 7 of 37 on the merged tracks. Here: 3 of 12 at `a03e99d7`; 3 of 36 at `d96ee68` (probed) | **The test's premise, named by a probe and forced.** The pass the second round's commit lends began after that round's own seal had published its freeze: sixty writes wake nobody (`UPKEEP_WAKE_WRITES` is 256), so the thread begins the pass at its next poll, and the `true` arm holds the writer only after the freeze's publish (`KEPT_HOLD_ASK`). The pass pinned `lives 3` against its lend's `lives 2` and was skipped (`ran = state.lives == to.lives`), no look came, and the writer waited out its minute. In all three failures probed the sequence was `lend lives 2`, `swap lives 2->3` on the test's thread, `pass ran false state lives 3 to.lives 2`; in one the first round's lend was still untaken and the second round's post replaced it. The earlier reading, the first round's landing between the lend and the pass, is refuted: a landing of a frozen table does not move `lives`, and it fell after the freeze in all three. `look-landing.diff` waited for that landing and is red 4 of 4 under both forced phases | `git apply release/findings/flake-hunt-1/late-pass-probe.diff` (on `d96ee68`): `PROBE_I7=1` prints every lend, pass and state swap; `PROBE_I7_LATE=poll` makes the upkeep thread 100 ms late to take a posted lend out, `=pin` 100 ms late between taking it out and pinning. Then `PROBE_I7_LATE=poll $B --exact a_look_that_lands_inside_a_freeze_asks_the_upkeep_to_give_nothing_up` (B = `--test settle`), four at once. Old test: red 4 of 4 under each, the hosted message. Fixed: green 4 of 4 under each, plain, `SUPDB_TEST_STRIDE` and `SUPDB_TEST_ONEFILE`. Mutants: the second round's pass not held, red 4 of 4 under each; held before its pin (`hold_upkeep_pass`), red 4 of 4 under each; the first round's pass not waited for, red 4 of 4 under `pin` (the hold caught that pass instead) | **Fixed** in the test: the first round's pass waited out by the pass count, then the second round's pass held once it has pinned (`hold_upkeep_pinned`, `upkeep_holding`) and let go before the seal. Unforced: see the loops in `release/HANDOFF.md` |
| `tests/db.rs` `a_flush_that_does_not_partition_merges_the_rest_in_the_background` (I4): "schedules true: nothing partitioned in the flush", left 1 (db.rs:11157) | The gate run beside I3 at `fac7f89`, `test` group | **The test's premise, forced.** No piece was promoted in the flush: the merge the flush started landed before the test read the levels, and no commit published it. With the segment work on a thread of its own (`publish_in_background`, the default) its loop lands every finished merge at its next look (`Maint::collect`), the flush's among them; only inline does the merge wait for the writer's first commit after it (`flush_merge_finished`), which is what the test and the option's doc said of both. A merge of 4,000 keys finishes in milliseconds, so a writer descheduled for that long after the flush's answer reads a partition. Read by the probe: after the flush `(0 partitions, 7 pieces)`, one merge in flight, promotions `(0, 0)`; two seconds later with no call on the writer, `(1, 0)`, none in flight, promotions `(0, 0)`. Inline, the same two seconds leave `(0, 7)` and the merge in flight. | On `1701c3f`, `git apply release/findings/flake-hunt-1/flush-landing-old.diff`, then `PROBE_I4_LATE_MS=2000 $B --exact a_flush_that_does_not_partition_merges_the_rest_in_the_background` (B = `cargo test --profile checked --test db --no-run`): red 4 of 4, the hosted message; with `PROBE_I4_INLINE=1` beside it (the segment work inline): green 4 of 4. On the fix, `flush-landing.diff` and the same run: green 4 of 4 each plain, under `SUPDB_TEST_STRIDE=1` and under `SUPDB_TEST_ONEFILE=1`. Mutant, the fix's `db.hold_merge_start(true)` taken out: red 4 of 4 under each, `nothing partitioned in the flush (0 pieces, 0 merges in flight, promotions (0, 0))` | **Fixed in the test** (`fb9caadc`): the merge is held at its start (`Db::hold_merge_start`) across the flush and the reads of its shape, which now assert the one merge in flight and carry pieces, merges and promotions in the message, and let go before the commits; a third arm runs the segment work inline, where the writer's commit publishes the merge. The option's doc names both publishers |
| `tests/db.rs` `a_load_nobody_reads_files_no_forms` (H): the far arm built no forms | CI run 43642290174, `test (ubuntu-24.04)`, `a4fb791d`, 2026-11-14 | **Not named; its subject removed.** The failing half was the arm's (`Options::forms_settle_far` on: "the arm that files far from a scan built no forms"). Phase 1's group 18 inlined the option off and took the arm and its half of the test with it (`aed653f`). What left the arm's upkeep thread building nothing was never read: the failure's `did` line (the abandon state among it) is in no log kept, and the arm cannot be run now. The shipped half, nothing built far from every scan, never failed. | `git grep -n forms_settle_far` at `1701c3f`: no code, test or bench arm; only `docs/engine.md:8236` (the docs session's) and the release files. `settle_far` in `bench/src/engines.rs` and `bench/src/run.rs` is the shipped clause's refusal count (`Db::settle_refusals()[1]`), not the arm. The shipped half held its premise only by its result: `built == 0` passes as well where no maintenance looked at the stretch. It now asserts the far clause refused over the stretch (`settle_refusals()[1]` past its count before it). Mutants: the clause taken out of `settle_due` (`if far && !self.force_due.get()` made false, the removed arm's shape), red, `the commits' maintenance refused nothing as far: ... refusals [0, 0, 0, 0]`; a scan through the handle before the stretch, red the same way. Green plain, `SUPDB_TEST_STRIDE=1`, `SUPDB_TEST_ONEFILE=1` | **Closed, its subject removed, its cause not named.** The shipped half's premise asserted (`aa9819c4`) |
| `tests/durable.rs` `a_sync_failed_by_a_test_beside_a_helper_seam_answers_the_failure`: "no helper runs below its stride", left 1 | `sh scripts/check.sh` at `aa9819c4`, `stride` group, a quiet machine, 2026-11-29 | **The test's premise, forced.** A hundred records marked leave the segment at 16,384 bytes, the helper's stride (`sync_ahead`) itself, and the helper syncs once `landed - synced >= ahead`, as `WriterHelper`'s doc says. Where armed (`helper_failed` true) its sync fails and counts; the count read 0 only while the helper looked after the test's count. The engine does as documented. | On `1701c3f`, `git apply release/findings/flake-hunt-1/helper-stride-old.diff`, then `PROBE_HELPER_LATE_MS=500 $B --exact a_sync_failed_by_a_test_beside_a_helper_seam_answers_the_failure` (B = `--test durable`): red 4 of 4 plain and 4 of 4 under `SUPDB_TEST_STRIDE=1`, the gate's message. On the fix, `helper-stride.diff` and the same run: green 4 of 4 each plain, stride and onefile. Mutant, the hundred records put back: red 4 of 4 under each, at the new premise (`the marked file, 16384 bytes, is below the helper's stride`) | **Fixed in the test** (`0c4716c3`): fifty records, and the marked file's length asserted below the stride at the fixture |
| `tests/durable.rs` `an_open_makes_the_slot_it_takes_durable_under_a_cipher` (and the plain one beside it, the same fixture): "cipher: the control, a file the open does not touch, still waits for writeback", `Some(false)` | `DROP_SYNC=1 premise.sh drop` over the `durable` binary at `0c4716c3`, 1 of 3 (`flake-hunt-2.md`, "The premise runs") | **The test's premise, forced; not the engine's.** The open decides nothing from the kernel's state: it fdatasyncs each slot (`vault::sync_slot`), and the test holds that by the calls it records, which only this process's syncs make. The kernel's page flags are a second witness, and a file nobody syncs, the control, is what shows that witness can see a page not yet written back. The kernel says a page was written back, never by whom: a sync of the whole machine's beside the test writes back the slots and the control alike. After the slots' writes and before the first reading, it failed "the instrument sees the slots just written as not on the device"; after the open, the control's check. | On `74660b74`, `git apply release/findings/flake-hunt-1/os-sync-old.diff`, then `PROBE_OS_SYNC=written` or `=opened $B --exact an_open_makes_the_slot_it_takes_durable_under_a_cipher` (B = `--test durable`), a `sync(2)` from the test at that phase: red 4 of 4 at each, `opened` with the premise run's message; the plain test the same. On the fix, `os-sync.diff` (phases `first`, after the first file written, `written`, `opened`): both tests green at every phase, plain, `SUPDB_TEST_STRIDE=1` and `SUPDB_TEST_ONEFILE=1`, each forced run saying `a writeback beside the test reached the control; the calls are the test`; unforced, the kernel's word is judged and says nothing. Mutants: the skip taken out, red at `written` and `opened` (the control's check); the control written after the slots with the sync between, red at `written` (the slots read as on the device, a foreign writeback the control missed); the engine's slot fdatasync skipped with the call still recorded (`vault::sync_slot` answering `Ok` without `sync_data`), red unforced, `both slots ... are on the device once the open has returned` | **Fixed in the test** (`4026f39d`; `sh scripts/check.sh test stride onefile lint lists` there: all passed): the control is written before the slots, so any writeback after their writes reaches it; the kernel's word is judged only while the control still reads not written back, and otherwise the test says so and holds the open to its calls, as it does where the filesystem has no device. A run beside a machine-wide sync gives up the kernel's witness for that run: the price of an instrument that cannot attribute a writeback |
| `tests/db.rs` `the_merge_path_files_the_keys_written_since_its_snapshot` (and its two siblings on `fold_model_with`: `a_live_write_over_a_frozen_key_folds_into_it_after_the_snapshot`, `the_fold_answers_the_same_model_with_hot_wide_copies`): "assertion failed: db.in_flight().0" after `db.seal()` | The coordinator's gate, `sh scripts/check.sh onefile` at `2c8a525`, once, a `cargo check` overlapping the group's start | **The test's premise, forced.** The test asserted the seal it had just asked for still in flight, then read eight phases that need its frozen table standing, with nothing holding the seal: with the segment work on a thread of its own it lands a finished seal itself, and a seal of two hundred keys finishes in milliseconds. I4's shape, on a seal. | On `c4aebecb`, `git apply release/findings/flake-hunt-1/seal-late-old.diff`, then `PROBE_SEAL_LATE_MS=1000 $B --exact` the three tests (B = `--test db`): red, all three, plain, `SUPDB_TEST_STRIDE=1` and `SUPDB_TEST_ONEFILE=1`, the gate's message; green unforced. On the fix, `seal-late.diff` and the same runs: green forced and unforced under each. Mutant, the fix's `db.hold_seal_landing(true)` taken out: red, all three under each, `the seal: the held seal's frozen table stands` | **Fixed in the test** (`0de080ae`; gated at `19dc3696`): the seal's landing held (`Db::hold_seal_landing`) from before `seal()` to just before the `settle()` that lands it, and after each of the eight phases' checks the one frozen table and the seal in flight asserted (`frozen_tables()`, `in_flight().0`) |
| `tests/db.rs` `a_merge_that_finishes_while_a_seal_is_between_its_phases_lands_after_it`, and `tests/durable.rs`'s three callers of `ss_store_with_a_merge_due` that held nothing (`a_seal_whose_data_fsync_failed_after_its_publish_is_named_by_no_manifest`, `a_seal_whose_envelope_failed_under_a_cipher_is_made_durable_by_no_manifest`, `a_merge_whose_helper_sync_failed_lands_nothing`): "the merge's start: the case was not reached" | The `in_flight()` audit's forced run (below), every mode; never seen unforced | **The test's premise, forced: the merge-unheld shape.** Each waits for a merge to be in flight (`wait_for(.., in_flight().1)`) and then needs it still in flight when the third piece is published, with nothing holding it: a merge of the 400,000-key partition that finished and landed before the look missed the case. | `late-reading.diff` on the tree before (the `in_flight()` audit's probe): red in all three modes for the `db` test, red plain for the three `durable` tests; with the fix, green, the whole binaries in all three modes. The mutant is the tree before: the holds taken out | **Fixed in the test** (`19dc3696`; `sh scripts/check.sh test stride onefile lint lists` there: all passed): the merge's landing held (`Db::hold_merge_landing`) from before the seal that starts it until the third piece is published inside the held window, then let go so it finishes there; `ss_store_with_a_merge_due`'s doc says every caller holds it, and all eight do |
| `tests/db.rs` `a_read_consults_the_pieces_over_its_range`, `a_seal_drops_the_scan_snapshot_before_the_next_rehash`, `a_write_after_a_handed_seal_takes_a_fresh_table_from_whichever_side_swapped` (the writer-first arm) | The `in_flight()` audit; never seen unforced | **The test's premise, forced: the seal-unheld shape, as the fold tests'.** Each asserts a seal in flight after `seal()` or `sync()` and reads phases over its frozen table, with nothing holding the landing. | `late-reading.diff` on the tree before: all three red in all three modes; with the fix, green | **Fixed in the test** (`19dc3696`, gated as above): `hold_seal_landing` from before the seal to the phase that lands it, the frozen table asserted standing at each phase |
| `tests/db.rs` `an_open_cut_tail_handed_beside_a_seal_in_flight_is_promoted_on_its_keys`: "the held seal's piece has not landed", left `(3, 0)`, right `(2, 0)` | The `in_flight()` audit's forced run on the tree before, plain, once in six whole-binary runs (0 of 3 on the fixed tree, whose test is the same) | **The test's premise, forced: two readings taken apart.** The loop read `levels()`, then `in_flight()`, and set the hold on the levels it had read: a seal that landed between the two readings (handed at the last commit, durable and promoted before the second) left `parts` one partition short of the store the hold was set on, and the later assertion read the extra partition. Not the engine's: every seal and run path waits at `SEAL_HOLD_LANDING` before it writes or finishes (the seal thread's, the run's close, the drain's close on the writer), and `in_seal` is counted on the writer before a seal is sent, so nothing passes the hold. The candidate the hunt named (a run's close past the hold) is refuted by that reading. Earlier probes found nothing because they delayed the readings, and no seal stood at that iteration; the forced phase puts a landing there. | On `2e04e1da`, `git apply release/findings/flake-hunt-1/tail-between-old.diff`, then `PROBE_TAIL_LAND_BETWEEN=1 $B --exact an_open_cut_tail_handed_beside_a_seal_in_flight_is_promoted_on_its_keys` (a `flush()` between the two readings at the first `(2, 0)`): red 2 of 2 plain, `SUPDB_TEST_STRIDE=1` and `SUPDB_TEST_ONEFILE=1`, the hosted message. On the fix, `tail-between.diff` (the landing between the look and the reading, printed): green in each mode, the probe printing `(2, 0) -> (3, 0)`. Mutant, the old order with the landing between: red in each mode, the same message | **Fixed in the test** (`68709911`; `sh scripts/check.sh test stride onefile lint lists` there: all passed): nothing in flight read first and the levels after it |
| `tests/db.rs` `reader_threads_over_forms_a_buffered_writer_files_at_its_commits`: "a scan went backwards: key 652 scanned 20 after 60" (a wrong answer) | CI run 45443958511, `test (macos-latest)`, `5a083d3b`, 2026-11-24 17:08 | **The engine, fixed.** A writer's drop left the forms it had published, and a look that rebased with every table gone kept the forms of partitions it held no table for. The handle took the published copy as the block. | `54fecff2` (PR #27): `a_writer_that_drops_its_forms_withdraws_what_it_published` and `a_look_withdraws_the_forms_of_a_partition_it_holds_no_table_for` build both states through seams and fail without their halves; `check_published` asserts it in a checked build | Fixed in history |
| `tests/db.rs` `the_sweep_at_an_operations_end_finds_the_pin_gone`: "(0, 300) waited under it / left: (0, 75)" | CI run 45439873596, `test (macos-latest)`, `stride`, `59454e02` | The test's premise: the segment work on its own thread pinned beside the sweep under the stride switch | `54fecff2` sets `publish_in_background = false` for the fixture, with the reason in the comment | Fixed in history |
| `tests/zpages.rs` `a_form_build_under_a_cipher_says_what_its_file_is_to_hold` | CI run 46022839187, `test (ubuntu-24.04-arm)`, `054bf219` | The test's premise: a baseline was read after the open while builds start at the open | `c16ec3dd` (forced by a 2 s sleep after the open) | Fixed in history |
| `tests/onefile.rs` `an_opens_publish_tells_the_table_its_manifest_is_on_the_device`: "the premise: nothing published since / left: 6" | CI run 46023605914, `test (macos-latest)`, `stride`, `de366221` | The test's premise: a form build of the closed store unfinished at the close was built by the next open | `0e6ec308` (forced with the thread held 1.5 s) | Fixed in history |
| `tests/zpages.rs` `a_spare_started_as_a_settle_ends_is_not_the_settles_to_sweep` | CI run 45487933741, `test (ubuntu-24.04)`, `stride`, main `5b8d64ae` | Gone: the spares and the test went in `745febd9` | `git show 745febd9 --stat` | Closed |
| `tests/zpages.rs` `builds_ahead_at_landing_start_past_the_percent_and_only_from_resident_records`: "forms 64/365" | CI run 41271819751, `b02e5b18`, 2026-11-01 | The engine: `WILLNEED` capped by the kernel at the device's request size | `d68b30af` (forced at a device of 256 KiB requests) | Fixed in history |
| `tests/zpages.rs` `the_model_moves_the_rung_between_fits_and_suspect_on_the_injected_budget`: "raw throughout" | CI run 41253995880, `18d808ca`, arm | The test's premise: it asserted that no build happened while builds ahead at landing start past half the budget | `786082d3` | Fixed in history |
| `tests/runlog.rs`, four tests: the binary was killed by SIGBUS under `stride` | CI runs 45886882900 and 45897245358 | The engine's tests' crash left the dead store's threads running, so a builder truncated a name a mapping read | `e8900661` (PR #31) | Fixed in history |
| `tests/db.rs` `the_trim_thread_counting_by_resident_bytes_trims_a_dead_arena_again` | CI runs 41567217677 and 45439873596 | A process-wide count in a shared binary | `5a083d3b` moved it to `tests/resident.rs` | Fixed in history |

**I5.** `release/HANDOFF.md` names I5 open beside I3 in hunt 1's row, written at `b68f1f01` (2026-11-28 19:01). No file in any branch's history defines it (`git log --all -G '\bI[56]\b' -- release/` finds that row alone, and the unsafe audit's `I5`, an `unsafe impl` row), and the sessions that numbered the flakes are gone. Hunt 1's own labels are I2, I3, I4, H and I7, given in the order the rows came; between I4 (`9f0ed45c`, 16:48) and I7 (`766fec4d`, 20:40) this file gained two rows (`01c8d059`, 18:16): the crash's merge, which the same sentence of the hand-off names apart ("the crash's hold seam ... pending its gate"; fixed, `ecaea0a9`), and `tests/zpages.rs` `a_form_file_built_at_a_merges_finish_in_a_coding_taken_back_is_built_again` (the "Open" row in the loop's table below). I5 is read as that zpages test: a reconstruction from the order, not a record. It is the zpages-flakes session's.

The other race-shaped failures in the history were each fixed by a change
to the test's own wait: `dfb83730`, `a4fa9a70`, `2f73388a`, `ab62ac36`,
`7fda1f94`, `21d5f91f`, and `331bc809` for the hot-raw policy test. The
full listing is the CI section below.

For the other hunt (the `onefile` group, the lib, the suite):
- `tests/zpages.rs` `a_build_ahead_bought_while_in_flight_is_trusted_at_once_where_its_read_back_read_the_device` (run 46023605914, `onefile`)
- `builds_ahead_under_a_cipher_seal_their_form_files_and_keep_them_cold` (run 46007723722, `onefile`)
- `db::pager::tests::an_advice_given_before_the_envelope_is_the_envelopes_when_it_comes` (run 45998304848, `cross-arm`)
- `a_pass_in_its_own_process_answers_the_row_the_pass_in_this_one_does`, exit 2 on ubuntu-24.04

All of these were sent to @parent.

## The loop

`sh scripts/check.sh test stride` on `abeecbdd`, with `TMPDIR` a directory
of its own and its stores removed between runs. The driver is
`release/findings/flake-hunt-1/loop.sh LOAD N [GROUP...]`, with `HUNT_OUT` naming where its logs and stores go (`env.sh`).

| Load | Runs | Failures |
|---|---|---|
| quiet (the loop stopped there, at @parent's word, for the targeted work below) | 8 started: runs 1 to 3 green and quiet (13:25 to 14:10); runs 4 to 7 green but beside this hunt's probe builds, so not quiet; run 8 stopped by the shell's two-hour limit (rc 143), not a failure | none |
| `tests/zpages.rs` `a_form_file_built_at_a_merges_finish_in_a_coding_taken_back_is_built_again`: "the raw tails taken back", `coding_repicks` 0 (zpages.rs:11702) | `abeecbdd`'s gate beside the I3 rounds, `stride` group, 17:1x | **The engine, forced.** The raw-tail pick was taken again only at a build's plan; a merge's plan reads the partitions before the merge, so a doubling whose pieces the rewrite's last merge took in grew the store with no plan after the landing, and the pick stood. A second shape (`ahead_recoded 0`) is not proven | Reproduced 2 of 240 at `1701c3f` (`SUPDB_TEST_STRIDE=1`, six at once beside load). `release/findings/zpages-flakes/join-merge-probe.diff`, `PROBE_JOIN_MERGE=1`: red 4 of 4 before `b0dc7699`, green 4 of 4 after, plain, stride and in one file (`release/findings/zpages-flakes.md`, 2) | **Fixed** in the engine (`b0dc7699`): the tick takes the pick again when the partitions' generation moves. 2b open |
| beside a gate, the I3 and B work | gates of `abeecbdd` at 15:24 and from 17:00, and of `fac7f89` at 16:05, each beside rounds of six | `fac7f89`'s gate: `tests/cipher.rs` `the_compact_form_is_built_and_read_within_a_cache_the_store_does_not_fit` (owned by the flakes session) and I4 above |
| two busy loops | not started | |
| four busy loops | not started | |

## The gate on `01c8d059`

`sh scripts/check.sh`: `build` and `test` passed. `stride` failed once on
`tests/durable.rs` `a_drain_names_its_runs_segment_durable_before_it_answers`
("background-early: the drain answered early where it may", left 0,
right 1). That test is the flakes session's, fixed on
`claude/supdb-pretag-flakes` (`b19aba9`) and not in this tree. Then
`sh scripts/check.sh stride onefile lint wasm bench lists` passed whole,
`stride` included.

## The `in_flight()` audit

From the fold tests' fix (`0de080ae`), and asked the same day: every `in_flight()` and `merges_in_flight()` in `tests/*.rs` and `src/db.rs`, at `0de080ae`. For each that asserts a seal or a merge is in flight, or that one is not, the question is whether a hold seam stands from before the job starts to the reading (the hold set before the job's call, by a read of each function), or what else makes the state certain.

| Count | Class |
|---|---|
| 133 | sites |
| 60 | held by a seam (named in the table) |
| 3 | held by the subject: the stopped queue holds every landing (`seals_wedged` asserted first), the paused segment work |
| 2 | held by construction: the segment work inline (`publish_in_background: false`) and no commit before the settle |
| 46 | a wait for the event by its count (`wait_for`, a loop on the state) |
| 4 | read after a `settle` or `flush` that joins the job |
| 3 | either state accepted (`in_flight().0 || levels() == ..`) |
| 3 | nothing can start one, by construction (no piece to merge; no seal threshold reached) |
| 6 | not an assertion (a test's name, a failure message, engine code) |
| 6 | **not held: fixed** (the fold tests, three seal sites, two waits for a merge's start) |

The family proved once a shape: the seal unheld by the fold tests (forced by a delay after `seal()`, `seal-late-old.diff`, red; the mutant, the hold out, red) and the merge unheld by `a_merge_that_finishes_while_a_seal_is_between_its_phases_lands_after_it` (forced, red in all three modes; the mutant is the tree before). Over the whole binaries, `late-reading.diff` makes every reading of a job's state late: `PROBE_LATE_MS=300` sleeps at the start of `Db::in_flight`, `merges_in_flight` and `frozen_tables`, so the segment work lands whatever nothing holds before it is read. On the tree before the fixes, `--test db` was red in five tests plain (the four fixed and the lead above) and four under `SUPDB_TEST_STRIDE=1` and `SUPDB_TEST_ONEFILE=1`, and `--test durable` red in the three fixture callers. On the fixed tree: `--test db` 263 of 263 in each mode, `--test durable` 253 of 253 in each mode, and plain `fences` 12, `runlog` 26, `dirkey` 2 (5 ignored, the cipher's), `zpages` 219, all green.

| Site at `0de080ae` | Function | Class | Seam |
|---|---|---|---|
| `db.rs:6963` | `the_seal_grows_with_the_store` | either state accepted |  |
| `db.rs:7121` | `the_seal_grows_out_of_core_as_in_core` | either state accepted |  |
| `db.rs:7196` | `fold_model_with` | **not held: fixed** | `hold_seal_landing` |
| `db.rs:8294` | `a_wide_blocks_window_stops_at_the_scans_limit` | held | `hold_seal_landing` |
| `db.rs:8554` | `a_read_consults_the_pieces_over_its_range` | **not held: fixed** | `hold_seal_landing` |
| `db.rs:8628` | `a_seal_drops_the_scan_snapshot_before_the_next_rehash` | **not held: fixed** | `hold_seal_landing` |
| `db.rs:8677` | `a_direct_run_opened_after_a_landing_the_writer_has_not_seen_keeps_the_piece` | held | `hold_seal_durable` |
| `db.rs:9265` | `overlay_model_z` | held | `hold_seal_landing` |
| `db.rs:9285` | `overlay_model_z` | held | `hold_seal_landing` |
| `db.rs:10181` | `a_flush_that_does_not_partition_merges_the_rest_in_the_background` | nothing can start one (premise by construction) |  |
| `db.rs:10188` | `a_flush_that_does_not_partition_merges_the_rest_in_the_background` | held | `hold_merge_start` |
| `db.rs:10196` | `a_flush_that_does_not_partition_merges_the_rest_in_the_background` | held | `hold_merge_start` |
| `db.rs:11434` | `a_piece_kept_across_a_merge_is_ranked_against_the_partition_it_meets` | a wait for the event, by its count |  |
| `db.rs:11438` | `a_piece_kept_across_a_merge_is_ranked_against_the_partition_it_meets` | held | `hold_merge_landing` |
| `db.rs:11443` | `a_piece_kept_across_a_merge_is_ranked_against_the_partition_it_meets` | a wait for the event, by its count |  |
| `db.rs:11448` | `a_piece_kept_across_a_merge_is_ranked_against_the_partition_it_meets` | held | `hold_merge_landing` |
| `db.rs:11552` | `a_scan_snapshot_stands_across_a_publish_that_leaves_the_memtables` | a wait for the event, by its count |  |
| `db.rs:11556` | `a_scan_snapshot_stands_across_a_publish_that_leaves_the_memtables` | held | `hold_merge_landing` |
| `db.rs:11557` | `a_scan_snapshot_stands_across_a_publish_that_leaves_the_memtables` | a wait for the event, by its count |  |
| `db.rs:11576` | `a_scan_snapshot_stands_across_a_publish_that_leaves_the_memtables` | held | `hold_merge_landing` |
| `db.rs:11621` | `a_scan_snapshot_stands_across_a_publish_that_leaves_the_memtables` | a wait for the event, by its count |  |
| `db.rs:11627` | `a_scan_snapshot_stands_across_a_publish_that_leaves_the_memtables` | a wait for the event, by its count |  |
| `db.rs:11674` | `a_scan_snapshot_stands_across_a_publish_that_leaves_the_memtables` | held | `hold_seal_landing` |
| `db.rs:11678` | `a_scan_snapshot_stands_across_a_publish_that_leaves_the_memtables` | a wait for the event, by its count |  |
| `db.rs:11682` | `a_scan_snapshot_stands_across_a_publish_that_leaves_the_memtables` | a wait for the event, by its count |  |
| `db.rs:11948` | `extend_order_model_with` | held | `hold_seal_landing` |
| `db.rs:11950` | `extend_order_model_with` | held | `hold_seal_landing` |
| `db.rs:12192` | `carry_model_with` | held | `hold_seal_landing` |
| `db.rs:12200` | `carry_model_with` | a wait for the event, by its count |  |
| `db.rs:14126` | `a_failed_landing_stops_the_seals_behind_it_and_a_reopen_replays_them` | held | `hold_seal_landing` |
| `db.rs:14251` | `a_merge_that_finishes_while_a_seal_is_between_its_phases_lands_after_it` | a wait for the event, by its count |  |
| `db.rs:14253` | `a_merge_that_finishes_while_a_seal_is_between_its_phases_lands_after_it` | **not held: fixed** | `hold_merge_landing` |
| `db.rs:14266` | `a_merge_that_finishes_while_a_seal_is_between_its_phases_lands_after_it` | held | `hold_seal_durable` |
| `db.rs:14270` | `a_merge_that_finishes_while_a_seal_is_between_its_phases_lands_after_it` | held | `hold_seal_durable` |
| `db.rs:14278` | `a_merge_that_finishes_while_a_seal_is_between_its_phases_lands_after_it` | held | `hold_seal_durable` |
| `db.rs:14287` | `a_merge_that_finishes_while_a_seal_is_between_its_phases_lands_after_it` | read after a settle or flush that joins it |  |
| `db.rs:14564` | `reader_handles_across_seals_see_every_value_once_and_in_order` | a wait for the event, by its count |  |
| `db.rs:14569` | `reader_handles_across_seals_see_every_value_once_and_in_order` | held | `hold_seal_durable` |
| `db.rs:14668` | `await_seal_snapshot` | held by construction: the segment work inline, no commit before the settle |  |
| `db.rs:14693` | `a_handle_reads_the_seals_snapshot_while_the_seal_runs` | held by construction: the segment work inline, no commit before the settle |  |
| `db.rs:14734` | `a_seal_far_from_reads_builds_no_copy` | held | `hold_seal_landing` |
| `db.rs:14969` | `a_frozen_tables_snapshot_outlives_the_state_it_was_published_in` | held | `hold_seal_landing` |
| `db.rs:15097` | `a_live_write_over_the_frozen_table_is_one_key_on_every_scan_path` | held | `hold_seal_landing` |
| `db.rs:15225` | `the_writer_keeps_its_live_snapshot_across_a_landing` | read after a settle or flush that joins it |  |
| `db.rs:15355` | `load_ordered_with_tail_opts` | either state accepted |  |
| `db.rs:15357` | `load_ordered_with_tail_opts` | in a failure message |  |
| `db.rs:15514` | `a_write_after_a_handed_seal_takes_a_fresh_table_from_whichever_side_swapped` | **not held: fixed** | `hold_seal_landing` |
| `db.rs:15530` | `a_write_after_a_handed_seal_takes_a_fresh_table_from_whichever_side_swapped` | a wait for the event, by its count |  |
| `db.rs:16090` | `a_crash_with_three_seals_in_flight_replays_them_all` | held | `hold_seal_durable,hold_seal_landing` |
| `db.rs:16303` | `a_handed_tables_seal_snapshot_serves_the_state_that_freezes_it` | held | `hold_seal_landing` |
| `db.rs:16375` | `a_hashed_tail_handed_beside_a_seal_in_flight_lands_as_a_piece` | held | `hold_seal_landing` |
| `db.rs:16377` | `a_hashed_tail_handed_beside_a_seal_in_flight_lands_as_a_piece` | held | `hold_seal_landing` |
| `db.rs:16383` | `a_hashed_tail_handed_beside_a_seal_in_flight_lands_as_a_piece` | held | `hold_seal_landing` |
| `db.rs:16391` | `a_hashed_tail_handed_beside_a_seal_in_flight_lands_as_a_piece` | a wait for the event, by its count |  |
| `db.rs:16461` | `a_handle_extends_the_seals_snapshot_with_the_keys_written_after_it` | held | `hold_seal_landing` |
| `db.rs:16487` | `a_handle_extends_the_seals_snapshot_with_the_keys_written_after_it` | held | `hold_seal_landing` |
| `db.rs:16504` | `a_handle_extends_the_seals_snapshot_with_the_keys_written_after_it` | held | `hold_seal_landing` |
| `db.rs:16853` | `a_form_dropped_under_a_landings_carry_is_retracted_at_the_writers_look` | held | `hold_seal_landing` |
| `db.rs:17030` | `an_open_cut_tail_handed_beside_a_seal_in_flight_is_promoted_on_its_keys` | a wait for the event, by its count |  |
| `db.rs:17040` | `an_open_cut_tail_handed_beside_a_seal_in_flight_is_promoted_on_its_keys` | a wait for the event, by its count |  |
| `db.rs:17062` | `an_open_cut_tail_handed_beside_a_seal_in_flight_is_promoted_on_its_keys` | held | `hold_seal_landing` |
| `db.rs:17068` | `an_open_cut_tail_handed_beside_a_seal_in_flight_is_promoted_on_its_keys` | a wait for the event, by its count |  |
| `db.rs:17479` | `a_closed_wal_outlives_a_seal_between_its_phases_and_a_crash_there` | held | `hold_seal_durable` |
| `db.rs:17856` | `a_pending_manifest_is_the_store_only_once_its_segment_reads_back_whole` | held | `hold_seal_durable` |
| `db.rs:18163` | `a_synced_runs_drain_closes_on_the_writer_and_defers_its_directory_sync` | a wait for the event, by its count |  |
| `db.rs:18342` | `a_landing_makes_a_fresh_table_only_where_it_installs_one` | a wait for the event, by its count |  |
| `db.rs:19994` | `the_writes_since_a_scan_are_counted_once_across_a_landing` | held | `hold_seal_landing` |
| `db.rs:20222` | `a_merge_in_flight_at_a_crash_is_through_before_the_crash_returns` | held | `hold_merge_start` |
| `db.rs:20226` | `a_merge_in_flight_at_a_crash_is_through_before_the_crash_returns` | a wait for the event, by its count |  |
| `db.rs:21123` | `a_durable_flush_is_answered_at_its_seals_readable_landing` | held | `hold_seal_durable,release_seal_durable_after` |
| `db.rs:21170` | `a_durable_flush_is_answered_at_its_seals_readable_landing` | a wait for the event, by its count |  |
| `db.rs:21229` | `a_crash_after_a_flush_answered_at_readable_keeps_every_commit` | held | `hold_seal_durable` |
| `db.rs:21310` | `a_flush_owed_anything_waits_for_its_seals_fsync` | held | `hold_seal_durable` |
| `db.rs:21321` | `a_flush_owed_anything_waits_for_its_seals_fsync` | held | `hold_seal_durable,release_seal_durable_after` |
| `db.rs:21348` | `a_flush_owed_anything_waits_for_its_seals_fsync` | a wait for the event, by its count |  |
| `db.rs:21410` | `a_buffered_flush_syncs_its_log_beside_its_seal_and_answers_readable` | held | `hold_seal_durable,release_seal_durable_after` |
| `db.rs:21441` | `a_buffered_flush_syncs_its_log_beside_its_seal_and_answers_readable` | held | `hold_seal_durable,release_seal_durable_after` |
| `db.rs:21500` | `a_drain_the_beside_sync_cannot_answer_pays_nothing_beside` | a wait for the event, by its count |  |
| `db.rs:21532` | `a_drain_the_beside_sync_cannot_answer_pays_nothing_beside` | a wait for the event, by its count |  |
| `dirkey.rs:475` | `a_store_under_a_key_left_by_a_crash_reopens_with_every_acknowledged_commit` | held | `hold_seal_durable` |
| `durable.rs:237` | `seal_held` | held | `seal_held (hold_seal_landing / hold_seal_durable)` |
| `durable.rs:1931` | `a_failed_seal_drops_no_held_batch_it_would_have_covered` | a wait for the event, by its count |  |
| `durable.rs:5491` | `a_sync_puts_an_open_runs_commits_where_a_process_kill_keeps_them` | nothing can start one (premise by construction) |  |
| `durable.rs:5574` | `a_sync_with_a_run_open_makes_the_logs_unsynced_frames_survive_a_power_cut` | held | `hold_seal_durable` |
| `durable.rs:5632` | `a_sync_that_hands_an_open_run_to_a_seal_has_put_its_commits_on_the_file` | held | `hold_seal_landing` |
| `durable.rs:6027` | `a_sync_after_a_run_closed_into_a_seal_covers_its_logged_commits_under_a_cipher` | held | `hold_seal_landing` |
| `durable.rs:6458` | `ss_merge_landed_or_held` | a wait for the event, by its count |  |
| `durable.rs:6503` | `ss_commit_answer` | in a failure message |  |
| `durable.rs:6549` | `ss_store_with_a_merge_due` | a wait for the event, by its count |  |
| `durable.rs:6551` | `ss_store_with_a_merge_due` | **not held: fixed** | `hold_merge_landing (every caller)` |
| `durable.rs:6681` | `a_seal_whose_data_fsync_failed_after_its_publish_is_named_by_no_manifest` | a wait for the event, by its count |  |
| `durable.rs:6762` | `a_later_seal_names_no_seal_whose_fsync_failed_and_retires_none_of_its_log` | a wait for the event, by its count |  |
| `durable.rs:6832` | `a_seal_whose_envelope_failed_under_a_cipher_is_made_durable_by_no_manifest` | a wait for the event, by its count |  |
| `durable.rs:7159` | `ss_run_close_fails` | a wait for the event, by its count |  |
| `durable.rs:7165` | `ss_run_close_fails` | a wait for the event, by its count |  |
| `durable.rs:7840` | `a_presync_that_fails_before_its_seals_publish_stops_every_manifest` | held by the subject (the stopped queue, the pause) |  |
| `durable.rs:7907` | `a_presync_that_fails_before_its_seals_publish_stops_every_manifest_inline` | held | `hold_merge_landing` |
| `durable.rs:7954` | `a_presync_that_fails_before_its_seals_publish_stops_every_manifest_inline` | held by the subject (the stopped queue, the pause) |  |
| `durable.rs:14085` | `a_merge_whose_helper_sync_failed_lands_nothing` | a wait for the event, by its count |  |
| `durable.rs:15315` | `a_paused_segment_work_lands_nothing_until_it_goes_on` | held by the subject (the stopped queue, the pause) |  |
| `durable.rs:15327` | `a_paused_segment_work_lands_nothing_until_it_goes_on` | a wait for the event, by its count |  |
| `fences.rs:1161` | `a_third_merge_runs_only_in_a_stretch_of_writes_nobody_reads` | held | `hold_merge_landing` |
| `fences.rs:1178` | `a_third_merge_runs_only_in_a_stretch_of_writes_nobody_reads` | read after a settle or flush that joins it |  |
| `fences.rs:1268` | `a_second_merge_runs_beside_the_first_over_ranges_it_does_not_hold` | held | `hold_merge_landing` |
| `fences.rs:1284` | `a_second_merge_runs_beside_the_first_over_ranges_it_does_not_hold` | read after a settle or flush that joins it |  |
| `fences.rs:1381` | `a_piece_cut_at_fences_a_re_cut_replaced_reads_older_than_the_pieces_after_it` | a wait for the event, by its count |  |
| `fences.rs:1394` | `a_piece_cut_at_fences_a_re_cut_replaced_reads_older_than_the_pieces_after_it` | held | `plan_joins_merge,hold_merge_start` |
| `runlog.rs:1609` | `held_frames_wait` | held | `hold_seal_durable` |
| `zpages.rs:2032` | `a_settle_asks_nothing_back_of_a_partition_its_build_has_in_flight` | not an assertion (a name) |  |
| `zpages.rs:6630` | `an_eager_auto_store_waits_for_the_segment_work_in_flight` | not an assertion (a name) |  |
| `zpages.rs:7436` | `wait_for_merge` | a wait for the event, by its count |  |
| `zpages.rs:9715` | `a_merges_outputs_have_their_form_files_when_it_lands` | held | `hold_zpage_build` |
| `zpages.rs:9730` | `a_merges_outputs_have_their_form_files_when_it_lands` | a wait for the event, by its count |  |
| `zpages.rs:9886` | `a_merge_waiting_for_a_build_slot_holds_nothing_of_a_ciphers_cache` | held | `hold_zpage_build` |
| `zpages.rs:9895` | `a_merge_waiting_for_a_build_slot_holds_nothing_of_a_ciphers_cache` | a wait for the event, by its count |  |
| `zpages.rs:9977` | `an_output_being_built_at_its_finish_is_not_built_ahead_again` | a wait for the event, by its count |  |
| `zpages.rs:10834` | `the_sample_waits_for_a_seal_in_flight_where_the_controller_suspects_at_the_crossing` | held | `hold_seal_landing` |
| `zpages.rs:11068` | `a_form_file_built_at_a_merges_finish_in_a_coding_taken_back_is_built_again` | a wait for the event, by its count |  |
| `zpages.rs:12985` | `a_rewarm_due_beside_a_merge_in_flight_waits_for_its_landing` | held | `hold_merge_landing` |
| `zpages.rs:13014` | `a_rewarm_due_beside_a_merge_in_flight_waits_for_its_landing` | held | `hold_merge_landing` |
| `zpages.rs:13017` | `a_rewarm_due_beside_a_merge_in_flight_waits_for_its_landing` | a wait for the event, by its count |  |
| `zpages.rs:13088` | `a_rewarm_is_asked_for_at_the_turn_after_the_scan_and_not_the_step` | nothing can start one (premise by construction) |  |
| `zpages.rs:15885` | `a_merges_outputs_are_built_in_the_stride_form_at_their_finish` | a wait for the event, by its count |  |
| `zpages.rs:16019` | `a_merges_outputs_built_at_their_finish_keep_why_the_stride_form_does_not_hold_them` | a wait for the event, by its count |  |
| `zpages.rs:16654` | `a_finish_in_flight_at_a_crash_is_through_or_held_when_the_crash_returns` | held | `hold_zpage_build` |
| `zpages.rs:16740` | `a_finish_in_flight_across_a_promotion_is_the_one_build_of_its_form_file` | held | `hold_zpage_rename` |
| `zpages.rs:16927` | `until` | a wait for the event, by its count |  |
| `zpages.rs:17343` | `a_merges_outputs_are_built_in_the_block_form_where_the_room_is_short` | a wait for the event, by its count |  |
| `zpages.rs:19088` | `a_merges_outputs_keep_the_form_of_the_partition_they_rewrite` | a wait for the event, by its count |  |
| `db.rs:46551` | `zpages_settle_with` | engine code |  |
| `db.rs:61505` | `a_close_that_joins_a_merge_holds_nothing_of_the_cache` | a wait for the event, by its count |  |
| `db.rs:61625` | `a_merge_writing_an_envelope_holds_nothing_of_the_cache` | held | `hold_merge_start` |
| `zselect.rs:5155` | `an_eager_selector_waits_out_the_segment_work_in_flight` | not an assertion (a name) |  |

## The gate on `427949e2` (branch `claude/supdb-pretag-db-flakes`)

In a worktree of its own (`git switch -C gate-db-flakes 427949e2`, its own target directory, FASTER's sources copied in, `TMPDIR` of its own), nothing else on the machine. `sh scripts/check.sh`: `build` passed; `test` failed on one test, `tests/zpages.rs` `a_settle_waits_for_the_form_files_the_store_asked_for` (zpages.rs:10430, "settle joins asks, Evicted: the files were not put out: 430080 of 1478656"), a flake on no list, the zpages-flakes session's, sent to the coordinator and not taken up here. Then `sh scripts/check.sh stride onefile lint wasm bench lists`: `all checks passed: stride onefile lint wasm bench lists` (`lists` signed 281 commits after the base). Then `sh scripts/check.sh test` again: `all checks passed: test`. The fuzz past the gate's ranges: `ZFUZZ_CIPHER=1` and `ZFUZZ_ONEFILE=1`, each `ZFUZZ_FROM=48 ZFUZZ_TO=144 cargo test --profile checked --test fuzz fuzz_range -- --exact` and `ZFUZZ_FROM=8 ZFUZZ_TO=24 ... concurrent_range`: all four green.

The first whole gate, on `aa9819c4`, passed `build` and `test` and stopped in `stride` on the durable test above (`0c4716c3`).

## The CI history

Read through the Actions API: every workflow, every page, and the jobs of
every attempt. `ci` had 240 runs, the oldest from 2026-08-22. 199 jobs
failed and 32 were cancelled. The logs of 33 had expired. No job timed
out, and no log shows a watchdog's exit, a full disk or an `ld` bus error.
Most failures were deterministic and were fixed by a named commit:

- the macOS zpages controller tests and the bench `/proc` reads (`9e9a48fd`)
- `a_merges_asks_ahead_only_where_its_inputs_are_not_resident` (`7a6d5142`)
- `an_ask_ahead_brings_the_cold_pages_in` (`b02e5b18`)
- the macOS thread clock (`b02e5b18`)
- the 71 macOS cipher tests (`5241ae34`)
- the qemu advice tests (`786082d3`, `21d5f91f`, `dd83d582`)
- clippy releases, lint and fmt, and the cost gate before it left the default set
- runner-image breakage

The flakes are the rows above.

## Next steps

1. The cost count for `316c29aa` is done, with the machine to itself, against `abeecbdd` (`sh scripts/cost.sh abeecbdd`). No read, scan or commit probe moved (the load and work probes within their slack), and the seam is on no read path. The count reads RED for one reason: valgrind read no symbols from the head's `merge_walk` binary, the layout hazard `scripts/cost.sh` describes, which hit the count against main (`b3a043dc`) the same way. A worktree's cost count needs FASTER's sources copied into it (`bench/vendor/faster/src` and `COMMIT`). So the count earns no verdict for `merge`.
2. I2: six instances beside a gate run, and read `samples` in the failing counts.
3. The loop: the rest of the quiet runs, then 10 under two busy loops and 10 under four.
