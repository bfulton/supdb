# Six `tests/zpages.rs` flakes

A session of its own, off `1701c3f` on `claude/supdb-pretag-zpages-flakes`.
Read with `flake-hunt-1.md` and `flake-hunt-2.md`, whose rows for these
tests point here. Times are UTC, 2026-11-29. No timing run was made. The
host is a 4-core guest; "busy loops" are `for i in 1 2 3 4; do (while :;
do :; done) & done` (or two of them where said).

B below is the zpages test binary at the commit named:
`cargo test --profile checked --test zpages --no-run`. A probe is a patch
under `release/findings/zpages-flakes/`; it is never committed to `src/` or
`tests/`.

## 1. I2: `a_merges_outputs_have_their_form_files_when_it_lands`

Symptom: `sample_refreshed 0` with `sel_installs 1` at the last assertion.

**Cause, forced.** Two mechanisms reach the install and the test asserted
the second. With eight builders the merges land while the builds at the
outputs' finish are held, the generation moves, the refresh is refused
(no files yet) and the selector samples again. That sample runs on a
thread of the idle class. Where it is still in flight when the test lets
the builds go, it is taken in after they end (`Maint::z_sample_collect`
counts `on_disk` at the tick that takes it in), finds every file on disk,
and stands as a reading at the partitions' generation. `z_tick` then has a
reading that is neither stale nor gone, refreshes nothing, and the
selector installs from the sample. The failing counts are `samples: 2`,
`sample_refreshed: 0`, `sel_installs: 1`, the second sample's trace line
`on_disk 3`.

Forced by `sample-probe.diff` (applies to `fcf1842f`): the sample started
while finish builds are live and no merge is in flight is held until the
builds have ended and no merge is in flight (bounded at 3 s), then 300 ms
more, and the tick waits for a sample in flight once the builds are over,
so the sample is taken in at the test's first tick after its settle.

    git apply release/findings/zpages-flakes/sample-probe.diff   # on fcf1842f
    B=...; for i in 1 2 3 4; do (cd $T$i && TMPDIR=$T$i PROBE_SAMPLE_UNTIL_BUILDS=2 $B --exact a_merges_outputs_have_their_form_files_when_it_lands) & done

| binary | under the probe |
|---|---|
| the test at `1701c3f` | red 8 of 8 (two rounds of four), the hosted message |
| the fix with its wait removed (the mutant: the loop's condition `false &&`) | red 8 of 8 |
| the fix (`fcf1842f`) | green 8 of 8; the probe's line reads the sample held the full 3.3 s, which the test waited out |

The two-builder case is not reached by this probe: there the merge waits
for its builds and lands after them, the generation moves at the landing,
and the refresh is taken.

**Fix (`fcf1842f`), in the test, with a count.** The test ticks, with the
builds still held, until every sample job started has been taken in, and
asserts that no sample starts after it lets the builds go.
`ZCounts::samples_collected` is new: the sampler's jobs the tick took in
(a job that could not be spawned is counted taken in at once). It is
counted once a sample, on the controller's tick (`Maint::z_sample_collect`,
`Maint::z_sample_start`), on no read path.

Unforced, before the fix: 0 of 180 (six at once, the test and item 2's,
beside four busy loops). The hosted rate was 2 of 6 beside a gate run.

## 2. `a_form_file_built_at_a_merges_finish_in_a_coding_taken_back_is_built_again`

Symptom: "the raw tails taken back", `coding_repicks 0`.

**Reproduced.** At `1701c3f`, `SUPDB_TEST_STRIDE=1`, six at once beside two
busy loops and a whole zpages run, `release/findings/zpages-flakes` loop
with `SUPDB_ZPAGES_TRACE=1`: 2 of 240 red. One is this message; the other
is item 2b below.

**Cause, forced: the engine.** A raw-tail pick is taken back where the
partitions' records have grown past the fill share (`Maint::z_repick`),
and it was asked only at a build's plan: a build ahead's (`z_start`), a
merge's at its start (`z_finish_plan_repicked`), a refresh's and a
reading's from the files. A merge's plan reads the partitions before the
merge; the records it folds in from its pieces count only once its
outputs are partitions. In the red run the store's doubling was sealed
before the rewrite's last merge was planned, and that merge took the
doubling's pieces in (`zmerge t=0.8 inputs 5 [p34 l0:30 l0:1 l0:31 l0:32]`):
every output was built raw-tailed at its finish, held, and with the
controller installed (phase 3) no plan came after the landing. In the
green runs the flush made the doubling a partition of its own
(`par-00000001-...69580`) and its build ahead's plan took the pick back.

Forced by `join-merge-probe.diff` (applies to `b0dc7699`, a test probe):
the rewrite's merges held at their landing (`hold_merge_landing`) from
before the rewrite until the doubling is sealed, so the chain's next merge
is planned with the doubling's pieces among its inputs.

    git apply release/findings/zpages-flakes/join-merge-probe.diff
    PROBE_JOIN_MERGE=1 $B --exact a_form_file_built_at_a_merges_finish_in_a_coding_taken_back_is_built_again   # four at once

| engine | under the probe |
|---|---|
| `fcf1842f` (no repick at the landing) | red 4 of 4 plain, 2 of 2 under `SUPDB_TEST_STRIDE=1`, the hosted message |
| `b0dc7699` | green 4 of 4 plain, 4 of 4 under `SUPDB_TEST_STRIDE=1`, 4 of 4 under `SUPDB_TEST_ONEFILE=1` |

The mutant is the fix taken out, which is `fcf1842f`'s engine: red.

**Fix (`b0dc7699`), in the engine.** `z_tick` takes the pick again whenever
the partitions' generation moved since its last step (a landing, a
promotion, a file attached or retired). The outputs built in the refused
coding are then on record as refused and given back at their attach, as
for a pick taken back while they are built. The whole zpages binary passes
plain and under `SUPDB_TEST_STRIDE=1` with it (219 each). Expected to move
in the count: `Maint::z_tick` (one compare a step, a `z_repick` at a
generation change, which returns at once unless the pick is the raw
tails); no read path.

**A first gate on `5f903e4b` was red** in `stride` by one lib test,
`db::finish_coding::a_finish_build_records_the_coding_the_builds_ahead_record_for_its_plan`:
the tick's repick took the finish builds' records in
(`z_take_finish_codings`) at the store's first step, which nothing at a
tick did before, and the test, which reads that record after its build,
found it gone where the first step came after the build. `927cdba9` asks
the repick at the tick only under a raw-tail pick, the one case it can
change. Forced by `late-first-step-probe.diff` (the first step held
500 ms, the test's read 1.5 s, `PROBE_LATE_FIRST_STEP=1`): red 4 of 4 with
`b0dc7699`'s tick, green 4 of 4 with `927cdba9`'s, plain and under
`SUPDB_TEST_STRIDE=1`; item 2's probe stays green 4 of 4.

Whether this is the hunt's "I5": not confirmed. `git log --all -S I5`
finds the name only in hand-off text, which assigns "what I5 was" to the
db-flakes session; hunt 1's row for this test carries no I-number.

### 2b. the same test: "the outputs built at their finish raw-tailed given back", `ahead_recoded 0`

The second red of the 240, under `SUPDB_TEST_STRIDE=1`. The pick was taken
back (`coding_repicks 1`, at a build ahead's plan) while the finish builds
were held, before their codings were on record (`finish_refused 0`). The
two outputs then built at their finish raw-tailed (0.8 MB each, the raw
tails' size) were built again in the block coding (0.5 MB) by builds of
the builder's, and the attach never gave a raw-tailed file back, so
`ahead_recoded` stayed 0 while every partition read block-coded. Two
mechanisms again reach the end state, and only the attach's give-back is
counted. **Not proven**: which path started those builds over files on
disk is not named, and the phase is not forced. Next: a trace line at
each `z_start` naming its kind and whether the partition's file on disk
is on record in the refused coding, then a hold that keeps the attach
behind that build.

## 3. `builds_ahead_at_landing_start_past_the_percent_and_only_from_resident_records`

Premise: nothing outside the test drops or reclaims the page cache while
it runs.

**The red.** At `1701c3f`, with `echo 1 > /proc/sys/vm/drop_caches` every
3 s, eight runs one after another: 1 of 8 red by a residency check
("crossing, near false: under: records 52/676 forms 0/361").

**Fix (`5f903e4b`), in the test.** A witness made at the fixture: a file of
the test's own, 64 pages, written, synced and read whole into the cache,
so its pages are clean as the records are. Its pages are read (`mincore`)
beside each read of the cache and each wait for the builds ahead, before
either is asserted on, and a witness short of pages fails the test by its
premise, with a message that names it.

Under the same drop loop, twelve runs: 6 red, every one by the premise
("drop past true: built ahead: the premise, that nothing outside the test
drops the page cache while it runs, does not hold: 0 of the witness's 64
pages are cached", and once at "crossing, near true: near"). Before the
witness was checked at the waits for the builds ahead, one red came from
the wait ("crossing, near true: built ahead"): a drop leaves the records
cold, and the builds ahead skip them, so those waits rest on the premise
too. Unloaded: 6 of 6 green. The mutant is the test at `1701c3f`, red by
its checks under the drops.

## 4. `a_build_ahead_bought_while_in_flight_is_trusted_at_once_where_its_read_back_read_the_device` (onefile)

CI run 46023605914 at `de36622`: the fixture
`stride_store_with_a_build_ahead_held` read `(build_starts, prebuilt,
left_seals) = (17, 17, 16)`, one build ahead's read-back having found
pages of its own file cached after its three drops (`zfile::reads_device`).

**Not reproduced, cause not proven.** The page-cache trace is rebuilt
(`trace.sh`, `an.py`, `oneloop.sh` in `release/findings/zpages-flakes/`):
the `filemap:mm_filemap_add_to_page_cache` and `..._delete_from_...`
tracepoints through tracefs, filtered to the loop device's `s_dev`
(7340032, an ext4 image of 3 GiB mounted at `/home/user/hunt-ext4`, its
`read_ahead_kb` 2560), each line naming the task; `an.py TRACE INO LO HI`
merges a file's adds and deletes into runs by task. `oneloop.sh` runs this
test and item 5's two at a time each, `SUPDB_TEST_ONEFILE=1`, traced, and
keeps a failing round. At `b0dc7699`'s tests (with item 5's print probe):

- 150 rounds (600 runs) beside two busy loops: 0 red.
- 300 rounds (1200 runs) beside the gate run of `5f903e4b`, its `build`,
  `test` and `stride` groups: 0 red.

So the task that brought the pages back is not named. What is left to try
is a slower device: the drop that the read-back repeats is a
`POSIX_FADV_DONTNEED`, which skips a page dirty or under writeback, and a
neighbour's reading around is bounded by the device's read-ahead, so
both candidates turn on the device's speed and its `read_ahead_kb`, which
the hosted runner's are and this host's are not.

## 5. `builds_ahead_under_a_cipher_seal_their_form_files_and_keep_them_cold` (onefile)

CI run 46007723722: one envelope had 56 of its 56 pages cached after
`vault::persist_form`'s cold path.

**Not reproduced; one candidate removed, the symptom's shape named.** The
traced loops above ran this test too (0 red). A clean traced run
(`an.py trace 11 2097152 3932160`) shows the seven envelopes in
consecutive 256 KiB slots from 2 MiB, each written by its `supdb-zbuild`
thread as 56 pages and deleted by the same thread within 1 to 14 ms, and
nothing added after. The same range held, at the load, 512 pages the test
thread wrote (the log's pre-written tail) and the segment work dropped
when it retired them (`One::forget`, whose comment says a page still
dirty stays).

`cold-envelope-probe.diff` (on `5f903e4b`) makes the cold path's two steps
skippable (`PROBE_SKIP_WB`, `PROBE_SKIP_DROP`) and prints each envelope's
place (`PROBE_ENV`):

| probe | result, one run |
|---|---|
| `PROBE_SKIP_DROP=1` | red: "56 of its 56 pages in the page cache", the hosted message exactly |
| `PROBE_SKIP_WB=1` | green: every envelope 0 cached; the drop's own writeback finished before its invalidation on this device |

So the symptom is a drop that took nothing: never made, or made over
pages dirty, under writeback or mapped, or a whole re-read of the region
after it. The discarded `written_back(0, 0)` alone does not produce it
here, without load: on this device a drop of pages never waited for still
empties the range. Whether `written_back` failed on the hosted run cannot
be read now, since its result is discarded; keeping it (a count, as the
other cold paths count their outcomes) is the instrument the next hosted
failure would need. Not done here: it is not a fix of a proven cause.

## 6. `a_settle_waits_for_the_form_files_the_store_asked_for` (from db-flakes)

"settle joins asks, Evicted: the files were not put out: 430080 of
1478656", once in `sh scripts/check.sh test` on a quiet machine at
`427949e2` (1701c3f's engine).

**Not reproduced, cause not proven.** At `927cdba9`'s engine: 0 of 240
(four at once) and 0 of 300 (six at once beside four busy loops).

The eviction the test asserts is one ask of the kernel read once: after
the crossing's `WILLNEED` of each file (`zfile::ask_file`), the test waits
until half the bytes read resident by `mincore`, drops each file it lists
(`evict`: a sync, then `POSIX_FADV_DONTNEED`) and asserts under a quarter
resident. 105 of 361 pages stayed. Two mechanisms leave pages after such
a drop, and the sum does not tell them apart:

- pages whose reads are still in flight. `mincore` counts a page the ask
  has put in the cache before its read completes, so the half-resident
  wait can end at once, and the drop skips a locked page.
  `ask-inflight-probe.diff` stands in for that ask (each file dropped and
  asked again just before the test's drop): green 8 of 8 here, plain and
  in one file, on the loop ext4 and on the root disk, whose reads finish
  before the drop. Not refuted, not shown.
- whole files mapped, or not among those dropped: 105 pages is about two
  of the seven files whole.

The test's message now gives each file's pages beside the sum and the
list it dropped (`8f443655`), so the
next failure names which. Next: that message, or a slower device
(a `dm-delay` target) under the probe.

## The gate

On `7bfa462f`, in a worktree of its own with its own `TMPDIR`:
`sh scripts/check.sh` ran build, test, stride, onefile, lint (with door,
seal and the cost-red anchors) and wasm green, then stopped in `bench` at
the suite's build: the worktree had no FASTER sources (`bench/vendor/faster/src`
is git-ignored). With them copied from the main checkout (`faster.sh`:
"sources at 332ea7da"), `sh scripts/check.sh bench lists` ended
"all checks passed: bench lists". No tree change between the two runs.

The fuzz past the gate's ranges, `env $v=1 ZFUZZ_FROM=24 ZFUZZ_TO=524
cargo test --profile checked --test fuzz fuzz_range -- --exact`: green
under `ZFUZZ_CIPHER=1` and under `ZFUZZ_ONEFILE=1`.

`cost` was not run. The functions expected to move in its count are
`Maint::z_tick` (the repick on a changed generation under a raw-tail
pick), `Maint::z_sample_collect` and `Maint::z_sample_start` (the
`samples_collected` count); no read path and no form.

# Round two: the short drops, and 2b

From the coordination branch at `d12725b`, merged in first (a fast
forward). The coordinator's reading: items 4, 5 and 6 are one family, an
ask of the kernel to put pages out that fell short and was judged as if
it had taken (CLAUDE.md, Measuring: "An ask of the kernel ... is held to
the kernel's count after it ... and repeated where it fell short").

## The three asks as they were

| ask | asked | its result read | the kernel's count after | repeated |
|---|---|---|---|---|
| (a) item 5: the cold envelope's drop, `vault::Vault::persist_form` | once | the writeback's discarded | no | no |
| (b) item 6: the settle test's own `evict` (a test helper, not the engine's) | once | no result | read once, by the assert | no |
| (c) item 4: the stride read-back's drop again, `zfile::reads_device` | after the build's own drop | none (`drop_range`) | yes, `mincore` by the build's map | twice, with no writeback wait between |

## The rule, in the engine

`vault::File::drop_held(at, len, skip)` (`99d15d7d`): the
range's writeback waited for and its error answered (`written_back`), the
drop asked (`drop_range`), the range's pages then counted by `mincore`
over a fresh read-only mapping (`File::cached_pages`, which faults nothing
in); where the count finds pages, the three steps again, the writeback
wait first, which waits out a writeback in flight: `DROP_ASKS` = 3 asks in
all. What it came to (`Dropped { asks, left }`) goes back to the build,
which counts it: `ZCounts::drops_again` (asks after a count found pages)
and `ZCounts::drops_short` (held drops that met the bound with pages
left), never a silent pass. A writeback that fails now fails the persist
(a) or the build (c), where before (a) discarded it.

- (a) `persist_form`'s cold path calls it. Runs once per form file built
  with its output dropped under a cipher (a build ahead past the line),
  at the seal of its envelope, on the build's thread.
- (c) `reads_device` calls it in place of its two bare drops again. Runs
  once per stride build that drops its output, and only where the look
  before the read-back found pages.
- Off every read path and every store that asks for nothing: a build
  that keeps its output, and a plain store's persist, make no call. The
  repeat adds, where a count finds pages, at most two writeback waits of
  a range already written back and two drops, per file, to a build's
  thread; its cost is the `mincore` of the file's pages, one byte a page.

The seam: `ZInject::skip_drops(n)`, the next `n` held drops not asked, as
a drop that takes nothing (per store, through `BuildPlan::inject`). For
(c) the stride file's own drop before its read-back takes the seam too,
so a skip makes the read-back find the file in the cache.

Expected to move in `cost` (not run): `vault::File::drop_held`,
`File::cached_pages` (new), `Vault::persist_form`, `zfile::reads_device`,
`zfile::check_stride`, `zfile::write_stride` (the seam's test before the
drop), `zfile::name_built` / the build's persist call, `ZEvents::built`
(two adds). No read path, no form.

## (a) item 5: proven, fixed

Forced phase: the first held drop not asked (`skip_drops(1)`), the test's
`Seam::Skipped` case.

| engine | `Seam::Skipped`, plain and `SUPDB_TEST_ONEFILE=1` |
|---|---|
| the repeat out (`DROP_ASKS = 1`, the old drop-once shape with the count kept) | red, "56 of its 56 pages in the page cache: drops again 0, short 1" -- the hosted message exactly |
| `99d15d7d` | green, `drops_again >= 1`, `drops_short == 0`, every envelope cold |

The old code itself has no seam; its shape under a drop that takes
nothing is `PROBE_SKIP_DROP` in round one (same message). This proves the
mechanism and its fix. The hosted runner's own reason for the short drop
stays unnamed: `drops_short` and `drops_again` are what its next run
will say.

The second seam asked for, the drop made before its writeback's wait (a
dirty range), was built (`held-drop-with-dirty-seam.diff`) and does not
force the phase on this device: under the mutant it is green 8 of 8,
plain and in one file, a drop over the dirty range emptying it all the
same, as `PROBE_SKIP_WB` was green in round one. A seam no run makes red
is not kept in the tree.

## (b) item 6: the test's drop, fixed in the test

The drop that fell short is the test's own (`evict`, a sync and one
`POSIX_FADV_DONTNEED` a file), not the engine's: the engine's ask in this
test is the crossing's `WILLNEED`. The test now holds its drop to
`mincore`'s count (`resident_under`) and drops again where the files are
not out, three rounds at the most, and a case `Case::Short` whose first
round is not made.

| test | `Case::Short`, plain and `SUPDB_TEST_ONEFILE=1` |
|---|---|
| the repeat out (one round) | red: "the drop not made was not made again"; with that assert out, "the files were not put out: 1478656 of 1478656 after 1 drops" -- the hosted message's shape (the hosted run's drop took part, 430080 of 1478656) |
| `99d15d7d` | green |

## (c) item 4: not this family

Under the seam (the stride file's drop before its read-back not made),
the old shape -- `reads_device` dropping again twice with bare drops --
is green, plain and in one file: it already held its drop to the
kernel's count and repeated it. The mutant with the repeat out is red in
the hosted shape ("each partition built ahead once, its word kept",
`left_seals` one short, "drops again 0, short 0"). So a drop that fell
short once does not give the hosted failure: that needed pages there at
all three looks. What its message needs, and now has, is which: the
fixture's assert prints `drops_again` and `drops_short`. `drops_short`
nonzero is pages the held drop's three asks did not take (dirty, under
writeback, locked, mapped); `drops_short` zero with the word lost is pages
brought back after a drop that took, the neighbour's read-around that
`reads_device`'s comment names. The fixture takes the seam on every run
(`skip_drops(1)`), so every user of it runs the repeat.

## 2b: proven, a test fault

Reproduced: 2 of 360 (60 rounds of six at once, `SUPDB_TEST_STRIDE=1`,
beside two busy loops and the start of a gate run), with
`attach-trace-probe.diff`'s line at every attach of a file on disk. In
both reds the finish builds of `p17` and `p28` ended raw-tailed and **no
attach of either came before the panic**; the counts read `attached: 7,
partitions: 6, form_files: 4`. The test's last wait was `attached >=
partitions`, a count of every attach ever made, and the three partitions
the rewrite's merges retired had been attached once each: seven attaches
over six partitions read "every partition served" with the merge's two
outputs not yet attached, so nothing had been given back. A settle joins
the finish builds and attaches nothing (`MaintAsk::Settle`); the turn
that attaches them came after the test's first look. In round one's red
(`c3/t-4-2`) the builds of `p17` and `p28` print after the panic, the
same order.

Forced by `late-finish-turn-probe.diff`: each finish build's record held
until the store has seven attaches (the doubling's partitions built and
attached first, as in the reds), and a job on a partition a finish build
left a file for not started for 500 ms from the first. Red 3 of 4 at the
old test, every red at `attached: 7, partitions: 6, form_files: 4`.

**Fix (`3afe86b7`), in the test**: the wait reads the files installed,
`form_files + small_partitions >= partitions`. Under the probe, green 4 of
4 plain, 4 of 4 `SUPDB_TEST_STRIDE=1`, 4 of 4 `SUPDB_TEST_ONEFILE=1`. The
mutant is the old wait: red as above.

The same shape -- `attached >= partitions` as "every partition served" --
stands at 30 waits in `tests/zpages.rs` (and one or two elsewhere: `grep -n
'attached >= ' tests/`). It is sound where no partition with a file has
been retired before the wait, which is most of them (the first install);
any after a merge has retired attached partitions ends early in the same
way. Not changed here, unproven per site: the next step is each site
read for a retirement before it.

## Round two's gate

`sh scripts/check.sh` on `bd8d6420`, in its own worktree and `TMPDIR`:
build, test, stride and onefile green (every `test result` with 0
failed), then `lint` red at the format gate ("run 'sh scripts/fmt.sh' to
fix"). `b18b6c73` is the formatter's change alone (whitespace, two
files); on it `sh scripts/check.sh lint wasm bench lists` ended "all
checks passed: lint wasm bench lists" (door, seal, the cost-red anchors,
`hostile` 0 failures, the ratchet green, 346 commits signed). The fuzz
past the gate's ranges (`ZFUZZ_FROM=24 ZFUZZ_TO=524`, `fuzz_range`) on
`b18b6c73`: green under `ZFUZZ_CIPHER=1` and under `ZFUZZ_ONEFILE=1`.

# Round three: the 2b shape at every wait

From the coordination branch at `539851a1`, merged first. The shape: a
wait for every partition served that reads `attached >= partitions` (or
`attached >= n`, `n` the partitions read before), where `attached` counts
every attach the store has made, one for each partition a merge has
since retired and each file the hot-raw policy has since released, so it
reads every partition served while some are not.

**Fix (`079c6b22`), in the tests:** one helper, `all_served(c)`
(`c.form_files + c.small_partitions >= c.partitions`, the files installed
now), at every site; `tests/zpages.rs` names `c.attached >=` at a wait
nowhere after it. One assert of the shape is no wait and stays: line
4539's `assert_eq!(c.attached, c.partitions)` reads a store just reopened,
whose counts begin at its open.

**The forcing for the whole binary (`late-attach-probe.diff`,
`PROBE_LATE_ATTACH_MS`):** a form file on disk not yet attached is passed
over by the job picker (`z_next_where`) and by the two loops over the
files on disk unattached, for that many milliseconds of the wall from the
first look at it, so every partition waiting for an attach of a file on
disk waits that long while every other job goes on; the first hold of each
file is printed. Builds are never held, so a wait for builds bounded in
ticks is not run out. (Two first versions did not force: holding every
job by the wall ran the tick-bounded waits for builds out, nineteen reds
of another shape; holding the first three looks at a file ended before the
test's first look. The first that held a job in `z_start` alone starved
the partitions after it in key order and kept `attached` short.) The
family's proof: 2b's old wait under the probe at 300 ms, red 4 of 4 plain
and 3 of 4 under `SUPDB_TEST_STRIDE=1`, its message.

**The whole binary under `PROBE_LATE_ATTACH_MS=300`**, the tree before
(`539851a1`'s tests, 2b's site already fixed) and the fixed tree (`079c6b22`),
plain, `SUPDB_TEST_STRIDE=1`, `SUPDB_TEST_ONEFILE=1`:

| tree | plain | stride | onefile |
|---|---|---|---|
| before | 20 red | 19 red | 21 red |
| fixed | 19 red | 17 red | 20 red |

Of the shape, red before and green fixed in every mode: one,
`a_raw_tail_pick_is_taken_back_once_the_store_grows_past_the_fill_share`,
at the assert after its second wait ("the partitions served before keep
their raw tails, the ones after are block-coded: [false, false, false]",
three of its partitions served). Every other red is the probe's own and
the same test on both trees: a test that opens a store over files on
disk, or settles, and reads the files attached at once (the refused and
torn files, the crash windows, the promotions' kept files, the oracle
under the stride form, the crossing's reading "within a few steps"); none
is at any of the 29 sites. On the fixed tree a probe build of the helper
printed, wherever `attached >= partitions` held with a partition not
served, the site's line (`--nocapture`, since a passing test's output is
kept back otherwise): **line 11113 and line 11247 only**, 17 and 41 looks
plain, 31 and 49 under the stride switch, 26 and 47 in one file; no other
site met it once, with the probe holding 323 attaches in the plain run.

Sites 29, sound 27, early 2, fixed 2 (and all 29 on the one helper):

| line (at `079c6b22`) | test | verdict |
|---|---|---|
| 7654 | `a_partition_asked_for_or_released_raw_is_not_dropped_again` | sound: the first install after the fixture's load, nothing attached before it to retire or release |
| 8888 | `a_lifted_hold_holds_nothing_and_the_builders_jobs_balance_at_rest` | sound: the first install after the fixture's load, nothing attached before it to retire or release |
| 11075 | `a_raw_tail_pick_is_taken_back_once_the_store_grows_past_the_fill_share` | sound: the first install after the fixture's load, nothing attached before it to retire or release |
| 11113 | `a_raw_tail_pick_is_taken_back_once_the_store_grows_past_the_fill_share` | early: writes, an append and a flush after the install: the merges retire attached partitions |
| 11191 | `a_form_file_built_at_a_merges_finish_in_a_coding_taken_back_is_built_again` | sound: the first install after the fixture's load, nothing attached before it to retire or release |
| 11247 | `a_form_file_built_at_a_merges_finish_in_a_coding_taken_back_is_built_again` | early: 2b: the rewrite's merges retired three attached partitions |
| 11307 | `a_form_file_built_ahead_in_the_coding_the_pick_refuses_is_built_again` | sound: the first install after the fixture's load, nothing attached before it to retire or release |
| 11427 | `an_attach_of_form_files_built_ahead_is_bought_on_the_prediction` | sound: the first install after the fixture's load, nothing attached before it to retire or release |
| 11527 | `a_buy_before_the_crossing_makes_the_crossing` | sound: the first install after the fixture's load, nothing attached before it to retire or release |
| 11644 | `the_reading_at_the_crossing_comes_from_the_files_on_disk` | sound: after a close and an open, whose counts begin at the open, and nothing retired after it |
| 12341 | `the_controller_serves_the_hottest_partition_raw_within_the_budget` | sound: the first install after the fixture's load, nothing attached before it to retire or release |
| 12609 | `scans_after_a_quiet_stretch_have_the_cold_form_files_asked_for` | sound: the first install after the fixture's load, nothing attached before it to retire or release |
| 13143 | `a_rewarm_due_beside_a_merge_in_flight_waits_for_its_landing` | sound: the first install after the fixture's load, nothing attached before it to retire or release |
| 13255 | `a_rewarm_is_asked_for_at_the_turn_after_the_scan_and_not_the_step` | sound: the first install after the fixture's load, nothing attached before it to retire or release |
| 13350 | `the_hot_raw_policy_rates_a_partitions_skew_over_the_windows_looks` | sound: the first install after the fixture's load, nothing attached before it to retire or release |
| 13445 | `the_hot_raw_policy_reads_a_burst_over_its_window` | sound: the first install after the fixture's load, nothing attached before it to retire or release |
| 13523 | `a_raw_partitions_scans_count_the_groups_a_form_walk_would_open` | sound: the first install after the fixture's load, nothing attached before it to retire or release |
| 13610 | `a_raw_partition_read_under_the_median_stays_raw_until_the_fill` | sound: the first install after the fixture's load, nothing attached before it to retire or release |
| 13707 | `the_hot_raw_policy_holds_its_skew_bar_where_the_candidate_fits_the_room` | sound: the first install after the fixture's load, nothing attached before it to retire or release |
| 13786 | `the_hot_raw_fill_releases_partitions_read_alike_into_the_room_and_gives_them_back` | sound: the first install after the fixture's load, nothing attached before it to retire or release |
| 13976 | `the_hot_raw_policy_releases_into_the_groups_unused_memory_where_the_line_would_not` | sound: the first install after the fixture's load, nothing attached before it to retire or release |
| 16316 | `a_stride_file_built_ahead_is_trusted_at_its_late_attach_where_its_read_back_read_the_device` | sound: guarded by `form_files == n` as well |
| 16718 | `a_build_ahead_in_flight_across_a_promotion_is_the_one_build_of_its_form_file` | sound: guarded by `form_files == n` as well |
| 16771 | `a_build_ahead_bought_while_in_flight_is_trusted_at_once_where_its_read_back_read_the_device` | sound: guarded by `form_files == n` as well |
| 17742 | `convert_store_with` | sound: the first install after the fixture's load, nothing attached before it to retire or release |
| 17858 | `a_run_with_gaps_waits_for_a_reader_and_is_converted_at_no_rent_where_it_fits` | sound: the first install after the fixture's load, nothing attached before it to retire or release |
| 19550 | `the_hot_raw_policy_releases_a_block_partition_beside_stride_files_and_never_a_stride_one` | sound: the first install after the fixture's load, nothing attached before it to retire or release |
| 19802 | `the_words_kept_for_stride_files_are_held_to_the_live_partitions` | sound: guarded by `form_files == n` as well |
| 19875 | `a_stride_file_built_ahead_is_not_given_back_when_the_pick_moves` | sound: the first install after the fixture's load, nothing attached before it to retire or release |

## Round three's gate

`sh scripts/check.sh test stride onefile lint lists` on `bab87a8a`:
test, stride and onefile green (no `test result` with a failure), `lint`
red by clippy's `redundant_closure` at the six waits that read the helper
alone. `cb7cd148` hands them the helper itself; on it the whole zpages
binary passed plain, `SUPDB_TEST_STRIDE=1` and `SUPDB_TEST_ONEFILE=1`
(219 each), and `lint` was red again for macOS: the helper had been put
between `codings`'s doc and `cfg` and the function, so `codings` lost its
`cfg` and was dead off Linux. `3758f1b9` gives `codings` its doc and
`cfg` back and `5499f6d9` gives the helper the Linux `cfg` its every
caller has; on Linux both compile as at `cb7cd148`. On `5499f6d9`
`sh scripts/check.sh lint lists`: "all checks passed: lint lists".
