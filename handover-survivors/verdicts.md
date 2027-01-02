# Faults no test saw, run, machine 04

At `51910cecb9e8e461c527d03be09aa386990752c5`. `tests.patch` applies to it. No fault of the engine as it stands was found.

4 `same` (833 834 883 1005), 2 `named` (864 881), 5 `test` (806 819 824 829 831).

The `same` verdicts are by reading the code; `power` and the unit tests were not run whole under them.

## 824: `test`

`power:a_refused_commit_of_single_writes_has_its_close_ask_for_room` (new).

The state: a run refused a commit's write, in a store that takes each write by itself, then closed with room for its tail and not for its index. The line has the close ask for the whole close's room first. Without it the seal fails part way and the store keeps the failure until it is reopened. `a_refused_runs_close_over_a_staged_batch_asks_for_its_index_too` passes under the fault.

With no switch (20 runs, four at once): 20 of 20 runs passed, each: test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 196 filtered out

With `ZZ_MUT=824`:

```
thread 'a_refused_commit_of_single_writes_has_its_close_ask_for_room' (15629) panicked at tests/power.rs:2793:5:
assertion `left == right` failed: single writes, refused: the store refuses every commit, sync, flush and settle until it is reopened: a seal failed to make its segments durable: direct finish: writing /tmp/tmp.LshAdmpem4/supdb-next-full-single-close.0-15628/direct-00000000.tmp: No space left on device (os error 28)
  left: Kept
 right: Io
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 196 filtered out; finished in 0.03s
rc 101
```

## 829: `test`

`durable:a_write_behind_a_runs_kept_failure_is_not_taken` (new).

The state: a run's helper has failed an fdatasync, which a single-write store keeps. Without the line a later put is taken and read back, by a store that has refused it every commit.

With no switch (20 runs, four at once): 20 of 20 runs passed, each: test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 374 filtered out

With `ZZ_MUT=829`:

```
thread 'a_write_behind_a_runs_kept_failure_is_not_taken' (14842) panicked at tests/durable.rs:25429:5:
a write behind the kept failure was taken
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 374 filtered out; finished in 0.02s
rc 101
```

## 831: `test`

`durable:a_single_writes_batch_refused_its_write_under_a_cipher_is_kept` (new, `cipher`).

The state: under a cipher a run's batch is refused its write ahead of its log frames, and the store takes no write back. The engine keeps the failure. Without the line the refused commit is not kept.

With no switch (20 runs, four at once): 20 of 20 runs passed, each: test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 374 filtered out

With `ZZ_MUT=831`:

```
thread 'a_single_writes_batch_refused_its_write_under_a_cipher_is_kept' (15085) panicked at tests/durable.rs:25451:5:
a batch the log has none of, not kept: the run's write failed (injected)
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 374 filtered out; finished in 0.02s
rc 101
```

## 833: `same`

`run_batch_stays`, the `d.unsynced = true` inside `if d.committed < mem.len()` (write.rs, near 3299 at 51910cec).

`commit_run_batch` sets `committed` and `unsynced = true` together (write.rs near 4443), so the line differs only for a run's first batch refused before that point. `d.unsynced` has three readers:

- `sync_wal` (db_log.rs near 580) resets a counter.
- `sync_run` (write.rs near 4619) is not reached: this branch runs only where `puts_share`, which needs `SyncPolicy::Unlogged`, whose `sync` is `flush` (the log is frameless) and whose commits are never due a sync.
- `close_run` (write.rs near 4804) counts the loose run owed as `unsynced || !named`. A refused run is closed only by `close_cut_run`, `leave_direct` or the drop, each of which asks the close's room and lands its seal (`seals_land`) before it returns, so nothing is left owed.

The line could go only by giving up that `unsynced` says what is unsynced. It costs one store on a cold path. Programs run with the switch on: `share`, 58 passed; `durable`, no failure before its 240 s limit (not run whole).

## 834: `same`

`run_batch_stays`, `mem.commit(wk.writing())` (write.rs near 3305).

It moves the table's commit marks. This branch runs only under `Atomicity::Write`, where `Isolation::Latest` is held as `Dirty` (reader_enter.rs, `held_as`) and `Snapshot` is bounded by `dirty_at` (`snapshot_at`): no handle's read is bounded by a commit mark. A `Latest` handle was checked to read a staged put before any commit. `freeze_table_under` (flush.rs) reads a frozen table to its end where each write is seen as made. What else reads the marks is a heuristic (db_log.rs `points_far_now`, maint_forms.rs) or `run_waits` with no run open, which is not this state.

The line keeps the marks true to what was committed; it costs one mark on a cold path. With the switch on: `share`, 58 passed; `durable`, no failure before its 240 s limit (not run whole).

## 864: `named`

`power:a_refused_runs_close_over_a_staged_batch_asks_for_its_index_too` (exists). It fails under the fault, three runs of three.

With no switch: 1 of 1 runs passed, each: test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 196 filtered out

With `ZZ_MUT=864`:

```
thread 'a_refused_runs_close_over_a_staged_batch_asks_for_its_index_too' (15871) panicked at tests/power.rs:2752:17:
a delete behind an ordered put: z past every commit
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 196 filtered out; finished in 0.10s
rc 101
```

## 881: `named`

`durable:a_runs_first_batch_on_the_file_whole_is_cut_before_its_name_goes` (exists). It fails under the fault: after the power cut the open is refused, two runs starting at one sequence.

With no switch: 1 of 1 runs passed, each: test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 374 filtered out

With `ZZ_MUT=881`:

```
thread 'a_runs_first_batch_on_the_file_whole_is_cut_before_its_name_goes' (15915) panicked at tests/durable.rs:16497:51:
first: the power cut opens: refused: direct-00000000.tmp and direct-00000002.tmp are runs of ordered ingest that start at one sequence, 1134, and a store writes one: take the copy away; nothing was removed
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 374 filtered out; finished in 0.02s
rc 101
```

## 883: `same`

`close_cut_run`, `return Err(self.run_failed(e))` after `run_tail_out` (write.rs near 3547).

`run_failed` (write.rs near 4658) does two things: `keep_lost` where `sync_lost` is set, and `refused = true`. `run_tail_out` has set `refused` already where its write fails (near 4685). Its write never sets `sync_lost`: `lose()` is called from `spread_sync` (a run takes no spread syncs), the writer's own sync, `helper_failed` (which reaches `run_failed` by `run_helper_failed`) and retire.

So the call could be `return Err(e)`. It costs nothing off the error path. With the switch on: `share`, 58 passed; `durable`, no failure before its 240 s limit (not run whole).

## 1005: `same`

`run_commit_failed`, `drop(d)` ahead of `run_not_begun` (write.rs near 3242): the fault drops the run after it.

`Direct`'s drop closes the writer's files and joins its helper. The order could be seen only if that helper had bytes still to write while `run_not_begun` empties and removes the file. It writes only for a whole run (`set_behind`), which needs `!memory_file`. This path is taken where `run_batch_stays` answers false with nothing committed: a logged run under a cipher, which is a memory file with no such writes, or a writer that took records and no marker, which the calls between cannot fail by the device's doing (`put_encoded*` fail on misuse alone, `stream_out` hashes memory, and a `mark_stream` refused by its flush has its marker, so the batch stays).

The drop could be left to the end of the block. As written it costs nothing. With the switch on: `share`, 58 passed; `durable`, no failure before its 240 s limit (not run whole).

## 806: `test`

`supdb` (unit): `db::threading::a_forked_childs_write_closes_no_run_of_its_parents`, one assertion more.

The state: a forked child writes below the key of its parent's run, under `SyncPolicy::Always`, where no tail is held that `run_tail_out` would refuse. Without the line `leave_direct` goes on to close the run: the child's write is still refused and the run's file is unchanged, so the test as it stood passed. The run is gone from the child, though, and in a probe that went on to a second write the child did not return from it and ended by its 10 s alarm (status 14). The assertion stops the child before that write.

With no switch (20 runs, four at once): 20 of 20 runs passed, each: test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 1731 filtered out

With `ZZ_MUT=806`:

```
thread 'db::threading::a_forked_childs_write_closes_no_run_of_its_parents' (16296) panicked at src/db/tests/threading.rs:385:5:
assertion `left == right` failed: the child's end: 14 is its alarm, 512 a list left held, 768 its parent's run taken
  left: 768
 right: 0
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 1731 filtered out; finished in 0.02s
rc 101
```

## 819: `test`

`durable:a_run_never_begun_and_due_for_a_seal_is_begun_by_the_next_write` (new).

The state: a run the device let nobody begin holds writes that came to what a seal takes. The next write closes it first. Without the line the later table is sealed ahead of the run's, and the store keeps "a seal landed out of its order" until reopen.

With no switch (20 runs, four at once): 20 of 20 runs passed, each: test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 374 filtered out

With `ZZ_MUT=819`:

```
thread 'a_run_never_begun_and_due_for_a_seal_is_begun_by_the_next_write' (15327) panicked at tests/durable.rs:25482:10:
the run closed ahead of the write's table, and each sealed in its turn: Error { kind: Kept, words: "the store refuses every commit, sync, flush and settle until it is reopened: a seal failed to make its segments durable: a seal landed out of its order: a table frozen before its own has no seal" }
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 374 filtered out; finished in 0.01s
rc 101
```
