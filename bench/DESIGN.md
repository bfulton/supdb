# The benchmark suite

One question: how fast is supdb against what people would use instead, on the
workloads that matter, on the machines people actually run, and is that getting
better or worse.

The suite is a time series of measurements. There are no claims, no expected
states, and no thresholds anyone typed. A run appends a row; a regression is a
row outside the error bars its neighbours drew.

## Workloads

The workloads below, plus four floors. Each yields one or more quantities.

| workload | shape | quantities |
|---|---|---|
| `load` | n keys in key order, 100-byte values, a commit per batch under the arm's guarantee | ops/s, device bytes written per byte stored, bytes on disk per byte stored |
| `load-shuffled` | the same keys in shuffled order | ops/s |
| `read` | uniform point reads over the loaded set, on one thread and again on each of the class's reader-thread counts: two, doubling, one fewer than its cores | reads/s, p99 µs; reads/s per thread count |
| `scan` | `size/100` scans of 100 entries, from uniform random starts, on one thread; `size` scans a thread again on each of the class's reader-thread counts | entries/s; entries/s per thread count |
| `ycsb` | core A–F on the loaded store, a Zipfian over the key space itself (the hot keys the lowest, contiguous) and D's reads uniform, a sixth of the keys in operations per mix | ops/s per mix |
| `scan-mixed` | the threaded `scan` passes again on the store the six mixes leave | entries/s per thread count |
| `ycsbs` | core A–F again, on the store `scan-mixed` leaves, with YCSB's own key distributions: its scrambled Zipfian for A, B, C, E and F, and the latest distribution for D | ops/s per mix |
| `threads` | `threads-A`, `threads-A-uniform`, `threads-RMW` and `threads-RMW-uniform`, on a store of their own, loaded in key order: point reads and updates from several threads at once, half reads and half updates (`A`) or every operation a read-modify-write (`RMW`), under YCSB's scrambled Zipfian or uniform keys. A read-modify-write is atomic where the engine has one: FASTER's `Rmw`, and supdb's, a handle's `Reader::rmw` or, with one writer, a read through the thread's handle and a put through the writer, each thread's puts made a hundred at a time in one hold of the writer and a put whose key another thread wrote since the read made over the writer's own read in that hold, the handle reading the writer's staged puts; elsewhere it is a get and a put, which another thread's update between them is lost to; on one thread and then on each of the class's reader-thread counts, a store's worth of operations a thread, each thread's updates committed a hundred at a time. In a row in core for the arms of the guarantee FASTER's is, whose comparator's own benchmark they are; `--passes mixes-threaded` runs them for every arm, a row of which is written under `runs/passes/` | ops/s per thread count |
| `scan-lag` | on the store the shuffled load leaves, the keys updated in slices to 0, 1, 10 and 100% of the store, each slice a burst of batches followed by the `scan` workload's scans with nothing merged between | entries/s of each point's scans; updates/s of each point's burst |
| `recover` | a fresh store given the `load` workload's batches by a process of its own, each committed under the arm's guarantee with no sync behind the last, and one batch more staged and never committed; the process killed there, and the store it left opened in the run's process | open ms, first read µs; for a buffered arm, acknowledged batches not recovered |
| `recover-shuffled` | the same after the `load-shuffled` workload's batches | the same |
| `wal-floor` | framed 1,000-record batches appended to one file, one `fdatasync` each, no engine | ops/s |
| `scan-floor` | one `mmap` sequential walk of a file the top rung's size (capped at 4 GiB), no engine | bytes/s |
| `mem-floor` | one dependent load at a time around a permutation of a 64 MiB buffer's cache lines, no engine | chases/s |
| `page-floor` | one first touch per page of a fresh anonymous mapping of a thousand pages, the mapping held to the row's end; sampled with the other floors and again after every rep of every rung, no engine: the price of a page inside the pool every store is primed with (below) | pages/s |
| `seek-floor` | bounded rows only: 1,024 reads of one page at page-aligned uniform offsets of the scan floor's file, its pages dropped from the cache first (`posix_fadvise(DONTNEED)`) and the kernel's readahead asked off (`RANDOM`), each read timed on its own; sampled with the other floors and after every rep of every rung, no engine: the device's random read, which every out-of-core point read costs before an engine adds anything | p50 µs, p99 µs |
| `seek-floor-again` | the same offsets after a second drop | p50 µs, p99 µs |

A read or a scan consumes what it returns: every value is copied out, into
the reading thread's own buffer, on every arm, in the workloads above and in
the mixes. A caller gets a value to use it, and a read that only measured the
length of what it was lent priced the lookup and nothing after it.

The keys are a stated parameter, as their distribution is, and a row is of
one shape of them (`bench run --keys`, `bench ab --keys`,
`workload::KeyShape`):

- `numbered`, the default, and the shape of every row from before it was a
  parameter: sixteen decimal digits of the key's index, db_bench's keys. The
  keys of a store are a dense run of numbers, and the next key is the next
  number.
- `ids`: sixteen lowercase hex digits of a 64-bit id, what an application's
  own identifiers look like to a store. The loaded keys' ids are spread as
  that many independent uniform draws are -- how many fall in any stretch of
  the space varies as draws' counts do, which a test holds (`workload::Ids`)
  -- no key is the successor of another, and a key's bytes give a compressor
  nothing. The ids ascend with the key's index, so a load in key order is
  still one, a scan still starts at a drawn key and the unscrambled
  Zipfian's hot keys are still the lowest and contiguous; a key inserted
  after the load is a uniform draw of the whole space and falls anywhere
  among the loaded keys, never above them, so an insert is never an append.

The workloads, the sizes and the quantities are the same over either. What
differs is what an engine can make of a key, which is part of what is
measured: a partition whose keys are a run of numbers can have its values
read by arithmetic on the key, and one of random ids cannot. So the two
shapes are two series: a row of ids carries its shape (`Row::keys`; a row
of numbered keys says nothing of them, so the rows before the field read as
they did), its class ends in `/kids`, the gate holds it to rows of ids of
its machine and bound alone, and the figures draw it under its own class,
the `latest` copy staying the numbered keys' newest.
`KEYS=ids sh scripts/check.sh quick` takes the quick row of ids.

Every workload runs at a ladder of store sizes, not one: keys at 1, 3, 10,
30 ... × 10⁴ up to the scale's cap. A number is a point on a curve, and the
curve is what shows where an engine's behaviour changes — most importantly
the knee where the store crosses the machine's memory. A geometric ladder
costs about 1.5× its largest rung, so the curve is nearly free.

`--bottom` starts the ladder above 10 000. The low rungs are cheap next to
the top one but not free, and when the question is at the top they are hours
spent re-answering what is already answered: on a 16 GiB M2 the rungs below
ten million keys took 7h17m of a run whose next rung alone needed about a
day. A row records the size of every measurement, so a bottom-limited run
contributes the points it took and claims nothing about the ones it skipped
— it is points rather than a curve, and the gate keys on size, so those
points still land in the series beside every other run's.

The floors are per-machine constants, not per-engine and not per-size. They
are what "as fast as possible" means on that host; an engine's distance from
them is the headroom left, and they are the gate's control over the host
(below). Four, because a host moves in four ways this suite feels: the
device's sync rate, the mapped sequential read, the latency of a load
that nothing can predict, which is the shape of every table, index and
chain the engine walks and the one the sequential floors cannot see, and
the price of a page nobody has touched since it was freed, which every
load's tables and every written file's page cache pay and which the
other three cannot see either: about a microsecond where the guest still
backs the page, five to fifteen where its host has to. That last one
moves within a row, with what was freed before each pass and how long
ago, so it is sampled after every rep of every rung as well as at the
start, and its mappings are kept to the row's end, since pages freed are
cheap again for the pass that follows.

That price is paid before the measurement, not inside it. Before every
store a pass opens, the runner touches and frees a fresh anonymous
mapping of 512 bytes a key of the rung, between 16 and 512 MB, so the
load that follows draws its tables and its files' page cache from pages
the guest still backs: the largest footprint a load on the quick ladder
takes is about 340 bytes a key, RocksDB's memtable and files or the
supdb arms' shuffled load at the top rung, and a load at the full scale
is gigabytes, which no prime covers. Without it, which arm ran before
which decided how large a pool each load met, and two rows read every
arm's load at the top rung at a third to a half of the rows before with
every control in band. The pages stay fresh to the allocator, zeroed on
the load's first touch as before; only the host's part of the price
moves to the prime, whose microseconds a page the pass line prints and
`ab` pairs, and the page floor reads the price inside the primed pool,
which is the price the loads then pay. The scan floor's file fits in memory at `quick`
and is served from the page cache after its first walk, which is also what a
store that fits in memory sees; at `full` neither fits.

A pass an arm skips leaves the next pass a different machine for that
arm. FASTER has no ordered scan and runs neither scan pass, nor E, nor
`scan-mixed`, nor the lag sweep's scans, so its first mix follows its
threaded reads where every other arm's follows its threaded scans, its
scrambled family follows its D where theirs follows `scan-mixed`, and
its lag bursts follow its own bursts where theirs follow their scans.
Three threads scanning a store a hundred times over push out of the
last-level cache what scans never read, a point read's slot table among
it, and the C after them waited on memory where FASTER's C found its
index in the cache. So before each mix family the runner reads every
arm's store through, outside the clock (`run::rewarm`): the read pass's
count of point reads, each of a key drawn uniformly over the loaded set,
the bytes held to a value of the suite's size each, as the threaded
reads' are. Every arm's mixes then begin on a store a read pass has just
been through, the state the arm with no scans always began them in, and
reached by the arm's own reads, so no replacement policy of the cache
can keep it from a scanning arm; a sweep of a buffer twice the
last-level cache, the first form of the step, read once a line at a
time, did not displace what the reads before had reused, and the C after
the threaded scans waited on its slot table as before.

The rule that places the step: it brings every arm to the state the arm
that skips the pass already begins the phase in, and changes nothing about
how that arm is measured, so the skipping arm's own cells are its count.
Priced by alternated runs with and without it at a hundred thousand keys,
both orders, four rounds, eight pairs, the read-through asked at every
place where a predecessor differs (`SUPDB_REWARM=none` against
`SUPDB_REWARM=mixes,scrambled,lag`, `bench ab --arms
supdb-heldnoframes,faster --size 100000 --reps 30`, at `cdf0f3c`), with
the cells before the first read-through as the control. FASTER's control
read 0.94-1.13x of itself, and every one of its mixes in both families
0.84-1.19x, its C 0.84-1.11x and its scrambled C 0.93-1.16x around a
median of 1.01 and 1.04: inside the control, so the step leaves its mixes
as it measured them. Its lag bursts read 1.09-1.69x, faster in all eight
pairs: there the step would change what FASTER's bursts are, and by the
rule they are not read through. The scanning arm's bursts read the same
either way. The scanning arm's cells before it read 0.91-1.10x, and its
first C 1.18-1.36x, its scrambled C 1.22-1.48x and its B and scrambled B
1.00-1.22x with it, the rest of both families within its control. The
effect on C resolves at thirty reps a sitting and not at ten: at this
rung C is a pass of some 17 ms that reads two shapes by rep in both arms,
3.4-8.4 million a second, the host's two speeds, and four pairs at ten
reps read the scanning arm's C 0.98-1.11x of itself beside a control
leaning 0.90-0.97 (`SUPDB_REWARM=none` against `=mixes,scrambled`,
`bench ab --arms supdb-heldnoframes,faster --size 100000 --passes
load,read,read-threaded,scan,scan-threaded,mixes,scan-mixed,mixes-scrambled
--reps 10`, and `--pairs ycsb-C` for the reps), so a re-pricing at the
row's five reps reads nothing either way. The
threaded mixes run on a store every arm loads fresh right before them, and
are not read through; a pairing at three hundred thousand keys still read
the scanning arm's threaded cells a fifth higher with the scan passes left
out, so what the scans leave reaches those cells by something other than
the store's lines, and the step does not claim them.

A row carries point reads in two states, and names them apart. The warm
cell is C (`ycsb-C`, and `ycsbs-C` in the scrambled family): a store read
through by the arm's own reads before its family, the state FASTER's arm
always ran it in, and what a store a process is serving looks like. The
cold cell is `read-cold`: what a get costs when the machine's caches hold
none of the store, a process woken after other work, the question the
warm cell cannot answer. Every arm is brought to one state outside the
clock and then timed, last on the store the mixes leave (`run::cold_reads`):

- The store read through by the arm's own reads (`run::rewarm`), whatever
  ran before, so that the state is the cell's own: over a store just
  loaded, LMDB's first reads were the faults of its mapping's first
  touches, dearer than any cache.
- Thirty-two rounds of 256 gets (fewer where the store has fewer than
  sixty-four times as many keys, 156 at ten thousand) of keys no get of
  the attempt read before, each after the reading core's own caches are
  walked over by a buffer of twice its L2 (`run::flush_own_caches`), the
  last-level cache left as the phases before left it: the control, timed
  and never in the rate.
- Thirty-two rounds more of as many fresh keys, each after a churn of
  every core's caches by memory of no store's (`run::churn_caches`): the
  last-level cache's bytes in all as `Machine` reads them, split across a
  thread a core, each walking its share a line at a time, writing, twice.
  These are the cell. Where `Machine` reads no L3 the cell is left out, as
  the device's bytes are where no device can be read, and that is its
  definition there by a measured reason and not for want of a counter. On
  the hosted macOS runner (three cores, one L2 of 12 MiB for the cluster,
  no L3 named; CI runs 292 and 297 of `ci.yml`, at `8d91e36` and at a probe
  taken out after it, `f47f680`) churns of the L2 times one to sixty-four,
  12 to 768 MiB, held the premise in six tries of fourteen over stores of
  2.7 and 26 MB, with no trend in the size, and the cold reads read
  0.9-1.5x the control. The control there was as dear as a cold get,
  789-1,728 ns: its walk of twice the core's own L2 is already past the
  last cache the host names, so the two sides do not differ in what the
  premise sets apart, and no size of churn makes them.

The sizes are counts (`examples/cold_curve.rs`, the price of a get by its
place after a churn beside the same keys again, at `33d3a8c`). A store
does not stay cold for long under its own reads: over a round of 2,048
fresh keys at a hundred thousand, every arm's cold get fell from its first
128 gets to its last by a third to a half (the held arm 715 to 347 ns,
FASTER 486 to 233, LMDB 1,370 to 867, RocksDB 3,377 to 1,751) as its upper
levels and pages came back, and by three tenths to two fifths within the
first 512. So a round is the first 256 gets, and the cell is many rounds,
each churned outside the clock. The churn's size moved the cold gets less
than the host did between readings: a quarter of the cache a core walked
twice read the first 128 gets at 659, 430 and 1,229 ns for the held arm,
FASTER and LMDB, and the whole cache a core walked four times at 728, 763
and 1,482, at twelve milliseconds against 124. A walk read once over twice
the cache did not do it (the pass an arm skips, above), and the walk here
is twice over each line.

Where the churn did not take, the cell would be the warm one under another
name and nothing in a rate would say so, so the premise is held per arm and
per pass: the churned rounds read slower than the control's of the same
index by the sign test at the pairing's level (`run::SIGN_ALPHA`), 23 of 32
or more (`run::cold_premise_holds`). The two sides differ in what the
last-level cache holds and in nothing the core holds: without the walk of
the core's own caches the control, read first, had the lines the
read-through left in the core, and with no churn at all the cold rounds
after it read 7-13% slower and passed in four attempts of twenty. An
attempt that fails is taken again once, the whole of it in its order, and
a second failure refuses the pass with what both read: a control the
machine disturbs reads as dear as the cold rounds, the reading thread's own
CPU doubled across it with the engine's counts the same, once in some fifty
passes of the forms arm and once in some eight hundred of the others, where
a churn that took nothing fails both attempts; a retake of the control
alone, read after the cold rounds, read faster than they had and let a
liar through. Sixteen rounds took a second attempt in two passes of 88 at
ten thousand keys, where a cold round reads some 1.25x its control; thirty-
two read 27 to 32 of 32 in 194 passes of every arm there and of the forms
arm at a hundred thousand. The liar's test has a binary of its own
(`tests/cold.rs`), since a test beside it that churns makes its store
cold. The pass line prints both prices and who ran across each side
(`coldread`: the reading thread's wall, its own CPU, the other threads'
CPU and its preemptions). The cell runs in core alone: under a bound the
churn's buffer would be charged to the pass's group, and out of core a
first touch is the device's.

Priced as a definition step by alternated runs with and without it, two
sittings in opposite orders, the cells it cannot reach (every phase before
it) as the control (`bench ab --arms supdb-heldnoframes,faster` and
`--arms supdb,lmdb --size 100000 --reps 6 --passes
load,read,read-threaded,scan,scan-threaded,mixes,scan-mixed,mixes-scrambled,lag`
against the same with `read-cold`, and `--arms supdb-heldnoframes,faster
--reps 10 --passes load,lag` against `load,read-cold,lag`, at `4999261`):
the cells after it, the shuffled load and the lag sweep on the second
store, read 0.81-1.25x with it where the cells before it read 0.86-1.20x,
and FASTER's bursts with only the load and the sweep beside the cell
1.00-1.07x, its load 1.03x and 1.10x: it moves no other cell. That was
not so while the churn's buffers were the process's for its life: held,
they moved FASTER's bursts on the fresh store after the cell 1.11-1.37x
faster in both orders, the cells before it 1.00-1.10x, and given back at
the cell's end, as they are, 0.82-1.14x either way; why memory held
beside it moves that cell is not known, and a cell that gives back what it
made does not leave the question to the cells after it. It adds about half
a second to a pass at a hundred thousand keys: the read-through, the
buffer's pages faulted afresh, and thirty-two churns of twelve
milliseconds.

The cell's first figures, every arm of the roster against FASTER in both
orders (`pair.sh ARM faster SIZE --passes
load,read,read-threaded,scan,scan-threaded,mixes,scan-mixed,mixes-scrambled,read-cold
--reps 4`, at `4999261`), FASTER's rate over the arm's, the arm first and
then FASTER first: the held arm 1.11 and 1.13 at ten thousand keys, 1.01
and 0.96 at a hundred thousand, 0.95 and 0.94 at three hundred thousand;
the other supdb arms 1.05-1.23, 0.93-1.02 and 0.92-1.03; LMDB and LMDB
without sync 1.40-1.69, 1.47-1.52 and 1.58-1.81; RocksDB and RocksDB
without sync 3.56-3.87, 4.32-4.78 and 4.95-5.15. Cold, FASTER's gets lead
every supdb arm at ten thousand keys and none of them past it, and lead
both comparators at every rung. Of 840 passes two took a second attempt
and none was refused, the fewest slower rounds 23 of 32.

At ten thousand keys, where the cell reads FASTER ahead, the held arm's
cold get pays three dependent loads where FASTER's pays two, profiled in
the cell itself, its rounds marked and the reading thread's samples cut to
them (`SUPDB_LAG_MARK=1 perf record -e cpu-clock -c 50000 -k
CLOCK_MONOTONIC` over `bench ab --arms supdb-heldnoframes,faster --size
10000 --reps 30` and the row's passes with `read-cold`, at `4999261`, a
mark at each round's edges for the profile and not kept, the cell reading
FASTER at 1.12x under it as without): the live table's slot load (three
quarters of its probe's samples, a quarter of the get), the record header's
load in the partition behind it (half of that read's samples) and its slot
before that (a fifth), where FASTER's waits on its hash bucket's entry
(36% of its read's samples) and its record's header (46%). At this rung the
mixes' updates make the live table a large share of the store, and every
get asks it first. The cold point read at ten thousand keys is a loss the
design accepts: the live table is the write buffer every read consults before the
files, and a partition is its file as written, the slot table and the
records two regions of it mapped and read where they lie, nothing built at
its open and the same bytes the browser's reader reads; a store that keeps
one index over everything in memory lays one level fewer. Past ten
thousand keys the cell reads level or ours. The first row with the read-through is a definition step
for the mixes, and the first with `read-cold` one for the cold cell, each
banked on its controls (`bench/CLAUDE.md`, the pass an arm skips).

A bounded row (`ooc`, below) carries two floors more, the seek floors,
and five counts beside every timed phase of every arm. The counts are
per operation of the phase, read before its first operation and after
its last and never between: `read_bytes_per_op` and `majfaults_per_op`
are the operating threads' own, from each thread's `/proc/thread-self`;
`bg_read_bytes_per_op` is the process's device bytes less the operating
threads', which is the merges' streaming and a comparator's background
jobs and, for a threaded phase, the readers' opening before their
release; `refaults_per_op` is the group's `workingset_refault_file`, the
file pages reclaimed under the bound and read back; `read_us_per_io` is
the device's read ticks over its read I/Os across the phase, from
`/sys/block/<dev>/stat`, and is omitted where that file cannot be read.
None is a sum of any two, so a reader can tell the engine's reads from
the kernel's readahead and both from the comparator's compaction. The
pass line prints a self-check per phase, `counts ok` where the threads'
device bytes cover their major faults and those cover the refaults, and
`counts odd` where a count is not what its name says, with the three raw
counts beside the word. A pread engine fails the second leg by
construction, since its refaults are `read()`s and not faults, so `odd`
on a comparator's phase is the engine's read path and not a broken
count. Every count is a cost and moves with the machine. A bounded
row's read passes run a divided count of operations (`--ops-div`, ten
by default, never below a thousand operations); its loads and bursts are
whole. Ten and not thirty because a divided pass has to outlast the
engine's own adaptation: at ten million keys a pass divided by thirty was
some two seconds, and the arm whose controller reads its faults to choose
a form reached SUSPECT as the pass ended.
A divided pass is a different pass where its first operation builds
what the rest reuse: at a tenth of the scans three of the four lag
points at three million keys read supdb at a quarter to two fifths of
LMDB, and with the whole count in one process all four read 1.0-1.9x. A
bounded row's divided passes are
read beside an undivided rung of the same size before a trailing cell
is called the engine's, and the engine's anonymous memory is read by
phase first, since under the bound it is page cache the store does not
have: the default's forms, maintained at every commit, held about the
store's own size during a shuffled load until they were gated on a
reader being there.

The load's two byte quantities are taken apart, and they are not the same
question. Device bytes written per byte stored is a flow: the device's
write counter across the load, what the engine made the disk do to take
the keys durably, amplification included. It is read from the device's
own counter (`env::DeviceWrites`): on Linux the `stat` of the block
device the store's directory is on (sectors written), on macOS the
statistics IOKit's block storage driver keeps for the disk under the
store's volume (`Bytes (Write)`), which are the whole disk's. The
filesystem is synced (`syncfs`, on macOS the volume's `fsync_volume_np`)
before the load's first batch and again after the arm's `sync`, both outside the
clock: the first so that the window holds nothing an earlier pass left
for the kernel to write, the second so that it holds everything this load
did, the files an engine leaves to the kernel's writeback included
(supdb writes its ordered indexes unsynced, since it rebuilds them) and
the filesystem's journal and metadata. Where no such device is under the
store -- an overlay, a tmpfs, a host that is neither -- the quantity is
omitted, never taken from another counter. The device is the machine's, so another
writer on it inside the window is counted too; the syncs leave the
window only the load's own length for one.

In the rows banked before it was read at the device, the quantity is the
process's `write_bytes` from `/proc/self/io`, which is a count of pages the process
dirtied and not of what the device wrote: it charges a whole folio
re-dirtied after a sync where the device writes the blocks that changed,
so durable LMDB read 2.006 bytes a byte stored at three hundred thousand
keys where its device wrote 1.362; it charges a page dropped dirty, which
the device never sees; and it leaves out the journal. Where every page
is dirtied once and synced once, as in `lmdb-nosync` and
`rocksdb-tuned-nosync`, the two read the same to three places. The first
row read at the device is a definition step for this quantity, banked
on its controls with the quantity's own regression against a window of
the old counter read as the definition's and not the engine's; its
history is the device's from there. The sync ahead of the load moved
its rate by no more than the sitting moved the shuffled load, which no
sync reaches
(`bench/CLAUDE.md`, the device bytes that were the process's).

Bytes on disk per byte stored is
a state: what the store's files hold once the load is done and before any
read, every file under the arm's directory at any depth, in allocated
blocks rather than lengths, since a map file's length can run past what
was ever written to it.

Bytes on disk is a quantity supdb is willing to lose, and the figures
show it as measured. A segment keeps its key section, its ordered index
and its filter beside the records, and out of core the compact form's
files stand beside the raw ones: that is the price of the reads those
structures serve.

Neither follows from the other. Ordered ingest cut supdb's device bytes
from 2.63 to 1.48 and left its 1.44 on disk exactly where it was, because
what went away was the WAL write and not a byte of the segment. The state
is also what the ladder's own top depends on, since `full` stops at the
rung where the store is 1.5x the machine's memory.

Both are read at one point, the moment the load's guarantee is met, so the
pair describes one moment rather than two. That is what an arm has on disk
when it says the load is durable and not what it settles to, so whatever an
engine leaves unmerged at that point -- a log tail, a memtable's worth not
yet sealed -- counts as a user would find it. What the choice of point
costs is measured rather than assumed: `rocksdb-tuned` holds its memtable
there on purpose, because flushing it would charge that arm a compaction
the others do not pay, and at 300 000 keys its WAL weighs 1.03 against the
1.00 of the SST it becomes.

A lag point's burst is timed beside its scans. An engine can convert a
burst's writes into the form its scans read while it takes them, and
another leaves them for its scans or its background; timed alone, the
scans would credit the first for work they never see it do. The two
quantities are each a rate, and a change that moves work between them
is read by both.

The recovery workloads time what an engine does to open a store its
writer died over. The writer is a process of its own (`bench crash-load`),
killed with SIGKILL where its last batch was acknowledged and a batch more
sits staged in its memory, so nothing of it runs after the kill: no close,
no flush, no join of what it had in flight. That is a process's death and
not a machine's -- what the process had handed the kernel is there whether
or not it was synced, and the page cache is as the process left it -- so
the quantity is the engine's work at the open and not the device's. The
open is the arm's own, under the options the arm was loaded with, and it
draws from a primed pool as every store a pass opens does; the first read
is of the last key the dead process committed. There are two because an
engine recovers what its write path left, and the two loads leave supdb
different things: the ordered load a segment open for append, whose
records the open walks to the last commit marker and whose index it then
writes behind them, and the shuffled load a log to replay with seals and
merges cut off in flight.
LMDB's file is consistent at every commit and its open recovers nothing;
RocksDB replays its log into a memtable.

Outside the clock the opened store is held to what was acknowledged, a
batch at a time by its first and last key. Under either guarantee the
batches it holds are a prefix of the ones acknowledged, each whole, and no
key of the staged batch is there; a store that fails that fails the run,
since an open that answered fast for a store nobody was promised measured
nothing. A durable arm holds every batch, or fails the run the same way.
A buffered arm promised the device nothing, and what a process's death
costs it is a quantity and not an assumption: `unrecovered_batches`, the
acknowledged batches the opened store does not hold, recorded for the
buffered arms alone. Every engine of the group hands every commit to the
kernel, where it outlives the process -- LMDB without its sync, RocksDB
without its sync, and supdb through its log or, for ordered ingest, the
run's own file -- so the quantity reads zero in every row, and the row
that reads anything else is the finding: supdb's ordered ingest wrote a
run's records a write piece at a time once, and the rows from before it
wrote every commit read two to eight batches there. The first read is
recorded only where it found its key, since a miss is not the read the
hits are.

The workloads are the in-core scales'. A pairing or a bounded row runs
them only when asked (`--passes recover`), each being two loads more an
arm a rep.

The mixes run twice, as two families of six. The first, `ycsb-A..F`, is the
one every row so far carries: its Zipfian is over the key space itself, so
rank 0 is key 0 and the hot keys are the lowest keys and contiguous, and its
D reads uniformly over the loaded keys. The second, `ycsbs-A..F`, runs the
same six with YCSB's own distributions. A, B, C, E and F draw from YCSB's
scrambled Zipfian: a Zipfian over YCSB's ten billion items, hashed with its
FNV-1a and folded onto a key space fixed at the mix's start (the keys that
exist plus twice the inserts the mix expects, YCSB's own margin, so which
keys are popular does not move as keys are inserted; a draw above the last
committed key is drawn again, as YCSB draws it), so the hot keys are spread
over the store rather than piled at its head. D draws from YCSB's latest
distribution: a Zipfian over the keys that exist with the newest the hottest,
and the count grows as this mix's inserts commit -- one more term of the
harmonic sum a key, one `powf`, at each insert batch's flush, inside the
mix's window: about two microseconds for a batch of a hundred, beside a
commit of at least hundreds. The second family runs
after `scan-mixed`, on the store the first family and the threaded scans
leave, so every quantity before it is of the store it was of before the
family existed; what it reads is the store the first family grew, as
`scan-mixed` reads it, and that is part of its definition. The first family
stays as it is because a time series is compared to its own history, and
its Zipfian's contiguous head is a workload of its own, the one an
unscrambled key space gives any engine with a sorted layout.

Every workload runs one thread against the engine, and `read` and `scan`
run again on each reader-thread count of the machine's class -- two,
doubling, and one fewer than its cores as the top; two and three on four
cores -- so a row shows where an arm's throughput stops scaling against
LMDB and RocksDB at the same count. Each count is a quantity of its own
on the workload it repeats: `reads_per_s_2t`, `entries_per_s_3t`. The
top stops one short of the cores because a pass with as many readers as
cores shares them with the harness's thread, the engines' own threads and
the host: at the core count the cells read two to four times the spread
of the counts below, within a row and across rows, for every engine, and
the class is keyed on the core count, so one class runs one set of counts
and names one set of quantities. The threaded passes run on the store as loaded, after
the single-threaded pass they repeat and before the mixes, with the writer
idle. Every thread reads through a handle of its own -- supdb's
`Db::reader`, an LMDB read transaction begun on the thread, RocksDB's
shared handle -- and draws its keys from a uniform generator seeded apart
from the others'. Every thread runs `size` operations -- the
single-threaded read pass's count, and for the scans a hundred times
the single-threaded scan pass's, since that pass is a few milliseconds at
the small rungs and a threaded pass that short reads the host's
unevenness between its vCPUs rather than the engine -- so a pass on
three threads is as long as the pass on one and not a third of it, and
the quantity is total operations over the pass; they are released
together, each times itself from its release to its finish, and the
quantity is the aggregate throughput over the span from the first
release to the last finish, so the spawning and the opening are outside
the clock. Every thread's bytes are held to what the loaded store
holds, because a reader that answered a different store would post a
throughput like any other. The counts are a function of the class's
cores, since the counts name the quantities and the gate names every
quantity. The threaded scans run once more after the
mixes, on the store they leave, as the workload `scan-mixed`: the keys
the mixes updated and inserted are unsealed there, so every handle's
pass builds the blocks it walks over them, and what the pass measures
is an engine's cost of reading past its own unsealed writes on several
threads; the pass on the store as loaded walks clean partitions and
measures the walk. Every thread's bytes are held to at least the loaded
store's, since a mix only adds to a key. Still on the backlog: the mixes threaded,
readers beside a writer, and writers beside each other, which is an
engine question first, since supdb is single-writer. An engine's own
threads are the engine's: supdb seals, merges and, with the block cache,
builds the cache ahead of a scan on threads of its own, as RocksDB
compacts on its own; a workload's thread count is the count of threads
reading, and the figure is their throughput with the engine doing what it
does beside them.

## Arms

Every comparison is guarantee-matched: durable against durable, buffered
against buffered, held in memory against held in memory. An arm is either
a shipping supdb configuration or the comparator a user would otherwise
pick.

| guarantee | supdb | comparators |
|---|---|---|
| durable per batch | `supdb` (default), `supdb-forms`, `supdb-settle`, `supdb-nosnap`, `supdb-noadvice`, `supdb-nocache`, `supdb-cache256` | `lmdb`, `rocksdb-tuned`, and in the bounded roster `rocksdb-tuned-lz4` |
| buffered | `supdb-ingest` | `lmdb-nosync`, `rocksdb-tuned-nosync` |
| in memory until a checkpoint | `supdb-heldnoframes`, and in the bounded roster `supdb-heldpart`, where `faster` is built | `faster`, where it is built |

`faster` is Microsoft's FASTER, its C++ store: the comparator a user would
otherwise pick for point gets and puts alone, a hash index over a log that
updates in place. Its promise is weaker than a buffered commit's and it has
no stronger one to configure. A write is in the process's memory when it
returns and reaches the device at a checkpoint, so a process that is killed
loses what it wrote since, where a buffered arm's every commit is in the
kernel. That is a guarantee of its own, `supdb-held` the engine's arm of
it. It has no ordered scan and the arm does not reopen a store, so it runs
no scan workload, no YCSB E and no recovery workload, and its row has no
cell there. A load's window ends where the arm's guarantee is met,
which for FASTER is a checkpoint of its log, written in whole pages of
32 MiB. Read-modify-write in the `threads` workloads is FASTER's own single
operation, supdb's a read and a put no other thread's write of the key
comes between, and a read and then a write for every other arm.

`supdb-heldnoframes` is `supdb-ingest` opened under the one policy of the
engine's that promises what FASTER does (`SyncPolicy::Explicit`) with its
log building no frames (`Options::held_frames` off): a commit is in the
memtable alone, the arm's `sync` is its drain as its sibling's is, and a
process that is killed loses what it committed since. It is in the roster
where `faster` is and in no other, the pair being what it is measured for.
`supdb-held` is the same arm with the frames the log holds, which the drain
that covers them drops unwritten: the roster's arm of the guarantee until
the frames were priced at a quarter of an update's instructions, and kept
for pricing.

Its live table follows who writes it (`Options::share_on_write`, the
engine's under this log): the one writer's, with the block cache, the
upkeep thread and ordered ingest, until a thread's handle writes, and
then one every handle writes at once with no lock between them, sized
from the store's keys as FASTER's log is, until the handles have gone and
the writer has left it. So in the `threads` workloads its threads write
through their own handles, as FASTER's sessions do, and in every other
workload it is the arm it was. The handles are claimed as handles that
write, where the threads are given them and outside every clock
(`Db::writer`, `Engine::thread_writers`): the claim installs the shared
table and makes it whole, its index and its arena populated, as FASTER's
log and index stand from its open, so that a cell times its operations and
not the first touches of a table made inside it. `supdb-heldnoshare` is
that arm with the table the one writer's whoever writes, its threads
taking the writer in turn; `supdb-heldnopopulate` installs the table at the
claim and leaves its memory to the writes that reach it; and
`supdb-heldsharedbig` is the arm whose every table is shared, with what a
shared table refuses turned off for the store's life. `supdb-heldhandle`
makes the arm's own updates a write at a time through such a handle, with
no batch behind a commit, which is the one isolation level FASTER has, and
never leaves the shared table. All four are for pricing.

A burst of its own writer's -- the lag sweep's -- is lent to the upkeep
thread and never filed by a commit or waited for
(`Options::held_bursts_lend`, the engine's under this log), so the burst
cells are the writer's rate, as FASTER's are of a store that files nothing
and scans nothing, and the scan pass straight after a burst is the one
that pays for the block forms the burst did not file. That pass has no
cell in `faster` to stand beside, and reads against the arm's own rows.
Its loss to the filed arm's pass is a price the held log pays for its
bursts at the writer's rate, and the design is willing to lose it: the
pass walks as many entries as the store holds from uniform starts, so it
meets 1-1/e of whatever the one upkeep thread has not filed when it
begins, and level would take the burst slowed to the thread's filing
rate. Filed by its commits instead (`supdb-heldfiles`), the sweep's
weighted time at three hundred thousand keys reads 1.34x and 1.48x of
the lent arm's in the two orders (`bench/scripts/pair.sh
supdb-heldnoframes supdb-heldfiles 300000 --passes load,lag --reps 4`,
at `ac33a8c`; `docs/engine.md`, the pass after a lent burst, by what it
walks).
`supdb-heldfiles` files a burst's batches in their commits, as the engine
does under every other policy; `supdb-heldpaced` lends the batches after a
burst's first and holds each commit until the thread has filed its batch,
which was the engine's shape, and `supdb-heldpacelends` lets the thread
trail by a hundredth of the store; `supdb-heldnfnocache`, with no block
cache, files nothing at all. For pricing, as `supdb-ingestpaced` and
`supdb-ingestpacelends` are of the buffered arm.

What filing a batch costs is the settle's, and the settle's four lean
shapes each have the shape before as an arm under the durable, the
buffered and the held log's names: `supdb-settleloads`,
`supdb-ingestsettleloads` and `supdb-heldsettleloads` read each key's
write and its bytes by index (`Options::settle_gathers` off);
`...settlesortstwice` sorts the batch by key offset ahead of its sort by
prefix (`Options::settle_sorts_once` off); `supdb-settlepatchstaged`,
`supdb-ingestsettlestaged` and `supdb-heldsettlestaged` stage every patch
(`Options::settle_patch_in_place` off); `...settlenoconvert` leaves a
dense form's conversion to the fill (`Options::settle_converts` off); and
`...settlefat` is the four together, the settle before any of them. For
pricing: the instruction count is the measure for the arms whose commits
file (`examples/lag_only.rs` under callgrind, toggled on the engine's
`maintain_forms`), and the pass after a lent burst for the held log's.

The two differ on the ordered scan and the reopen, which `faster` has not
got and has no setting for. The check that holds a guarantee's arms to one
set of features (`engines::check_matched`, where a run starts) refuses
every difference but the ones written down for it by arm and by axis
(`engines::ALLOWED_GAPS`): `faster`, those two axes, and only where
`faster` is the arm without the feature. An arm beside it that lacked a
scan, a difference on any other axis, and a `faster` that had what its
neighbour lacked are each refused as before. So the comparison is over the
workloads both arms have, the loads, the point reads, the mixes without a
scan and the update bursts, and a figure of the group is drawn where both
have the cell; `supdb-heldnoframes` runs the scan workloads, E and the recovery
workloads as well, with nothing beside it there and no figure, and what a
killed process cost it is its `unrecovered_batches`: of a shuffled load,
every batch no seal's manifest covered, which at a rung
that seals nothing is all of them; of an ordered load none, a run's
records going to the run's own file at each commit under every policy.

`supdb-held1m` and `supdb-held8m` pin the bytes the held log spills at
(`Options::wal_hold_bytes`) where the arm takes the engine's, and
`supdb-heldmarch` has the held log leave the bytes it dropped where they
lay whenever much is held behind them, so its frames go on into fresh
pages where the default's write over the dropped ones
(`Options::wal_hold_reuses`); all three are in no roster.

The store is not a crate. `scripts/faster.sh` fetches its sources at the
commit `vendor/faster/PIN` names and installs the libraries they link, and
the build fails without them; the upstream repository is no longer
maintained, so the pin is its last commit. It is built on Linux x86-64
alone, the one platform the store supports that the suite runs on, and a
row from an ARM or macOS host has no `faster` cells.

A comparator runs one stated configuration in both groups, the two
differing in the sync alone: RocksDB as its tuning guide sets it for this
load (`rocksdb-tuned`, `rocksdb-tuned-nosync`: a 256 MB block cache, a
10-bit Bloom filter with index and filter blocks cached, bulk-load write
buffers, four background jobs), and LMDB as it opens, which in memory is
how its documentation configures it (past memory the bounded roster's
LMDB has its readahead off, below). The buffered group ran
RocksDB as it ships (`rocksdb-nosync`: its 32 MB default block cache and
no Bloom filter) beside the tuned durable arm until the rows banked at
`b1bd544` on 31 October 2026, so every buffered cell against RocksDB in the
rows before is against a configuration no deployment would choose; that
series stops there and the tuned one starts.

RocksDB stores its blocks uncompressed in every arm but `rocksdb-tuned-lz4`,
the tuned durable arm with LZ4 over its SSTs, which the bounded roster
(`ooc`) carries: past memory what the device holds is what a read costs, and
an uncompressed RocksDB there is a shape no deployment would run. Every arm
runs RocksDB on the system allocator, its own guidance being jemalloc; the
`rocksdb-alloc` workflow builds the suite with and without the crate's
prefixed jemalloc, runs `rocksdb-tuned` over the quick ladder from each on
one hosted runner, and prints the two beside each other with the reps'
spread. A switch of the suite's RocksDB to jemalloc is a definition step,
banked with the row that priced it, never a change the table makes alone.

The comparator cells are held to the comparators' own tools once a week
(`comparators.yml`, by hand as well): db_bench built from the RocksDB
source the suite links, run with the tuned arm's options, and a C program
against the LMDB the suite links, on the suite's shapes, beside the
suite's `rocksdb-tuned` and `lmdb` arms over the quick ladder in the same
job. The suite's cell must be at least 0.7x the tool's on the load, the
point reads and the scans at every rung, or the job fails naming the
quantity; the margin the cells hold is the job's summary (`docs/engine.md`,
the comparators' check).

What the suite's shape reaches in each engine. Every key holds one
100-byte value, appended at the load and replaced by a `put` after it, so
every supdb value lies inline in its index record (`Options::inline_bytes`
is 256): no pass writes or reads a value block, and the block format's
numbers are the tests' and the probes', never a row's. The tuned RocksDB
arms flush a memtable only once two of their 128 MB write buffers have
filled, and their `sync` fsyncs the WAL and flushes nothing. So every
RocksDB cell of the `quick` scale reads a memtable: its top rung loads
35 MB into a store and its lag sweep rewrites that store about once more.
At the `full` scale's top rung the ordered load leaves one SST beside
about 140 MB of memtable (`bench/examples/store_size.rs` lists a store's
files). The arms' compaction trigger is eight level-0 files, and no
banked row is known to have compacted them.

What each engine verifies. The checksum axis is matched downward: LMDB has
no checksum to turn on, so every arm that can leave one off at a read does
(`Features::checksums`, false for every arm of the rosters). The supdb arms
write their blocks with no CRC (`SegmentOptions::checksums` off) and
RocksDB reads with `ReadOptions::verify_checksums` off (`rocks_read`).
What each engine checks beside that is what it has no setting to leave
off:

- supdb. Every commit's batch in the log carries a CRC-32C, checked where
  an open replays it, which is the recovery workloads' open, as an
  ordered load's commit markers in its run's file are, and a manifest
  slot carries one, checked where an open reads it. A segment's
  superblock carries a checksum, checked at every open of the segment,
  and its key section a checksum row whatever the switch says, checked
  whole at the open of a segment this process did not write -- a merge's
  output, every segment of a reopened store (`Options::verify_at_open`)
  -- and at no read; an ordered index's file carries a CRC, checked at
  its open. A form file's page carries a CRC, checked at the page's first
  decode in a process and not again, except in a stride file this process
  built and read back from the device, whose pages it trusts; only the
  bounded roster builds form files. The switch the arms turn off reaches the blocks alone, and the
  suite's stores hold none: no segment of `supdb` or `supdb-ingest`
  holds a block after the ordered load, the shuffled load or a full
  rewrite of either, at three hundred thousand keys or three million,
  where a 300-byte value puts 138 in a store of thirty thousand
  (`cargo run --release --example check_reach -- 3000000
  supdb,supdb-ingest,rocksdb-tuned,rocksdb-tuned-nosync,lmdb`, and the
  control `-- 30000 supdb 300`). So it reaches no cell.
- supdb under a cipher (`supdb-cipher` and its family). Every chunk of
  every file is under a GCM tag, checked as the chunk is decrypted into
  the store's cache: at its first read, and again at a read after the
  cache gave it back. A read of a chunk the cache holds checks nothing.
  A log record, a manifest slot and an envelope's header are checked as
  they are read. The key section's row and the ordered index's CRC are
  not taken, the tags having covered every byte they cover; a form
  file's page CRC is, as it is in the clear.
- RocksDB. Every log record carries a CRC-32C, checked where an open
  replays the log whatever the read's options say (`log::Reader` is made
  with its checksum on in `db_impl_open.cc`). Every block of a table
  carries an XXH3 checksum written at the flush (`checksum` is `kXXH3` at
  10.4.2, the version the suite links), and the flush that wrote a table
  opens it with checks on, its footer, index and filter included. With
  `verify_checksums` off, a block a read fetches from a table file is not
  checked (`BlockFetcher::ProcessTrailerIfPresent`); a block found in the
  block cache is checked by no read, whatever the option says; and the
  memtable carries no protection (`memtable_protection_bytes_per_key` is
  0). At the quick scale no RocksDB arm holds a table file after any
  load or a full rewrite, so the option reaches no cell there; at three
  million keys the ordered load leaves one and a full rewrite seven (the
  same command), and out of core every block-cache miss is a read the
  option leaves unchecked.
- `rocksdb-tuned-enc`. The same, under an Env whose AES-256-CTR has no
  tag: a changed byte decrypts to a changed byte, and the block checksums
  over the plaintext, which would see it, are the ones its reads leave
  unchecked (`shim/rocks_enc.cc`). The arm authenticates nothing. Its
  tables are the plain arm's: none at three hundred thousand keys, one
  and seven at three million (the same example in the encrypted build,
  `cargo run --release --no-default-features --features enc --target-dir
  target-enc --example check_reach -- 3000000 rocksdb-tuned-enc`).
- LMDB. Nothing: its pages carry no checksum. `lmdb3-enc` checks a page's
  GCM tag at every decryption LMDB asks of its hook, and refuses a page
  whose tag does not match (`shim/lmdb_enc.c`); LMDB decrypts a page, and
  checks its tag, once for each transaction that reads it.
- FASTER. Nothing: its log records carry no checksum.

What the matching leaves is the work no setting removes, and it falls on
the arms that do it: supdb's checks at an open, at a replay and at a form
page's first decode, and RocksDB's at its replay, are each engine's price
for refusing a damaged file rather than answering from it, a price no
setting of theirs takes back and LMDB's cells do not pay. In the encrypted
roster, `supdb-cipher` and `lmdb3-enc` authenticate every byte they
decrypt and `rocksdb-tuned-enc` authenticates none, so a cell of
`supdb-cipher` against it prices an authenticated store against one that
is not, and is read so.

Every shipping option is an arm because a user can choose it and deserves the
number. `supdb-forms` is where the range-read structure is kept at every
commit: the writer holds every overlaid block's form current whether or not
a handle is there to read it, so a reader walks one structure, against the
default, which keeps the forms only once a caller's handle is live and
otherwise leaves each read to merge the partition with the unsealed keys for
itself. `supdb-settle` files the writes at the commit with no forms, and
`supdb-nosnap` gives each handle a scan snapshot of its own instead of the
one the state publishes (`Options::share_snapshot` off). The pair prices the trade directly --
what the writer pays at its commits against what a scan past unsealed
writes costs -- and `scan-mixed`, the threaded scans on the store the mixes
leave, is the workload it was added for. A cache is matched like a guarantee: `supdb`'s block cache has no
bound, as LMDB's page cache has none but the machine's, and `supdb-cache256`
bounds it at the 256 MB `rocksdb-tuned` runs its block cache on, so each
comparator is read against the arm on the same memory. An option that is never better than the default on any machine class
is a question the series answers.

All arms in one process, interleaved one round at a time, so a machine that
drifts drifts across all of them. The rounds differ in their order: a rep
starts one arm on from the rep before and steps through the arms by a stride
of its own (`run::rep_order`), so that an arm's pass follows a different
arm's in each rep, since what a pass leaves behind is a variable of the pass
after it and a fixed order would make it a constant of the arm.

Two families are arms for a pairing and never the roster's. A write-once
segment, the format's other producer: `supdb-segment` takes the ordered
load through the segment writer, finishes the file at `sync` and reads it
through `Blob`; `supdb-segment-enc` publishes the same file as an
encrypted envelope and reads it through the reader that keeps what it
decrypts, and `supdb-segment-encbounded` through the one that keeps
nothing. The three again with every value in a block
(`supdb-segmentblocks...`), since the suite's hundred-byte value lies
inline in the index record and a read there reaches the index alone. They
take `load`, `read` and `scan`, threaded or not; the shuffled load is left
out for them and a pass that writes is refused by its first update. And a
store under a key: `supdb-dirkey` is `supdb`, and `supdb-ingestdirkey`
`supdb-ingest`, with the kernel encrypting the store's directory
(`Encryption::Kernel`). Both arms of that pairing stand on a filesystem that
can encrypt, which `scripts/fscrypt.sh` makes in a file behind a loop
device, so `ab` names the device at its table's head and its rates are
read as two arms on one device and not as a disk's. And a store under a
cipher of the caller's (`Encryption::Cipher`), here AES-256-GCM:
`supdb-cipher` and `supdb-ingestcipher`. Its pair is `supdb`, or
`supdb-ingest`, itself, which differs from it by the cipher and the
store's own cache of plaintext. More price a store under a cipher
against itself: `supdb-cipherlog` and `supdb-ingestcipherlog`, an
ordered load through the log with no run, which is the shape before the
run was kept there; `supdb-ciphernoauto` and `supdb-ingestciphernoauto`,
the compact form's controller left out under a cipher
(`Options::zpages_under_cipher` off), the shape before it shipped on;
and `supdb-cipherauto` and `supdb-ingestcipherauto`, the controller
pinned on, the arms it was priced by before, with
`supdb-cipherautolandmodel` the
first of those with its builds ahead at landing started by the
controller's budget alone (`Options::zpages_land_cache_pct` at zero),
where the engine starts them past a share of the store's own cache as
well. `supdb-cipherautomergeapart` is `supdb-cipherauto` with
its merges asking nothing ahead of their walks of their inputs
(`Options::merge_read_ahead_cipher` at zero), the shape before, and
`supdb-cipherautomergestream` the same with its merges reading their
inputs beside the store's cache (`StoreCipher::merges_beside_cache`), and
`supdb-cipherautodropskeep` the same with a drop of a file's pages leaving
the plaintext it covers in the store's cache
(`StoreCipher::drops_keep_plaintext`), the shape before, and
`supdb-cipherautorewarmbeside` the same with its rewarm made beside the
merges in flight (`Options::zpages_rewarm_beside_merges`), and
`supdb-cipherautoaheadflat` the same with its merges asking ahead in one
window for every input and over their records alone
(`Options::merge_ahead_shares` off), the shape before. And three kept
in one file (`Options::one_file` beside the cipher), the store's
envelopes extents of its data file where the arms above keep each a
file of the directory: `supdb-cipheronefile` beside `supdb-cipher`,
`supdb-cipherautoonefile` beside `supdb-cipherauto`, and
`supdb-ingestcipherautoonefile` beside `supdb-ingestcipherauto`; the
plain store kept so is `supdb-onefile` beside `supdb`, and
`supdb-ingestonefile` buffered. And
two that force the compact form
there, each coding priced by itself: `supdb-cipherzpages`, every
partition's form file in the block coding, and `supdb-cipherzstride`,
every build asking for the stride form; `supdb-cipherzstrideapart` is the
second with each chunk's ciphertext read from the device by itself
(`StoreCipher::chunks_apart`), where the store asks for the chunks of one
ask together. That
cache follows the room the process has, read as the store runs, unless an
arm says otherwise, which at the suite's in-core rungs is a store that
fits it; `supdb-cipherhalf` and `supdb-cipherzstridehalf` are
`supdb-cipher` and `supdb-cipherzstride` with the cache as it was before,
half of what the process may use as the store opens
(`StoreCipher::cache_half_at_open`);
`supdb-cipher64` is the same store with a cache of sixty-four mebibytes,
which from a million keys up is a store several times its cache, read by
the chunk it decrypts and gives back. The suite does not reopen a store,
so an open under a cipher is `cargo run --release --example cipher_store`
and no cell.

And the comparators encrypted, which is what `supdb-cipher` is for being
read against: a user who needs a store encrypted at rest would otherwise
pick one of these, each the comparator's own mechanism under a cipher the
application supplies, as the engine's is (`src/enc.rs`). LMDB encrypts on
its 1.0 line alone, a page through a hook: `lmdb3-enc` is that under
AES-256-GCM, and `lmdb3` the same library with no hook, so the pair prices
the encryption on LMDB's own side. RocksDB encrypts through an Env that
wraps every file in a cipher stream: `rocksdb-tuned-enc` is `rocksdb-tuned`
on that Env under AES-256-CTR, which authenticates nothing where the
other two stores authenticate every byte, and the arm says so rather than
being given a tag RocksDB's mechanism does not have. Both ciphers are
OpenSSL's, a context a thread keyed once, the shape their deployments run;
each has a buffered twin (`-nosync`). They are a build of their own,
`--no-default-features --features enc`, since LMDB's two lines define the
same C symbols and one binary links one of them: in that build the `lmdb`
arms are refused by name and every other arm is as it is in the default
one, so a pairing against `supdb-cipher` or the plain arms is one process.
`bench run --arms enc` is the encrypted roster, both guarantee groups, each
encrypted store beside its plain twin; its rows are no part of the
standing series, whose class they would otherwise share, so they are
written with `--out` somewhere of their own, and `scripts/encrow.py
ROW.json` reads one cell by cell: the store under a cipher against each
encrypted comparator and against its plain twin, a cell resolved where
every rep of one lies on one side of every rep of the other. A pairing
against one is `scripts/pair.sh` with `BIN` naming that build's binary
(`BIN=$PWD/target-enc/release/bench`). LMDB's encryption is on a
line it has not released, and the arm is that line as it stands: its
sample hook's shape is load-bearing under reader threads
(`shim/lmdb_enc.c`), and an encrypted environment fails a write
transaction that reaches across some two thousand of its sixteen-page
chunks, which the suite's shuffled load does between three hundred
thousand keys and a million (`src/enc.rs`, with the test that reproduces
it on LMDB's C API alone). So the encrypted roster runs to the quick
scale's top, and past it the encrypted comparator is RocksDB's.

Every arm is compiled to one build (`.cargo/config.toml`): one machine level
and one code-generation policy for the engine's Rust and the comparators'
C and C++ alike. x86-64 Linux is held at x86-64-v3 with PCLMUL and ARM Linux
at ARMv8 with CRC and the crypto extensions; macOS takes Apple's default CPU.
The C and C++ have frame pointers as rustc has them for the target, and none
of the stack protector, CET or fortified string calls a host compiler may add
to C and C++ alone, which rustc does not add to the engine. GCC is told that
no global function of a library is replaced when the program loads, which
the position-independent code `cc` compiles otherwise makes it assume and
which keeps it from inlining them; clang and rustc assume nothing of the
kind. Rows before the
row's `build` field had the comparators' C and C++ with frame pointers and
those protections, and RocksDB checksumming its log with a table where the
engine used the CRC instruction; the first row with the field is a
definition step, banked on its controls. `bench` refuses a host without the
level, and the build refuses to run where the file did not reach it.

## Scale

Three. `quick` gates pull requests; `full` is the number; `ooc` is the
out-of-core regime reached under a memory bound.

| scale | top of the ladder | reps | where |
|---|---|---|---|
| `quick` | 300 000 keys | 5 | every pull request, on a GitHub Actions runner |
| `full` | the rung at which the store is at least 1.5× the machine's memory | 7 | on demand or scheduled, on a quiet machine |
| `ooc` | ten million keys, from three million, under `--bound BYTES`: each pass's process in a group of its own with that memory limit, made for the pass and joined before the process runs anything, the run's own process in none of them -- under cgroup v1 under a group the run makes and never enters, under cgroup v2 beside a leaf the run moves itself into in a delegated service (`systemd-run -p Delegate=yes -p MemorySwapMax=0`); a v2 group that is not delegated and has the limit on it is shared by the run and its passes, held to the bound | 3 | on demand, on a quiet Linux machine with the cgroup v1 memory controller writable (`scripts/ooc.sh`), or by hand on a hosted runner (`ooc-hosted.yml`), its own class |

`ooc` exists because every banked row is in-core: `full`'s top was never
reached. The bound is the row's class (`/b<MiB>m`), since a store past it
reads from the device where the same store unbounded reads from memory,
and its rows live under `runs/ooc/`. Its default arms are the default,
the three options whose difference is what a read past the page cache
costs (`supdb-nocache`, `supdb-cache256tofit`, `supdb-noadvice`), the
raw form alone (`supdb-nozpages`), the shape the engine shipped before
the compact form's controller was its default, and the durable
comparators: LMDB with its
readahead off (`lmdb-nordahead`), as LMDB's documentation configures a
store larger than memory, and RocksDB tuned; and, where FASTER is built,
FASTER beside `supdb-heldpart`, which is `supdb` under FASTER's promise.
A store larger than memory is what FASTER's log is made for -- its tail
in memory, the rest read from the device with `O_DIRECT`, past the page
cache -- and it sizes its index and that tail at open and reads nothing
of the group it runs in, so the pass tells it the bound beside the key
count and it divides the bound as a user of it would
(`engines::faster_sizes`): the index at its own benchmark's ratio rounded
down, the 64 MiB page of overflow buckets it allocates at open, a quarter
of the bound for the process, and the rest to the log in whole pages.
The in-core roster's arm of the guarantee, `supdb-held`, is the buffered
arm's shape, which leaves partitioning a flush to the background and had
never run under a bound, so the bounded roster has the shape it runs
everywhere else. The bound is chosen so that
the top rung is out of core for every engine: a store of ten million keys
is 1.3 GB in LMDB and 1.4 in supdb's raw form, so under 1.5 GiB LMDB's
fits and supdb's sits at the edge of its budget, and under 1.25 GiB both
read from the device, which is the regime the second form is for. What
sets the bound a row can run under is the process's anonymous memory at
the lag sweep's full rewrite, not the engine's live bytes, and three
things set that. The memtables' blocks came from the allocator's heap
and stayed there when their tables dropped, so the default arm held
1.3 GB at that point with the engine holding a third, until the engine
mapped its blocks from the kernel itself (`Options::blocks_mapped`). The
cache arm whose budget counts contents (`supdb-cache256`) keeps its
budget only where a scan builds a block, so the full rewrite builds the
whole store's forms and the first scan sheds them into the allocator's
free lists: two gigabytes of anonymous memory for a cache of 256 MB at
ten million keys, 1.3 GB of it free chunks nothing trims, which a bound
of 1.25 GiB kills every time; the roster's budgeted cache is the one
held to its budget by capacity (`supdb-cache256tofit`), which ends the
same point under a gigabyte, and the contents-counted arm stays for the
pairing that prices the difference. And the roster runs its arms in one
process, which keeps twenty to thirty megabytes of the allocator's
fragments past each store's trim, so the fifth arm of a rep opens
0.3 GB above the first; the controller arm, whose own full rewrite
holds 0.9 GB with a third of it forms shed into the allocator's free
lists and returned by nothing, was killed there in its second rep under
1.25 GiB, where it runs four reps alone under the same bound in 0.9.
So a bounded run gives each arm's rep a process of its own
(`Plan::fresh_process`; `--fresh-process` and `--one-process` set it at
any scale): `run` spawns its own binary again for the pass, inside the
group it entered, hands it the plan and reads the pass's quantities
back. A pass the kernel kills is a cell of the row and not the end of
the run (`run::PassOutcome`): the run goes on to the next arm, the row
records the arm, the rung, the rep and the phase the kill fell after,
with what the group held at that phase's end, and the row is written
under `runs/killed/<scale>/`, where neither the gate's history nor the
figures read, with the command's status the kill's, 137, once it is.
A roster the bound does not fit is not a measurement of the bound, and
the number to move is the bound; what the other arms measured stands,
and the kill says where to look. Where it says to look is read from outside
the pass, since the pass dies with what it knew: the group's
`memory.stat` every 10 ms and the process's mappings every 100 ms
(`scripts/groupmem.py`, whose `end` lays out a pass's last samples and
its largest charge), beside the engine's mapped blocks by length printed
by a thread of the pass at each new peak (`SUPDB_BLOCKS_WATCH`), which
says what of the anonymous memory the kernel's merged mappings hide is
the engine's and in which structure, and each thread's stack at the
limit (`scripts/stallwatch.py`). The reps stay interleaved as they
were, and each store opens from nothing; with every pass in a process
of its own there is no warmup rep, since a warmup warms a process and
under a bound every rep costs what the first does (`run::first_rep`).
In core the arms share the process as they always have, so the quick
and full rows' conditions are unchanged.

The bound is the pass's and nothing else's: the engine and the workload
driving it get `--bound` bytes, the run's floors, ledger and samples
come out of no pass's bound, and no pass starts with what one before it
left charged. Each pass records what its group held at its start and its
own resident bytes then (`bound-start`, `group_bytes` and
`process_bytes`), a record the gate judges none of and the figures draw
none of, and the run names any pass that began with more than a few
megabytes charged (`run::audit_note`); a pairing pairs the two like any
quantity. The pass's group is made under the group the run was started
in, and a limit on a group above is a second bound on the pass, so each
pass records the least room a limited group above it had at its start
beside them (`room_above_bytes`, absent where none above is limited), and
the run names any pass that began with less of it than its bound
(`run::room_note`); `scripts/room.sh`, which the roster's and a bounded
pairing's scripts call first, drops the page cache to make that room and
reads the run's binary back. `--one-process` under a bound is refused, since a pass in the
run's process would run outside it.

The roster runs twice: under 1.25 GiB at three and ten million keys
(`sh scripts/ooc.sh 1342177280`), and under 1 GiB at ten million alone
(`sh scripts/ooc.sh 1073741824 --bottom 10000000`). Under 1.25 GiB the
comparator's file at ten million keys is the bound's size within a
percent or two, the edge of fitting, where a few megabytes either way move
its rates by half; under 1 GiB it is clearly out of core. A cell read at
the edge is read with the other bound's beside it. The same regimes are
reached by a pairing (`bench ab --bound`) over the passes that hold one
store at a time, each pass there in a process of its own too, a killed
rep's pair lost and the pairing going on.

A run writes what it measures to a ledger as it goes, one fragment a
pass and one a rep, under `runs/inflight/<utc>-<sha7>/`, and composes
its row from the ledger; `bench run --resume DIR` takes a cut run up
from its last whole rep (`ledger`). The pass is the grain the suite
already paid to make independent, and the rep is the grain a bankable
row resumes at, since the arms are interleaved within one: a rep cut
between two arms is taken again whole, its passes dropped and its
kills kept for the row, since no retake undoes what the bound did,
unless `--resume-passes` keeps what it holds for a loop that is not the
series'. A resume is the same
binary, the same class and the same bound, with the plan the ledger's
and `--reps` the one thing it may raise; the floors are taken again at
every sitting, since the host may have moved between them, and the row
records where each later sitting began (`Row::resumptions`). What a
resume cannot do is make two sittings one host, so that record is the
part that matters.
LMDB as it opens by default, which reads every random read past the
cache with its readahead window, is not in the roster. The
scan floor's file is written and synced outside the group and dropped
from the cache; the floors and every pass run inside it.

Further arms exist for a bounded pairing and are in no roster, because
each prices one engine option against the arm it differs from in one
process (`bench ab --arms <base>,<arm>`) and is chosen by hand:
`supdb-nocacheautozpages` is `supdb-nocache` with the compact form the
controller's to choose, as `supdb-autozpages` is `supdb` -- the
controller is the engine's default, so each is its base's shape under
the name the rows and the pairings before the default moved carry (a
pass asks nothing of the form under the controller: what it builds and
reads through is its decision, carried by the `zpage_*` rows, and only a
form file out of service refuses the pass),
`supdb-nocacheordread` reads a point through the ordered index,
`supdb-nocachezpages` forces the compact second form for point reads and
counts (a pass refuses it unless every partition has its form file and the
reads went through the form files), and `supdb-nocachezpagesnodrop`,
`supdb-nocachezpagesnowarm`, `supdb-nocachezpagessettle`,
`supdb-nocachezpagesnomemo`, `supdb-nocachezpagesheads`,
`supdb-nocachezpagesprefetch` and `supdb-nocachezpagesrankwalk` are that
arm with one of its options moved: the build's release of the raw
records off, the warm of a form file after its attach off, every
build left to the settle of the form rather than started as its
partition lands, the memo of decoded groups off, a scan's seeks by the
ordered index's heads instead of the form file's fence, a scan's prefetch
of the pages it will cross on, and the overlay walk of a covered
partition cut by rank rather than carried through a cursor; and
`supdb-nocacheautozpagesfairio` is `supdb-nocacheautozpages` with the
form's threads at the readers' I/O class rather than the device's idle
class, for a build under a bound that shares the device with the faults it
is there to remove, and `supdb-nocacheautozpagesnoahead` the same with its
builds asking nothing of the raw records ahead of their walks, the shape
before the window, whose every wait fetched the device's readahead and no
more, and `supdb-nocacheautozpageseager` the controller buying the form at
SUSPECT on the model's prediction, once the sampler has priced it and the
partitions have stood for the settle, instead of after the ski rental's
wait; `supdb-cache64tofit` is `supdb-cache256tofit` with its bound at
64 MB, and `supdb-cache64tofitautozpages` is that arm with the compact
form the controller's to choose, the block cache's merged forms over the
hot blocks kept to fit beside the compact form for the rest of the
store, so that the pair against `supdb-nocacheautozpages` prices the
cache under a bound: what the short scans of the Zipfian head gain from
the merged forms against what the point reads lose to the page cache the
cache displaces (a cache of 256 MB beside the form did not fit a 640 MiB
bound at five million keys: the cgroup killed the harness in the shuffled
load), and `supdb-cache64tofitautozpagesraw` is that arm with the cache's
reads of a partition through the raw records rather than the form file
(`Options::zpages_block_cache` off), the shape the combined arm was first
priced in, and `supdb-cache64tofitautozpagespromote` is the combined arm
with a block that reads have walked a block's worth of entries held as a
merged copy in its slot under the form, a clean block included
(`Options::zpages_promote_copies`), so the hot blocks are walked without
a group decoded. The form's page is a container of groups, each
compressed on its own and cut at `Options::zpages_group_bytes` of
records, so that a point read decodes the group its record is in and not
the page: `supdb-cache64tofitautozpagesonegroup` is the combined arm with
the target at zero, the page as one group, the shape before the cut,
`supdb-nocachezpagesonegroup` is the forced arm with the same, which
prices the cut on a point read through the form from the pass's first
read, and `supdb-cache64tofitautozpagesgroup1k` cuts at a kibibyte where
the default cuts at two. `supdb-cache64tofitautozpagesprebuild` is the
combined arm with the form files built ahead of the controller's
decision once the store outgrows its budget and left dormant on disk
(`Options::zpages_prebuild`), so that the shift to the form is an attach
and not a build under the readers' faults; a store that fits builds
nothing. `supdb-cache64tofitautozpagesspan` is the combined arm with a
block-cache scan's block taken from the fence and the page's directory
and its rank sought only for a block not held as a copy
(`Options::zpages_seek_span`), where the default seeks every scan's rank
through a group. `supdb-cache64tofitautozpagesmemolinear` is the combined arm with the
memo's slot the group's number plus a multiple of the form file's
identity (`Options::zpages_memo_hash` off), where the default hashes the
two over every slot. `supdb-cache64tofitautozpagesexactcut` is the combined arm with a
settle resolving every written key's cut through a seek
(`Options::zpages_settle_span` off), where the default files a key under
the block the fence and the directory name and leaves its cut to the build
that reads the block. `supdb-cache64tofitautozpagescheckedviews` is the
combined arm with every view of a form file's page checked and the memo
asked after it (`Options::zpages_trusted_views` off), where the default
reads a verified page's directory trusted, and `supdb-nocachezpagescheckedviews`
is the forced arm with the same, the pair against `supdb-nocachezpages`;
`supdb-cache64tofitautozpagesrecord` is the combined arm with the form
file's groups holding their records one by one, each decodable alone
(`Options::zpages_record_coding`), where the default holds a group as one
LZ4 block, and `supdb-nocachezpagesrecord` is the forced arm with the same,
the pair against `supdb-nocachezpages`;
`supdb-cache64tofitautozpagesmemofirst` is the combined arm with a
verified page's group asked of the memo before any view of the page
(`Options::zpages_memo_first`), where the default asks after it;
`supdb-cache64tofitautozpagesfencetree` is the combined arm with the
form file's fence searched through a tree over the entries' words built at
the attach (`Options::zpages_fence_tree`), where the default searches the
keys; `supdb-cache64tofitautozpagesmemonoahead` is the combined arm
with a decode asking nothing ahead for the memo entry its put displaces
(`Options::zpages_memo_ahead` off), where the default asks for its line
before the decode; `supdb-cache64tofitautozpagesstartcache` is the
combined arm with a scan's start key kept with its block
(`Options::scan_start_cache` at 4,096 entries), a scan starting where a
scan started skipping the partition's seek, where the default seeks every
start; `supdb-cache128tofitautozpages` and `supdb-cache256tofitautozpages`
are the combined arm with the block cache's budget at 128 and 256 MB
(`Options::scan_cache_bytes`), where the combined arm's is 64;
`supdb-nocachezpagesstored` is the forced form with every group stored
verbatim (`Options::zpages_store_all`), no LZ4, where the default compresses
every group that shrinks; `supdb-cache64tofitzpages` is the forced form with
the combined arm's block cache and budget, the form installed from the start
whatever the controller would decide, and `supdb-cache64tofitzpagesstored`
the same with every group stored; `supdb-nocachezpagesrecordraw` and
`supdb-cache64tofitzpagesrecordraw` are the two under the record coding with
every tail stored raw (`Options::zpages_raw_tails`), the heads front-coded
and the values the records' own bytes, and
`supdb-cache64tofitzpagesrecordrawlean` is the cached one with the memo of
decoded groups off and the allocator trimmed once after the form files'
install (`Options::zpages_trim_install`), the fit check of that form, and
`supdb-cache64tofitzpagesrecordrawleantrim` the same with the trim thread
asked to look at every upkeep pass end (`Options::upkeep_trim_look`), and
`supdb-cache64tofitzpagesrecordrawleanresident` the same with the trim's
stride counted by the anonymous bytes resident beyond the allocator's use
instead of its free count (`Options::trim_by_resident`);
`supdb-cache64tofitzpageshot4` and `supdb-cache64tofitzpageshot1` are
`supdb-cache64tofitzpages` with the first four, or the first, partitions by
key order in the raw-tail coding and the rest in the block coding
(`Options::zpages_raw_tails_first`), the upper bound of a coding chosen per
partition by its heat;
`supdb-cache64tofitzpagesdrop` and `supdb-cache64tofitzpageshot4drop` are
`supdb-cache64tofitzpages` and its hot4 arm with each partition's raw file
and ordered index unmapped and dropped from the page cache once its form
file serves it (`Options::zpages_drop_raw`);
`supdb-cache64tofitzpageshot8drop` is the hot4 drop arm with the first
eight partitions raw-tailed, `supdb-cache64tofitzpageshot8dropsettleevery`
the same with every commit near reads settling its batch into the forms
(`Options::forms_settle_every`), where the update mixes' writes are
otherwise filed by ycsb-E's first scans,
`supdb-cache64tofitzpageshot8dropsettlebuilds` that with the commit's fill
building a form for every block its settle filed into that held none
(`Options::forms_settle_builds`), and `supdb-cache64tofitzpagesrecordrawdrop`
`supdb-cache64tofitzpagesrecordraw` with the drop, the two sides of the fit
line the drop moves;
`supdb-cache64tofitzpagesrecodedrop` is `supdb-cache64tofitzpagesdrop` with
its partitions re-coded while served by what their decodes cost
(`Options::zpages_recode`), the policy the key-order arms bound, and
`supdb-cache64tofitzpagesrecodekeepdrop` the same with the form file a
re-code replaced kept beside the served one, so that a partition's later
re-codes exchange the two without a build (`Options::zpages_recode_keep`);
`supdb-cache64tofitzpagesbothdrop` is that with both codings of every
partition built at write time, the other beside each served file on the
builder's thread, and the policy only exchanging them
(`Options::zpages_both`);
`supdb-nocachezstride` is `supdb-nocachezpages` with every build of a form
file asking for the stride form -- a partition's values alone at their
stride, where its keys are one run of numbers at one width and every record
one inline value of one width -- and making the block form in the same call
where the partition does not qualify (`Options::zpages_stride` at
`Forced`); a pass refuses it after the ordered load unless the store holds a
stride file, beside the forced arm's own rules, and the `zpage_stride_*`
counters say what the stride files served and why a partition declined;
`supdb-nocachezstrideprefetch` is it with a walk's pages asked for ahead
(`Options::zpages_scan_prefetch`), and `supdb-cache64tofitzstride`
and `supdb-cache64tofitzstrideprefetch` are `supdb-cache64tofitzpages` with
the stride form, and with the ask beside it;
`supdb-cache64tofitzstridedrop` is `supdb-cache64tofitzpagesdrop` with the
stride form, the arm to read a bounded cell from: `supdb-cache64tofitzpages`
keeps the raw records in the page cache, and under a bound they hold the
room the stride files need, which then fault at their first touches; no arm
moves the trust in this
process's builds (`Options::zpages_stride_trust_built`), which reaches only
a build whose read-back read the device, and a forced build keeps its pages
and reads them back from the cache, so the forced form's every arm checks
the pages it touches, as a file found on disk is checked;
`supdb-settlelate` and `supdb-ingestsettlelate` are `supdb` and
`supdb-ingest` with a commit near reads leaving a batch under the backlog
bound to the scans, the shape before every such commit filed its batch and
built the blocks it filed into (`Options::forms_settle_every`,
`forms_settle_builds`), and `supdb-cache64tofitautozpagessettlebuilds` is
`supdb-cache64tofitautozpages`, which pins that shape, with the two on;
`supdb-rebasedrops` is `supdb` with a partition's sparse block forms
dropped at the look that carries its table across the merge that rewrites
it (`Options::rebase_recuts_sparse` off), `supdb-settleshedunbound` with
the fills' forms shed where their room goes while the cache's budget is
not bound (`Options::forms_settle_sheds_unbound`), and
`supdb-rebasedropsshed` with both, the default as it stood before the two;
`supdb-settlegallop`, `supdb-settleformnear`, `supdb-settlepatchwhole`,
`supdb-settlevaluenear` and `supdb-settletablenear` are `supdb` with one of
a settle's asks ahead taken away -- each raw resolve a gallop over the
heads where its stride is planned (`Options::settle_seek_ahead`), the next
form's header read where its buffers are asked for
(`Options::settle_form_ahead`), a copy patched by its rank asked for whole
(`Options::settle_patch_at_cut`), a written chunk's header asked for
without its value (`Options::settle_value_ahead`), the block table's own
lines not asked for (`Options::settle_table_ahead`) -- and
`supdb-settlenoahead` with all five, the loops as they stood;
`supdb-headslook` is `supdb` with one look at a partition's heads'
residency standing in for a settle's asks of the kernel for a hundred
milliseconds (`Options::heads_look_ms`);
`supdb-headsmapped` is `supdb` with the ordered indexes' heads read
through their mappings throughout, no copy of a raw-served partition's
held in the process's own memory out of core (`Options::heads_owned`
off);
`supdb-zpointwhole` is `supdb` with a point read through a form file
decoding its group whole into the handle's memo at every miss, no decode
of a first-touched group only as far as its key and no admission at the
second touch (`Options::zpages_point_part` off), `supdb-znopointkeys`
with no table of where the keys read through the memo lie
(`Options::zpages_point_keys` off), and `supdb-zpointplain` with both
off, the point read through the form as it stood; `supdb-zscanputs` is
`supdb` with every decode of a walk through a form file put in the memo,
no first touch of a group decoded into the cursor's own buffer
(`Options::zpages_scan_admit` off), and `supdb-zmemoplain` with all three
off, the memo as it stood; `supdb-zwalkwhole` is `supdb` with every group
a walk opens through a form file decoded whole, none only as far as the
walk reads (`Options::zpages_walk_part` off); `supdb-zbulkmemo` is
`supdb` with every decode of the bulk walk through a form file
(`ZFile::scan_at`) put in the memo, no first touch decoded into the
thread's own buffer (`Options::zpages_bulk_admit` off), and
`supdb-zbulknoahead` with the bulk walk asking for no group's lines ahead
of its open (`Options::zpages_bulk_ahead` off), `supdb-zbulkpart` with
its own decode of the group it ends inside made only as far as it reads
(`Options::zpages_bulk_part` on), and `supdb-zbulkaheadwithin` with its
ask made for the next group of a page as well as the next page's head
(`Options::zpages_bulk_ahead_within`), and `supdb-zbulksearch` with the
fence searched at every page and the memo asked twice a group
(`Options::zpages_bulk_steps` off), and `supdb-zflatshort` with the flat
LZ4 decoder lent the fast loop's slack alone, so each group's last
sequences go the fast loop's way (`Options::zpages_flat_slack` off);
`supdb-noscanrawahead` is `supdb` with a walk of a partition's raw
records asking for none of them ahead of it (`Options::scan_raw_ahead`
off), `supdb-scanrawahead` with the ask made on every store, within the
last-level cache or past it (`Options::scan_raw_ahead_past_llc` off), and
`supdb-scanrawpaced` with it made a kilobyte ahead as the walk goes
(`Options::scan_raw_ahead_lead`); `supdb-settlegated` and `supdb-ingestsettlegated` are `supdb` and
`supdb-ingest` filing a commit's batch at the write only where the
partitions' data passes the last-level cache
(`Options::forms_settle_past_llc`); `supdb-readhashes` and
`supdb-ingestreadhashes` are `supdb` and `supdb-ingest` with a point read
hashing its key in each source it consults (`Options::read_hash_once`
off), and `supdb-readnoahead` and `supdb-ingestreadnoahead` with it asking
for the memtable's slot alone ahead of its probes
(`Options::read_lines_ahead` off); `supdb-settlebuildsfiled` and
`supdb-ingestsettlebuildsfiled` are `supdb` and `supdb-ingest` with a
burst's batch filed in the commit building the forms its settle filed into
(`Options::forms_settle_builds_filed`); `supdb-ingestpromote` is
`supdb-ingest` with a block the reads have taken 256 entries from held as a
merged copy beside its cheap form (`Options::promote_entries`);
`supdb-convert16` and `supdb-ingestconvert16` are `supdb` and
`supdb-ingest` with the upkeep thread's fill converting a sparse form to a
copy only at the dense count, the shape before a light form of four deltas
or more converted (`Options::forms_convert_from`), and
`supdb-densefrom` and `supdb-ingestdensefrom` take the line from
`DENSEFROM`, with the reads a form takes first from `CONVREADS` and the
writer's fills, the yields and the walk's crossing from `CONVWRITER`,
`CONVSTRICT` and `CONVWALK` (`Options::forms_convert_reads`,
`forms_convert_light_writer`, `forms_convert_light_yields`,
`forms_convert_at_walk`); `supdb-formahead`, `supdb-sparsespan` and
`supdb-runsheld`, with their `supdb-ingest` siblings, are the scan's seek
asking for the first two blocks' form headers
(`Options::scan_form_ahead`), a sparse form asked for over the walk's share
of it (`Options::scan_prefetch_sparse_span`) and a partition walk's raw
runs through one walker (`Options::scan_runs_held`), and
`supdb-scanlevers` and `supdb-ingestscanlevers` the three together;
`supdb-widefull` and `supdb-ingestwidefull` merge a wide block's sources
whole for a scan, where the default stops at the scan's limit
(`Options::scan_wide_capped`), `supdb-lonetombs` and
`supdb-ingestlonetombs` search every overlay key's sources for its newest
tombstone, a lone source's too (`Options::emit_lone_unsearched`), and
`supdb-widewalks` and `supdb-ingestwidewalks` walk a block wide by its
count of keys past the end for as long as it is, where the default copies
it once its walks have paid (`Options::forms_copy_hot_wide`), and
`supdb-widecopyfixed` and `supdb-ingestwidecopyfixed` copy it at the walk a
fixed ratio of a walk to a hundred copied keys names, where the default
copies it once the keys its walks merged reach the entries the copy will
merge (`Options::forms_copy_wide_priced`);
`supdb-pacesyncsbatch` holds a syncing commit's paced batch within the
share or the batch, the larger, and `supdb-pacesyncsthresholds` holds a
batch of a twentieth of the store and at most 2048 writes within the share
alone and paces no batch under 256 writes
(`Options::upkeep_pace_syncs_to_share`), where the default holds a
commit for its batch's filing where the store's own runs of commits
between scans make a scan the likelier next operation, and paces every
other batch within the backlog bound (`Options::upkeep_pace_syncs_model`);
`supdb-walaheadbeside` writes the log's pre-write on a helper once the
buying commit has synced, where the default writes it ahead of the
commit's frames on the writer's path (`Options::wal_ahead_beside`,
refuted);
`supdb-probestwice` and `supdb-ingestprobestwice` have a point read over a
store with tombstones probe every source again after its tombstone pass,
where the default keeps what the pass found of each source
(`Options::read_probes_once`);
`supdb-pointexts` and `supdb-ingestpointexts` have a point read rebuild
the extent of every record it reads and walk the run by it, where the
default takes the values of the common record, the compact record with a
fixed run, from the record where it lies (`Options::point_fixed`), and
`supdb-pointsources` and `supdb-ingestpointsources` have every point read
take the general read of its sources, where the default reads a partition
and the live table alone, or the partition, its pieces, the frozen tables
and the live one in a single pass, wherever each holds the key in its
common shape (`Options::point_lone`), and
`supdb-nopool` and `supdb-ingestnopool` unmap every block a table gives
back at its drop, where the default keeps them for the next tables
(`Options::blocks_pool_bytes`);
`supdb-layersasone` and `supdb-ingestlayersasone` have that single pass
set up for every source before it asks one, where the default asks the
live table first and ends there at a tombstone, with the pieces over the
key's partition placed at the state's publish
(`Options::point_layers_lean`);
`supdb-zhotresident` is `supdb` with the hot-raw fill asking for the
partitions the reads have not skewed by how much of their records the cache
holds, most first (`Options::zpages_hot_fill_resident_first`);
`supdb-zrewarminstall` is `supdb` with the controller's install making a
rewarm due, so the form files short of resident are asked for at once
(`Options::zpages_rewarm_at_install`); `supdb-zhotfillquiet` is `supdb` with
the hot-raw fill's quiet looks taking the growth share into their room
(`Options::zpages_hot_fill_quiet`);
`supdb-zpromote` is `supdb`
with a block that scans have walked a block's worth of entries held as a
merged copy in its slot under the form file (`Options::promote_entries` at
sixty-four with `zpages_promote_copies`), and `supdb-zpromotestarts` the
same with the scan start cache beside it (`Options::scan_start_cache`), so
that a scan from a key scanned from before finds its block's copy with no
seek through the form; `supdb-zhotstarts2` and `supdb-zhotstarts3` are
`supdb` with a scan that starts in a block scans have started in twice,
or three times, holding the blocks it walks as copies under the form
(`Options::promote_starts`), and `supdb-nohotstarts` with none held so;
`supdb-formsoffkept` is `supdb` whose writer, its block forms given up on a
reading of its scans, keeps them off until its next scan whatever it
commits meanwhile (`Options::scan_forms_off_stale_writes` at zero), and
`supdb-settleroomstill` with the room its commits' fills build in closed
for a second by any growth of the memory group's refaults since the last
reading, however old (`Options::forms_settle_room_pressure` off);
`supdb-snapdrops` is `supdb` whose handles, and whose writer on the merge
paths, drop their scan snapshot at every publish their look has no tables
to carry across, a merge's or a seal's landing among them
(`Options::snapshot_stands` off); `supdb-mergedropscovered` with its
merges dropping behind them the raw records of an input partition its form
file serves (`Options::merge_drops_covered`), and
`supdb-sameblocksrecords` with the landing's question whether a rewritten
partition cuts the same blocks asked of the records whatever the ordered
indexes hold (`Options::same_blocks_from_index` off), and
`supdb-mergedropsrecords` with both, the shape the drop was first priced
in;
`supdb-applydeaf` and `supdb-heldpartapplydeaf` are `supdb` and
`supdb-heldpart` with the upkeep thread's settle hearing the ask to give
its forms up only once a batch's writes are applied, the shape before it
heard it between them (`Options::settle_apply_looks` off);
`supdb-zgroup1k` is `supdb` with the form's pages cut into groups of a
kibibyte of records where the default cuts at two
(`Options::zpages_group_bytes`);
`supdb-cache64tofitzpagesdropparse` and `supdb-cache64tofitautozpagesparse`
are the forced form with the drop and the combined arm with their
block-coded groups written by the engine's parsing encoder
(`Options::zpages_parse`), the same block format in fewer sequences;
`supdb-cache64tofitzpagesdropflexdec` and `supdb-cache64tofitautozpagesflexdec`
are the same two with their groups decoded by `lz4_flex` and not the engine's
own LZ4 decoder (`Options::zpages_own_decoder` off);
`supdb-cache64tofitautozpagescodingfixed` is the combined arm with the coding
of its form files the options' block coding wherever the controller builds
(`Options::zpages_coding_auto` off), where the default's selector picks the
raw tails where the model predicts that form fits the fill share of the
budget (`zselect::FORM_FILL`) and the block coding otherwise;
`supdb-cache64tofitzpagesrecordrawdecode` is the forced raw-tail form with
the block cache whose scans decode a group whole before walking it
(`Options::zpages_inplace_walk` off), where the default reads a raw-tail
group record by record where it lies;
`supdb-cache64tofitautozpagesperrun` is the combined arm with a block read
through a cursor a run, a seek a cut and a read by rank a replaced record
(`Options::zpages_block_cursor` off), where the default reads a block through
one cursor held across it; `supdb-cache64tofitautozpagesmemo4`,
`supdb-cache64tofitautozpagesmemo16` and `supdb-cache64tofitautozpagesmemo32`
are the combined arm with the memo of decoded groups capped at four, sixteen
and thirty-two mebibytes (`Options::zpages_memo_bytes`), where the default
caps it at eight. The
forced arm's
`sync` builds the form files, so its load carries the build, and in memory
it reads slower than the raw form: it is an arm for the bound, not a
default.

`full`'s top is a function of the machine, not a constant, so its curve
crosses the memory line everywhere it runs — the 16 GB box and the 4 GB VM
alike. It is also why `full` is not a job with a timeout on it: on a 16 GiB
M2 the top it asks for is 222 million keys, which the ladder rounds up to its
300-million rung, and the ladder measured 344s at 300 000
against 19 815s at ten million — about 4.3× a rung for 3.3× the keys.

Do not size a run from that. It is a whole-rung figure averaged over seven
arms, and per arm the law holds for one engine and breaks for the other. One
pass at ten million took supdb 467s and LMDB 665s; at thirty million, LMDB
2 624s — 3.9×, as the ladder says — and supdb 10 288s, which is 22×. A pass
at a hundred million then ran 27.5 hours without supdb finishing it, already
past 9.6× its own thirty-million pass. Size a run from the arm that is slowest
at the rung you want, and treat any rung past the one you have measured as
unbounded until you have. (The run those figures come from also carried an
ordered-index leak, since fixed, so supdb's share of them is an upper bound.) The
out-of-core regime is where an embedded store on a small VM lives, and the
old suite's largest run (100 MB) never entered it.

A rep is one complete pass of a workload for one arm. Arms are round-robined
within a rep, in the rep's own order; one warmup pass is discarded where the arms share the process,
and none is run where each pass has a process of its own.

`bench ab` is the instrument for choosing between two arms; the series is
not. For a question whose answer is a count -- the faults, refaults and
bytes an operation takes under a bound, the controller's counters, the
group's memory -- `scripts/zram.sh` runs it with the stores on a RAM-backed
block device, where a fault costs a tenth of the disk's and the counts are
the disk's own; its rates are nobody's, the table says so, `run` refuses
such a device, and a row of the series never comes from one.
It runs both in one process with the order swapped every other rep,
so neither stands first more often than the other, pairs them rep by rep
so a drift that lifts or drops both cancels, and reports a sign test over
the pairs rather than two medians. It also reports what the engine counts
-- forms held, snapshot builds, snapshot merges -- because a count is
exact where a whole-pass throughput is not. The first question put to it
had defeated three rows of this series: maintaining the canonical forms
regardless read 1.156x, then 1.186x, then 1.247x the other way on the
threaded scan mix. Fifteen pairs give it as 1.075x on thirteen of fifteen
(p 0.007) and `scan-lag` at full lag as 0.859x on fourteen of fifteen
(p 0.001) -- a real trade rather than a coin, and neither sign is the one
a single row happened to show.

The counts are the half that no timing gives, and they have to be read
as carefully as a timing. Maintaining regardless holds 3,099 forms and
2.8 MB at the end of a pass against 1,537 and 1.3 MB, twice the memory,
while reads take a form 24,225 times either way, on 6,000 of 12,000
scans through a caller's handle. That equality was read here as "the
forms built at a commit are not the ones read", and it is not: both arms
maintain by the end of a pass, since the gate moves when maintenance
starts and not whether it happens. The arm that actually separates them
is `supdb-settle`, which settles at a commit and builds no form -- takes
fall to zero and the threaded scan mix to 0.585x on four threads, all
fifteen pairs. Forms at a commit are worth 1.71x there and cost 1.172x
on `scan-lag` and 1.130x on ycsb-E. A count says what happened; which
two things to put beside it is still the hard part.

Swept over `--len`, `ab` separates what a scan pays once from what it
pays per entry, which is the difference between a structural cost and a
loop. Four threads at a hundred thousand keys, seven pairs a point,
against LMDB, fitting microseconds per scan over lengths 1, 10, 100 and
1000:

| | fixed per scan | per entry |
|---|---|---|
| `scan`, drained | 232 ns vs 126 (1.84x) | 3.99 ns vs 4.81 (**0.83x**) |
| `scan-mixed`, unsealed keys | 301 ns vs 134 (2.24x) | 6.91 ns vs 5.84 (1.18x) |

So the walk itself is faster than LMDB's and the losses are two things
that can be named: a fixed cost of about 230-300 ns a scan against its
130, which is the whole of why short scans read 1.7x to 2.0x behind, and
an unsealed key costing 6.91 ns against this engine's own 3.99 on a
drained store. At a length of a hundred those are 167 ns and 290 ns of a
993 ns scan, and closing both would put `scan-mixed` at about 0.70 us
against LMDB's 0.682. That is what the aggregate throughput of a row
cannot tell anyone, and it took four `ab` runs.

A counter has to be read where the thing happens. These said no read ever
took a form until the instrument was fixed: a pass opens two stores, the
loaded one and a fresh one for the shuffled load and the lag sweep, and
the counters were read from the second, where no reader handle scans at
all. Use `ab` for an option; use the series for a commit.

**`ab` has a control, and it is an arm against itself.** `--arms
supdb,supdb` runs one arm twice under the same alternation, so every
difference it reports is the instrument's. Over three dozen quantities a
sign test at one in twenty marks one or two by chance, and the control
did: two runs at a hundred thousand keys marked ycsb-F ten of ten at
p=0.002, and then the load and the scan two of twelve at p=0.039 with
ycsb-F back at five of twelve. So `ab` marks a quantity once at p<0.05
and twice only where Holm's step-down holds it for the whole table, and
its last line says how many a coin would have marked. A single mark is
a place to look, and `--pairs` prints the pairs rep by rep to look with;
it is not a result. The order is the rep's parity, not the name: by name
an arm against itself was always A, and the control measured standing
first instead.

**The arm order is the same in every rep, and the arm that goes first pays
for it.** Interleaving was meant to spread a drifting machine across the
arms, and it does, but position is not drift: `plan.arms[0]` is first in
every rep, so whatever a rep's first pass pays it pays in the same arm every
time. Measured over four rows at one commit, every supdb arm beat `supdb` on
the load -- 1.041x, 1.076x, 1.058x, 1.072x, 1.072x for the arms in positions
two to six -- and `supdb-cache256`, whose budget is above anything the quick
ladder reaches, was 1.072x with fifteen of sixteen rungs ahead. On
`scan-lag` at full lag the same arm was 1.083x. Rotating the roster so that
one arm ran first instead inverted both: the arm that had been 1.076x on the
load became 0.934x, and 1.081x on `scan-lag` became 0.943x. So a cross-arm
ratio against `supdb` on those two quantities carries about 7% that belongs
to the order, and the direction always favours the arm being tried. What
survives the swap is what the suite can say: `scan-mixed` on four threads
read 1.135x with the arm third and 1.136x with it first.

What the penalty is made of, measured by timing each pass's load in two
parts and printing it by position. It is a fixed cost and not a rate: the
arm at position zero was dearer than the five behind it by 1.167x at ten
thousand keys, 1.062x at thirty, 1.100x at a hundred and 0.979x at three
hundred -- a few milliseconds, which is a fifth of a twelve-millisecond
load and a hundredth of a three-hundred-millisecond one. It is not the
teardown: removing the store a pass leaves took 0 to 6 ms for every arm
alike, position zero included. Part of it is the device: syncing and
letting it settle before each pass cut the penalty to 1.067x, 1.056x and
1.019x at the first three rungs, so the first arm of a rep does wait on
what the pass before it queued -- position zero is the only arm whose
predecessor is the previous rep's last, the buffered RocksDB, which never
flushes and hands the kernel its memtable at close. A sync without the
settle did not reproduce that, so queued writeback is part of the cause
and not all of it.

Two corrections were tried and neither is confirmed, so neither landed. A
discarded pass at the head of every rep, so that no measured arm stands
first -- the rule rep zero already follows one rung up -- removed the
penalty at a hundred thousand keys in one run (1.095x to 1.016x) and left
it at ten and thirty thousand; made a whole discarded pass rather than a
load, it removed it at thirty thousand (1.143x to 1.039x) and left it at a
hundred. The scatter is the instrument, not the fix: the same statistic on
`ycsb-C` and on `scan`, where the arms differ by an option that cannot move
either much, wandered between 0.838x and 1.059x across those runs. One run
of five reps cannot resolve a six-to-fifteen percent effect at these rungs,
so confirming any fix needs about three rows per condition, and what is
written above survives only because the rotation test compares one
quantity between two orderings rather than across conditions.

Nothing here corrects for it yet, then, and not because the interventions
are unclean so much as unmeasured: at the two smallest rungs a load is 11-37 ms
and settling the device before each pass moves it by about as much as the
bias does, so the cure is inside the error of the disease. Rotating the
roster would spread the cost rather than remove it, and with twelve arms
and five reps it cannot spread it evenly, so it would trade a bias that is
named for one that is not. Until the residual is found, read a cross-arm
ratio on `load` or `scan-lag` against `supdb` as carrying a few percent
that is the order's, and confirm any ratio worth acting on by running the
roster with the arm somewhere else.

Disk, because a run has run a host out of it. One pass builds its store and
the store is dropped when the pass ends, so the peak is one arm's, never the
ladder's or the matrix's: measured, about 3.1x the rung's records at the
small rungs and 1.9x at a hundred million, where a fixed seal size amortises
over more keys. LMDB's map is sized at three times the records but grows with
what is written, so it costs its data and not its map. The scan floor's file
is reclaimed once the floors are measured rather than held for the rung
phase, and a rung whose filesystem cannot hold it is refused before it
starts rather than dying on ENOSPC hours in.

## Rows

One file per run: `runs/<scale>/<utc>-<engine-sha7>.json`. Nothing in it is
derived; everything is what was read or measured.

The file is written when each rung finishes, not once at the end, and every
write replaces the last — so the row on disk always holds the rungs that
have completed. Two `full` runs were lost whole for want of that: both were
killed by a job timeout, the artifact step never ran, and the only survivor
was whatever the log had printed. A rung past the memory line takes days,
which is long enough that the rungs below it must not depend on it. The file is JSON; this is
its shape in outline:

```
utc, sha, rustc, build, scale
machine:
  arch, cpu_model, cpus, mem_total_kb, page_size,
  cache_line, cache_line_detected, l1d, l2, l3,
  kernel, governor, thp, smt_on, pmu_available, aslr_disabled,
  virtualised
measurements[]:
  workload, arm, size, quantity, unit, samples[]
```

`size` is the ladder rung in keys. The floors carry no size.

`build` is the flags every engine was compiled with: the Rust flags cargo
passed and the C and C++ flags the comparators' builds read. A resume is held
to it as it is to `sha` and `rustc`.

`samples` is the raw per-rep values — three, five or seven floats. Median,
confidence interval (CI) and spread are computed when the series is read, so a change to the statistic
recomputes history rather than stranding it.

`machine` is read, not classified. The class — which rows are comparable —
is derived when reading `runs/`, from `arch`, `cpu_model`, `cpus`,
`mem_total_kb` and `virtualised`. Change the classifier and history
re-buckets. `virtualised` is new: `kvm`, `firecracker`, `none`, from DMI or
the cpuinfo hypervisor flag. A noisy VM is a class like any other.

Rows are committed like any other change. `quick` runs on GitHub Actions write theirs as
a workflow artifact; a person commits the ones worth keeping. Bands come from
whatever is in `runs/`.

## Error bars

For each measurement, the CI is a percentile bootstrap of the median over its
samples, seeded from the values so it recomputes identically. With five to
seven samples that interval is essentially the sample range — coarse, and
true. It makes the gate conservative on a noisy machine, which is the right
direction to be wrong in.

## The gate

For each (class, workload, arm, size, quantity), take the last 10 rows at
the same scale in `runs/` for that class. The new row **regresses** if its CI lies
entirely on the worse side of every one of those rows' CIs. A row with a
regression fails. A row better than every prior CI is flagged, not failed:
it is either a win or a broken measurement, and a person should know which.

Fewer than three prior rows: no band, and the gate says so.

A row with a pass killed under its bound fails whatever its cells read,
and the gate names each kill: its roster did not fit the bound, which is
the number to move. That holds a kill in a rep the run cut and took
again, which the row keeps beside the retake's cells.

### The machine is judged first

A class is the architecture, the CPU model, the core count, memory and
whether the host is virtualised — which does not pin the host a guest lands
on. So a row is read for its machine before it is read for its engine, from
two controls the row already carries.

**The comparators**, which are exact. LMDB and RocksDB are measured in the
same process as the arms, interleaved within a rep, over the same data, and
no engine change can touch their code. So a comparator below its own window
is this row's own statement that this machine is slower at that workload
and quantity, and an arm's regression there gets **no verdict**. It is a
statement about a workload and a quantity, not about the row.

**The floors**, which are coarse and global. When a floor's median is below
every prior median in the window, every quantity that moves with the
machine gets no verdict. A floor is judged on medians where an engine's
quantity is judged on disjoint CIs, and the asymmetry is deliberate: a
regression claim costs a day when it is wrong, so it must survive the
noise; a control costs a rerun, so it must survive a bad machine. The CI
rule was tried first and is useless here — a floor's samples range over a
factor of two inside one run, so its CI overlaps the window on a host where
LMDB's own scan ran at a third of its band.

The wal, scan, mem and page floors are judged on that one side, below:
a page that costs less or a chase that runs faster is a host that got
better and takes the engine's cells with it. The two seek floors are
judged on both sides: a seek faster than every prior row's is the host
serving the device's reads from a cache the guest cannot see, which
flatters every out-of-core cell under it, so a bounded row whose seek
floor is above its window withholds the machine's verdicts as one below
it does.

Either control withholds; neither ever fails. A floor or a comparator below
its window is the machine, and the run did not choose its machine. What
keeps its verdict whatever they say is `device_bytes_per_byte` and
`bytes_on_disk_per_byte`: counts of what the engine wrote and stored,
which came back identical to three decimals across hosts that moved every
rate by half, and the device's count repeats between reps to a fortieth
at the smallest rung and to three places at the quick scale's top.

The case this answers cost a day. A quick row failed with 121 of 1,106
quantities regressed; LMDB's scan at three hundred thousand keys read a
third of its window, ten of eleven workloads had a comparator among their
regressions, and the row's own wal floor stood at 0.74 of the window's
lowest. A second row on the same host repeated it. Both now read "no
verdict", and the same rows with their floors raised by hand still fail on
what the comparators do not explain, which is the check that the control
did not simply switch the gate off.

The price is a verdict withheld when the machine dips and the engine is
fine. Over the twenty-six rows banked in this class, the floors call the
machine out of band on five, and in only one of those does that withhold a
verdict that would otherwise have been given.

That is the whole rule. The window is the only parameter and it is stated
once, here.

## Figures

A figure states one thing, and the thing is its title — a sentence, not a
label: *Point reads stay ahead of LMDB until the store leaves memory*, not
*Read throughput vs. keys*.

The form is a curve per arm over the size ladder. Never a bar chart of one
size: a bar hides the knee, and the knee is the finding.

- x is store size in keys, log scale, ticks at the ladder rungs and nowhere
  else. y is the quantity; linear from zero unless the range forces log.
- One curve per arm: the default in ink, the shipping option in one accent,
  both comparators in one grey told apart by dash. The palette was computed,
  not chosen — an all-grey ladder failed the normal-vision separation check
  between its two lightest greys. Each curve is labelled at its right end in
  its own colour. There is no legend.
- The CI is a light band behind the curve. No whiskers, no markers unless
  the points are sparse enough to need them.
- A vertical rule where the store crosses `mem_total`, labelled *memory*.
  A horizontal rule for the floor where one applies, labelled *mmap floor*
  or *one-barrier floor*; a floor more than three times above every curve
  would flatten them into the axis, so it is stated in a note instead.
- Two axes and nothing else: no frame, no gridlines, no fill, no shadow.
  Tick labels are sparse and in the unit's natural form — 10⁴, 10⁵, not
  10000, 100000 — with the unit stated once on the axis.
- The title is the message in numbers: supdb's factor against each
  comparator at the top rung, in whichever direction the quantity is good,
  supdb being the guarantee's own arm of it (`supdb`, `supdb-ingest`,
  `supdb-held`). The context and the provenance (class, engine commit,
  date, reps) are the two lines under it.
- A figure is a comparison: in the memory guarantee, whose two arms do
  not run the same workloads, a cell one arm has alone is drawn nowhere.
- One typeface, two sizes. Black on white. A palette that reads in
  greyscale and to a colour-blind reader.

The rules are Doumont's: maximise the signal-to-noise ratio, put the message
where the eye lands first, and remove anything the reader would not miss.
Every figure is SVG, drawn from `runs/` by one program, so a figure that
disagrees with the data is a bug in that program and not a stale file.

The set it draws is committed under `docs/figures/<scale>/<class>/`, with
`latest/` a copy of the newest row's class so the README can embed a
figure by a path that survives a change of host, and the checks hold the
committed set to the rows: `bench/scripts/figures.sh --check` (the
`figures` group) draws the set again and fails where the committed one
differs, so a committed figure is never older than its rows and never
edited by hand. A row's banking commit redraws them
(`sh bench/scripts/figures.sh`), and a change to the renderer redraws
every one, which is the diff that shows what the change did.

## Machines

The series is columns, one per class. Nothing is the canonical machine. A
figure is drawn per class from the class's rows, stamped with its engine
commit and date.

## Where the old suite went

Removed: the claims file, the results archive, the verifier, the committed
figures, the plan files, and the internal and browser experiments. Its
reasoning is in the history of the supdb-bench repository for anyone who
wants it. The browser reader's correctness checks -- three readers agreeing,
ranges exact, dictionary walks matching -- are engine tests and moved there.
The two floors became workloads.

## What stays true from before

Interleave the arms. Never compare two separate runs. Never run two timing
benchmarks at once. Two rows is not a band. Those are why a red is believed.
