# The cipher's cache past its budget: two flakes

What this covers: the two `tests/cipher.rs` flakes the coordinator gave
this session, `the_compact_form_is_built_and_read_within_a_cache_the_store_does_not_fit`
(item 1) and `the_builders_rest_at_every_block_of_a_store_of_wide_values`
(item 2), each taken again on the branch's base, `1701c3f`, and each
taken to a cause, a fix and a mutant. The branch is
`claude/supdb-pretag-cipher-bound`: item 1's fix is `c1d93ba`, item 2's
is `9c7f144`. Rows 24 and 25 of `flakes.md` point here.

Conventions, as in `flakes.md`. `$B` is the binary `cargo test --profile
checked --test cipher --no-run` names, built at the commit given. A probe
is a patch under `release/findings/flakes/` that applies at the commit
given, behind an environment variable. "Busy" means four
`sh -c 'while :; do :; done'` loops on this four-CPU VM (Firecracker,
Linux 6.18, `vda` on `mq-deadline`). Every run had a `TMPDIR` of its own,
cleared between runs. No timing run was made.

## Item 1: the compact form's cache, held by an idle-class builder

### The record before this session

`flakes.md` row 24 (as it stood at `1701c3f`) read the overshoot as whole
files adopted at `Paged::adopt` from two sites of `src/db/vault.rs`,
`Vault::settled` with `keep` (a check and then an add) and `Vault::page_of`
(no check), and the coordinator chose to bound the backed bytes: a
`peak_backed`, a give-back at `Paged::back`, the budget's doc and a bound
on unbacked bytes. Track D's `3f2594a` (merged at `d7622d8`) changed the
cache after that was filed, so the cause was taken again on the head
before anything was written.

### The cause on the head

**Probe** `flakes/cipher-idle-probe.diff`, at `1701c3f`, behind
`SUPDB_PROBE_PASS=1`. Every pass of the evictor is a `PASS` line: held and
unbacked at its start, the goal, what it freed, the bytes filled since
the pass before, its wait for pins, and the evictor's run delay
(`schedstat`). Every whole file adopted is an `ADOPT` line and every
envelope given to a view a `BACKED` line, each with the evictor's tid so
that a store's own lines are read apart. Each adoption site prints a
`SITE` line, the room it saw and the thread. And where the evictor's wait
for pins passes 30, 60, 120 ms, ... it prints a `WAIT<ms>` line. That line
names the holds and reader slots behind the pass's era by the thread that
took them, with each such thread's state, `wchan`, `schedstat` and kernel
stack from `/proc/self/task/<tid>`.

**Reproduced on the head.** Beside four busy loops:
`SUPDB_PROBE_PASS=1 $B --exact the_compact_form_is_built_and_read_within_a_cache_the_store_does_not_fit --nocapture`
failed 5 of 12 runs with the first version of the probe (no `WAIT`
lines). The failures read held 10,863,428, 16,572,780, 10,586,580,
10,860,904 and 18,933,668 bytes against a budget of 2,097,152, all at the
builds' assertion (`tests/cipher.rs:1823`). Each had a `longest_wait_us`
of 123,016 to 402,187, where the record before had passes waiting 0 µs.

**The shape, by the failing store's own lines.** In each failure one pass
begins at about 2.1 MB held and waits 123 to 167 ms for pins (`wait_us
166654`, `wait_us 123134`). Through that wait `supdb-maint` adopts a
merge's outputs one after another through `page_of`: `pcs-…` pieces of
0.5 to 1.6 MB, each with its `ord-…` index. Each is `BACKED` 1 to 17 ms
later. The next pass starts at 9.8 to 10.0 MB held, of which only 1.5 MB
is unbacked, and gives back its goal in under 2 ms. So by the time the
evictor could act, the bytes were backed: the coordinator's give-back at
`Paged::back` is marked only at the evictor's next pass, which is behind
the same wait, and could not have lowered either peak.

**Who the pass waits for.** Over 8 busy runs (one failed), every `WAIT30`
line named one hold, by a `supdb-zbuild` thread, and no reader slot. The
next probe sampled that thread at 30, 60 and 120 ms of one wait: state `R`
each time, its kernel stack `irqentry_exit_to_user_mode` (preempted in user
mode), and its `schedstat` run time unchanged across the three samples
(e.g. `1114605` ns, then the same). The form builder is runnable and off
its core with its hold standing. It is off its core because the store
puts it there: the builder's thread enters the idle scheduling class at
its start (`idle_cpu_priority`, `SCHED_IDLE`, `src/db.rs`), which the
kernel runs only when nothing else wants the core. Under a cipher the
build reads its segment through the cache under a `pager::Hold` from its
first read to its last, resting at each page it writes, and a rest
re-pins at once, so the hold stands for the whole build. The evictor
gives nothing back past a standing hold (CLAUDE.md, "Under a cipher, pins
hold the cache"). So this is a priority inversion: the evictor, in the
normal class, waits on an idle-class thread, and the segment work fills
the cache meanwhile.

**The class's price, by itself.** A thread in `SCHED_IDLE` pinned to one
core beside one normal-class spinner on that core, timing its own loop
for 3 s: its longest gap was 1.37 s, and 3.5 s of gaps over 2 ms in all.
Alone on the core: longest gap 3 ms (`idle.py`, below).

**Quiet, for the record.** At `1701c3f`, the test alone and quiet: 166
`page_of` adoptions, 76 of them with no room under the budget, all by
`supdb-maint`. 410 `settled` adoptions, none past the budget. Peak held
after an adoption 4,069,104. The adoptions past the budget are the
segment work's opens of files still in their writers' memory files; the
evictor gives them back at its next pass once they are backed.

### The fix (`c1d93ba`)

Under a cipher the form builder stays in the normal scheduling class. At
the builder's spawn the idle class is entered only for a segment a plain
store opens (`zfile::SegSrc::File`). A segment the cipher keeps
(`SegSrc::Kept`) is read through the cache, and its builder stays in the
normal class. A plain store's builder enters the idle class as before.
`supdb-zwarm`, the other idle-class thread, takes no hold.

Lifting the class while the evictor waits (inheritance by hand) was
read and set aside. Linux lets a thread leave `SCHED_IDLE` only where
`RLIMIT_NICE` allows nice 0, which its default of 0 does not, or with
`CAP_SYS_NICE`. A store run by an ordinary user would get `EPERM` from
the evictor's `sched_setscheduler`, and the inversion would stand.

Under debug assertions, `Hold::pin`, at a hold's taking and at every
rest, asserts that its thread is not in the idle class
(`idle_class_holds_nothing`, `src/db/pager.rs`). The unit test
`db::pager::tests::a_thread_of_the_idle_class_holds_nothing_of_the_cache`
holds the check to firing, for a hold taken in the class and for a
thread that enters the class under its hold and rests, and holds that a
normal-class thread holds and rests as before.

**A store in the clear.** The builder's spawned closure now tests the
segment's kind once a build, before it calls `idle_cpu_priority`. No read
path and no form changes. For the coordinator's cost count, the function
expected to move is the `supdb-zbuild` closure of the segment work's
build start (`Maint`'s, around `src/db.rs:59600`), by one compare and a
branch, once a build. No probe op builds a form file, so no probe total
should move.

### Forced, mutants, and the busy runs

- **Mutant, the fix taken out** (`idle_cpu_priority()` for every builder,
  on `c1d93ba`): the test failed every run, quiet, at
  `the store's partitions have 0 form files`, each builder having panicked
  at its first hold with `a thread of the idle scheduling class holds the
  cache`. That is the cause made red without load: every build under a
  cipher meets it.
- **Mutant, the check taken out** (`idle_class_holds_nothing()` gone from
  `Hold::pin`): the unit test fails (`a thread of the idle class stood a
  hold`).
- **The busy runs, after:** at `c1d93ba`, beside four busy loops,
  `$B --exact the_compact_form_is_built_and_read_within_a_cache_the_store_does_not_fit`
  passed 12 of 12 (5 of 12 failed before, same load and command).
- **Not forced by a seam.** The symptom's phase was not made to fail every
  time. Two external attempts did not do it: the binary and one spinner
  pinned to CPU 0 failed 1 of 3, and every `supdb-zbuild` thread moved
  onto a spinner's core as it appeared (`pinbuild.py`) failed 0 of 4
  with no wait over 30 ms. A builder starved from its birth holds nothing
  yet, and the phase needs a builder preempted under its hold while the
  segment work lands a merge. The cause stands on the samples above and
  the kernel's documented class semantics. The check makes the cause's
  precondition red deterministically.

### The other way, tried first (CLAUDE.md: a feature switched off under a mode)

The coordinator asked that the idle class be kept and the part the cipher
breaks be given another way before the class is given up under a cipher.
Two ways were read; the second was built and run.

1. **The idle class only between holds.** Linux lets a thread enter
   `SCHED_IDLE` but not leave it without `CAP_SYS_NICE` or an
   `RLIMIT_NICE` of 20, which the default of 0 is not (a thread may raise
   its priority only within `RLIMIT_NICE`, and the idle class counts as
   nice 20). So a builder can enter the class once, at a point after which
   it never holds again, which is after its last read. The build's reads
   and its encoding interleave page by page under the hold (`Held`, a
   rest at each page written), so that point is the end of the build. Not
   worth a change.
2. **The evictor goes on without an idle-class hold.** Sound only if the
   evictor knows which views the hold can be lent from. Built in a
   worktree (`flakes/cipher-scoped-hold.diff`, at `9c7f144`, not
   committed). `Pager::hold_over` takes a hold scoped to the views its
   thread reads: the segment, and the form file as the stride walk maps
   it (`Hold::scope`). A `Weak` of each view keeps its allocation, so the
   views are known by identity (CLAUDE.md, a cache keyed by identity).
   Once a pass has waited its longest nap (2 ms), it goes on without the
   scoped holds behind it: it keeps their views' marked units and gives
   back the rest (`excused`, counted). An idle-class thread may stand only
   a scoped hold, and a read outside the scope panics under debug
   assertions. Its unit test,
   `a_pass_goes_on_without_a_scoped_hold_and_keeps_its_scope`, passed 5 of
   5, and each of three mutants failed it: a pass that never goes on
   ("the other file was kept", `excused: 0`), one that goes on and frees
   the scope too ("a unit of the scope went"), and the scope check taken
   out ("a read outside the hold's scope went on"). The whole
   `tests/cipher.rs` binary passed on it, with no read outside a scope.

   **It does not hold the bound.** Beside four busy loops the compact-form
   test failed 2 of 12. The `excused` count showed the mechanism firing (1
   to 35 a run), and the longest wait fell to about 5 ms. The next probe
   named the next wait. A `BUSYWAIT` line in `Paged::mark` showed the
   evictor spinning up to 111 ms on a chunk that `supdb-zbuild` had set
   `BUSY` (mid-decrypt) and was starved holding: the mark waits for a
   fill that began before it. A mark that passes over such a unit,
   leaving it live and its marked chunks dying as `unmark` does, removed
   those lines. Then with every probe off the test still failed **5 of
   24**, as often as the head did before any fix, against 12 of 12 green
   for `c1d93ba`. The failures that were probed showed the evictor making
   no pass for 330 to 421 ms with no run delay and no wait for pins. That
   stall was not named. A builder in the idle class can be preempted
   holding anything the evictor also needs: its own chunk's fill state,
   the cache's list of views (its adoptions push to it), the holds list,
   the wake mutex its fills nudge through (a probe found no wait on that
   one), and, with the probe on, stderr's lock. Each wait that was taken
   away exposed the next. So the class is given up under a cipher, as
   `c1d93ba` does, for the reason the debug check states: a thread the
   kernel runs only when nothing else wants its core cannot share the
   cache with the thread that gives it back.

### The price, in the suite's shape

Two binaries alternated in one sitting, at `1701c3f` (base) and `9c7f144`
(head, `c1d93ba`'s change and a test). Each run is `bench ab --arms
supdb,supdb-cipher --size 1000000 --reps 2`, with nothing else on the
machine. Sitting 1 ran in ABBA order (base first), six runs of each
binary; sitting 2 reversed it (head first). `supdb` is the control: its
code is the same in both binaries. The table is `supdb-cipher`'s median
rate head over base, with the control's beside it. The commands, from a
checkout with both binaries built (`cd bench && cargo build --release
--bin bench` at `1701c3f`, copied to `bench-base`, and at `9c7f144`, copied
to `bench-head`; `bench stamp` names each one's commit):

```
# sitting 1; sitting 2 is the same with the order
# "head base base head head base base head head base base head" and prefix s2
i=0; for b in base head head base base head head base base head head base; do
  i=$((i+1)); rm -rf "$TMPDIR"/supdb-*
  ./bench-$b ab --arms supdb,supdb-cipher --size 1000000 --reps 2 > s1-$i-$b.out 2> s1-$i-$b.err
done
python3 release/findings/cipher-bound/pairread.py s1
```

Form builds ran in both
binaries (`convert_build_us` counted). The `enc` arms were not run: the
encrypted comparators need a second build with OpenSSL
(`deps.sh openssl`), and the change reaches no comparator.

| cell | sitting 1: cipher (control) | sitting 2: cipher (control) |
|---|---|---|
| load | 0.962 (0.952) | 0.959 (0.937) |
| load-shuffled | 0.985 (1.001) | 0.973 (1.025) |
| read | 0.883 (0.958) | 1.190 (1.074) |
| read, 3 threads | 0.998 (1.299) | 0.998 (0.894) |
| scan | 0.833 (1.073) | 1.120 (0.984) |
| scan, 3 threads | 0.971 (0.981) | 0.900 (1.011) |
| scan-lag 10% | **0.818 (1.015)** | **0.822 (0.884)** |
| scan-lag 1% | 0.959 (1.078) | 0.901 (0.992) |
| scan-mixed, 2 threads | 0.980 (0.871) | 0.781 (1.030) |
| ycsb-A | 0.999 (1.084) | 0.928 (1.084) |
| ycsb-D | **0.917 (1.102)** | **0.918 (1.069)** |
| ycsb-E | **0.906 (1.004)** | **0.937 (1.040)** |
| ycsbs-E | 1.115 (1.080) | 1.118 (0.859) |

The reps are in `pairread.py`'s output, kept with the logs. **Reading.**
The control moved 0.86x to 1.30x between two binaries whose code it runs
is the same, so most cells are unresolved, and the read and the scan
change sign between sittings. Three cells lean slower in both sittings
and beyond their control: the scan after the 10% burst (0.82x and
0.82x), YCSB-D (0.92x in both, control 1.07x to 1.10x) and YCSB-E (0.91x
and 0.94x). These are the mixes that run beside form builds, and a
builder in the normal class takes their cores, which is what the idle
class was for. So the change likely costs the cipher arm up to a tenth
to a sixth on those cells. Each cell is inside the spread the control
shows elsewhere in the table, so this is not resolved.

**Not done, and why: the coordinator's direction.** `peak_backed`, the
give-back at `back()` and the doc's bound were not written. On the head
the overshoot is the evictor's wait on an idle-class builder, and a
give-back marked at `back()` waits for the same pass. With the inversion
fixed the test is green beside load with `peak` as it is, so a bound on
backed bytes has no failing test to answer to here. The record of
`page_of`'s unchecked adoption (above) stands as a design note for the
coordinator.

## Item 2: the wide builders' bound was the line itself

### Reproduced

At `1701c3f` with `cipher-idle-probe.diff`, the whole binary beside four
busy loops (`SUPDB_PROBE_PASS=1 $B`), 6 runs: run 5 failed item 1, and run
6 failed this test, `the cache held 6343484 bytes of a budget of 2097152`
(`adopted_bytes: 0`, `longest_wait_us: 9162`, `breaths: 1`, `evictor_tid:
3671`).

### The shape, by that store's `PASS` lines (`tid 3671`)

Two passes 124 ms apart, at 30,661.9 ms and 30,786.0 ms. The evictor's
run delay grew by 6.54 ms between them, so it was not off its core for
the gap. It was under its budget, with nothing to give back, until the
burst. The pass at 30,786.0 ms found 5,596,084 held, 5,054,616 filled
since the pass before, and waited 5,080 µs for pins. So once the burst
crossed the budget, the evictor waited 6.5 ms to run and 5 ms for pins.
The builds filled at about half a megabyte a millisecond meanwhile. The
peak was 6,343,484.

**The line.** The store's own work waits where the cache holds more than
its budget and four units, 2,097,152 + 4 × 1,044,480 = 6,275,072
(`Pager::set_budget`, `crowded`). The test's bound was the budget and
four mebibytes, 6,291,456: the line and 16,384 bytes. A builder looks at
the line at each rest between two blocks (`Reader::build_rest_unless`)
and reads its next block where the cache is under it, so by design the
cache passes the line by the block in flight. The peak above is 68,412
past the line.

**Probe** `flakes/cipher-rest-probe.diff`, at `1701c3f`, behind
`SUPDB_PROBE_PASS=1`. It counts the plaintext each thread fills, the most
one thread fills from one builder's rest to the next, and the breaths
that end with the cache still crowded, each started again at
`restart_cipher_peak`. The test prints them beside its peak. With
`SUPDB_PROBE_HOLD_EVICTOR=1`, the evictor, once the burst passes the
budget, makes no pass until a builder's breath begins, or until what it
could give back is two units past the line.

Quiet, 2 runs: one filler, `supdb-upkeep` (25.5 MB), the most from one
rest to the next 155,040 bytes (38 chunks), no breath ran out, peaks
2,407,960 and 2,403,880.

### Forced

`SUPDB_PROBE_PASS=1 SUPDB_PROBE_HOLD_EVICTOR=1 $B --exact the_builders_rest_at_every_block_of_a_store_of_wide_values --nocapture`

- At `1701c3f` (the test as it was): **failed 6 of 6**, peaks 6,375,792
  and 6,323,084, 48 to 100 KB past the line. One breath each, none ran
  out.
- At `9c7f144` (the bound restated): **passed 6 of 6**, peaks 6,323,084
  and 6,395,764.
- **Mutant** on `9c7f144`, a builder that never waits at its rest
  (`build_rest_unless` returns false where the cache is crowded): failed
  3 of 3 under the forced phase, peaks 8,516,724 to 8,639,124. Quiet, the
  mutant passes, since the evictor keeps up. The forced phase is what
  reads the rest.

### The fix (`9c7f144`), in the test

The bound is the line and one unit: `cache + crowded_past(cache) +
cache_unit()`, named from the cache's own quantities (a unit of 256
chunks of 4,080 bytes per four-kilobyte page, `pager::unit_chunks`; four
units or a sixteenth of the budget, `Pager::set_budget`). The fixture
asserts its premise: a block, as the store's bytes over its blocks say, is
under a quarter of a unit. A builder that rests only every sixty-four
blocks, the shape the test is for, reads eight units past the line, which
the mutant above shows is caught. The other two users of the helper keep
their bounds.

**Busy, after:** the whole binary at `9c7f144` beside four busy loops
(`$B`), **10 of 10 green** (34 tests each).

**Left as stated, not fixed:** a breath ends after 20 ms whether or not
the cache came back (`Pager::breathe_unless`). Each breath that runs out
lets a builder read one more block past the line. The unit holds about
six such blocks of this store. A run whose evictor is kept off its core
past several breaths would pass the bound, and the probe's
`breaths_out` count is how such a run would be read.

## Tools

- `flakes/cipher-idle-probe.diff`: item 1's probe, above.
- `flakes/cipher-rest-probe.diff`: item 2's probe and forcing switch.
- `flakes/cipher-scoped-hold.diff`: the scoped hold, the other way that
  was tried, at `9c7f144`.
- `cipher-bound/pairread.py PREFIX`: the pricing table from a sitting's
  `bench ab` outputs (`PREFIX-<n>-<base|head>.out`).
- `cipher-bound/idle.py`: a `SCHED_IDLE` thread's longest gap beside a spinner on its
  core:

  ```
  taskset -c 3 sh -c 'while :; do :; done' & python3 idle.py; kill %1
  ```

  where `idle.py` pins itself to CPU 3, enters `SCHED_IDLE`, and records
  the gaps over 2 ms in its own loop for 3 s.
- `cipher-bound/pinbuild.py PID supdb-zbuild 3`: moves each thread of that name onto
  CPU 3 as it appears (the attempt that did not force the phase).

## Gate

`sh scripts/check.sh <group>` with a `TMPDIR` of its own, each verdict its
script's last line. On `9c7f144`, all green but one: `build`, `test`,
`stride`, `onefile`, `wasm`, `bench` and `lists`. `lint` was red, because
clippy builds `--release`, where the idle-class test is compiled out with
the debug assertions it tests, so its helper `set_policy` was dead code.
That helper now carries the same `cfg`, and on that commit `lint` is green
and the pager's unit tests pass under `checked`, where the attribute
changes nothing. The fuzz past the gate's ranges is in the next section.
`sh scripts/cost.sh` was not run (the coordinator counts).

## Fuzz past the gate's ranges

At `0312a88`, `TMPDIR` of its own, each
`ZFUZZ_FROM=24 ZFUZZ_TO=1024 cargo test --profile checked --test fuzz fuzz_range -- --exact`:

- `ZFUZZ_CIPHER=1`: ok, 299 s.
- `ZFUZZ_CIPHER=1 ZFUZZ_ZPAGES=1`: ok, 294 s. Form files are built under
  the cipher here, and the range itself fails where no read went through a
  form file (`zreads > 0`), so the builder's holds, and the idle-class
  check at each, were exercised.
- `ZFUZZ_ONEFILE=1`: ok, 201 s.
