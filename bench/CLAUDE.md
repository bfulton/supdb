# Working in the suite

This directory is the benchmark suite for the engine in the directory
above, a cargo workspace of its own so the engine's builds never pay for
the comparators. `DESIGN.md` is the specification: read it first. This file
is the rules for working on the suite, beside the repository's in
`../CLAUDE.md`.

The incident behind each rule, with its commands and figures, is in this
file as it stood at `3055d09a`. A pointer elsewhere of the form
(`bench/CLAUDE.md`, *entry*) names an entry there.

## What the suite is

A time series. `bench run` measures every arm over a ladder of store sizes
and writes one row under `runs/<scale>/`. A row holds raw per-rep samples
and the machine fields as read, and nothing derived: medians, error bars
and the machine class are computed when `runs/` is read. A regression is a
row whose error bars lie entirely on the worse side of the last ten rows'
in the same class. There are no claims and no expected states.

## Comparing

- The arms are interleaved in one process, round-robin within a rep, and
  each rep runs them in an order of its own (`run::rep_order`): an order
  that repeats makes a pass's predecessor a constant of its arm.
- The only comparison is within a row. Across rows a quantity is compared
  only to its own history in its own class. A ratio to a comparator is no
  steadier than the rate, and does not stand in for it.
- Never two timing benchmarks at once, an agent's included, and nothing
  reads large files beside one.
- Two engine revisions are two binaries alternated in one sitting, several
  rounds each, and no result until a second sitting, the order flipped, says
  the same. A deterministic quantity (device bytes per byte, bytes on disk)
  says why; the second sitting says whether.
- A pairing's control is the cells its option cannot reach. They are read
  first, and an effect no larger than their lean is unresolved however many
  pairs agree. A control is one code in both arms, checked before it is
  called one.
- A pairing holds fixed everything but what it judges, the harness above
  all: the base is the head's suite over the base's engine.
- A pass or phase only one side runs is a difference before every phase
  after it. What a pairing runs is what both sides can run.
- A difference between a row and a pairing of the same two arms is the
  harness's until the row's shape is reproduced in the pairing.
- A cell lost in both arms of a pairing is the sitting's. The baseline's
  binary is run again in the sitting at hand before a commit is suspected.
- A cell whose reps stand apart has no median until the count that separates
  them is found.

## The gate

- A verdict needs a full window of ten prior rows. Below it the gate says
  "not judged", with an exit of its own.
- A row's controls are read first: the comparators, whose code no engine
  change touches, and the floors. A row whose comparators moved is about the
  machine and adjudicates no change.
- A row from a disturbed machine (its floors dip, its comparators stand) is
  not banked. A row from the machine the fleet now is, is banked.
- A move that lands with a change of machine class is gated by nobody: a
  deterministic quantity flagged against a short window is read across every
  class first.
- A bound has two sides. A value implausibly good is flagged, not passed.
- Nothing typed: a threshold in code stands in for a measured quantity, and
  that quantity is found instead. The window of ten is the one parameter.
- The first row after a workload's definition changes is a definition step.
  It fails on what the step moved and is banked on its controls.
- A red that names other cells each time is the instrument's until one cell
  repeats.

## Arms and guarantees

- A group is matched on every axis a user could mean: what a machine's crash
  may take, what a process's may, checksums, scans, reopening. Each axis is
  held by a workload that tests it, and `Features` reports it from the
  options the arm was opened with.
- What an arm cannot have is excused by name in `engines::ALLOWED_GAPS`,
  never by dropping the axis. What it has a setting for is set.
- A change to a comparator's version, its options or its build flags
  dispatches `comparators.yml` by hand on its branch, and a failure is read
  over several runs: the check reads each side once, minutes apart, and
  nothing else runs it.
- A policy field that follows the engine is an `Option` resolved through
  `supdb::Options::default()`. A default stated twice is two defaults
  (`scripts/policy_defaults.py`).
- An arm new to a roster is run in it before it is believed to fit, and its
  memory is sized from what its process measures to hold.
- A comparator is built as its own build builds it on the host, on the
  interface its authors ship, and its sync is read in each platform's
  syscalls (`scripts/rocksdb_platform.py`). Where a wrapper adds work or
  takes a guarantee away, the arm goes under it.
- Every engine is compiled to one set of rules, `.cargo/config.toml`'s, read
  per target off what each compiler was handed. `build.rs` refuses a build
  the file did not reach.
- A comparator that fails the suite's shape is measured where it runs and
  said to stop where it stops, never reshaped until it passes. Its test reads
  back and compares every value it wrote, under threads.
- A tool that stands beside an arm as its yardstick is read against the
  harness's loop line by line. A comparator's own benchmark is read before
  its rate is believed.
- An arm's drop closes everything its open made. A store removed and still
  readable is the sign that it did not.
- `open` hands each arm's construction to a call it does not inline: a match
  that builds large values is sized by all of its arms.

## Workloads and timing

- A workload does with an answer what its caller would. Every read and scan
  copies each value into its thread's buffer (`consume`).
- What the harness adds to an operation is counted in instructions, per arm,
  and held to the arm that pays least.
- Each thread times itself from its release to its finish. Every thread runs
  the whole pass, and the top count is one fewer than the cores
  (`run::thread_counts`). A pass as short as a thread hand-off is a floor.
- What one pass leaves is a variable of the pass after it: freed memory is
  returned after every store a pass drops, the page pool is primed before
  each store opens (`run::prime_fresh_pool`), and the store is read through
  before each family of mixes (`run::rewarm`), since a pass an arm cannot
  run makes the next one another machine for that arm.
- A step that brings every arm to one state is placed by a rule stated
  before the cells are read, never by which arm a cell favours.
- A cell whose premise is a state is held to a count of that state in each
  pass. A comment about the store's shape is a claim the counters check.
- A control reads the axis the measurement moves on, where, when and at the
  footprint the measurement has, and holds what it touched.
- A synthetic input is held to the statistic the code under test is priced
  by, not to looking random.
- A probe of a read that misses is serial by a data dependency.
- A mix that writes is read with its first commit apart
  (`SUPDB_MIX_KINDS`), since that commit's sync flushes what the passes
  before it wrote.
- A quantity named for a counter is read from that counter. The device's
  counter is the machine's: the filesystem is synced on both sides of the
  window, outside the clock.
- A cell an arm cannot have is no sample, never a NaN (`Samples::push`).

## Under a bound

- The bound is the pass's. Each pass's process joins a group of its own
  before it runs anything, the run's process is in none, and the charge and
  the room above it are recorded at the start (`bound-start`).
- A bound made inside another group's is two bounds: `scripts/room.sh` drops
  the page cache before a bounded sitting and reads the binary back.
- A pass the bound killed is a cell of the row, named by the phase it fell
  after. Such a row goes under `runs/killed/`, and the gate fails a row on
  any kill, a retaken one included.
- A count is the engine's and a rate is the device's. `scripts/zram.sh` is
  for counts alone, and `run` refuses stores in memory (`tmpfs`, a RAM-backed
  device).
- A bounded `run` at one small rung is the smoke before a roster of hours.

## Long runs

- A run writes a ledger as it goes and is taken up from its last whole rep
  (`bench run --resume DIR`, `RESUME=1 scripts/pair.sh`). It is resumed by
  exactly what started it: nothing a run in flight reads, its binary or its
  scripts, is edited until it has banked.
- A row's provenance is fixed at the build. A binary stamped dirty is refused
  at the start (`bench stamp`).
- A container may be restarted under a long run. It is detached with `nohup`
  and waited on, and planned as sittings of under two hours.

## Checks

- `scripts/check.sh` is the one definition, which the engine's calls by
  group. Tests run under `checked`; only what a measurement times is built
  `release`.
- A script's verdict is its own exit, never a pipe's, and a red input goes
  through the job once to see it fail.
- `scripts/workflows.sh`, in `lint`, parses every `run:` block and holds
  runners to an image by name and cache steps to directories that exist.
- `scripts/libclang.sh` and `scripts/faster.sh` ready a host for RocksDB and
  FASTER. FASTER's arm exists on Linux x86-64 alone.
- Cargo warns on every build here that it ignores the engine's profile. The
  repetition in `Cargo.toml` is what keeps the measured engine the shipped
  one.
- A change to a comparator's version, options or build flags dispatches
  `comparators.yml` by hand on its branch: nothing else runs it, and it reads
  each side once, so a failure is read over several runs.

## Rows and figures

- The figures in `docs/figures/` are drawn from `runs/` by
  `scripts/figures.sh`, and `--check` draws them again and fails on a
  difference. The renderer is a function of the rows alone, the same on a
  host that builds fewer arms (`engines::drawn_order`).
- `main.yml`'s `perf-record` job measures each merge, and the next request's
  first commit takes its rows in (`scripts/hosted_rows.py`), each read by
  `bench gate`. A row that is not history is named in `runs/left-out.txt`
  with why.
- A runner's label is not a class, and no default changes on a hosted number
  alone. A hosted row is never read against one of another class.
