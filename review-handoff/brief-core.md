You are a session started by "supdb: review" (session_01LJyyn5tY25LdccyoChtyGm), which coordinates the fixes from a review of this repository. You take over the thread named below from an earlier helper session that stopped when its account's usage ran out. Its scratchpad is gone: its pushed branch is all that survives, so redo anything known only from scratch. CLAUDE.md's "A session started by a session" binds both of us: read it first and follow it.

**Start.**
- `git fetch origin BRANCH claude/happy-meitner-3vvc5d && git switch -C BRANCH origin/BRANCH`, then read `git log` back to the base to learn what is done.
- `sh scripts/deps.sh` first; gate on its `all deps ready` line.
- Push your branch after every commit. Every commit is signed (`git commit`, `merge -S`, `cherry-pick -S`; never `commit-tree`). No model identifier in commits or request text.

**The base** is `claude/happy-meitner-3vvc5d`, pushed at c2c24063 (long keys, #86, merged). Keyed hashes (#87) is merged on it locally and under its gate; I will tell you when it is pushed. Merge the base into your branch when I say so, not before.

**Merging.** Your work reaches the base by a pull request from your branch, never into `main`. A request is ready only when your own checks below are green and a hosted run of your head is green on every job (`gh api -X POST repos/bfulton/supdb/actions/workflows/ci.yml/dispatches -f ref=BRANCH` when no request is open; an open request's pushes run it). I run the checks on the merged tree and merge; nothing else merges it.

**The owner's standing instructions.**
- The most correct behaviour, not a parked one: nothing goes onto `ROADMAP.md` that can be built or tested. Take an entry out in the commit that meets its "Done when".
- A flake is root-caused and fixed, never retried, widened or quarantined.
- Fewest PRs. Each check or benchmark runs once per change. Keep things simple.
- Message me first, with the evidence and a recommendation, before you write anything down if a "Done when" cannot be met as written, the most correct behaviour differs from it, or a change has real consequences for users (an option removed, a compatibility promise, an API break, anything irreversible). A cause you find in the engine outside your thread comes to me before any fix.
- The owner ruled today on the hosted quick gate: the head-against-base pairing on one runner is the gate for the engine arms (alpha family-wise inside the pairing; unresolved fails), banked rows are a drift report, and disk bytes (device bytes per byte, its handed and fs parts, bytes on disk) are shown and judged by nothing. Benchmark claims is building it. Until it is on the base, a quick job red only on supdb rate cells or disk-bytes cells is read by me: report it, don't chase it.

**No regression: the owner's condition.**
- `COST_BASE=80ca119 sh scripts/check.sh cost` green on your head. A `~probe: path BOUND` line in `scripts/cost-hot.txt` covers only a move inside a probe whose total went down, a function that follows the clock, or a price the owner accepted, each with its counts in a comment. A real raise is taken away, never declared.
- Timing: the base's binary against your head's, alternated by process, in two sittings with the order flipped; the passes your change reaches, and beside them passes it cannot reach as the control; ordered and shuffled loads quoted together. Nothing may be worse by more than a tenth in both sittings; any lean that holds its direction is settled by a count before you report.
- Nothing else runs on your machine beside a timing run or a cost count.

**Checks, each run once per change.**
- `sh scripts/check.sh`, whole, with its own `TMPDIR` spelled as `pwd -P` gives it, and a command timeout of two hours (a 30-minute default cuts it mid-group).
- The groups outside the default set your change reaches. `cross-arm` runs under qemu with `RUST_BACKTRACE=0` and needs `libc6-dev-arm64-cross` (install through `scripts/apt.sh`).
- The fuzz past the gate's ranges (`ZFUZZ_FROM=24 ZFUZZ_TO=224 cargo test --profile checked --test fuzz`) under `ZFUZZ_CIPHER=1` and under `ZFUZZ_ONEFILE=1`, each with and without `ZFUZZ_ROLLBACK=1 ZFUZZ_CACHE=all ZFUZZ_OPTVARY=1 ZFUZZ_SYNCVARY=1`.
- Mechanical mutants of every new check, wake and guard, in a worktree of their own, each killed by a named test.

**Neighbours**, each on its own branch: crash file layer (#88), cipher (#85), keyed hashes (#87, merging now), threads and waits (#91 into its branch), storage forms (#92), benchmark claims (#89), ten times its bound, kept seal failures. Stay inside your thread. Where you need a file another session also touches (`STORE_FORMAT` and the magics, the lists under `tests/data/` and `scripts/`, `scripts/cost-hot.txt`, `README.md`), change only what yours needs and say so in your report; I resolve the merges. The store formats 6 (files) and 7 (one file) are unreleased: any format move of yours folds into them, with no new version number.

**Reporting.** Message me with `send_message` (session_01LJyyn5tY25LdccyoChtyGm): when you are stuck or need a decision, at once; otherwise one report per request, once it is ready, holding its number, what changed, each figure with the command and the commit that reproduce it, the checks with their verdicts, and what is left and why. Stamp a message with the time read off the clock (`TZ=America/New_York date '+%-I:%M %p ET'`).

**Cleanup.** Once I merge your request, check with `git ls-remote` that your branch is gone, tell me if it is not, and archive yourself.
