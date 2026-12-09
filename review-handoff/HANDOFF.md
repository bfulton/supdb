# Review handoff: state at 9 Dec 2026, about 1 PM ET

The coordinator of the review fixes ("supdb: review") hands over here. Read
`CLAUDE.md` first, then this file. `decisions.md` beside it is the whole
ruling log, oldest first. `brief-*.md` are the briefs each helper started
from.

## The goal and the owner's rules

- Every defect from the DB-researcher review is fixed, with no performance
  regression against `80ca119` (the review's base on main).
- Helpers' requests go into the base branch `claude/happy-meitner-3vvc5d`.
  One pull request into `main` comes at the very end, after wave 1, wave 2,
  the format collapse and the final timing.
- The owner's rules, in force:
  - no new sub-task while a piece is in flight;
  - an extra finding is fixed only if it blocks the piece's own merge or is
    at the finish line, and otherwise goes into ROADMAP.md as one paragraph;
  - flakes are root-caused, never retried, widened or quarantined;
  - fewest pull requests, and each check runs once per change;
  - be independent: bring the owner only decisions with real consequences,
    one recommendation each, no multiple choice.
- Status to the owner: the time in US Eastern read off the clock, then three
  or four short bullets, in one short reply.

## Where the base stands

`claude/happy-meitner-3vvc5d` is at **4036f56d**. Merged in wave 1 so far:
#87 (keyed hashes), #92 (forms), #94 (prune workflow), #88 (crash file
layer). Main is at 13e55e21; the final PR must merge main (#76, #77) in.

Merge procedure, by the starting session:
1. Read the work at its final head.
2. Run `sh scripts/check.sh` whole on the merged tree, in a worktree of its
   own with its own `TMPDIR` (`pwd -P`). Copy `bench/vendor/faster/src` and
   `bench/vendor/faster/COMMIT` into the worktree first. Leave
   `CARGO_TARGET_DIR` unset: `bench/scripts/figures.sh` reads `./target`.
3. Where engine code changed: also run `COST_BASE=80ca119 sh scripts/check.sh cost`
   alone, and the fuzz past the gate's ranges (`ZFUZZ_FROM=24 ZFUZZ_TO=224`
   under `ZFUZZ_CIPHER=1` and `ZFUZZ_ONEFILE=1`, each with and without the
   rollback set).
4. Merge signed (`git merge --no-ff -S`, or fast-forward), push, and check
   with `gh api repos/bfulton/supdb/pulls/N` and `git ls-remote`.

## Open: the cost of the base itself

Crash fs reported `COST_BASE=80ca119 sh scripts/check.sh cost` green on
4036f56d. Bench (#89) and cipher (#85) both see red lines that do not move
between the base and their heads (`Seg::bloom_and_tombs` +17.0 against its
bound of 16.1, `Options::clone` +65 and +520). The coordinator's own run of
that cost check on 4036f56d was killed when its container was recycled, so
this is unsettled: run it first, alone. If the base is red, the
base's lines are the coordinator's to fix or bound before the final PR, and
the helpers count only their own moves against 4036f56d.

`lists` is red on 4036f56d itself (kept read it on the base alone in its own
worktree; the coordinator recounted it): `scripts/raises.txt` line 252
declares `tests/data/couplings.txt src/db.rs run logged code 19 -> 20`, a
raise #88 counted against its own request's base. On 4036f56d the row sums
to 20 and at 80ca119 to 28, so nothing is raised, and every request into the
base reds `lists` until the line goes. Kept dropped it at 3db3474d;
if kept's request is not the first to land, drop it in whichever is.

`AlignedWriter::stream_hash` reds the cost check on unchanged code. Cipher ran
the base against itself three times in commit_durable: 2,898,448 / 2,898,810 /
2,898,010, and head − base deltas of −218, −364, +596 and +444 against a toggle
slack of 64. Bench sees the head 142–596 over the base, identical by objdump,
200 calls each side. It hashes what commits stream into an ordered run's file,
so its count follows where rotations fall, which follows thread timing.
It is the base's, not a request's: before any verdict that rests on cost, name
what moves the count (`--dump-instr=yes` over two runs of one binary, per
line), then make the count deterministic or bound it by its measured spread.

## Each piece

Every helper session was told to stop at a convenient point, commit and push
(saying in the message if the commit is not green), and archive. The heads
below are from before that: read the live ones with
`git ls-remote origin 'refs/heads/claude/review-*'`, and each branch's last
commit message for where it stopped.

| Piece | Branch, head | Request | State and next |
|---|---|---|---|
| cipher | `claude/review-cipher-a54478a` bf0d4362 | #85 | Base merged. SEAL_STEPS rows reverted to its engine's answers (the kept contract is in kept's branch). `Options::clone` red fixed at bf0d4362: `StoreCipher`'s Clone by hand, `#[inline(never)]`, `expect: Option<Arc<CipherMark>>`; 170 a call against the base's 180, land 1,376 against 1,456, no cost-hot line. Passed: the whole gate on c8f9d1d2; fscrypt 6/6 on 7ea4ceaa; on bf0d4362 cipher 59/59 and cost against 4036f56d (commit_durable, land); mutants by hand, each failing its test (crash close ×2, the lock's identity check, put-back as no-op and stopped at the barrier). Not green: on bf0d4362 the whole gate (stopped in test; the change since c8f9d1d2 is the clone and the mark's Arc), enc, the fuzz ×4, cost against 80ca119. Next, in order: the whole gate with its own TMPDIR; `sh scripts/check.sh enc`; `ZFUZZ_FROM=24 ZFUZZ_TO=224` under `ZFUZZ_CIPHER=1` and `ZFUZZ_ONEFILE=1`, each with and without `ZFUZZ_ROLLBACK=1 ZFUZZ_CACHE=all ZFUZZ_OPTVARY=1 ZFUZZ_SYNCVARY=1`; `COST_BASE=80ca119 sh scripts/check.sh cost` alone, `stream_hash` read as the base's open item above; merge. fscrypt needs `sudo sh scripts/fscrypt.sh up /mnt/supdb-fscrypt "$(id -u):$(id -g)"` first. Whichever of #85 and kept lands second moves the four SEAL_STEPS rows to the kept contract. |
| kept seal failures | `claude/review-kept-1cc5a1a4` 3db3474d | none yet | Base merged. Settle reads the open run's helper error word and keeps it as a commit would (a red-first test, red without the fix, green with it, 8f4e97ad). Gate on 8f4e97ad: build, test, stride, onefile green (everysync's 7 arms included); lint, wasm, bench green on 9db9ee30 (two `is_multiple_of` lines in everysync since). 3db3474d drops the base's stale raises.txt line 252 (above). Not green: `lists` not rerun on 3db3474d; cost stopped before its count against 80ca119; cross-arm, the fuzz, mutants, a hosted run unrun. Next, in order: `sh scripts/check.sh lists`; `COST_BASE=80ca119 sh scripts/check.sh cost` alone; cross-arm (qemu, `RUST_BACKTRACE=0`, libc6-dev-arm64-cross through `scripts/apt.sh`); `ZFUZZ_FROM=24 ZFUZZ_TO=224 cargo test --profile checked --test fuzz` under `ZFUZZ_CIPHER=1` and `ZFUZZ_ONEFILE=1`, each with and without `ZFUZZ_ROLLBACK=1 ZFUZZ_CACHE=all ZFUZZ_OPTVARY=1 ZFUZZ_SYNCVARY=1`; mutants in a worktree of their own (drop settle's helper read and z_collect's keep, put one `vault::context` back to `err(&format!)`, rename an interposed symbol away); the hosted run; the request. The report says `vault::context` covers 38 sites (34 moved), 6 named exempt. Whichever of #85 and kept lands second moves the four SEAL_STEPS rows to the kept contract (first_commit Either, the five after It), with ZFUZZ_ROLLBACK's range green. |
| ten times its bound | `claude/review-tenx-a54478a` ff9dbcf7 | none yet | 30M under 332 MiB is still killed (at 777 s, lag point 1's burst). Done: the writer's 1 MiB buffer mapped (ad23baf4); the room re-read at every landing (fea72856, test and mutant); the trim through the engine's existing trim thread, asked at a landing whose room shrank, skipping the thread's 32 MiB stride (ff9dbcf7: 73 asks, 73 trims, 87.7 MB returned by lag point 1). Named: a 64 MiB block from `Snapshot::from_frozen` → `SnapArena::with_capacity`, the seal's copy of a frozen table, made through `blocks::alloc` and never charged to the table's `Charge`, so the room sees it only at the next landing. Not green: the whole gate has not run on ff9dbcf7. Passed on it (`--profile checked`): the room tests, the trim gate test, the landing re-read test (mutant killed), the bounds tests, `jobs_mapped`, `segwriter`, the `blocks` and kernel-charge unit tests; `seals_room` 0 at 3M and 10M under 1 GiB and 1.25 GiB. Unrun: the gate, cost against 80ca119, the fuzz, mutants, the two 10M sittings (stopped at round 0). Next, in order: (a) `SnapArena` takes the frozen table's charge when the seal makes the copy, so `mem_charged` and the top count it as it is made, then 30M at `--ops-div 100`; (b) price the trim: time per call, the lag cells against fea72856; (c) the reserve count at 10M and two sittings, head against 4036f56d; (d) cost, the gate, the fuzz under `ZFUZZ_CIPHER=1` and `ZFUZZ_ONEFILE=1`, mutants of the new checks, a hosted run, the request. Tools on the branch: `scripts/groupmem.py`; probes `SUPDB_LOAD_CENSUS`, `SUPDB_SYNC_CENSUS`, `SUPDB_PASS_WRAP`; census fields `room_top`, `room_reserve`, `mem_charged`, `room_trim_asks_n`, `trims_n`, `trim_returned`, `big_*`. Not a ROADMAP line: it is the thread's own defect. |
| benchmark claims | `claude/review-bench-a54478a` 0b902b38 | #89 | Base merged (1113e7b8). Against the base the engine keeps: filter blocks align(64) in their Vec; `TableHead` (seed, index) repr(C) at `MemTable`'s start, unaligned; `open_direct_table` out of line (bounded in cost-hot.txt at 0b902b38: moved code, `append_pinned` −358 in the same run); the open/open_sized split so cost's probes build on any base. `SegProbe`, `Secrets`, the boxed blocks and the writer split taken back (2ba07494). Passed: lint and bench (6faf25e4); lib tests `seg bloom scan direct ordered slot seed hash` 55/55 and 0 engine functions with `and $-64,%rsp` (2ba07494); cost head against itself green; first get's D1 level with 4036f56d (seed 3,4: Ir 877/877, D1mr 24–28 against 26–29). Red: `sh scripts/cost.sh 4036f56d` on `AlignedWriter::stream_hash`, the head 142–596 over both base runs, identical code by objdump, 200 calls each side, unnamed. Unrun on 0b902b38: the whole gate, cost against 80ca119, the engine/suite split of recover first_read_us 10000 (0.85–0.94 against 80ca119 under seed 3,4), the hosted run. Next, in order: (a) `--dump-instr=yes` over both builds for commit_buffered, stream_hash per line, then fix or name it; (b) `sh scripts/check.sh` whole and `COST_BASE=80ca119 sh scripts/check.sh cost`; (c) 80ca119's and the head's engines under one suite, seed 3,4, two sittings, ordered and shuffled; (d) the hosted run, then merge. Its scratch tools (alternated sittings, callgrind parsers, the probe model Ir = 878 + 17 × steps) were in its container and are gone. |
| threads and waits | `claude/review-threads-a54478a-loom` 3817c946 | #91 | Ready. Waits until #89 lands, then merges the base once; that hosted run is the request's. |
| seams and API | `claude/review-seams-076aa7e4` 261404f5 | none | Wave 2, stage B not started; waits for wave 1 on the base. |
| layout and docs | `claude/review-docs-076aa7e4` bf26df89 | none | Wave 2; stage B waits for the format collapse. |
| tests | `claude/review-tests-076aa7e4` | merged stage A | Stage B needs a new session after wave 1. |

## After wave 1

1. Collapse the formats (the SUPDORD/segment/one-file magics) before docs'
   stage B; main writes SUPDORD1 and every cross read refuses and rebuilds.
2. Wave 2 stage B: seams and API, layout and docs, tests.
3. Wave 3 from the merged wave-1 tree, held to the review's entries.
4. The final step: merge main into the base, collapse `scripts/raises.txt`
   against main, retire or re-size the `~` bounds, take the final timing
   against 80ca119 in two sittings, write the README rows, open the one PR
   into main, dispatch kernel.yml, cost.yml, fuzz.yml and cover.yml, write
   release notes. Then run `.github/workflows/prune.yml` by hand (dry run,
   then `delete=true`) and check with `git ls-remote`.

## Lessons from this session

- A session that goes idle with a run in the background can be recycled:
  hold long runs with back-to-back foreground waits.
- A helper that asks "shall I go ahead?" in its own chat waits forever:
  tell each helper that a ruling is its go-ahead and that questions come by
  `send_message`.
- A message to a session holding its turn arrives only when the turn ends;
  `interrupt_session` delivers it at once.
- A helper's cost "red that is the base's" is checked against a cost run of
  the base itself before anyone bounds it.
