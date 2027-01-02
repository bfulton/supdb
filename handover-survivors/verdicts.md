# Room a refused run asks for: 14 faults, machine 07

Engine at 51910cecb9e8e461c527d03be09aa386990752c5. All fourteen are `test`; none is `same` or `named`.
The tests are in `tests.patch` (`tests/power.rs` alone). One existing test stalls with no switch on (first section below); its cause is not known.

## First: a `power` test that does not finish, with no change and no switch

`power:a_failed_sync_of_a_run_is_kept_and_the_store_reopens_to_what_returned` stalls on this machine, on the
clean checkout of 51910cec (no planted fault, no test of this patch), run alone:

    cargo test --locked --profile checked --features cipher,testing --test power -- --exact \
      a_failed_sync_of_a_run_is_kept_and_the_store_reopens_to_what_returned

It stopped in the first arm (`fail-run-always.0`): after a few minutes no file of its store was being written and its
CPU time hardly moved. Last sample (elapsed, CPU), then its threads:

    04:43 00:00:27
    (power-ddfe13984) S cpu_s=0
    (a_failed_sync_o) S cpu_s=0.1
    (supdb-maint) S cpu_s=0
    (supdb-upkeep) S cpu_s=0.37
    (supdb-seal) S cpu_s=26.5

It did the same on the planted tree with no switch (killed after 240 s alone). Not established: whether this is the
engine, the test or this machine (root was mounted `nobarrier` during this job), or whether it would end much later.
No stack above the futex was taken. The other 204 tests of the planted tree's `power` program passed with no switch,
this patch's among them.

## How the verdicts were checked

Each test passed 20 of 20, four at once, with no switch, and failed once with its switch on (below).
Both ran on the planted tree with no switch for "without"; `git apply --check`, rustfmt, and clippy of the `power`
test on Linux and aarch64-apple-darwin ran on the clean tree (no warning from the tests; clippy warns
`type_complexity` at `src/db/build.rs:289` of the engine as it stands).

Not done: the whole `durable`, `db` and unit programs were not run with the switches on, so `named` is not ruled out
for a test there. `maps`, `lock` and `share` ran whole with each of the fourteen switches and all passed.

## 808: test

`power:a_write_that_ends_a_refused_run_asks_for_room_behind_what_is_owed` (new).

`leave_direct` asks with `land` false: the seals in flight and the owed ordered indexes are written after the ask, into the room it was given. The test holds an index owed, refuses the run's thread a write, ends the run with a delete, and reads from the trail that the index is created ahead of the file the room is asked with.

Without the switch: `exit 0`.
With it: `exit 101 thread 'a_write_that_ends_a_refused_run_asks_for_room_behind_what_is_owed' (4410) panicked at tests/power.rs:16530:5: the index owed is written ahead of the ask: at 21, the ask at 3`

## 810: test

`power:a_call_that_closes_a_refused_run_waits_for_its_seal` (new).

`leave_direct` does not wait for the closed run's seal, so the batch's frames and the commits after it go into the room the seal needs. The test holds the seal at its landing for 500 ms and asserts none is in flight when the delete that ends the run returns.

Without the switch: `exit 0`.
With it: `exit 101 thread 'a_call_that_closes_a_refused_run_waits_for_its_seal' (5926) panicked at tests/power.rs:16658:9: a write below the run: returned with the run's seal in flight`

## 849: test

`power:a_commit_refused_for_other_than_room_waits_for_no_seal_it_need_not` (new).

A commit refused by `EIO` also lands every seal ahead of its close and after it: a wait. The test holds one seal and asserts the commit returns with the hold not expired.

Without the switch: `exit 0`.
With it: `exit 101 thread 'a_commit_refused_for_other_than_room_waits_for_no_seal_it_need_not' (14473) panicked at tests/power.rs:16591:13: 1 seals held: the commit waited for the seal held`

## 853: test

`power:a_commit_refused_for_other_than_room_waits_for_no_seal_it_need_not` (new).

`run_close_asks` skips `run_has_room`. With `land` false (an error that is not for want of room) and three seals held, the close freezes into a full list: the checked build panics in `freeze_under`; a release build has no such assertion.

Without the switch: `exit 0`.
With it: `exit 101 thread 'a_commit_refused_for_other_than_room_waits_for_no_seal_it_need_not' (27374) panicked at src/db/flush.rs:2273:9: the live table is the writer's own to freeze, and `land_seal` left room`

## 861: test

`power:a_call_that_closes_a_refused_run_waits_for_its_seal` (new).

The same in `drop_staged_run`, by a rollback that is the first call to close the refused run.

Without the switch: `exit 0`.
With it: `exit 101 thread 'a_call_that_closes_a_refused_run_waits_for_its_seal' (8126) panicked at tests/power.rs:16658:9: a rollback: returned with the run's seal in flight`

## 872: test

`power:a_run_under_a_cipher_takes_no_more_than_its_close_asked_for` (new).

Under a cipher the ask lacks the envelope's tags. Over a run of 65 MB on a disk with just what was asked, the seal is refused and the store keeps the failure.

Without the switch: `exit 0`.
With it: `exit 101 thread 'a_run_under_a_cipher_takes_no_more_than_its_close_asked_for' (30833) panicked at tests/power.rs:2793:5: assertion `left == right` failed: one file: false: the store refuses every commit, sync, flush and settle until it is reopened: a seal failed to make its segments durable: writing /tmp/fau`

## 876: test

`power:a_write_that_ends_a_run_behind_a_stopped_full_queue_answers` (new).

`run_has_room` goes round for ever behind a stopped queue with the frozen list full. The test runs the delete and commit on a thread and fails after 20 s without an answer; under the fault that thread spins until the process ends.

Without the switch: `exit 0`.
With it: `exit 101 thread 'a_write_that_ends_a_run_behind_a_stopped_full_queue_answers' (11286) panicked at tests/power.rs:16688:10: the write that ends the run, and its commit, answer: Timeout`

## 878: test

`power:a_seal_that_fails_under_a_refused_runs_close_is_the_calls_answer` (new).

A seal that fails while `seals_land` waits for it is dropped, and the `seal` that closed the run answers `Ok`.

Without the switch: `exit 0`.
With it: `exit 101 thread 'a_seal_that_fails_under_a_refused_runs_close_is_the_calls_answer' (3755) panicked at tests/power.rs:16717:24: the call whose wait met the failed seal: ()`

## 879: test

`power:a_close_of_a_refused_run_owes_the_segment_works_error_it_meets` (new).

An error of the segment work that `seals_land` takes is not put back, so no call ever answers it.

Without the switch: `exit 0`.
With it: `exit 101 thread 'a_close_of_a_refused_run_owes_the_segment_works_error_it_meets' (4207) panicked at tests/power.rs:16620:10: the commit answers the segment work's error: ()`

## 902: test

`power:the_room_a_close_asks_for_is_asked_with_bytes_that_do_not_compress` (new).

The room is asked for with zeros, which reserves nothing of the kind on a filesystem that compresses. The test reads the file as it is removed.

Without the switch: `exit 0`.
With it: `exit 101 thread 'the_room_a_close_asks_for_is_asked_with_bytes_that_do_not_compress' (4308) panicked at tests/power.rs:16791:5: 70193 zero bytes of the 70193 asked with`

## 904: test

`power:asking_for_a_link_leaves_no_name_and_one_refusal_costs_no_links` (new).

The probe's link stays: a `compact-*.tmp` name is left in the directory until an open sweeps it, holding the run's file.

Without the switch: `exit 0`.
With it: `exit 101 thread 'asking_for_a_link_leaves_no_name_and_one_refusal_costs_no_links' (4422) panicked at tests/power.rs:16749:9: the first link refused: false: a name left by the asking: ["compact-00000000.tmp"]`

## 905: test

`power:asking_for_a_link_leaves_no_name_and_one_refusal_costs_no_links` (new).

One `EIO` from the probe's link is taken to say the filesystem has no links: runs are copied from then on, and their closes ask for the room of a copy.

Without the switch: `exit 0`.
With it: `exit 101 thread 'asking_for_a_link_leaves_no_name_and_one_refusal_costs_no_links' (4540) panicked at tests/power.rs:16754:9: the first link refused: true: the run is linked to its segment, not copied: 1 links asked`

## 906: test

`power:a_run_under_a_cipher_takes_no_more_than_its_close_asked_for` (new).

In a store of one file under a cipher the ask lacks the boundary the envelope is laid on: short by about 1 MB for a run of 1 MB, and the store keeps the seal's failure.

Without the switch: `exit 0`.
With it: `exit 101 thread 'a_run_under_a_cipher_takes_no_more_than_its_close_asked_for' (4588) panicked at tests/power.rs:2793:5: assertion `left == right` failed: one file: true: the store refuses every commit, sync, flush and settle until it is reopened: a seal failed to make its segments durable: writing /tmp/fault`

## 1191: test

`power:a_refused_runs_close_asks_for_the_slot_of_a_store_of_many_ranges` (assertion added).

The ask lacks `SLOT_ROW` for each segment. The assertion holds the ask to what `run_close_writes` says of the slot: what it lacks of the other, 128 bytes a segment, and 64 KiB. **It holds the ask, not a lost store**: by reading, the disk runs short only once the names given since the slot was written pass the 64 KiB spare, about 1,100 of them at 60 bytes each; no such store was built.

Without the switch: `exit 0`.
With it: `exit 101 thread 'a_refused_runs_close_asks_for_the_slot_of_a_store_of_many_ranges' (9603) panicked at tests/power.rs:4111:5: the close asked for 242339 bytes: the slot alone may take 271947`
