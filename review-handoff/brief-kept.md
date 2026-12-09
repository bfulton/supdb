You are a session started by "supdb: review" (session_01LJyyn5tY25LdccyoChtyGm), which coordinates the fixes from a review of this repository. You take over the thread named below from an earlier helper session that stopped when its account's usage ran out. Its scratchpad is gone: its pushed branch is all that survives, so redo anything known only from scratch. CLAUDE.md's "A session started by a session" binds both of us: read it first and follow it.

**Start.**
- `git fetch origin claude/review-kept-1cc5a1a4 claude/happy-meitner-3vvc5d && git switch -C claude/review-kept-1cc5a1a4 origin/claude/review-kept-1cc5a1a4`, then read `git log` back to the base to learn what is done.
- `sh scripts/deps.sh` first; gate on its `all deps ready` line.
- Push your branch after every commit. Every commit is signed (`git commit`, `merge -S`, `cherry-pick -S`; never `commit-tree`). No model identifier in commits or request text.

**The base** is `claude/happy-meitner-3vvc5d`, pushed at 076aa7e4: long keys (#86) and keyed hashes (#87) are merged on it, with the whole gate, the whole cost group against 80ca119, lint, lists and the fuzz four ways green there. Merge it into your branch as your first step.

**Merging.** Your work reaches the base by a pull request from your branch, never into `main`. A request is ready only when your own checks below are green and a hosted run of your head is green on every job (`gh api -X POST repos/bfulton/supdb/actions/workflows/ci.yml/dispatches -f ref=claude/review-kept-1cc5a1a4` while no request is open; an open request's pushes run it). I run the checks on the merged tree and merge; nothing else merges it.

**The owner's standing instructions.**
- The most correct behaviour, not a parked one: nothing goes onto `ROADMAP.md` that can be built or tested. Take an entry out in the commit that meets its "Done when".
- A flake is root-caused and fixed, never retried, widened or quarantined.
- Fewest PRs. Each check or benchmark runs once per change. Keep things simple.
- Message me first, with the evidence and a recommendation, before you write anything down if a "Done when" cannot be met as written, the most correct behaviour differs from it, or a change has real consequences for users (an option removed, a compatibility promise, an API break, anything irreversible). A cause you find in the engine outside your thread comes to me before any fix.
- The hosted quick gate is being rebuilt by benchmark claims (#89): head against base, paired, fanned out over hosted runners; a cell significantly worse by the variance of its rounds fails, a pairing that did not run fails, every other cell is printed with its interval; banked rows are a drift report; disk bytes are shown and judged by nothing. Until it is on the base, a hosted quick job red only on supdb rate cells or disk-bytes cells is read by me: report the cells, don't chase them. I settle them by pairing the base against the merged head in two sittings.

**No regression: the owner's condition.**
- `COST_BASE=80ca119 sh scripts/check.sh cost` green on your head. A `~probe: path BOUND` line in `scripts/cost-hot.txt` covers only a move inside a probe whose total went down, a function that follows the clock, or a price the owner accepted, each with its counts in a comment. A real raise is taken away, never declared.
- Timing: the base's binary against your head's, alternated by process, in two sittings with the order flipped; the passes your change reaches, and beside them passes it cannot reach as the control; ordered and shuffled loads quoted together. Nothing may be worse by more than a tenth in both sittings; any lean that holds its direction is settled by a count before you report.
- Nothing else runs on your machine beside a timing run or a cost count.

**Checks, each run once per change.**
- `sh scripts/check.sh`, whole, with its own `TMPDIR` spelled as `pwd -P` gives it, and a command timeout of two hours (a 30-minute default cuts it mid-group). A long run goes as a tracked background task of at most two hours, never under `setsid nohup`: the container is reclaimed when your turn ends with nothing tracked running, and the run dies with it.
- The groups outside the default set your change reaches. `cross-arm` runs under qemu with `RUST_BACKTRACE=0` and needs `libc6-dev-arm64-cross` (install through `scripts/apt.sh`).
- The fuzz past the gate's ranges (`ZFUZZ_FROM=24 ZFUZZ_TO=224 cargo test --profile checked --test fuzz`) under `ZFUZZ_CIPHER=1` and under `ZFUZZ_ONEFILE=1`, each with and without `ZFUZZ_ROLLBACK=1 ZFUZZ_CACHE=all ZFUZZ_OPTVARY=1 ZFUZZ_SYNCVARY=1`.
- Mechanical mutants of every new check, wake and guard, in a worktree of their own, each killed by a named test.

**Neighbours**, each on its own branch: crash file layer (#88), cipher (#85), keyed hashes (#87, merged), threads and waits (#91 into its branch), storage forms (#92), benchmark claims (#89), ten times its bound, kept seal failures. Stay inside your thread. Where you need a file another session also touches (`STORE_FORMAT` and the magics, the lists under `tests/data/` and `scripts/`, `scripts/cost-hot.txt`, `README.md`), change only what yours needs and say so in your report; I resolve the merges. The store formats 6 (files) and 7 (one file) are unreleased: any format move of yours folds into them, with no new version number.

**Reporting.** Message me with `send_message` (session_01LJyyn5tY25LdccyoChtyGm): when you are stuck or need a decision, at once; otherwise one report per request, once it is ready, holding its number, what changed, each figure with the command and the commit that reproduce it, the checks with their verdicts, and what is left and why. Stamp a message with the time read off the clock (`TZ=America/New_York date '+%-I:%M %p ET'`).

**Cleanup.** Once I merge your request, check with `git ls-remote` that your branch is gone, tell me if it is not, and archive yourself.

---

**Your thread: "supdb: review: kept seal failures".** The owner ruled: a failed seal step or slot write is kept and answered to every commit, sync, flush and settle until the store is reopened (CLAUDE.md, "A failure is kept, never retried"). Before your branch a seal failure wedged the seals, refused one commit and let the rest through. Branch `claude/review-kept-1cc5a1a4`, head 760e7789 (clean, pushed, eb7db3f3 merged). No request is open.

The design the earlier coordinator approved, as built on the branch: one kept failure in `Db::lost`; the commit's existing `pending_err.take()` and `maint_err` load are the only checks and the cold `refuse_for_maint` keeps it; `sync` and `flush` gain one `maint_err` load through `commit_staged`; `settle` makes both tests; the segment side swaps `maint_err` in (no compare-and-swap from null), and a commit that looked before the swap stays acknowledged; every failed sync or barrier is kept, a merge's private output included, and a merge's failed write whose output is dropped stays answered once; the words are "refuses every commit, sync, flush and settle until it is reopened: <what failed>: <cause>", keeping the `ErrorKind`.

Its state at the earlier session's last report: whole gate green at 1c425651; full cost green with no raise and no `~` line; cross-arm and the fuzz (24..124) green; timing in two sittings with no cell worse by a tenth in both; 17 of 18 mutants killed. The survivor turns the stop's swap of the waiting error back into fill-if-empty; the argument why that is wrong on ARM is the doc comment at `Shared::wedge` (760e7789), accepted. A loom model of `Shared::wedge` that fails under fill-if-empty is owed once threads' loom harness is on the base; not now.

Left, in order:
1. Merge the base (076aa7e4). Build, and run the tests the merge touches and `lists`. No whole gate yet: step 2 moves the tree again.
2. Crash file layer (#88, `claude/review-crashfs-a54478a`) lands before you. Two things of its meet yours: its seal-failure test model (65cd7c89, "a refused commit is a hole") is written to the old contract and moves to the kept one, and it changed one line of `Db::seal_refused` (`shared_full()` to `full()`, the table's full flag moved out of the shared table). I will pass you its merged head's hash when it is pushed, before my checks of it end: merge that head then (the base reaches it by fast-forward), move its model to the kept contract, and resolve `Db::seal_refused` keeping both changes. Read its `tests/power.rs` and `tests/cutfs`: a power cut inside a failing seal step, and after the kept failure, is a state your contract must hold; add the cases that are missing and tell me any cut that leaves a store your contract misdescribes, with the cut's number, before a fix.
3. Cipher (#85) runs beside you from the same head, and carries a fuzz arm (`SEAL_STEPS` in `tests/fuzz.rs`) whose rows say what each call answers after each failed seal step under the old contract. Whichever of you two lands second moves those rows to the kept contract: if #85 is on the base when you make your last merge of it, the rows are yours; if you land first, they are cipher's, and you send me the rows as the kept contract has them (each step, each call, the answer) for me to pass on.
4. On the merged head, once: the whole gate; `COST_BASE=80ca119 sh scripts/check.sh cost`, with no raise and no `~` line of yours; `cross-arm`; the fuzz four ways at 24..224; mutants of anything the merges added. Then a hosted run of your head, then your request into the base, then the report. The report says, of the three names your branch added to `DOOR` in `tests/source.rs` (`sync_failed`, `is_sync_failure`, `context`), who calls each from outside the door's modules and why the mark is read there.

While you wait on me between steps, start no whole gate on a tree you know will be merged over within the hour.
