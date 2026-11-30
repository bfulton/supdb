# The three cipher-looks tests

Three of `src/db.rs`'s lib tests in `db::cipher_looks`, each taken to a
cause on the tree after track D's cache change (`3f2594a`, merged at
`d7622d8`). The branch is `claude/supdb-pretag-cipher-looks` off
`1701c3f`. Times are UTC, 2026-11-29. No timing run was made: every
number below is a count or a wall the test or a probe printed.

The probes are patches under `release/findings/cipher-looks/`, behind
environment variables, not committed:

- `scan-probe.diff` applies to `1701c3f` and carries the two scan fixes
  as they stood when it was taken, so a red run takes the fix out on top
  of it: the class fix by `if io_ev.pager.is_none() || true`, the join by
  `if c == 99 && false` (twice). It adds to
  the pager a record of the evictor's wait in progress (its tag, era and
  start), of each `pager::Hold`'s thread (name and tid) and of why `mark`
  passes a unit over (hot, empty, not live, no envelope); a sampler
  thread in the two scan tests that, every millisecond while a wait has
  stood 2 ms, prints the reader slots and holds below the wait's tag and
  era, and once a wait stands 100 ms, the holder's state, scheduling
  policy and `schedstat` (`SUPDB_PROBE_GDB=1` adds one `gdb` stack dump of
  every thread at 200 ms); counts of the writes each settle filed and of
  which clause of `Reader::settle_due` made each commit file
  (`SUPDB_PROBE_DUE=1` prints each such commit); and the gate
  `SUPDB_PROBE_AHEAD=1`, which holds the writer's builder ahead at its
  start until the backlog's 35th commit (the forced phase of item 2).
- `close-probe.diff` applies to `67c993c` (both fixes in). At the close
  test's wait for the cache to come under its budget it prints, at 3 s and
  every 3 s after, `held`, `unbacked`, each file with no envelope (its
  label, owners and present bytes), the state, policy and `schedstat` of
  every `supdb-*` thread, the form files the vault names and the build
  counts.
- `loop.sh LIB TEST ROUNDS PAR LOGDIR` runs a test `PAR` at a time, each
  in a `TMPDIR` of its own; `qloop.sh BIN TEST ROUNDS PAR LOGDIR BUSY`
  does the same under `qemu-aarch64-static` with `BUSY` busy loops beside.

Native runs: `cargo test --profile checked --lib --no-run`, then the
binary it names. Busy loops: `for i in 1 2 3 4; do (while :; do :; done) &
done`. The qemu binary: `CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUNNER="qemu-aarch64-static -L /usr/aarch64-linux-gnu"
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS="--cfg supdb_emulated" RUST_BACKTRACE=0
cargo test --profile checked --target aarch64-unknown-linux-gnu --lib --no-run`
(`sh scripts/apt.sh gcc-aarch64-linux-gnu qemu-user-static
libc6-dev-arm64-cross` and `rustup target add aarch64-unknown-linux-gnu`
first, in a fresh container).

## Re-established on the head

At `1701c3f`, beside four busy loops, four at once
(`loop.sh $LIB db::cipher_looks::<test> 8 4 <dir>`):

- `a_reads_rest_waits_for_a_cache_another_reader_holds`: 2 of 32 red, both
  `the scan's settle read 7315440 bytes through the cache, which is no test
  of it` (and 5083680).
- `a_reads_settle_ahead_of_its_walk_gives_the_cache_back`: 7 of 32 red. Six
  were the bound (`the cache held 24631320 bytes through one scan's
  settle`, five of them the handle arm, peaks 18-25 MB against a 2 MiB
  budget, the evictor off for 0.5-5% of the scan by the test's own count),
  one the premise (`read 4859280 bytes`, the writer arm).

## Item 3 (a): the handle arm's peak is the builder's hold in the idle class

**Cause, measured.** With `scan-probe.diff`, eight rounds of four beside
four busy loops: in every run whose arm went past the bound, the evictor
stood in one `give()` wait for longer than the scan, for a `pager::Hold`
and not for a reader slot, and the hold was a `supdb-zbuild` thread's: the
form file builder `Maint::z_start` spawns. The hold stood at an era
before the wait's for 293 ms to 1.4 s (one run: the wait in progress at
the scan's start was still in progress at its end, 1.3 s later, the cache
at 24984976). The holder was runnable (`R`), its kernel stack the
return from a timer interrupt, its policy 5 (`SCHED_IDLE`), and its CPU
time did not move while the wait grew: `schedstat 24255847 393523236`
at 101 ms and the same 24255847 ns at 746 ms; `1576599` ns at 102 ms and at
1429 ms. `gdb` put it inside `zfile::write_pages`, in `fill_page` and
`verify_page_with`, between two of its rests (`Held::passed` rests after
every page). The builder calls `idle_cpu_priority()` on itself; under a
cipher it reads its segment through the cache under that hold, so the
evictor, which gives nothing back until every hold has rested, waited for
a thread the scheduler does not run while normal threads keep the cores.
The test's allowance for an evictor off its core (`2dc6ff2`) does not
cover this, and should not: the evictor was on its core, waiting.

**Fix: cipher-bound's `c1d93ba`, not this branch's.** The cipher-bound
pass found the same cause for its compact-form test and fixed it
(`c1d93ba`, on the coordination branch): under a cipher the builder of a
segment read through the cache stays in the normal class, and under
debug assertions a hold's pin asserts that its thread is not in the idle
class. This branch fixed it too (`089a560`, placed in `0ffb136`, with
`db::cipher_looks::a_form_build_under_a_cipher_keeps_the_readers_class`,
which read each builder's class from the kernel with the builds parked
before their rename and failed 3 of 3 under its mutants), before the
coordinator's note that the fix was cipher-bound's reached it. `5814eef6`
takes this branch's fix and test off, so the merge carries one.

**`c1d93ba` alone covers it.** In a scratch worktree, this branch at
`5814eef6` with `c1d93ba` cherry-picked and the class test above added
back: the class test green 3 of 3, and the settle test beside four busy
loops (`loop.sh $LIB db::cipher_looks::a_reads_settle_ahead_of_its_walk_gives_the_cache_back
8 4 <dir>`) 0 of 32 red, against 7 of 32 at `1701c3f`. With this branch's
own fix in its place the same loop was 0 of 32 too, and the longest wait
any run's sampler saw was 109 ms, on a holder of policy 0, against 1.4 s
before.

**Not forced.** I did not find a phase that makes the bound fail every
time. A builder in the idle class blocks the evictor only when it is
preempted after it pins and before its next rest; where the cache is
crowded its rest is a breath with its hold at 0, which blocks nothing.
Pinning the builders to one CPU beside a spinner, and one spinner a CPU
started before the builds are released, each left the mutant green in 4
of 4 (the probe's `SUPDB_PROBE_PIN`). The cause stands on the measurement
above and on the class test's mutant, not on a forced phase.

## Items 2 and 3 (b): the premise is the builder ahead's post

**Cause, forced.** A commit files the writer's backlog where
`Reader::settle_due` says it is due. With `SUPDB_PROBE_DUE=1`, 32 runs of
the rest test beside four busy loops: each made two filing commits, the
backlog's first (the `scans` clause: the first commit after a scan) and
one more (the `posted` clause: the writer's builder ahead has posted its
forms). The first commit's fill starts that builder over the state it
leaves (`Reader::fill_forms` → `start_ahead`, by backtrace), and it races
the backlog's commits. In 31 runs it posted with 100 to 1400 writes
unfiled, and the scan settled 3500 to 4900 of 5000. In the one red run it
posted with 3100 unfiled, that commit filed them, and the scan settled
1800 and read 6.5 MB. The forced phase: `SUPDB_PROBE_AHEAD=1` holds the
builder until the 35th commit; quiet, 4 of 4 red, `backlog 3500`, `settled
in scan 1400`, `the scan's settle read 6572880 bytes through the cache,
which is no test of it`. The settle test's writer arm has the same commits
and the same race. Its handle arm reads its own forms, which no commit
files, and never failed the premise.

**Fix (`67c993c`).** Both tests join the writer's builder ahead after the
backlog's first commit (`Db::settle`, which joins it), so its post falls at
the second commit, and assert at the fixture, before the scan, that all
but those two commits' 200 writes are left for the writer's scan to settle
(`writer_unfiled`: the live log past the writer's `log_seen`). Under the
forced phase: green, the scan settling 4800. Mutant (the join taken out):
red at the fixture 4 of 4, `1400 of the backlog's 5000 writes left for the
scan to settle`, before any scan.

**After.** Beside four busy loops, 32 runs of each test with both fixes:
0 of 32 red for the rest test (2 before) and 0 of 32 for the settle test (7
before).

## Item 1: the close test's 12 KiB is a form file with no envelope

**Re-established.** `a_close_that_joins_a_merge_holds_nothing_of_the_cache`
under qemu (the cross-arm binary above), four at once beside two busy
loops (`qloop.sh <bin> db::cipher_looks::a_close_that_joins_a_merge_holds_nothing_of_the_cache
10 4 <dir> 2`), at `67c993c` with `close-probe.diff`: 2 of 40 red with the
idle-class builder put back, 1 of 40 with it out, then 3 of 80 and 5 of 80
on later sittings with it out. Every red run is the hosted message,
`away true: the cache stayed over its budget before the drop`, `held:
2109440` (once 2158592) against 2097152.

**Cause, traced.** At the wait, at 3 s and every 3 s after, in every red
run: `held` equal to `unbacked`, all of it one file with no envelope,
`zpg-00000023-<end>.zpg.tmp` (the label a view keeps from the name it was
made under), 2113440 bytes present (2162400 once), one owner beside the
probe, and no `supdb-zbuild` thread alive. The vault's trace of that
file's names (`close-probe.diff`'s `PROBE ztrace`) reads, in all five red
runs of the last sitting: the build's read-back maps the temp name, the
build renames it to `zpg-…zpg`, and `persist_form` answers `Ok(false)`.
Natively the same probe (`SUPDB_PROBE_ZALL=1`, which prints every form
file's trace at the drop and what `persist_form` found) caught it in 3 of
24 runs, four at once: `seg par-00000022-0000000000162324-6b3030313434303030-.sup:
seg absent; form mem true page true disk false; like
["par-00000022-0000000000162324-6b3030313434303030-6b3030313632303030.sup"]`.
The timeline, by the same trace: `z_start` over
`par-00000022-…-6b3030313434303030-.sup` (the run's last partition, no
upper fence) at .4218 s; the promotion's link of that partition to
`…-6b3030313632303030.sup` at .4589 s (`Db::apply_promotion`, which keeps
the id and covered sequence and changes the fences); the build's
`persist_form` with the old name at .4856 s. `Vault::persist_form` looked
the segment up by the name the build was handed, found none, wrote no
envelope and returned false, which `zfile::name_built` does not read. The
form file stayed a memory file: counted in `held` and `unbacked`, held
whole, nothing the evictor can give back (`mark` passes over a file with
no envelope), until the store closed. Natively the file is under the
budget and the test's wait passes; under qemu the partitions come out a
little larger and the one file is 12 KiB over it. That is the "12 KiB
for 20 s". The earlier `ACCT` readings, that every byte over the budget
was in files with no envelope, read the same state; at the wait no seal
or builder was alive to give that file one.

An aside: at the wait `vault::under(&dir)` with the test's own `dir` is
`None` (the engine's directory is `db.dir`), so the probe's first reading
of the vault's entries came back empty; it reads `db.dir` since.

**Fix (`3cb4bf7`, reshaped in `0ffb136`).** `Vault::persist_form` finds
the segment by its name or, where that name is gone, by the id and
covered sequence its names share (`Vault::standing_disk`, by
`Db::ord_name_for`, which the vault already names for the ordered index;
the wall's raise is declared in `scripts/raises.txt`), which a promotion keeps and which the ordered
index's and form file's names are made of. A segment under no name of
the store, retired, still takes no form file. The vault counts form files
whose segment had left the name they were handed (`forms_renamed`). Cipher
only: the vault exists only under a cipher.

**Test.** `db::vault::tests::a_form_file_finds_its_segment_renamed_by_a_promotion`
makes the promotion's link and unlink between a form file's write and its
envelope, with the premise (the segment under its new name alone, with
its envelope) asserted before the call; asserts the envelope written, the
memory file gone and the envelope the renamed segment's own; a retired
segment takes none; a segment with the same id and another covered
sequence is not matched. Mutant (the lookup by name alone): red,
`assertion failed: v.persist_form(open, form, false, false).unwrap()`.
The phase was not chosen end to end: with the segment work on its own
thread the test cannot see which segment a parked build holds, and with
it inline no build starts over an open partition (counted: `build_starts`
0 through the load). The close test under qemu is the end-to-end check
(below).

**After.** At `3cb4bf7`, no probe, the same shape under qemu beside two
busy loops (`qloop.sh <bin> db::cipher_looks::a_close_that_joins_a_merge_holds_nothing_of_the_cache
20 4 <dir> 2`): 0 of 80 red, against 1 of 40, 3 of 80 and 5 of 80 at
`67c993c` (the class fix in, this one not) in the sittings above. One
sitting; the class fix alone did not move it (2 of 40 with it out, the
rest with it in).

## Not done

- The follow-on the coordinator noted, `Maint::tops_before_publish`
  re-reading each ordered index's top 5-10 times between two evictor
  passes: not a cause of any of the three. The heated units are cooled on
  the evictor's first visit of a pass and marked on its second
  (`Pager::mark` walks every unit twice), and the close test's stalls
  over its budget skipped no unit as hot. Its price is not measured here.
- A form file whose build finishes before its segment has an envelope at
  all (a seal's partition, readable before its persist) would meet the
  same `Ok(false)`. No run here showed it: every `Ok(false)` traced was
  the renamed segment. Not tested.

## The gate

At `e15742d` (the fixes as placed at `0ffb136`, and this file), with
`sh scripts/deps.sh` (`all deps ready`), `git fetch --unshallow origin`
and `git fetch origin main:refs/remotes/origin/main`, a `TMPDIR` of its
own and nothing else on the machine:

- `sh scripts/check.sh`: `all checks passed: build test stride onefile
  lint wasm bench lists`.
- `RUST_BACKTRACE=0 sh scripts/check.sh cross-arm`: `test result: ok. 626
  passed; 0 failed`, `all checks passed: cross-arm`.
- The fuzz past the gate's ranges, `ZFUZZ_FROM=24 ZFUZZ_TO=120 cargo test
  --profile checked --test fuzz fuzz_range -- --exact` under
  `ZFUZZ_CIPHER=1`, `ZFUZZ_CIPHER=1 ZFUZZ_ZPAGES=1`, `ZFUZZ_ONEFILE=1` and
  `ZFUZZ_ONEFILE=1 ZFUZZ_CIPHER=1`: each `ok`.
- `sh scripts/cost.sh` not run here (the coordinator's). The one engine
  change left on the branch is the vault's, which exists only under a
  cipher.

**Again at `5814eef6`**, which took the class fix off, the same way:

- `sh scripts/check.sh`, whole, twice. The first stopped in `test` on
  `db::threading::a_reader_takes_a_commit_whole` (`src/db.rs:62028`, `the
  reader read beside the writer: 0`): a memtable over two threads with no
  store, which nothing changed here reaches. The second passed `build`,
  `test` and `stride` and stopped in `onefile` on
  `db::pager::tests::a_cache_that_follows_its_room_gives_way_as_the_room_does`
  (`src/db/pager.rs:3936`, `premise: more held than the room is about to
  be: 6365184`): a pager unit test over no store; `src/db/pager.rs` is
  unchanged here. Neither read further: db-flakes' and cipher-bound's.
- The groups after the stop, run by name: `sh scripts/check.sh lint wasm
  bench lists`: `all checks passed: lint wasm bench lists` (`ratchet:
  green`); `sh scripts/check.sh onefile`: `all checks passed: onefile`.
  So each default group passed at `5814eef6`, in one of those runs.
- `RUST_BACKTRACE=0 sh scripts/check.sh cross-arm`: `625 passed; 0
  failed`, `all checks passed: cross-arm`.
- The fuzz past the gate's ranges as above, all four shapes: `ok`.

The first whole gate, at `b504e3d`, stopped in its `test` group on three
targets. `tests/source.rs` was this session's: the wall counted the
class fix naming the pager in `Maint::z_start` and the new tests'
tokens, which `0ffb136` answers. The other two are not this session's
and were green in the second gate:

- `db::pager::tests::threads_read_the_plaintext_while_the_cache_turns_over`
  (`src/db/pager.rs:4276`, `c.evicted_units > 0`): `PagerCounts { budget:
  4177920, held: 41938320, passes: 19, stalls: 0, rescues: 456,
  evicted_units: 0, waited_us: 572286, ... }`: every unit marked in 19
  passes was taken back by a reader before its pages went. A pager test
  over no store; `src/db/pager.rs` is unchanged on this branch. Not read
  further: the cipher cache's bound is the cipher-bound session's.
- `tests/db.rs` `a_syncing_commits_burst_batches_are_paced_behind_the_thread`
  (`tests/db.rs:19163`): `unpaced-sync-burst: the thread filed the lent
  batches: 0 passes`. A plain store with the compact form off, which no
  change here reaches. Not read further: the db-flakes session's.

## The merged head

`230821c` merges the coordination branch at `7c6208f`. The vault's
`persist_form` there answers `(bool, Dropped)` and takes its cold look as
an option, and `standing_disk` sits inside it. `scripts/raises.txt` has
one line for each key that both branches raised: the vault's file names
in tests, 180 to 194, and its identifiers in tests, 54 to 62. The line
for `src/db.rs attn/rest word code` reads from the base `b3a043d`'s 21,
where it had said 20 and the ratchet refused it. At `230821c`, alone on
the machine:

- `sh scripts/check.sh`: `all checks passed: build test stride onefile
  lint wasm bench lists`, whole in one run.
- `RUST_BACKTRACE=0 sh scripts/check.sh cross-arm`: `641 passed; 0
  failed`.
- The fuzz past the gate's ranges in the four shapes above: each `ok`.
