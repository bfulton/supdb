# Faults no test saw: readers (1130 1136 1155 1157 1175 1176 1007 505)

Engine at 51910cecb9e8e461c527d03be09aa386990752c5; line numbers are that commit's. Programs were built with
`--profile checked --features cipher,testing`. Nothing wrong with the engine was found.

With no switch, with `tests.patch` in: unit tests (`supdb`) 1732 passed, 1 ignored; `share` 58 passed.
Both new or changed tests: 20 of 20, four at once; rustfmt clean; the build's one warning is a planted line's.

## 1130: same

`long_read_gone` (reader_enter.rs:1662) has five callers. Three are in `leave_marked` (1530, 1560, 1592), each
after `depth.set(by)` (1527, 1557) and `leave_by(by, ..)`, which takes `by` off (280): depth is nought there, so the
test the switch removes is true anyway. The other two are a cursor's end and drop (handle.rs:2273, 2325), where
another cursor or a read of the handle's may stand. There, over a store that has ended, the switch makes
`sweep_behind` run while the handle is still pinned. `sweep_waiting` (segment_work.rs:2470) frees only what no pin
holds, this handle's among them, and `trim_swept` (state.rs:4250) asks only once no retired form and no state
holding forms waits. So memory no pin holds goes at that cursor's end and not at the handle's last end or drop:
no answer, wait or file differs, and nothing is kept longer.

The depth test could go. It is one compare on a cold path and saves a fence and a look at five lists at each inner
cursor's end over a closed store.

Unit tests with the switch on: 1732 passed, 1 ignored.

## 1136: test

Over sealed records a range is long by its bytes (`scan_walked`, `advise_scan`); `range_long` ends the pin only
where nothing is sealed and there is no mean. With the switch on, any range whose pages reach `SCAN_REST` ends it,
sealed or not: a range short of `scan_readahead_bytes` gets an end, and with it a look's slot and pin at each form
it follows, and what is published during its callback is no longer held for it.

New test: `supdb` `db::snapshot_ends::a_range_over_sealed_records_is_long_by_its_bytes`.

Without: `test result: ok. 1 passed`. With:

    snapshot_ends.rs:667:9: assertion `left == right` failed: clear
      left: [(18446744073709551615, 18446744073709551615), (9223372036854775818, 9223372036854775818)]
     right: [(18446744073709551615, 18446744073709551615), (18446744073709551615, 18446744073709551615)]

Unit tests with the switch on: 1731 passed, that one failed.

## 1155: named

`supdb:db::cipher_looks::a_random_walk_of_a_handles_operations_leaves_its_word_and_its_view_right`.

Without: `test result: ok. 1 passed`. With:

    cipher_looks.rs:3016:9: assertion `left == right` failed: in a callback: a long scan's end and its mark
      left: true
     right: false
    seed 4, step 216

What it sees is the mark (`ENDED`) on the store's own handle, not anything a program sees. That handle is always
`Isolation::Dirty` (open.rs:994, 3451; `set_isolation` returns at no slot), so `scan_ends` gives it no end even with
the switch on, and the mark only sends its scan's end through `leave_marked`.

## 1157: same

The arm the switch changes is not reached. It is `moved.take()` answering none under `depth & MOVED != 0`
(reader_enter.rs:1558). `MOVED` is set in one place (1342), straight after `moved.set(Some(..))` (1334).
`moved` is emptied in one place (1558), reached only with no operation left and after `depth.set(by)` (1557) has
cleared the bit. So the bit stands only while `moved` is some.

The arm could go (`take()` then cannot fail there). It is on a cold path and costs code size alone.

Unit tests with the switch on (before `tests.patch`): 1731 passed, 1 ignored.

## 1175: named

`supdb:db::snapshot_ends::a_pin_holds_what_it_stood_between_the_ends_of`.

Without: `test result: ok. 1 passed`. With:

    snapshot_ends.rs:85:17: assertion `left == right` failed: asym false, past the first array false, 0: 12
      left: 10
     right: 18446744073709551615

## 1176: named

The same test. With:

    snapshot_ends.rs:74:17: assertion `left == right` failed: asym false, past the first array false, 0
      left: 9
     right: 10

## 1007: named

`supdb:db::table_ends::a_shared_table_is_full_at_the_end_of_what_it_addresses`.

Without: `test result: ok. 1 passed`. With:

    table_ends.rs:287:17: the arena never ended

## 505: test

With the switch on, a shared table's keys count as writes at `points_far_now` as well as in `share_looked`, so a
write that gives the table a key it lacks counts twice and the store reads as far from point reads after half the
writes: `points_far` turns early, and with it the cache's grant of the records' place. The test that stood writes
forty keys over and over, whose one extra count each stays inside its slack.

Changed: `share:writes_over_a_shared_tables_keys_count_toward_the_stretch_after_a_point_read`, which now also writes
keys the table lacks.

Without: `test result: ok. 1 passed`. With:

    share.rs:4470:13: a handle writes false, reads false, new keys true: far after 200

`share` with the switch on: 57 passed, that one failed. Unit tests with it on: 1732 passed.
