# The closing steps, as they stand

What is done. The last code commit is `5488cd3c` (a rotation's read of the spare, gated and counted, round b34); the items below were run at `4485d54e`, the code commit before it:

- The whole gate and both fuzz ranges past the gate's (round b32).
- The cost count against main, `b3a043dc` (round b33), with every gained
  name accounted for; the prices are in `bench/DESIGN.md`.
- The flake loops: three whole runs of `test` and `stride` beside four
  busy loops and three beside two, six of six green.
- A dry run of the last commit (`git rm -r release`, with
  `last-comments.diff` applied: two comments' pointers into `release/`
  given their commit) through the whole gate and both fuzz ranges, green.
- The measurement's three quick pairs of record against the freeze, each
  in one boot: level.

At `5488cd3c` itself: the whole gate and both fuzz ranges, the cost count
against `4485d54e`, its own test 240 of 240 beside four busy loops four at
once, and one whole run of `test` and `stride` beside four busy loops,
all green. The dry run of the last commit was made on the tree before it;
the last commit's own gate is the one that counts.

What is left, in order:

1. The measurement session (`claude/supdb-pretag-measure`): the bounded
   sittings, alternated between the freeze's binary and the head's, and the
   head's long rows for the series. Its pull request goes into the
   coordination branch; read it, run the checks on the merged tree, merge
   it, and see the session archive itself.
2. Reconcile its lists with `ROADMAP.md`: every cell a comparator wins is
   an item there or a loss `bench/DESIGN.md` states.
3. The last commit: `git apply release/closing/last-comments.diff`, then
   `git rm -r release`. Gate, cost against the commit before, both fuzz
   ranges, on that tree.
4. `pr-main.md` is the draft description of the one pull request into
   main: read every line again at the last commit (its last paragraph
   lists what is still to check). It is handed to Bright as text, since
   this directory goes with the last commit.
5. For Bright: open and merge the one pull request into main; tag
   `v0.1.0`; no crates.io (`publish = false`); the README keeps "A
   prototype"; and the housekeeping in `STATUS.md`, "For Bright", and
   `history.md`, "For the owner" (the self-hosted runner's fork approval,
   `.localmostrc`, the workflow dispatches, `cargo audit`, closing #38 and
   deleting the merged branches).
