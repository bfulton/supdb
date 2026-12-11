# Brief: supdb: review: tenx slices

You are taking over request #96 (`claude/review-tenx-a54478a` into
`claude/happy-meitner-3vvc5d`) from a session that stopped at its model's
usage limit. The branch is yours now: start from its pushed head 8ed9de9d,
push to it after every commit, and do not open another request; #96 stays
open. The coordinator is session `session_01YFNodyTRSAhX26UdbeKXGD`
("supdb: review"); its ruling is your go-ahead, and questions go to it by
`send_message`.

Read `CLAUDE.md` first: its rules are the owner's and bind you, notably
the checks, the measuring rules and "A session started by a session".
Then `bench/CLAUDE.md` and `bench/DESIGN.md`. In the fresh container run
`sh scripts/deps.sh` and gate on its `all deps ready` line.

The owner's rules: no new sub-tasks; an extra finding goes into
`ROADMAP.md` unless it blocks this piece's own merge; flakes are
root-caused, never retried; no performance regression against 80ca119.
Long runs are held with foreground waits. Every commit is signed. No
session deletes a branch.

## Where #96 stands

Everything the piece owed is done and checked, except the hosted `quick`.
The last hosted run, 48835100437 on 8ed9de9d, has every test job, cross-arm,
tsan, enc, fscrypt, wasm and lists green. Five quick slices passed, but
`quick-slice (top-lmdb)` was CANCELLED at its 250-minute limit in the
head-first sitting's round 10 of 20.

The cause, by the logs: its rounds took 8.4 minutes (17:50:53 to 20:29:56
for the first sitting's 20), against 4.6 on run 48768649630 (54013813). That
run logged "the head runs --without beside,multi, which the base does not
name". Since #89 landed, the base names the threaded passes, so both arms run
them in every round. top-rocksdb ended at 246 minutes and top-buffered at
232, both past the four fifths that ci.yml calls a finding. Every hosted
quick against this base now overruns, #97's and #91's included. It blocks
#96's merge, so by the owner's rule it is fixed here.

## The work

1. `bench/scripts/quick-slices.txt`: cut the slices so the longest slice's
   forty rounds fit under four fifths of the limit (200 minutes), sized by
   run 48835100437's round times. Read each slice's log
   (`gh api repos/bfulton/supdb/actions/jobs/<id>/logs`, the
   "alternate: round" stamps). Each slice keeps a comparator as its
   sitting's control. Together they stay the row, every arm at every rung
   once, which `quick-gate.sh read` checks. Leave `timeout-minutes` at 250
   unless a slice cannot be cut finer.
2. `.github/workflows/ci.yml`: the matrix with the new names, and its
   comment's figures from this run, cited by run id.
3. Before you push, send the coordinator the new slices with each one's
   expected minutes, in one message, and wait for its answer.
4. `sh scripts/check.sh bench lint lists` (quick-gate.sh's self-test runs in
   bench). Name the commit for what it fixes, then push.
5. On the hosted run that follows, read every job. For `quick`, read its
   verdict cell by cell: engine cells worse, within, unresolved and
   withheld, and every cell worse or unresolved by name with its ratio and
   interval. Also count the litmus lines in the `test (macos-latest)` and
   `test (ubuntu-24.04-arm)` logs
   (`db::room_order::a_reading_begins_after_every_ask`, and any line not
   "ok").
6. Report to the coordinator: what changed, the command and the commit
   behind each figure, the checks with their verdicts, and what is left
   open. The coordinator then merges #96.

When the coordinator says #96 is merged, read for yourself that it is
merged and its branch is gone (`git ls-remote`), say so, and archive
yourself.
