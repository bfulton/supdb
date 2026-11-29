# The coordinator's work in progress, as patch files

Kept as files, not commits, so that nothing ungated reaches the working
branch; taken out in the commit that lands them. None of it is built yet:
it was written while round 7 had the machine.

- `coord-wip/0001-*.patch` and `0002-*.patch`: PR18, the settle-filing
  and merge-walk clusters (`release/handoff/p1-c.md`), on `f787d2e`
  (`git am`).
- `coord-wip/0003-pr19-merge-onto-0002.diff`: PR19 (track A's four
  patches, applied with `git am` on `df96ce6`) merged onto 0002 with
  `release/tools/merge3.py`, every overlap resolved by hand and every file
  held to the three checks and to ours + theirs - base by function, arm
  name and policy field. `tests/fences.rs` is ours (PR19's three hunks are
  inside the test PR18 removes) and `tests/zpages.rs` is ours with PR19's
  edits made by hand, its `Windows` shape cut to the two fields both sides
  keep. `git apply` on 0002.
- `coord-wip/0004-pr28-29-merge-onto-0003.diff`: PR28 and PR29 (track D's
  four patches, `git am` on `5fd49ec`) merged onto 0003 the same way, four
  overlaps by hand. `git apply` on 0003.

Next, in order: build, the source test, the gate and the count of each
against the one before; the door's thread count after 0003 is 103 by
arithmetic (117, less ours' 12 and PR19's 2), to be read off
`tests/source.rs`.
