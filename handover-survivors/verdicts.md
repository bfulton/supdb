# Faults no test saw: close

All against 51910cecb9e8e461c527d03be09aa386990752c5. All seven are `test`.

## The engine as it stands drops a failure (engine.patch)

A failure the segment work leaves while a close's settle waits is missing from
the close's answer when that settle ends in a failure the store keeps.
`Db::close` says such an answer's words tell of them all. Read:
`maint_request` takes the waiting failure, tells it beside the ask's own, and
hands both to `heard`, which, with the seal queue stopped, answers
`keep_wedged()` instead, so the taken one is in no answer.

`engine.patch` holds the test alone, apart from `tests.patch` because it fails:
`power:a_close_ended_by_a_kept_settle_tells_of_what_came_while_it_waited`.
20 of 20 failed on the tree with no switch, and it failed on the clean engine:

    the store refuses every commit, sync, flush and settle until it is reopened:
    a manifest slot failed to be written and synced: syncing .../manifest.alt:
    Input/output error (os error 5)

Nothing is repaired.

## Read, not shown

`close_step` drops the first try's failure where the second's is of one kind
and one code. `maint_request` answers an ask's failure with a waiting one told
beside it, under the ask's kind and code. By reading, a settle whose first try
answered both and whose second fails the same way would lose the one beside.
No test was built for this.

## Every test below

Each passes with no switch, 20 of 20 with four at once. The `power` ones passed
once each under `SUPDB_TEST_STRIDE=1`, `SUPDB_TEST_ONEFILE=1` and
`SUPDB_TEST_FIRST_READ=1`. All pass on the clean engine with `tests.patch`
applied. The builds of `lib` and `power` warn of nothing there; clippy's one
warning is `src/db/build.rs:289`, not in the patch. The rest of each test
program, the check groups and cipher were not run.

## 898: test

The settle is made once. One that fails once then ends the close: it leads the
answer in place of the failure met first, and the spare log and run are not
given up.
`power:a_close_whose_settle_fails_once_goes_on_past_it`

- no switch: ok
- ZZ_MUT=898: `left: Damaged right: Refused: a failure while it settled; and a
  failure that waited for a call to tell it: a key of 65536 bytes is longer than
  the 65535 a store holds: ...`

## 1142: test

A refused write that waited is dropped from the answer when the commit made
again fails with the same kind and code.
`power:a_close_tells_of_a_refused_write_and_of_the_commit_that_fails_behind_it`

- no switch: ok
- ZZ_MUT=1142: `left: 0 right: 1: writing .../direct-00000000.tmp: No space
  left on device (os error 28)`, the write not taken untold

## 1144: test

Two failures of one step, of one kind and no code, are told as one.
`power:a_close_tells_of_each_try_of_a_flush_that_failed_with_no_code`

- no switch: ok
- ZZ_MUT=1144: `left: 0 right: 1: the second try's failure`, which is the whole
  answer: the first try's is gone

## 1145: test

Two failures of one code and two kinds (a full disk, then the kept sync) are
told as one.
`power:a_close_tells_of_both_failures_of_a_step_that_are_not_one`, kept arm

- no switch: ok
- ZZ_MUT=1145: `left: 0 right: 1: a close whose flush fails twice, the second
  kept: true: the store refuses every commit, ... No space left on device
  (os error 28)`

## 1148: test

Two failures of one kind and two codes are told as one. The same test, first
arm (ENOSPC, then EDQUOT).

- no switch: ok
- ZZ_MUT=1148: `left: 0 right: 1: a close whose flush fails twice, the second
  kept: false: writing .../direct-00000000.tmp: Disk quota exceeded
  (os error 122)`

## 1149: test

`close_ended` drops the writer's own waiting failure.
`supdb:db::failed_merges::a_closes_end_tells_of_what_waits_and_of_what_the_drop_meets`

The test sets `pending_err` and calls `close_ended`. It holds that function to
its contract; a sequence of public calls that leaves a failure there at a
close was not found, and none was ruled out.

- no switch: ok
- ZZ_MUT=1149: panicked; the words hold the segment work's failure and the
  merge's, not `the writer's own failure`

## 1150: test

`close_ended` leaves the segment work's failure in its slot over the drop. It
is still told, but the slot is full, so what the drop meets (here a merge that
failed, joined by the drop) is lost. The same test.

- no switch: ok
- ZZ_MUT=1150: panicked; the words hold the writer's own failure and
  `a merge that failed before it`, not the merge's damaged input

The planted tree with no switch adds the segment work's failure before the
writer's own in `close_ended`, the reverse of the engine. The test asserts no
order between them.
