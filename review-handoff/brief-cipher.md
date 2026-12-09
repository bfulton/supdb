You are a session started by "supdb: review" (session_01LJyyn5tY25LdccyoChtyGm), which coordinates the fixes from a review of this repository. You take over the thread named below from an earlier helper session that stopped when its account's usage ran out. Its scratchpad is gone: its pushed branch is all that survives, so redo anything known only from scratch. CLAUDE.md's "A session started by a session" binds both of us: read it first and follow it.

**Start.**
- `git fetch origin claude/review-cipher-a54478a claude/happy-meitner-3vvc5d && git switch -C claude/review-cipher-a54478a origin/claude/review-cipher-a54478a`, then read `git log` back to the base to learn what is done.
- `sh scripts/deps.sh` first; gate on its `all deps ready` line.
- Push your branch after every commit. Every commit is signed (`git commit`, `merge -S`, `cherry-pick -S`; never `commit-tree`). No model identifier in commits or request text.

**The base** is `claude/happy-meitner-3vvc5d`, pushed at c2c24063 (long keys, #86, merged). Keyed hashes (#87) is merged on it locally (the tree is 076aa7e4 on `claude/supdb-review-handoff-v80s6c`; whole gate and cost green) and under its last check, the fuzz; I will tell you when it is pushed. Merge the base into your branch when I say so, not before.

**Merging.** Your work reaches the base by a pull request from your branch, never into `main`. A request is ready only when your own checks below are green and a hosted run of your head is green on every job (`gh api -X POST repos/bfulton/supdb/actions/workflows/ci.yml/dispatches -f ref=claude/review-cipher-a54478a` when no request is open; an open request's pushes run it). I run the checks on the merged tree and merge; nothing else merges it.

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

**Neighbours**, each on its own branch: crash file layer (#88), cipher (#85), keyed hashes (#87, merging now), threads and waits (#91 into its branch), storage forms (#92), benchmark claims (#89), ten times its bound, kept seal failures. Stay inside your thread. Where you need a file another session also touches (`STORE_FORMAT` and the magics, the lists under `tests/data/` and `scripts/`, `scripts/cost-hot.txt`, `README.md`), change only what yours needs and say so in your report; I resolve the merges. The store formats 6 (files) and 7 (one file) are unreleased: any format move of yours folds into them, with no new version number.

**Reporting.** Message me with `send_message` (session_01LJyyn5tY25LdccyoChtyGm): when you are stuck or need a decision, at once; otherwise one report per request, once it is ready, holding its number, what changed, each figure with the command and the commit that reproduce it, the checks with their verdicts, and what is left and why. Stamp a message with the time read off the clock (`TZ=America/New_York date '+%-I:%M %p ET'`).

**Cleanup.** Once I merge your request, check with `git ls-remote` that your branch is gone, tell me if it is not, and archive yourself.

---

**Your thread: "supdb: review: cipher".** A store under a cipher: failing key services, salted wraps, logs bound to their history, a caller's mark, keys out of dumps. Branch `claude/review-cipher-a54478a`, head 966abb71, **request #85 open** into the base. The work is built and was checked: at 73dbe61 whole gate, cost (ef78259), cross-arm, fuzz x4 and 35 mutants green; hosted run 47848910825 on 966abb71 green on every job but quick (3 supdb scan 3t cells at 10k, 0.3-1.6% under the old window: mine to read, as above). What is left is the merge with its neighbours.

Left, in order:
1. Now, before any merge: tighten `a_log_file_from_another_history_behind_its_own_is_refused` (and any other refusal test of yours) to CLAUDE.md's rule: a refusal is tested by its words and a directory left as found (every name, length and byte the same before and after the refused open). If a refusal of yours changes the directory, that is a defect: bring it to me with the listing before a fix.
2. When I tell you the base carries #87 (soon): merge the base. A trial merge onto 076aa7e4 conflicts in `scripts/raises.txt` and `tests/durable.rs` only. Your wraps and marker live beside #87's per-store hash seed (`flatindex::Seed`, drawn at create, in the manifest): read whether anything of yours derives from or sits beside that seed, and say so in the report.
3. Crash file layer (#88, `claude/review-crashfs-a54478a`) lands before you. It rebuilt the open's order: walk, decide every refusal dry, then remove, then write (the orphan sweep is behind the walk), a create by temp + sync + rename + directory sync for the manifest, `store.one` and your cipher marker, and a test file layer (`tests/cutfs`, `tests/power.rs`) that cuts power at every write and sync. I will tell you when its head is ready (its head will carry the base, so the base reaches it by fast-forward): merge that head then, without waiting for my checks of it, so your checks run beside mine. Then:
   - compose your open (marker v3 read and upgraded at open, wraps unwrapped, the log's link chain checked, the bare-log re-begin in `Wal::open_append` after the walk decides) with its order: nothing of yours removes or writes before every refusal is decided, and your marker upgrade is a write like any other, made by temp, sync, rename and directory sync;
   - add your link and mark refusals to its as-found test;
   - run both power-cut matrices on the merged tree, its `tests/power.rs` with a store under a cipher at every cut it makes, and your own crash tests under its layer; a cut that leaves a store your open refuses or misreads comes to me with the cut's number before a fix.
4. Then, on the merged head: the whole gate, `COST_BASE=80ca119 sh scripts/check.sh cost`, `enc`, `cross-arm`, the fuzz x4, and mutants of everything step 3 added. Push; #85's hosted run starts with the push; report with the run's number.
5. Do not change the seal-step rows (`SEAL_STEPS`) or what a failed seal answers: kept seal failures moves those rows to the kept contract after #85 merges.

While you wait on me between steps, do not idle the machine into a reclaim with work untracked, and do not start a whole gate on a tree you know will be merged over within the hour.
