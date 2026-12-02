# Pre-tag passes: hand-off

Everything lands on one branch, `claude/supdb-pretag-coordination-4qj5t4`,
which becomes the one pull request into main at the end (Bright,
2026-11-28). `release/` comes off in that branch's last commit. This file
is where to pick the work up; `release/STATUS.md` has the decisions and the
per-phase record, `release/phase1.md` the rules every removal is held to.

The work is being wound down by stages because the account's weekly usage
is near its limit (Bright, 2026-11-28, about 9:20 AM Eastern). Each session
pushes after every finished unit and keeps a hand-off file current, so a
stop at any moment loses at most the unit in progress.

## To resume

Paste this into a new session:

> You are picking up supdb's pre-tag passes (repo bfulton/supdb) from an
> earlier coordinating session that wound down for the weekly usage limit.
> Everything is on one branch, `claude/supdb-pretag-coordination-4qj5t4`,
> which becomes the single pull request into main at the end (`release/`
> comes off in its last commit). Don't open that PR, merge it, push to
> main or close PRs: Bright does those. The one exception is his own rule
> for a session's branch, merged by a pull request into the coordination
> branch ("Cleaning up" below). Read first, in order:
> `release/HANDOFF.md` (this file), `release/STATUS.md` and
> `release/phase1.md`, and the repo's `CLAUDE.md` and `bench/CLAUDE.md`,
> which are authoritative. Phase 1 is done: its code (`1701c3f`) and the
> spill pass, its count against C0 read function by function
> (`release/findings/spill-pass.md`). Nine sessions took
> the open flakes and phase 3's fixes in parallel, each on its own branch
> off `1701c3f` ("Sessions off `1701c3f`" below): merge each with the three
> checks and run a round after each batch. Next, in order: (1) the
> sessions' branches reviewed, merged and gated, the table below saying
> which are in; (2) a count of the merged tree against `ef7b425`;
> (3) every flake to a proven cause (Bright: "track down completely any
> flakiness": a forced phase, a fix, a mutant, never a retry or a wider
> margin), the open ones with their next steps in
> `release/findings/flakes.md`, `flake-hunt-1.md` and `flake-hunt-2.md`;
> (4) then phases 2 to 7 below. Working with Bright: no in-the-weeds
> process questions (take the default), and one pull request in all. A
> status whenever something lands, and about every half hour while long
> work runs, in one form: the time in US Eastern first (read the clock),
> then three or four short bullets: what finished and its verdict, what
> is running, what is waited on. A finished session's branch is merged by
> a pull request into this one, which deletes it, and the session is
> archived at once (below); the pull request starts Bright's CI on the
> merged tree, which is read.

## What the branch holds

Read with `git log --first-parent b3a043dc..HEAD`.

- C0 = `b3a043dc` (#37), main at the freeze.
- The cost count made deterministic (#38's `2fc48db0`, merged at `6f800c28`).
- Phase 1, the options the ledger removes: batches 1 and 2 (the reviewer's
  groups PR1 to PR4, `98e4e8f4`, `8e3f9d71`) and batch 2's review fixes
  (`2bf53fec`); track B's PR9 (`793cec2b`); tracks A, C and D's first
  groups, PR5, PR13 and PR22 (`64f1a7b2`, `7d08e666`, `37670e5b`); track
  C's PR14 (`e927955f`).
- The supply-chain fixes (`8ae4c5f6`): workflow permissions and pins,
  bank-row's build and push in two jobs, dispatch inputs held to digits,
  `publish = false`, `lz4_flex` 0.11.7 and the floors raised.
- The audits' findings (`release/findings/`), and the flakes session's test
  fixes to `e7828131` (`ca5d54ef`).

Rounds run on the merged tree (`release/tools/round.sh`):

| round | head | gate groups | cost against the round before | fuzz past the ranges |
|---|---|---|---|---|
| 1 | `793cec2b` | all green | green | green |
| 2 | `abeecbdd` | all green but one test: the settle copy's abandon, twice (named since: an engine race, fix in `claude/supdb-pretag-flake-settle`) | red: `compact_run` +2.0 and `Reader::settle_each` +13.9 an op, both spills carried (below) | green |
| 3 | `e927955f` | all green | green | green |
| 6 | `e3e98aaa` (tracks A, C and D's groups to PR8, PR17 and PR25; both hunts' fixes) | all green but stride, red on one test only: I7 (`tests/settle.rs` `a_look_that_lands_inside_a_freeze_asks_the_upkeep_to_give_nothing_up`, candidate fix `release/findings/flake-hunt-1/look-landing.diff`, not applied) | every probe's total down against round 5 (read −30, read_z −40, scan −133, scan_z −275, scan_long_z −5,419, merge −62, land −28, seal −18, work −12 an op); the functions flagged are each track's read: inlining that moved (`ZFile::open_group_with`, `Reader::pwalk_seek`, `ZCursor::stride_seek`, `SegmentWriter::end_with`, `seal_probe::seal`), block layout (`Db::finish_hand`), and the carried spills (`Reader::sync_log`, `seal_table`'s closure, `append_pinned`) | green |
| 5 | `0e0ec88d` (track B's PR10 to PR12 and PR20) | all green | red only by track B's known reads: `Reader::build_over` +0.33 (padding), `work_probe::main` +0.17, `BuildCtx::overlay_all` +0.05 (inlining), and `Reader::patch_block` +0.38 an op (carried: `splice_run` inlined); scans down 27 to 112 an op | green |
| 4 | `68c68ad0` | all green; holds track C's fix to PR14 (`607ed7d0`: removing a flag from `Db::z_attach`'s positional tuple shifted the raw-drop test onto the decode timer's slot, so a store with `zpages_drop_raw` off dropped anyway; now a named struct and a test) and the six hostile-input fixes | red by the hostile-input fixes' checks: `Db::append_batch` +13.8 an op (probes +4.8), `merge_walk::main` +2.0, `SegmentWriter::end_with` +1.0, the open path's few hundred over the run; and `compact_run` +13.5 an op on `merge`, read by instruction as inlining that moved (the k-way walk laid out again around `end_with`, which took `key_hash` and `BigVec::push` in), with the `merge` probe's total down 21 an op once the 4 GiB cut lands | green |
| 7 | `386db9e` (I7's fix `aeca7b4`; track D's PR26 and PR27, merged with the three checks by `release/tools/merge3.py`) | all green but two, each fixed and run again green on `543ea3b`: `bench`'s format check (the merged arm list, `543ea3b`) and `lists`, refused on a shallow clone (`git fetch --unshallow`) | red against `aeca7b4` by four functions, every probe's total down but `scan_z` +6.1 and `scan_long_z` +14.7 an op, which are libc's allocator, `memset` and `memcmp` alone, in bound (heap placement). Read by function: on `merge` `MemTable::chunk_prev` goes from 2.8M instructions to none while its callers `Db::seal_table::{closure#4}` (+8.5 an op) and `compact_run` (+5.0) gain 2.7M between them, inlining that moved (PR26's record stream changed `MemTable`); on `work` `work_probe::main` +0.83 an op against `chunk_len`, `chunk_prev` and `value_at` down 7.6M; `MemTable::len` +700 over the run on the commits. Not yet read by instruction: carried to the spill pass, where `compact_run` and the closure are counted against C0 after PR18 | green |
| 8 | group 18 (`aed653f`, `a74a9da` as they stood before rustfmt) | all green but `lint` and `bench`, both rustfmt's layout of group 18's edits; the two commits rewritten as rustfmt writes them, token for token the same, and the merges made again on them | red only by `Reader::settle_each` +1.36 an op on `land` (the probe +0.30): carried to the spill pass | green |
| 9 | groups 19, 28, 29 and 30 merged (`03fd979`, `d7622d8`, `3f80f43`) | all green but `lint`: clippy's needless struct update on six one-field `ReadOptions` literals and `pager::keep_apart` dead on the macOS check, both fixed in the merge (`cfg(all(test, target_os = "linux"))`) | red by `Reader::pwalk_seek` +1.0 a scan on `scan_z` (the probe +0.20), `Db::seal_table::{closure#4}` and `compact_run` on `merge`, `BuildCtx::materialize` +1.4 an op on `land` (the probe down 12.6), `Maint::answer`, `Reader::scan_blocks` and `vault::sync_dir` by a few hundred over the run: carried to the spill pass | green |
| spill | `1701c3f` against C0 (`b3a043dc`), then `ef7b425` with the spill pass's fixes (`3694dd6`), the docs and the db flakes' sessions merged | all green on `1701c3f`, on `e29ce15` and on `ef7b425` (the round worktree, each group on its own) | red by name and read by function, every probe's total down: `release/findings/spill-pass.md` has each gained function, what was taken back (the `vzeroupper`s in `sync_log`'s loop, at `patch_block`'s return and before each record of `append_batch`; `oldest_for`'s saves; the merge probe's shuffle) and what stands (inlining that moved, layout, and the hostile-input fixes' checks) | green on `1701c3f` and on `ef7b425` |
| b3, b4 | `2c8a525` (cipher-bound merged), then `c4aebec` (guarantees merged) | `2c8a525`: all green but `onefile`, red on one test, `the_merge_path_files_the_keys_written_since_its_snapshot` (with the db flakes' session); `c4aebec`: all green | `c4aebec` against `ef7b425`: no read, scan or commit probe moved; red by `Wal::spill` +1 a synced commit (a second spill in `Wal::sync`, the guarantees' tail takes it out), `Super::decode` +160 over `land`'s run (the flags' check at an open) and `SegmentWriter::finish` +2,534 over `seal`'s run, a symbol of its own again with `seal` 1.0 an op under | `2c8a525` and `c4aebec`: green |
| b5, b6 | `09ad320` (unsafe merged), then `d12725b` (zpages-flakes merged, the suite's counters line) | `d12725b`: all green (the round on `09ad320` was cut by the machine's restart) | `09ad320` against `c4aebec`: every probe level or down, red by one name, `zlz4::decompress_more_with`, the decoder's body under the name it now has (`decompress_more_flat_on` fell by more); `d12725b` against `09ad320`: green | `d12725b`: green |
| b7 | `22aa95b` (the db flakes' audit, the guarantees' tail) | all green but `stride`, red on one test, `tests/durable.rs` `a_failed_seal_drops_no_held_batch_it_would_have_covered` ("the commit after answers the seal's failure"), the flake the crypto session met on `6f276d7`, with the guarantees' session | `3dedd7e` against `d12725b`: green | green |
| b8 | `3410d0a` (crypto merged, the guarantees' fix of the posted failure) | all green | `4a97c21` against `3dedd7e`: reads, scans and commits level; red by `Wal::replay_frames` +9.0 a replayed record on `merge` (the cipher's floor test, run by a store in the clear: with the wal-format session, which is reworking that loop) and three names of a few hundred over `land`'s run, `Seg::open_full`'s callees standing as symbols | green |
| b9 | `28ad85a` (the unsafe session's tail) | all green | against `3410d0a`: green | green |
| b10 | `539851a` (the zpages flakes' second round) | all green | against `28ad85a`: green | green |
| b11 | `dd5f991` (the zpages flakes' third round, tests alone) | all green | not counted: no engine line moved since `539851a` | green |
| b12 | `ebc4d0c8` (four test fixes taken from the parallel branch `claude/jolly-maxwell-g6h8hh`: the settle-asks test, the cover-resident test, the copies' tests' looks) | all green | not counted: no engine line moved since `539851a` | green |
| b13 | `e8b74405` (the unsafe pass's third round by pull request #40, `5a5fa103`; the landing-first tests' wait) | all green | `2a3e49ea` against `539851a`, with the four shared-table probes: green. A shared table's read 43.0 an op down at the suite's shape and 53.3 mixed, its in-place update 42.0 and 56.7 down, every other probe level. A first count, made by a kept copy of the script older than those probes, read red by `Readers::oldest_walk` on `merge`: 26 calls against 24 at one cost a call, the walk's run-to-run bound having stayed on `oldest_for` when the spill pass split it (`c91a939b`) | green |
| b14 | `2324c5c2` (the unsafe session's vault test by pull request #41; the wal-format session's step 0 by #42; the build's look at the cache, `abb6a336`) | all green | against `5a5fa103`: red by step 0's names, each taken back since: a read two instructions more (`Blob::read_exts`) and a scan two a key (`Blob::scan_at_in`), read by instruction as two more reloads a key in the scan's loop, HM-2's arms beside the block's lookup (the never-written block is the table's to answer now, `09cb7960`); a write one (`Db::append_pinned`, F9's bound on a direct run's inline value taken on every write; made once, `Db::direct_inline`); `batch_fits` a third of one an op (F9's value bound as an add a record; two ors a record and exact off the loads' path, `801c19f7`). `Wal::replay_frames` 7.0 a replayed record under, the floor's hoist | green |
| b16 | `801c19f7` (step 0's cost taken back; the table's failed-sync test Linux's) | all green, on `f6b78521` (the same engine; the machine's restart cut the run on `801c19f7` in `stride`) | against `5a5fa103`: **green**, every read and scan level, the commit probe under what it was (47,407,113 against 47,451,293) | green |
| b18 | `c87b507a` (the envelope's first version read no more, `6fafd6f8`; a handle's read-modify-write under a cipher answers the failure its read met, with the source's check of a read's end) | all green but `lists`, red by the raise's own row: `c87b507a` widened a row main already carries where the raise wanted a row of its own (`ede10e92`, on which `lists` is green) | against `5a5fa103`: **green**, every read, scan and shared-table probe level, the commit probe as b16 read it | green |
| b19 | `ede10e92` (the raise's row; two tests' premises fixed, `83f79f31` the pager's readers and `9c9f4d83` the paced burst) | all green | not counted: no engine line moved since `c87b507a` | green |
| b20 | `1cb4e273` (two more tests' premises fixed, `78509561`: the reader that had not started and the cache read past its room) | all green | not counted: no engine line moved since `c87b507a` | green |
| b21 | `7fa7d3bd` (the cipher-looks session's three fixes by pull request #44, gated before the merge as the trial tree `1d220c73`, which the merge's tree is) | all green | against `5a5fa103`: green, every read, scan and shared-table probe level | green |
| b22 | `890941f9` (the roadmap's items from the cipher-looks session; the first round in the container that replaced the coordinator's at 03:56Z on 2026-11-30, every target built cold) | all green, from a fresh clone with every target built cold (`sh release/tools/gate.sh WORKTREE OUTDIR`) | against `5a5fa103`: green | green |
| b23 | a trial merge of the wal-format session's `0ee08258` onto `2350c8f7` (tree `a32e14f8`, not pushed; the three checks pass on `tests/db.rs`) | green but `test`, red by one test that is not the session's: `tests/zpages.rs` `a_partition_whose_raw_records_are_resident_counts_as_covered`, `cover resident false: priced`, a look of the upkeep's caught between its two readings by the test's scan and its removal of a form file. Forced with `release/findings/flakes/ahead-look-probe.diff`, fixed in the test (`07dec03b`; its row in `release/findings/flakes.md`) | against `2350c8f7`: **red by the session's laid copy**: reads and scans level, the commit probes 0.16 an op under, `work` +8.83 an op (`memcpy` +6.81, `wal_lay` +1.36), `land` +29.46 (`memcpy` +27.11), `merge` +31.15 (`memcpy` +32.16, `wal_pages_durable` +2.89, `wal_lay` +1.33, `Wal::replay_frames` +1.00, `wal_unlay` +0.92). Sent back: one shape for a plain write, slices with no laid copy, and `Wal::replay_frames`' instruction accounted for | green, both |
| b24 | a trial merge of the wal-format session's `5fd3366a` (the plain write as slices, no laid copy) onto `8aa5d0f2`, then onto `1ed63f76` | stopped twice, never whole: the coordination head moved under it (my test commits, then #49) | `5fd3366a` against `8aa5d0f2`: red by the pages' own names and no other, as the session reported: `Wal::put_out` +2.69 on `work`, +7.06 on `land`, +2.73 on `merge`; on `merge` the replay's copy (`memcpy` +16.4), `wal_pages_durable` +2.89, `Wal::replay_frames` +1.00, `wal_unlay` +0.92; reads and scans level | not run |
| b25 | `4774afcd`: the owner's squash of pull request #49, "Thirteen roadmap items closed" (the parallel branch `claude/jolly-maxwell-g6h8hh`, 205 commits at `refs/pull/49/head`, +14,401/-1,442), onto `1ed63f76` | `lists` green; the three test files both sides had edited hold the three checks; the gate stopped at 17 test binaries green, none red, for the round after | not counted alone | not run |
| b27 | the tree of pull request #50's merge, `8fd28f27`: `677450a6` (the plan of a read of a key with no value) with the wal-format session's `04c07fae`, which holds #49 by merge | **all green** | against `1ed63f76`, the head before #49 and the pages: red by name. The pages' names as in b24. #49's: `Reader::scan` +7 a scan (+11 under shared tables), `scan_z` +37 and `scan_long_z` +55 a scan; `work` +24 an op (`Reader::scan` +9.9, `Reader::emit_unsealed` +7.1, the memtable's chain accessors +2.9); `merge` +45 an op (`block::crc32_x4` in for the open's verification, `compact_run` +21, `MemTable::chunk_prev` +13); `land` +4.3, `seal` +2.0; point reads level; the shared updates 10 to 13 an op lower, the overwrite counted under `Reader::put`. Each to be read by instruction in the reading against the freeze | **green, both** |
| b28 | `b8c754e4`: pull request #50 merged (`1c46db23`, tree `8fd28f27`, the tree of b27) and the four fixes from the audits of #49 | **all green** | not counted | **green, both** |
| b29 | `8b86fa62`: b28's head, the record of the day, and the directory sync that fails beside a seal in flight | **all green** | not counted: to be read whole against the freeze | **green, both** |
| b30 | `76055c7f`: the suite's tests put no run beside the cold reads (tests only) | `bench` and `lint` **green**, the groups its tests run in | not counted: no code a store runs | not run |
| b31 | `3001060f`: the open's reading of the paged log (the walk ahead not made for an empty temp name, the log walked where it lies, its headers read behind the walk) | **all green** | against `39b7ab52`: every probe level but `merge`, +7.78 an operation, red by `Wal::replay_frames` +20.3, `Laid::gather` +3.3, `Wal::named_in` +1.4 and `Laid::left` +0.8, with libc's copy -12.3 and the old header read and `wal_unlay` gone | **green, both** |
| b32 | `4485d54e`: an open under a cipher reads its sealed log where it lies and cuts its frames only where a record may stand past; the form builder's class behind a test's seam, which the stride fuzz holds | **all green** | against `1bc5d224`: **green**, every probe within its slack; what moved is the store's clock-driven work (`Reader::sweep_retired_states` -12.4 an operation in `merge`, the allocator and libc's copy +4.6 in `land`) | **green, both** |
| b33 | `4485d54e` counted against main, `b3a043dc` (the closing reading) | the gate of b32 | every probe below main but the shared table's point reads: `read` -74, `read_z` -103, `read_s` -70, `scan` and `scan_long` -357, `scan_z` -423, `scan_long_z` -5,804, `scan_s` and `scan_long_s` -124, `load_durable` -3.8, `load_buffered` -6.3, the commits -4.9, `work` -40, `merge` -51, `land` -33, `seal` -17, `scan_at` -207, `shared_read` +24, `shared_read_mixed` +34, the shared updates level. Red by name, each name accounted for: the length checks (`batch_fits` +3.3, `append_batch` +9.0 its own loop out of the suite's function, `merge_walk::main` +2.0), the pages (`Wal::put_out`, `Wal::replay_frames`, `Laid`, `Wal::named_in`), #49's scans (`Reader::scan` +7.0 and `emit_unsealed` +7.1 in `work`; `pwalk_seek`, `open_group_with` inside falling scan totals), the open's verification moved (`crc32_x4` +128 for `verify_pieces_with` -147 in `merge`), `SegmentWriter::end_with` +64 with `key_hash` -55 and `BigVec::push` -33 inlined into it, and the shared copy (`read_shared_records`). The three prices are stated in `bench/DESIGN.md` and the shared read is a roadmap item | b32's |
| b34 | `5488cd3c`: a rotation reads one page of the spare it takes (the eight-byte read of a recycled log file's head advised random) | **all green** | against `4485d54e`: **green**, every probe within its slack | **green, both** |

## The coordinator's scratch, and what replaces it

The coordinator's container was replaced at 03:56Z on 2026-11-30: the
cipher-looks session, archiving itself, passed the coordinator's session
id, and undid it at once. Nothing pushed was lost. What a fresh container
needs before a round, in order: `git fetch --unshallow origin` (the clone
is shallow, which `scripts/base.sh` refuses); `sh scripts/deps.sh` to its
`all deps ready` line; a round worktree (`git worktree add --detach DIR
COMMIT`) with `bench/vendor/faster/src` and `COMMIT` copied in from the
main checkout, since the comparator's fetched sources are not tracked; the
kept cost script, `sed 's|rm -rf "$SRC" "$BIN" "$BUILD"/tmp-\*|rm -rf
"$SRC" "$BUILD"/tmp-*|' scripts/cost.sh`, run from the round worktree as
`COST_DIR=OUT sh cost-keep.sh 5a5fa103`; and `release/tools/gate.sh
WORKTREE OUTDIR` for the whole gate and both fuzz runs, with
`release/tools/check3.sh OURS THEIRS WORKTREE FILE...` for a trial merge's
three checks. A session that is to be archived is archived by the
coordinator, by the session's own id read from `list_sessions`.

## Branches still to merge

Of the branches below, only `claude/supdb-pretag-p1-d` and `release-measure` still stand on GitHub. Bright deleted the others on 2026-11-28, once each was merged here, so their commits and hand-off files are on this branch. Their names below say where the work came from.

Each session's branch, what it holds, and its hand-off file. Merge in this
order where they touch the same code, and run a round after each batch of
merges. A conflict in `bench/src/engines.rs` or `tests/fuzz.rs` between two
tracks is two removals side by side: keep both removals, and read the lines
after the hunk, since a hunk can end inside a block whose brace is common
(`abeecbdd` fixed one that did not).

A rule that keeps, in a hunk where both sides only delete, the base lines
both sides kept, matched line by line, can keep the tails of removed
functions (`..Policy::default()`, `},`, `)`, `}`) when adjacent arms are
removed one on each side. Hold every such hunk to three checks: the lines
that remain are ours + theirs - base; the delimiter balance changes by the
sum of the two sides' changes; each file's line count matches outside the
hunks resolved by hand. `62ad4f9c` was made so; `72f77695` and `0d6a3309`
were not; re-checked with the three checks (`603f2034`), they hold no stray.
`release/tools/merge3.py BASE OURS THEIRS GITFILE OUT [--hand-dir DIR]`
makes such a merge from each side's own edit script (`git diff
--histogram` against the base), applies the edits that do not overlap,
slides an overlapping removal along its run of equal lines, and prints
the three checks; an overlap left is a conflict, resolved by hand into
`DIR/N`. Git's own clean text is not trusted: in track D's merge its
diff took ours' `create_walkeep` for a move and kept, as clean, the
function theirs removed (`386db9e`). And a count file both sides edited
alike is read again: both lowered `door.txt`'s thread count to 107 for
their own removals, and the merged tree holds 105.

| branch | what | state | hand-off |
|---|---|---|---|
| `claude/supdb-pretag-p1-a` | PR5 to PR8, PR19 | stopped, session archived. PR5 and PR6 merged (`fdeeb878`); PR7 and PR8 merged (`603f2034`); PR19 merged at `03fd979` (round 9); its patch files in `release/handoff/p1-a-pr19/` are kept as the record of what was merged | `release/handoff/p1-a.md` |
| `claude/supdb-pretag-p1-b` | PR9 to PR12, PR20, PR21 | done, session archived; all merged (`0e0ec88d`, `e109b2b8`) | `release/handoff/p1-b.md` |
| `claude/supdb-pretag-p1-c` | PR13 to PR18 | stopped, session archived. PR13 and PR14 merged; PR15 to PR17 merged (`603f2034`); PR18 written here and merged (`aed653f`, `a74a9da`; round 8) | `release/handoff/p1-c.md` |
| `claude/supdb-pretag-p1-d` | PR22 to PR29 | stopped, session archived, head `5fd49ec`. PR22 to PR25 merged (`603f2034`); PR26 (`c881215`) and PR27 (`1f93efc`) merged at `386db9e`, held to the three checks (round 7); PR28 and PR29 merged at `d7622d8` with `merge3.py` from the branch with the patches applied (round 9) | `release/handoff/p1-d.md` |
| `claude/supdb-pretag-hostile-fixes` | the six highs of `release/findings/hostile-input.md` and `unsafe.md`, and a key's values past 4 GiB in total | done and merged at `68c68ad0` and `f9f267e8` (the writer cuts a run past an extent's 32-bit length into several extents; the real case of 66 appends of 64 MiB answers `Ok` through flush, close, reopen and `read_all`): gate green twice, fuzz past the ranges green; the browser reader opens all 14,364 crafted cases with no trap and no misread; the wasm module grows to 133,566 bytes (cap 131,556 at C0: the reason is the new refusals' checks and their messages); the count is red by those checks on the write and open paths, read paths unmoved | `release/handoff/hostile-fixes.md` |
| `claude/supdb-pretag-flakes` | the known flakes | stopped, session archived, all merged (`586864a3`). Five fixed in their tests; the pager's placeholder debt fixed in the engine (`58810f2`). Open when it stopped, and each closed since (`release/findings/flakes.md`'s rows; the adoption with no look at the room is on the roadmap, under "A store under a cipher under a bound"): the cipher cache's adoption overshoot (direction chosen: bound the backed bytes, `peak_backed`, a give-back at `Paged::back`; not written), the builders' rest test, `cipher_looks` close test (reproduces under qemu; no bytes counted without a chunk; next, catch a wait that stands 3 s), `a_reads_rest_waits_for_a_cache_another_reader_holds` | `release/findings/flakes.md` |
| `claude/supdb-pretag-flake-settle` | the settle copy's abandon | done and merged (`64ee887b`, `f79beb25`): a writer's freeze judged the upkeep by a position read before its publish; `keeps_short` reads the kept list, then the position, at all three sites; the seam `Db::look_inside_a_freeze`; the mutant red; the gate green twice on `4485fca`. The read-order test `cb7a9f9c` was merged before its own count and gates finished (the session was archived mid-check), so its first verdicts are the round's | `release/findings/flake-settle.md` |
| `claude/supdb-pretag-flake-hunt-1` | `test` and `stride` loops, CI history | fixes to `9f0ed45c` merged (`5862b46e`): the upkeep carry test, forced 4 of 4 by the seam `Reader::upkeep_passes_begun`; the crash's hold seam (`ecaea0a9`, `Life::held_while`) pending its gate and push; the frozen-room watchdog (I3, at C0's code too) and I5 open. I7 fixed at `aeca7b4`: the cause the hunt named (the first round's landing) is refuted by a probe of every lend, pass and swap; the second round's own freeze published before its pass pinned, and the pass was skipped. Forced both ways, three mutants red, `look-landing.diff` red under the forced phase and not applied; unforced 270 of 270 whole runs against 3 of 36 | `release/findings/flake-hunt-1.md` |
| `claude/supdb-pretag-flake-hunt-2` | `onefile`, lib, suite, fuzz, environment premises | fixes to `f44fdb03` merged (`e491f42c`): the dead-name sweep in two zpages tests, the five durable tests on tmpfs, the settle-ahead cache test, the shared table's late reader; the 4-busy loop and the premise runs in progress | `release/findings/flake-hunt-2.md` |
| `release-measure` | the baseline at C0 | stopped, session archived; hand-off in `measure/LOG.md` on that branch (`5b20f0b`). Banked, 2.10GHz class: quick numbered, enc quick, ooc 1.25 GiB numbered, ooc 1 GiB numbered, ooc 1.25 GiB ids. Banked, 2.30GHz class: quick numbered (the bridge), the noise floor in core and bounded (tables), full numbered, full ids. Not run: ooc 1 GiB ids on 2.30GHz (cut in rep 2 of 3M; ledger copied to `measure/rows/inflight/20261129T001828Z-b3a043d`, resume with `sh scripts/ooc.sh 1073741824 --resume <that ledger>` on a 2.30GHz host, from C0's binaries), and the floor band (its table reader is not written) | `measure/LOG.md` on `release-measure` |


## Sessions off `1701c3f`

Started 2026-11-29 about 12:10 AM Eastern, each from the coordination
branch at `1701c3f`, each pushing its own branch and reporting to the
coordinating session when done. Merge each with the three checks
(`release/tools/merge3.py`), and run a round after each batch.

Cleaning up (Bright, 2026-11-29): a session is archived as soon as its
list is done and its branch is merged, and its branch is deleted then,
always. A cloud session's git answers a branch's deletion with a 403, its
own branch included, so the deletion is GitHub's: a session's branch is
merged into this one through a pull request from that branch into this
one, which GitHub deletes the head of when it merges (Bright, with the
parallel session on `claude/jolly-maxwell-g6h8hh`: not great, and nothing
more ordinary works). In order: the session merges this branch into its
own and gates the merged head; the work is read and reviewed; a merge of
its head is made here locally, held to the three checks and type-checked,
and its tree noted; the pull request is opened and merged on GitHub by a
merge commit, whose tree is that tree or the merge is read again; the
branch is seen gone (`git ls-remote`), this clone is brought to GitHub's
merge commit, and the session is archived. A branch that conflicts goes
back to its session to merge this one first. Deleted by hand before this
rule: docs, db-flakes, cipher-bound, guarantees, crypto, zpages-flakes,
p1-d. `release-measure` is not merged and is kept for phase 6. The pull
request at the end, into main, is still Bright's to open and merge.

| session | branch | what |
|---|---|---|
| cipher-bound | `claude/supdb-pretag-cipher-bound` | **done, merged** (`2c8a525`, `921339d`): the compact form's cache test was a priority inversion (the evictor waiting on the hold of a form builder in the idle scheduling class); under a cipher the builder stays in the normal class, and a hold refuses an idle-class thread under debug assertions. A scoped hold the evictor passes was built and did not cure it (`release/findings/flakes/cipher-scoped-hold.diff`). Its price on three cipher cells is open work in `ROADMAP.md`. The wide builders' test was its premise. Record: `release/findings/cipher-bound.md` |
| cipher-looks | `claude/supdb-pretag-cipher-looks` | **merged, pull request #44 (`7fa7d3bd`), the branch deleted by the merge; the session archived by the coordinator.** Three causes: the close that joins a merge held a form file with no envelope, renamed out from under its build by a promotion (engine, `Vault::standing_disk`, with a test and its mutant); the read's rest that waits and the settle's writer arm were the tests' premise (the backlog's builder joined); the settle's handle arm was the cipher-bound session's inversion, already in. Its whole gate, cross-arm (641 of 641) and the fuzz in four shapes green on its side. Its two open items and its notes on the form builder are in `ROADMAP.md`. Its next piece, the form builder that shares nothing, was moved after the tag by Bright on 2026-11-29 and is the roadmap's first item. The two flakes it saw once on its machine, and the two that stopped its gates, are closed here (`83f79f31`, `9c9f4d83`, `78509561`; `release/findings/flakes.md`) |
| zpages-flakes | `claude/supdb-pretag-zpages-flakes` | **merged at `895e8e4e`** (`d12725b`, round two `539851a`): I2; the coding taken back (engine: the tick takes the pick again); the residency test's witness; a build's drops of its own output held to the kernel's count and repeated (`vault::File::drop_held`: the cipher's cold test, forced by a skipped drop); the settle test's own evict held the same way; `ahead_recoded 0` (the test waited on attaches ever made). Round three (`dd5f991`): the same wait read at all twenty-nine sites of `tests/zpages.rs`, two early and fixed, all on one helper. **The session's list is done; archived.** **Open for the loops:** `a_build_ahead_bought_while_in_flight_is_trusted_at_once_where_its_read_back_read_the_device`, not reproduced, its fixture now saying which mechanism a failure is |
| db-flakes | `claude/supdb-pretag-db-flakes` | **done, merged** (`e29ce15`, `ef7b425`): I4 fixed (the test's premise: the segment work lands a finished merge without a commit; the merge held at its start), H closed with its arm, "I5" reconstructed as the zpages `coding_repicks` test, the hunts' scripts and `premise.sh` committed, the `fresh_process` mutant red; found and fixed besides: the two-seams durable test at the helper's stride, and the open's slot test beside a machine-wide sync. Then (`6f276d7`, `3dedd7e`): the fold tests' seal held through their phases (the `onefile` flake of the round on `2c8a525`), an audit of all 133 sites that read a seal or merge in flight (six held nothing, fixed; the family proven once a shape, the binaries run whole under a late reading), and the open-cut tail test's two readings in the right order. **The session's list is done** |
| wal-format | `claude/supdb-pretag-wal-format` | **Merged whole, pull request #50 (`1c46db23`, 2026-11-30), the branch deleted by the merge.** Opened and merged by the coordinator: the session's own permission mode refused to open a request on a word that was not the owner's in that session. The pages as landed: the plain write as slices with no laid copy; #49 merged in by the session (`04c07fae`), its reading of five places where the two meet finding them not at odds. What it leaves is on the roadmap: the replay's copy, the sealed log's laid copy, two header shapes that still read as an empty log. Before that: **Step 0 merged** (pull request #42, `2324c5c2`): HM-2, F3, F9, F10's own part, F13, a sealed write past one record, the sealed read past a covered record, the floor asked once a batch; its cost taken back here (round b14's row). **The branch started again from `2324c5c2` for HM-1's replacement** (Bright, 2026-11-29): every 4096-byte page of a log starts with the sequence below which every commit was synced when the page was laid out, and an open refuses where a header names past where its walk ends. On the branch: the design with every case worked (`release/findings/wal-pages.md`), the prototype, the pages priced in one binary at no cell past the control's lean (a first 6% was a prototype bug, found by strace: recycled spares cut and no longer pre-written), the honest-crash matrix by model (every state opens under each policy and a cipher; the mutant that names the commit being written red), the every-bit damage test in the three kinds of store with its mutants. Still to come: its gate, the header raised at each commit priced (Bright's decision 5 waits on it), the pricing switch out, the fix of the sealed read-past across a split write, the refusal's words for a newer release's log, and whether the kinds (chained, loose) go where `chain` rewrites the live page's header (in the design, case c). Then one independent read of the whole of it, arranged here, before its pull request |
| unsafe | `claude/supdb-pretag-unsafe` | **merged at `d6e3bd4c`** (`09ad320`, tail `521f9d8`, `28ad85a`, the third round by pull request #40, `5a5fa103`): US-1 (four racing sites copy by relaxed atomics, TSan 8 races to none; held by `tests/source.rs`, a debug assertion and `sh scripts/check.sh tsan`), US-2, US-3 (the writer's key in a module of its own), `unsafe_op_in_unsafe_fn` denied, and a replay panic under `shared_writers` over a log with frames fixed. The third round (Bright, 2026-11-29: understand and fix the two tradeoffs): on x86-64 the sequence lock's copies are `copy_bytewise`, the C library's small-copy shape in assembly, every access inside the range (read here arm by arm); other targets and the `tsan` group keep the atomic cut. The session's pairing against `1701c3f`: mixed-length reads faster in two sittings, the fixed read level, the in-place update at the suite's shape 4 to 5% slower (+4 instructions outside the copy: `ROADMAP.md`). `scripts/tsan.sh` names one dated nightly and CI has a `tsan` job; four shared-table probes in `scripts/cost.sh`; the in-place test draws 31 lengths, its mutant red 20 of 20. The vault test under `cross-arm` (pull request #41, `4e7fda4e`): the ENOMEM is the emulator's, which lays a guest's shared file map down as a charged anonymous map that a container with no swap refuses past its memory; the test holds a gibibyte to the tag on every host and names which refusal sixteen met. The runner's `tsan` job and `cross-arm` passed on #40. **Done, its branch deleted by the merge, archived** |
| guarantees | `claude/supdb-pretag-guarantees` | **merged at `c7d97c7`** (`c4aebec`, tail `d89305c`): H1/F5, H2, M4, M5, the test lows, and the review's tail (a held log that could not be cut back writes nothing at its drop; the poison under `Explicit`; a count that the fault binary ran in one file; the oracle's floors from the fdatasyncs issued). **Open when it merged, fixed since** (`3410d0a8`, round b8: a seal failed on the segment work's turn is posted before it is counted out): `a_failed_seal_drops_no_held_batch_it_would_have_covered` failed 2 of 20 alone on `6f276d7` ("the commit after answers the seal's failure"): the test's wait, or a commit acknowledged between a seal's failed step and the failure kept |
| docs | `claude/supdb-pretag-docs` | **done, merged** (`de6edf7`): the removed options and arms out of the docs, M1, M2, M3, M6 (under a cipher; the kernel key's twin needs the fscrypt set), M7, the doc lows, the public `Options` fields' rustdoc. Its findings beside the docs are in `release/findings/docs.md`: rustdoc ran in no group (now in `lint`, `8b537b6`); `SegmentWriter::last_value` written and never read (on the roadmap, "Structures nothing fills, and a field nothing reads"), and `bench/src/run.rs`'s `hot_starts` counters that nothing emitted, out since |
| crypto | `claude/supdb-pretag-crypto` | **done, merged at `8f861e6b`** (`4a97c21`), its branch holding the coordination branch as of `6f276d7` and gated there with `enc`. Envelope version 2; a sealed log's header of 76 bytes carrying its id, the key wrapped as of id and kind, written whole by `chain` (`Wal::sealed` in place of `Wal::resume`): every changed byte refused, another file's own header read as empty whatever `recycle_wal` says; a retired log put back refused by its sequences under a cipher (`Wal::overlap`); both reviews answered in `release/findings/crypto.md`, with the list left for an outside review. One hunk by hand here: `Seg::open_full`'s refusals go through `Seg::refused`, which keeps the error's kind (the guarantees' tail). **For Bright:** the marker's version 2 refuses cipher stores made before it; the couplings it raises, declared in `scripts/raises.txt`: `src/db.rs` sealed log/manifest code 15 to 16 and `vault::shown` code 0 to 5, `src/db/vault.rs` tests 180 to 182, 12 to 14 and 54 to 55 (and the guarantees' `src/db.rs` pager code 39 to 40) |

## Carried on the merged tree

- **Spills and `compact_run`.** Done: the spill pass
  (`release/findings/spill-pass.md`). Against C0 `compact_run` reads 35 an
  op under, and the carried spills are either taken back or net under zero
  with what moved.
- **The hostile-input fixes' raises**, each a check a wrong answer needed:
  `Db::append_batch` and `put_batch` about 5 an op on `load_*` and
  `commit_*` (the batch's length pass), `Db::append`, `put` and `delete` 2
  an op (the length test of a write), `SegmentWriter::end_with` 1 a key,
  and the open path's checks on `land` (`Blob::open_with`, `Sec::get`,
  `MemTable::index_insert`). The count has no raise file of its own: the
  pull request names them with their reasons.
- **Positional lists.** Every track checks its removals for a tuple, array,
  bit set or positional list whose later entries shifted (track C's PR14
  bug), and records the check in its hand-off file.
- **PR30**, the last group of phase 1, merged (`3f80f43`): `#[doc(hidden)]`
  on the kept experimental and test-seam fields.

## After phase 1

- Phase 2, the split of `src/db.rs`, is after the tag by Bright's word of
  2026-11-29 and on the roadmap; nothing of it is owed before the tag.
- Phase 3's mediums are fixed and merged (`release/findings/hostile-input.md`,
  `unsafe.md`, `guarantees.md`, `format.md`, `crypto.md`, each with a state
  section), but for HM-1, the wal-format session's, and five that are on
  the roadmap by the pass below: F4, F6, the kernel key's twin of M6, SC2
  and SC4. What the audits and the hand-offs left open was read against
  the roadmap on 2026-11-30, finding by finding, and every open one is an
  item of `ROADMAP.md` now: twenty new items, nine extended or rewritten.
  The pointers from the roadmap into `release/` name the commit they are
  read at. One low waits on the wal-format session's answer: the two log
  header shapes read as an empty log (`release/findings/crypto.md`).
- Phase 4: the flake hunt's loops to dry on the last merged tree. Done
  ahead of it, at `07dec03b`: four copies of the checked `zpages` binary at
  once, a `TMPDIR` each, three rounds, 12 of 12 green beside a fuzz run,
  which was the roadmap's item on those tests' waits; the item is out.
  The same under `SUPDB_TEST_STRIDE=1` and under `SUPDB_TEST_ONEFILE=1`:
  12 of 12 each. Hunt 2's premise modes, the `test` group whole at
  `8aa5d0f2` (`HUNT_OUT=DIR sh release/findings/flake-hunt-2/premise.sh
  MODE TAG`): `drop` green (120 drops); `mem` green at 3 GiB, which the
  group never reached, and at `MEM_BYTES=1073741824`, which it did (151,808
  reclaims, no kill); `DROP_SYNC=1 ... drop` red by two `zpages` tests that
  read the kernel's page cache, one by its witness's words, as designed,
  and one by a bare check, which asks the witness now (its row in
  `release/findings/flakes.md`). The same drops every second, three runs of
  the group at `30237b0d`, found four more `zpages` tests of the kind; every
  test of that file has a witness from its scratch directory now, and a
  failure with the cache dropped under it says so (`aef7ee6e`,
  `tests/common` `witness_here`; the row after). A gate is not run beside
  a cost count or anything else that drops the page cache. Never run, and
  the scripts go with `release/`: hunt 1's loops beside two and four busy
  loops.
- Phase 5: a scan of 2026-11-30 for a backticked name that is nowhere in
  the tree, over `README.md`, `ROADMAP.md`, both `CLAUDE.md`,
  `bench/DESIGN.md`, `docs/engine.md` and `web/README.md`: no
  `Options::name` without its field. Fixed: `bench/examples/walsync.rs`
  named `Options::wal_ahead_steps` (it is `wal_ahead_bytes`), the design's
  figure rule `mem_total` (`mem_total_kb`), and `README.md`'s row that put
  the accepted losses in the roadmap (they are `bench/DESIGN.md`'s). Left
  as they are: `docs/zpages-design.md` and `docs/runs-form-design.md`,
  whose headers say they are designs as registered; `tests/fuzz.rs`'s
  comments, which say the options they name are gone and why the draws
  stay; and six function names in `docs/engine.md`'s account of what the
  build measured, the names of their day (`emit_both`, `fold_piece_block`,
  `index_inserts`, `owner_of_from`, `BuildCtx::rank_pieces`,
  `Reader::refresh_runs`).
- Phase 6: measure at the last code commit, C0's kept binaries paired
  beside it on the same host.
- Phase 7: Bright tags.

## Decided with Bright, 2026-11-29

Each is in the tree where it says; the work it leaves before the tag is
listed after.

- **A store under a cipher of the layout before this pass is refused**
  (the marker's version 2), and the layout may change between releases for
  now: `README.md` says so. The way across is an export and an import in a
  standard format, on the roadmap (JSON Lines, each column's type found by
  default, the caller's word over it).
- **The six rises of the wall are accepted** (`scripts/raises.txt`): the
  label a refusal shows, a log's header rewrapped where its kind changes,
  the vault's own tests, a settle asking the cache, the sealed read past a
  covered record, a newer sealed slot refused. The first three are
  expected to go with the store in one file.
- **The store in one file does not block the tag** and is the first work
  after it (`ROADMAP.md`, first item): a file at a path the caller names,
  its table by kind and number, a refusal naming a place in it.
  `README.md`'s status says the layout on disk is not settled.
- **No outside cryptographic review is waited for.** The pass was reviewed
  twice by sessions that did not write it, and its ten open questions were
  taken with Bright one at a time: an envelope that commits to its key, a
  key of each open's own, `aws-lc-rs` for a hash that touches a key and for
  the cipher the crate is to supply (the fastest the suite reads; no cell
  is paid for a cipher's safety), a resumed machine handled as a fork is,
  keys and working buffers out of swap and core files, all on the roadmap;
  rollback as documented; `README.md` says a cipher hides a store's
  contents, not its files' names or sizes.
- **The tag is `v0.1.0`**, on main after the one pull request; nothing is
  published to crates.io yet; `README.md` goes on saying a prototype.
- **A page's header is raised after each sync** (Bright, 2026-11-29, "Try
  R"), not laid once a page. The wal-format session paired both in the
  engine (`release/findings/wal-pages.md` on its branch, "The two designs
  paired, in the engine"): neither moves a cell past the control's lean in
  two sittings; raised, damage reads as a tear in the last commit alone
  (345 of 38,783 bytes against 3,656). Its cost, counted in the engine at
  the session's `949d94bd`: one 16-byte write a sync and nothing else
  (`strace`), 174.9 instructions a commit in `Wal::raise` (callgrind), 1.2
  to 1.5 us of CPU for the write here
  (`release/findings/wal-pages/raise.rs`) on a durable commit of about
  300 us, no pairing resolving it. The session lands it, and prices the
  raise riding the commit's own write, which takes the second write away.
- **`src/db.rs` is split after the tag, not before it** (Bright,
  2026-11-29): phase 2 is off the list before the tag and on the roadmap
  (`ROADMAP.md`, low, "`src/db.rs` in modules"), to go with the store in
  one file. Every gate that reads names moves with a split (`cost` by
  function, the wall by file), and two sessions still land on the file.

- **#49 is part of the release** (Bright, 2026-11-30, having merged it by
  squash onto this branch as `4774afcd`: "Let's assimilate the improvements
  as part of the release"). Its code had been through no pre-tag audit:
  three read-only reads of it were made (durability and crash order; the
  format and hostile input; unsafe code and threads; the reports are the
  coordinator's scratch, their findings in the commits that fix them and
  below). Fixed, each with a test red before: a plan that did not name
  what the read of a key with no value touches (`677450a6`); a freeze
  that waited on a snapshot held by a handle that had written, which is at
  the freeze commit too (`9d62542d`); `Db::put_if` answering `Ok` on a
  store that keeps a failure (`079523c0`); two docs (`729b7990`); the
  block pools' list growing a word an open (`b8c754e4`); a directory fsync
  that fails at a promotion or the spare's look while a seal is in
  flight, kept for that seal (`8b86fa62`). The rest, low, is two roadmap
  items (`5bc73e3f`). One flake of #49's, closed (`76055c7f`;
  `findings/flakes.md`, its last row): `bench/tests/resume.rs`
  `a_rep_cut_between_arms_is_taken_again_whole_unless_passes_are_kept`,
  met once by the wal-format session in `bench`, by the cold cell's own
  check ("the cold reads were slower than the unchurned rounds beside them
  in 14 of 32"). The suite's own tests ran rows' passes side by side, and
  a run beside another takes the cell's reader off its core in the control
  rounds and churns its caches: the cell taken again in 0 of 80 runs
  alone, 16 of 152 with seven at once. The resume tests run one at a time
  now and the real cell is in its own binary. What stays is the cell
  beside a machine loaded from outside the suite, a roadmap item ("The
  cold reads' premise beside a busy machine"). `bench` and `lint` green on
  the fix (round b30); the suite's measured code is untouched, tests only.
- **The measurement found a regression of the pages, fixed** (`3001060f`;
  `findings/recover-open.md`). Its first row (quick, numbered, at
  `87b88c05`) read the open after a killed shuffled load at 1.3x to 1.9x
  the freeze's. Paired here, 98-102 ms at the freeze against 172-183; three
  causes in the open's reading of the paged log, none a count of
  instructions showed; with them fixed, level. One test holds a read no
  test held before: a synced commit gone from a loose log file is refused
  by a later file's headers. The fix is an engine change, so **the rows of
  record are taken at `3001060f`** and the measurement's rows of `87b88c05` (three
  quick rows and a bounded row cut by a restart) stay in its log as what
  found it. Its container came back from that restart on another host
  class (2.80GHz), where the freeze has no row: every comparison with the
  freeze is now the freeze's own row taken on that host in the same boot,
  the head's first, and a family a pair flags is paired before it is
  called the engine's. A session that measures holds a run by foreground
  waits and ends its turn only between runs; a message for it mid-run is
  sent with priority "now". What the pairing here left unresolved: the
  ordered recovery open, some 2.5 ms of 70 over the freeze's in 31 of 40
  runs, by the same calls to the kernel and 0.4% more instructions.
- **And a second, under a cipher, fixed** (`4485d54e`; the same file's
  section on the cipher). The measurement's third pair (the encrypted
  quick row) read the buffered cipher arm's opens after a kill over the
  freeze's; here 160 and 152 ms against 124 and 128. The sealed log's
  replay still copied the file out of its pages, and cut its frames back
  by a pass of checksums at every end of a log, its ordinary end among
  them. Fixed: 112-115 against 110-123 in four alternated runs, and by
  count 319.3M against 312.5M with the library's copy out of both, the
  difference the walk's own, a roadmap item. It is an engine change again,
  so **the rows of record are taken at `4485d54e`**, and what was taken at
  `3001060f` (three pairs with the freeze and a bounded row stopped) stays
  in the measurement's log as what found this.
- **The stride fuzz's check of a conversion, beside four busy loops**
  (`4485d54e`; `findings/flakes.md`, its last row). The first whole run of
  `test` and `stride` beside four loops went red in the fuzz: the form
  builder takes the idle scheduling class over a store in the clear and
  was given no core. Proven by a probe of the class, held by a seam the
  fuzz sets (`Options::zpages_build_idle`), six of six green under the
  same load. The store's own conduct on a full machine is a roadmap item
  ("A form builder that is given no core").
- **The measurement's bounded comparison found a count, fixed** (`5488cd3c`;
  `findings/recycle-read.md`). Sixteen alternated sittings at three
  million keys, both bounds and both key shapes: no timed cell worse than
  the freeze, and the writer's thread reading four times the device bytes
  an operation in the shuffled load and the bursts. By the kernel's trace
  it was one read a rotation, of the recycled log file's head, sixteen
  kilobytes where the freeze read four; advised, it reads four. It is an
  engine change, so **the last code commit is `5488cd3c`**: the head's long
  rows for the series are taken at it, and the quick pairs and bounded
  sets taken at `4485d54e` stand as the comparison with the freeze, with
  one bounded set and the quick rows taken again at it as a second
  sitting.
- **The comparison out of core at ten million keys** (1 GiB, numbered, the
  measurement's host): one sitting each of `4485d54e`, the freeze and
  `5488cd3c` in one boot, supdb first, which resolves a factor and nothing
  under it. No factor anywhere. The sitting of `4485d54e` read the lag
  sweep's bursts about 0.8x of the freeze's relative to the control, with
  every count of the bursts level and the device and the control slower
  across that sitting; `5488cd3c` reads them 0.97x to 1.03x and nothing
  worse than the freeze with reps apart. Read here as the sitting's
  (`findings/recycle-read.md`, its last section).
- **The bounded set at `5488cd3c`** (three million keys, 1.25 GiB,
  numbered, four alternated sittings against the freeze): the writer's
  device reads are the freeze's again (0.012-0.014 an operation in the
  shuffled load, 0.018 in the full rewrite), and every timed cell is
  within a tenth but the lag sweep's scans after the full rewrite, 0.81x
  with the control at 0.99x, a pass of some seventeen milliseconds at that
  divisor that two arms of one binary read up to 1.23x apart here. The
  slow first scans show once at the freeze too, by rep (the roadmap's
  item). The head's long rows are being taken at `5488cd3c`.
- **The head's first long row of record** (bounded 1.25 GiB, numbered,
  `5488cd3c`, the measurement's host): banked, no kill, no rate of the
  default arm among the gate's flags. The flags that are ours: the one
  rotation's read falling in the 10% burst where the window's rows had it
  in the 1% burst, and the raw-form arm (`supdb-nozpages`) at ten million
  keys, its faults, refaults and read bytes an operation in the lag scans
  at 10% and in E a few percent past the window's top. Paired here, the
  lag pass alone at ten million keys under 1.25 GiB, the freeze's suite
  and the head's by turns (`bench ab --arms supdb-nozpages,supdb-nozpages
  --size 10000000 --bound 1342177280 --passes lag --ops-div 10 --reps 1`,
  C F F C, two passes a run): major faults a scan at 10% 2.69-2.91 at the
  freeze and 2.59-2.75 at the head, at 100% 6.05-6.70 and 5.90-6.20, on the
  settled store 1.05-1.13 and 1.04-1.12. The head faults no more than the
  freeze; the row's reading is against a window of other days.
- **The head's second long row** (bounded 1 GiB, numbered, `5488cd3c`):
  banked, no kill, the host out of band on two floors and LMDB below its
  window, fifteen cells withheld as the machine's, no rate of the default
  arm flagged. The raw-form arm's E mixes at ten million keys read more
  faults an operation than their window under both bounds. Paired here
  with the read-through taken away, which is the freeze's definition of
  the mixes, the arm faults the same at the freeze and at the head
  (0.207-0.209 an operation in E, 0.895-0.906 in the scrambled E); with it
  on, E's rise and A's and C's fall. It is the suite's step under a bound,
  stated in `bench/DESIGN.md`, and not the engine's.
- **The head's third long row** (full, numbered, `5488cd3c`): banked, no
  kill, nothing flagged but the stepped device bytes. Its one comparator
  rate lead with reps apart, RocksDB without sync over the buffered arm in
  the one-percent burst at three million keys (0.70x), is the roadmap's
  "Buffered bursts at a million keys and up", whose text now carries this
  row's reading.
- **The head's fourth long row** (full, ids, `5488cd3c`, a 2.30GHz host):
  banked, no kill, five sittings. The suite's cold cell refused four of
  its 297 passes there and ended the run each time, the row taken up from
  its ledger at the rep; the roadmap's "The cold reads' premise beside a
  busy machine" has the counts, the probe of that host and the change the
  suite wants. No comparator rate leads with reps apart.
- **The head's fifth long row** (bounded 1.25 GiB, ids, `5488cd3c`):
  banked, no kill, one sitting. One comparator rate leads beyond FASTER's
  standing ones: LMDB over the default arm in the scans after the full
  rewrite at three million keys, 2.5x, which the freeze's row of the same
  shape reads too; the arm without the engine's advice reads that pass
  ahead of LMDB in the same row. It is in the roadmap's "The pass after a
  full rewrite under a bound".
- **The head's sixth long row** (bounded 1 GiB, ids, `5488cd3c`): banked,
  no kill, one sitting. The same lead of LMDB's in the scans after the
  full rewrite at three million keys, 3x, the freeze's sittings alike; the
  arm without the engine's advice reads those scans level with LMDB and
  the rewrite itself at twice the default arm's rate, which the roadmap's
  item on that pass now says.
- **The closing flake loops** at `4485d54e`: three whole runs of `test`
  and `stride` beside four busy loops and three beside two, six of six
  green (`release/findings/flake-hunt-1/loop.sh 4 3` and `2 3`). Hunt 1
  never ran the four-loop load; its first run here is what found the
  fuzz's row above.
- **The measurement's pairs of record at `4485d54e`**, head then freeze in
  one boot: quick numbered and quick ids level, nothing worse than the
  freeze, and the cipher arm's opens after a kill 78-80 ms against 80-104
  on its host. Its container is restarted every one to five hours even
  with a run held, so the long rows are compared with the freeze by
  alternated sittings a rung, which a restart costs one of, and the head's
  long rows are taken alone for the series.
- **One session from here** (Bright, 2026-11-30), once the wal-format
  session is archived, but for the measurement, which gets a session and a
  machine of its own from the last code commit.
- **`CLAUDE.md` changed with #49**: a started session hands its work in as
  a pull request and archives itself; no session deletes a branch; two
  durability rules (a writeback error is reported once to each
  description; a job that folds segments starts only over inputs a
  manifest on the device names). The GitHub MCP tools are retired for this
  org: `gh api` (REST) is the way.

Before the tag, from these: the pages' headers, landed (pull request #50).
The form builder that shares nothing is after the tag by Bright's word of
2026-11-29 ("Put it at the top of the roadmap, high pri, but delay to
after the tag"): it is `ROADMAP.md`'s first item, and the first tag ships
the builder in the normal class under a cipher, the three cells leaning
slower as `release/findings/cipher-bound.md` read them. The cipher-looks
session ends with the merge of its three fixes. Done:
the envelope's first version is out of both readers (`6fafd6f8`), and the
source is held to every read of the store's records ending in the cache's
check (`c87b507a`, `tests/source.rs` `read_ends_check`; the type that
makes it so is a low roadmap item). That check found one read that did
not: a handle's read-modify-write of a key below a shared table, which
under a cipher answered `Ok(true)` over a chunk that failed its tag,
having read nothing, and put its value. Fixed in the same commit, held by
`tests/cipher.rs`
`a_handles_read_modify_write_answers_the_failure_its_read_met`. Three pointers lead into `release/`
from outside it, and the last commit, which takes `release/` off, takes
them with it: `ROADMAP.md`'s to `findings/cipher-bound.md` and to
`findings/unsafe.md`, and `tests/source.rs`'s comment on the sequence
lock's copies, to `findings/unsafe.md`.

## Bright's

- Version and tag name, and whether to publish to crates.io (until then
  `publish = false`).
- The items in `release/STATUS.md`, "For Bright", and `release/history.md`,
  "For the owner".
- Closing #38 and deleting `release-candidate` and the session branches
  once merged.
