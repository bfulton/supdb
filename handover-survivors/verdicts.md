# Faults no test saw: seal, at 51910cecb9e8e461c527d03be09aa386990752c5

Nothing in the engine as it stands was seen to answer wrong.

Line numbers are of the clean commit. "Switched" is the program run with
`ZZ_MUT=N`. Each new test passed 20 of 20, four at once, on the planted tree
with no switch and again on the clean commit with `tests.patch` applied, and
failed once with its switch on. The patched clean commit builds `--lib`, `db`,
`share` and `power` with no warning. The five files pass `rustfmt --check`.
The three `same` verdicts rest on reading the code; 842 also passed the whole
unit program switched, which is not a proof.

## 814: named

`supdb` (unit): `db::refused_threads::a_conditional_write_answered_a_kept_failure_is_not_made`.
Switched, the whole unit program: 1730 passed, 1 failed, that test:

    refused_threads.rs:61: the seal's refusal: true

The conditional write answers `Ok(true)` for a write that was not made.

## 835: test

`db:a_write_behind_a_handed_run_adds_nothing_to_it` (tests/db.rs).
With `adaptive_shape`, a `sync` hands a live run to its seal; switched, the
next write takes the handed table for a run still to be closed and commits its
records again.

No switch: 20 of 20. Switched, an assertion of the engine's own under the
checked profile, not the test's:

    write.rs:4544: a batch's records are the stream from the last marker, and their bytes
      left: (4000, 1600)
     right: (4024, 1600)

## 842: same

`held_run_closed` (write.rs:3346) is called only with `mem_handed` set, and
goes on only where `puts_share`, that is `Atomicity::Write`. The switch
differs only if `run_waits()` is then false. `mem_handed` is set in three
places: `hold_run_writes` (write.rs:3334), which returns first unless
`run_waits()`; `cut_run_stays` (write.rs:3488), whose two callers have the run
open (`direct` is `Some`); and `hand_tail` (flush.rs:1717, 1730), reached only
from `sync` with `adaptive_shape`, which the open refuses beside
`Atomicity::Write` (manifest.rs:397). A run that stops being open while a
table is marked does so in `close_cut_run`, which clears the mark
(write.rs:3553), or in `run_commit_failed`'s not-begun arm, which leaves the
table ordered with uncommitted entries, so `run_waits()` stays true.

The `!self.run_waits()` test could go. It costs one compare on a cold path,
and without it a mark left behind by a later change would reach
`close_cut_run` with no run.

## 882: test

`supdb`: `db::refused_threads::a_write_behind_a_cut_runs_refused_seal_goes_into_the_fresh_table`.

`close_direct_with_room` fails with the run already taken only where the seal's
thread is refused (`hand_seal`), which stops the queue and is kept. Switched,
`mem_handed` still names the old table. With a segment thread the next write
finds that table replaced and goes on as before. Inline
(`publish_in_background: false`, a hidden option), it joins the stopped queue
first, and the write is dropped at once: the writer no longer reads it before
the commit that answers the failure. This is all a program can see of it, and
only in a store that already keeps a failure.

No switch: 20 of 20. Switched:

    refused_threads.rs:464: background false: staged
      left: []
     right: [[66]]

## 884: test

`share:a_conditional_delete_asks_for_no_shared_table` (tests/share.rs).
Switched, a `delete_if` installs the shared table as a put does.

No switch: 20 of 20. Switched:

    share.rs:4527: a put: false
      left: true
     right: false

## 885: test

Two assertions and a `seal` more in
`power:a_refused_runs_table_of_single_writes_is_held_to_what_a_seal_takes`.
Switched, a `seal` over a run the device let nobody begin freezes its table
with no seal behind it and answers `Ok`.

No switch: 20 of 20. Switched:

    power.rs:3165: no room to close the run: ()

## 889: test

`supdb`: `db::failed_merges::an_owed_index_is_written_though_a_landing_answers_a_refused_merge`.
A range due over a damaged input is answered at each landing. Switched, the
ask made ahead of a run's close then returns with the landed piece's ordered
index still owed, to be written later into the room the close asks for. The
test asserts the index is written as the ask returns, not the full disk
itself. It holds the landing for 200 ms with `hold_seal_landing_until`, so
that the ask is the one to join it.

No switch: 20 of 20. Switched:

    failed_merges.rs:3307: round 3
      left: 9
     right: 0

The whole unit program switched, without this test, passed.

## 891: test

`db:a_seal_answers_a_refused_write_and_commits_nothing_of_its_batch` (tests/db.rs).
Switched, `Db::seal` behind a refused write commits and seals the batch short
of that write.

No switch: 20 of 20. Switched:

    db.rs:33632: the refused write: ()

## 892: named

`supdb`: `db::failed_merges::what_waits_is_answered_by_a_seal_and_a_flush_in_a_commits_order`.
Switched, the whole unit program: 1730 passed, 1 failed, that test:

    failed_merges.rs:588: the failure: ()

## 893: same

The switch changes only the `NotFresh` kind of the inline join's error in
`take_fresh_mem` (flush.rs:1747-1751). That join runs only for
`MaintHome::Here` with `mem_handed` set. `take_fresh_mem` has two callers,
`table_makes_way` (write.rs:2754) and `seal_live` (flush.rs:193), and both
test `run_waits()` first. By the list under 842, a marked table with no run
waiting was handed by `hand_tail`, which `sync` calls only for
`MaintHome::Away` (flush.rs:1660), and the home moves only from `Here` to
`Away` (`go_away`). So no state of the engine reaches the join with an error.

The whole `if` at flush.rs:1747-1751 could go. It costs one match on a cold
path.

## 895: same

The switch answers the stopped queue as `Refused` for `Met` where the wait
finds it wedged with no room. `seal_live` turns both into the same
`io::Error`. In `table_makes_way`, `keep_wedged` has set `lost` and a pending
copy before either arm. `Met` drops the error and returns false. `Refused`
calls `refuse_write`, which, with `goes_past()` false and `pending_err` set,
can only set `refused` to `Behind` (or leave a `Waits`), and `owe` does
nothing under `lost`. `Behind` is read by `cond_answer`, which returns the
kept copy on `lost` first; `close_was_refused` matches only `Waits` with no
`lost`; `rollback` matches only `Waits`; `refuse_commit` resets it;
`write_if_behind` puts back what it took. `lost` is never cleared before a
reopen.

The variant could not go: `Met` is the right name there. It costs nothing.
