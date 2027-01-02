# Faults no test saw: answers, machine 09

Tree: 51910cecb9e8e461c527d03be09aa386990752c5.

## The engine as it stands does something wrong: `shared_writers`

A handle refused for a full table is not given room by a commit that answers a refused write, where every table
is shared (`shared_writers` with `Atomicity::Write`). `Db::look_behind_answer` returns at `!puts_share`.
`Reader::put` says `Ok(false)` lasts "until the `Db`'s next `commit`, which makes room". With a write refused in
every batch the handle is never given room; a commit that answers nothing makes it. The option is `doc(hidden)`.
The test `a_commit_that_answers_a_refusal_makes_room_in_a_shared_writers_table` (tests/share.rs) is in
tests.patch and **fails on the engine as it stands**. Nothing was repaired.

## What was and was not run for "no test that exists sees it"

`share`, `maps` and `lock` whole under every switch. Slices of the unit tests (filters `db::shared_table refus
kept_failure`, 257 tests, for 1180 1182 1185 1187 1107; `a_commit_that_answers a_kept_failure_met refus`, 163
tests, for 836 837 1139). `power`, `durable` and `db` were not run whole under the switches: they did not finish
in the 100 s given to each. The whole unit test program did not finish in 400 s.

## 1180: `test` (differs only under `shared_writers`, where the fault is what the docs promise)

`puts_share` is `Atomicity::Write && !shared_writers` (options.rs), and `goes_past` already needs
`Atomicity::Write`, so the clause decides only in a `shared_writers` store. There `share_look` returns at once
(`shares` is false) and `hold_run_writes` returns, so what the fault adds is `seal_live` of a full table behind an
answered refusal: the handle then gets room. See the top. The test passes with the switch on and fails without.

Without the switch: a_commit_that_answers_a_refusal_makes_room_in_a_shared_writers_table clean 0/20. With `ZZ_MUT=1180`:

```
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 60 filtered out; finished in 0.01s
```

## 1181: `named`

share:a_batch_the_look_commits_is_answered_ok_beside_a_failure_the_store_keeps. Under a kept failure the fault
has `look_behind_answer` call itself through `seal_live`, `seal_answers` and `refuse_commit`; the engine's own
assertion ends it. Passes without the switch (whole `share`), and with `ZZ_MUT=1181`:

```
thread 'a_batch_the_look_commits_is_answered_ok_beside_a_failure_the_store_keeps' (23659) panicked at src/db/reader_enter.rs:170:9:
the writer's operations nested into the marks
```

## 1182: `test`

power:a_commit_that_answers_a_refusal_tries_no_close. A run held for its close (`mem_handed`) is what the line
skips. Without it a commit that answers a refusal looks at the handles, and for one that waits `share` closes the
run there, asking a full device.

Without the switch: a_commit_that_answers_a_refusal_tries_no_close clean 20/20 (four at once).

With `ZZ_MUT=1182`:

```
thread 'a_commit_that_answers_a_refusal_tries_no_close' (7781) panicked at tests/power.rs:16456:9:
assertion `left == right` failed: a refusal answered over a run to close, a handle waits: true: the commit tries
  left: 9
 right: 8
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 198 filtered out; finished in 0.02s
```

## 1185: `test`

share:a_look_refused_behind_a_failure_leaves_the_table_its_seal. A look refused its table returns early, and the
table that is due stays unsealed behind that commit.

Without the switch: a_look_refused_behind_a_failure_leaves_the_table_its_seal clean 20/20 (four at once).

With `ZZ_MUT=1185`:

```
thread 'a_look_refused_behind_a_failure_leaves_the_table_its_seal' (7372) panicked at tests/share.rs:4535:5:
sealed all the same
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 60 filtered out; finished in 0.01s
```

## 1187: `test`

power:a_commit_that_answers_a_refusal_holds_a_due_run_and_asks_nothing. The line matters for a run that comes to
a seal's size by the failing commit itself (one held already returns at `mem_handed`): the commit then closes it,
asking the device, where it is to be held for the next write.

Without the switch: a_commit_that_answers_a_refusal_holds_a_due_run_and_asks_nothing clean 20/20 (four at once).

With `ZZ_MUT=1187`:

```
thread 'a_commit_that_answers_a_refusal_holds_a_due_run_and_asks_nothing' (7996) panicked at tests/power.rs:16502:5:
assertion `left == right` failed: a run due behind a refusal: the commit tries the close
  left: 2
 right: 0
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 198 filtered out; finished in 0.02s
```

## 1117: `named`

share:a_put_over_a_full_table_behind_a_failure_goes_with_its_batch. A rollback of a store that commits batches
tells of the write it forgets. Passes without the switch (whole `share`), and with `ZZ_MUT=1117`:

```
thread 'a_put_over_a_full_table_behind_a_failure_goes_with_its_batch' (28181) panicked at tests/share.rs:4109:23:
behind a merge's: false: a key of 65536 bytes is longer than the 65535 a store holds: nothing staged with it was committed
```

## 838: `test`

share:a_look_refused_behind_a_failure_leaves_the_table_its_seal. A due hashed table is marked handed behind an
answered failure; `take_fresh_mem` then freezes it with no seal behind it, which no landing retires. The unit test
a_commit_that_answers_a_failure_seals_a_table_that_is_due does not pass under it but hangs (killed at 60 s, no
assertion), so it was not counted as seeing it.

Without the switch: a_look_refused_behind_a_failure_leaves_the_table_its_seal clean 20/20 (four at once).

With `ZZ_MUT=838`:

```
thread 'a_look_refused_behind_a_failure_leaves_the_table_its_seal' (7379) panicked at tests/share.rs:4535:5:
sealed all the same
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 60 filtered out; finished in 0.02s
```

## 836: `test`

power:a_batch_behind_a_seal_refused_its_run_is_staged_and_read. Where the store commits batches, a run whose seal
is refused the close is then held, and the next batch's writes are refused as not taken.

Without the switch: a_batch_behind_a_seal_refused_its_run_is_staged_and_read clean 20/20 (four at once).

With `ZZ_MUT=836`:

```
thread 'a_batch_behind_a_seal_refused_its_run_is_staged_and_read' (8188) panicked at tests/power.rs:16558:5:
assertion `left == right` failed: a batch behind a close refused: a write of the next batch
  left: 0
 right: 1
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 198 filtered out; finished in 0.00s
```

## 837: `test` (unit test that sets the state by hand)

db::shared_table::a_kept_failure_holds_no_run_from_its_writes. Under a kept failure a due run is marked handed,
and the next write tries its close. The test keeps a failure with `keep_lost` and calls `hold_run_writes`. From a
program the state needs a run that fails to begin with bytes on its file and then fails to empty it
(`run_not_begun`), or a race in `seal_live`; neither was built, so what a program sees there is read from the code
and not shown.

Without the switch: db::shared_table::a_kept_failure_holds_no_run_from_its_writes clean 20/20 (four at once).

With `ZZ_MUT=837`:

```
thread 'db::shared_table::a_kept_failure_holds_no_run_from_its_writes' (8339) panicked at src/db/tests/shared_table.rs:5330:5:
held for a close nobody may ask
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 1733 filtered out; finished in 0.02s
```

## 1107: `test`

share:a_write_behind_a_refused_one_ends_a_run_and_is_read. With a refusal waiting and a run the device has refused
nothing, a write that ends the run is dropped and not staged: the writer does not read its own write.

Without the switch: a_write_behind_a_refused_one_ends_a_run_and_is_read clean 20/20 (four at once).

With `ZZ_MUT=1107`:

```
thread 'a_write_behind_a_refused_one_ends_a_run_and_is_read' (7181) panicked at tests/share.rs:4487:5:
the writer's own delete
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 60 filtered out; finished in 0.00s
```

## 1139: `test` (unit test; the difference is whether the run is closed)

db::shared_table::a_kept_failure_lets_a_write_end_a_run_refused_its_close. A close refused before the failure was
kept goes on refusing writes, where `close_refused`'s comment says the close is made. The write that makes the
close is dropped by the engine too (`leave_direct` returns `lost.is_none()`), and the commit drops what follows,
so a program sees it only in what its writer reads before that commit.

Without the switch: db::shared_table::a_kept_failure_lets_a_write_end_a_run_refused_its_close clean 20/20 (four at once).

With `ZZ_MUT=1139`:

```
thread 'db::shared_table::a_kept_failure_lets_a_write_end_a_run_refused_its_close' (8529) panicked at src/db/tests/shared_table.rs:5363:5:
the close is made
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 1733 filtered out; finished in 0.00s
```

## 1003: `same`

The line is reached with `lost` set. `lost` is set only by `Db::keep` (db_log.rs), which leaves `pending_err`
filled, and every take of `pending_err` under it puts it back (`answer_pending`, `rollback`) or cannot be reached
(`refuse_write`'s and `write_if_behind`'s takes need `goes_past`, false under `lost`; `cond_answer` returns first;
the close consumes the store). So `refuse_write(e)` there finds `pending_err` filled: after a refusal that waits
it changes nothing, and otherwise it only sets `refused = Behind(e)`. Every reader of `refused` answers alike
under `lost` for `Behind` and `Nothing`: `cond_answer` returns on `lost` first, `rollback` asks only for `Waits`,
`close_was_refused` needs `lost` none, `refuse_write` asks only for `Waits`, and `refuse_commit` resets it. The
line drops the error; it costs a branch on a cold path.
