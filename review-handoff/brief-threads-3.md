# Brief: supdb: review: threads 2

You are taking over request #91 (`claude/review-threads-a54478a-loom` into
`claude/happy-meitner-3vvc5d`) from a session that stopped at its model's
usage limit. The branch is yours now: start from its pushed head 73183e52,
push to it after every commit, and do not open another request; #91 stays
open. The coordinator is session `session_01YFNodyTRSAhX26UdbeKXGD`
("supdb: review"); its ruling is your go-ahead, and questions go to it by
`send_message`.

Read `CLAUDE.md` first: its rules are the owner's and bind you, notably
the checks, the measuring rules and "A session started by a session". In
the fresh container run `sh scripts/deps.sh` and gate on its
`all deps ready` line.

The owner's rules: no new sub-tasks; an extra finding goes into
`ROADMAP.md` unless it blocks this piece's own merge; flakes are
root-caused, never retried; no performance regression against 80ca119.
Long runs are held with foreground waits. Every commit is signed. No
session deletes a branch.

## Where #91 stands at 73183e52

- Merged 54013813 (the base) at 5317eeb8. Ruling (A): the stopped store
  sleeps (b594b280, 611bdd48).
- Green on 73183e52: cross-arm under qemu (737 lib tests), `quiet_litmus`
  (the shapes as the code has them never missed in 2,000,000 rounds; the
  two weakened shapes did miss), `check.sh loom` (on 611bdd48), and the
  whole gate (on 611bdd48).
- Fuzz on 73183e52: both plain ranges green. Both varied ranges are red on
  seed 196 at step 870, after a failed manifest slot's fdatasync. Cause, by
  count: this branch's flush leaves a merge in flight, and that merge's
  landing slot takes the armed failure; with no frames, the put whose sync
  answered the failure is rightly lost. It is the fuzz model's, not the
  engine's. Kept slot's fix (#97, 867f8ee5..c5faa256) models it. With those
  commits picked in, seed 196 passed under a seam that held the race wide,
  and both varied ranges were whole green. Ruled: no change of your own to
  `tests/fuzz.rs`; your last merge of the base brings kept slot's model.
- `cost` against 80ca119 is red on rows that are ruled (below); every
  probe's total stays under 80ca119's.

## Lost with the stopped session: redo, ruled and accepted

1. `Maint::idle_now` gets a fourth term: a seal the stop left queued is not
   in flight (`sealing.is_empty() || stopped`, where stopped is
   `seals_stopped || seal_wedged`, the same word the one-file clause reads).
   The reasoning:
   - The writer's stop at a failed presync always leaves its seal queued.
     So (A) as pushed never quiet-swept that store: counted over 119 looks
     under the stop, `sealing` was 1 and every other term 0.
   - Under a stop, `seal_phases_due` answers (false, false), so nothing
     moves the queue but the close, which joins.
   - The writer's `join_seal` and `settle` answer the stop themselves.
2. A test in `tests/db.rs`,
   `a_store_the_writer_stopped_sleeps_and_frees_a_held_state_at_the_holders_leave`:
   - A store at rest, and a state retired under a snapshot's pin.
   - A run of ordered ingest whose presync is failed at the flush
     (`Db::fail_next_presync`, the writer's stop).
   - Premises asserted: `seals_wedged`, the state held.
   - A quiet sweep, then a sleep, each waited for by its count; then the
     release frees the state.
   - Bar: red without the term, green with it. Show both.
   Then `check.sh loom`, and the db binary's sleep, stop, kept and owed
   tests under `--profile checked`.
3. `ROADMAP.md`: drop the entry "A read-modify-write's closure that reads
   the store". 428b840 closes it: the read is served, and the write is
   refused with `ErrorKind::Deadlock`. The test is tests/shared.rs
   `an_rmws_closure_is_served_its_reads_and_refused_its_writes_of_its_key`.
   No ROADMAP line for a stopped store with a seal queued: item 1 closes
   it.
4. `docs/engine.md`, "A held log with no frames": add one sentence. With no
   frames a commit is in no log. Once a failure is kept (a merge's failed
   manifest slot as much as a seal's step), every flush and sync answers
   it, and the commits after the last flush that answered `Ok` are lost
   when the store is dropped.

Also owed from the first ruling, and done by the stopped session
(re-check): a grep of every read of `seal_wedged` and `seals_stopped` in
src/db.rs found nothing that leaned on the loop's poll.

Commit 1 to 4, pushing after each commit, with the whole gate run before
the last push.

## Then: the last merge of the base

The coordinator sends you the base's head once #96 and #97 have landed.
#96's hosted quick is blocked on a slice re-cut, which also fixes your
hosted run: until then a quick slice cancelled at its limit is that, not
yours. On that head:

1. Merge it once, signed, and push.
2. The cost lines, written once, in `scripts/cost-hot.txt` as
   `~probe: function N`, each with its reason. cost-diff holds a function
   to the larger of its lines, so a function both sides moved needs a line
   at the sum.
   - `MemTable::log_block`, +192 over land's run: the base's work, moved
     from under `Slab::grow`'s line. A line naming where its work came from.
   - Rows red on the branch before the 54013813 merge (since its take of
     95fe792a): lines at the branch's counts, naming the base's share
     where its count shows it.
   - The merges' own sums: lines with both sides' reasons.
   - Three rows are the base's seeded hash (8c6c64b, e0cd9bb), inlined into
     paths whose lines were counted at 12534b2 before the branch took it.
     Their lines cite those two commits and these counts:
     - land `Db::put_pinned`: +3.465 an op over its line.
     - shared_update_mixed `Reader::write_shared`: the base alone +22.689,
       the branch +0.338.
     - merge `Wal::replay_frames`: +4.03 an op.
     Recount each on the merged tree; do not copy the figures.
   An increase on a write path nobody can name by instruction is not
   written down as a line: bring it to the coordinator.
3. On the final head, run each of these and report its verdict:
   - `SUPDB_PR_BASE=<base head> sh scripts/check.sh` whole, with your own
     TMPDIR.
   - `check.sh loom`.
   - `COST_BASE=80ca119 sh scripts/check.sh cost`, alone.
   - `RUST_BACKTRACE=0 sh scripts/check.sh cross-arm`.
   - `quiet_litmus`.
   - The fuzz four ways: `ZFUZZ_FROM=24 ZFUZZ_TO=224 cargo test
     --profile checked --test fuzz --no-fail-fast` under
     `ZFUZZ_CIPHER=1` and under `ZFUZZ_ONEFILE=1`, each with and without
     `ZFUZZ_ROLLBACK=1 ZFUZZ_CACHE=all ZFUZZ_OPTVARY=1 ZFUZZ_SYNCVARY=1`.
     Seed 196 is read by name.
   - The hosted run, `quick` read cell by cell.
4. Report to the coordinator: what changed, the command and the commit
   behind each figure, the checks with their verdicts, and what is left
   open. Keep #91's description current under CLAUDE.md's rule for
   descriptions.

When the coordinator says #91 is merged, read for yourself that it is
merged and its branch is gone (`git ls-remote`), say so, and archive
yourself.
