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
| `load` | n keys in key order, 100-byte values, a commit per batch under the arm's guarantee | ops/s, device bytes written per byte stored, bytes on disk per byte stored, p99 µs of a commit |
| `load-shuffled` | the same keys in shuffled order | ops/s, p99 µs of a commit |
| `read` | uniform point reads over the loaded set, on one thread and again on each of the class's reader-thread counts: two, doubling, one fewer than its cores | reads/s, p99 µs; reads/s per thread count |
| `scan` | `size/100` scans of 100 entries, from uniform random starts, on one thread; `size` scans a thread again on each of the class's reader-thread counts | entries/s; entries/s per thread count |
| `ycsb` | mixes A–F in YCSB's core proportions but not its key distributions, on the loaded store: a Zipfian over the key space itself (the hot keys the lowest, contiguous) and D's reads uniform, a sixth of the keys in operations per mix | ops/s per mix |
| `scan-mixed` | the threaded `scan` passes again on the store the six mixes leave | entries/s per thread count |
| `ycsbs` | core A–F again, on the store `scan-mixed` leaves, with YCSB's own key distributions: its scrambled Zipfian for A, B, C, E and F, and the latest distribution for D | ops/s per mix |
| `threads` | `threads-A`, `threads-A-uniform`, `threads-RMW` and `threads-RMW-uniform`, on a store of their own, loaded in key order: point reads and updates from several threads at once, half reads and half updates (`A`) or every operation a read-modify-write (`RMW`), under YCSB's scrambled Zipfian or uniform keys. A read-modify-write is atomic where the engine has one: FASTER's `Rmw`, and supdb's, a handle's `Reader::rmw` or, with one writer, a read through the thread's handle and a put through the writer, each thread's puts made a hundred at a time in one hold of the writer and a put whose key another thread wrote since the read made over the writer's own read in that hold, the handle reading the writer's staged puts; elsewhere it is a get and a put, which another thread's update between them is lost to; on one thread and then on each of the class's reader-thread counts, a store's worth of operations a thread, each thread's updates committed a hundred at a time. In a row in core for the arms of the guarantee FASTER's is, whose comparator's own benchmark they are; `--passes mixes-threaded` runs them for every arm, a row of which is written under `runs/passes/` | ops/s per thread count |
| `scan-lag` | on the store the shuffled load leaves, the keys updated in slices to 0, 1, 10 and 100% of the store, each slice a burst of batches followed by the `scan` workload's scans with nothing merged between | entries/s of each point's scans; updates/s of each point's burst |
| `snapshot-hold` | in core, on the store the lag sweep leaves, after its last point and its counts: the store synced and its background work done (`Engine::compact`), a snapshot taken -- supdb's `Reader::snapshot`, LMDB's read transaction, RocksDB's snapshot -- every key updated once in key order with nothing held and then again with the snapshot held, the store synced and its background work done after each; nothing timed, and no cell for an arm with no snapshot, nor off Linux, where no `/proc` gives the held files or the anonymous bytes | bytes on disk (the store's files, and the files it removed and still holds open or mapped) and the process's anonymous bytes: what the held rewrite grew each by less what the first did, per byte stored |
| `recover` | a fresh store given the `load` workload's batches by a process of its own, each committed under the arm's guarantee with no sync behind the last, and one batch more staged and never committed; the process killed there, and the store it left opened in the run's process; then, outside that clock, the recovered store closed, its files synced and dropped from the page cache, and opened again cold under the arm's own options and, for a supdb arm, with the check of its key sections off and with it made at a piece's first read, in an order that turns | open ms, first read µs; for a buffered arm, acknowledged batches not recovered; cold open ms and the bytes it read from the device under each check; for a supdb arm, the log's bytes the open replayed, the live table's, and the seal threshold |
| `recover-shuffled` | the same after the `load-shuffled` workload's batches | the same |
| `beside` | on the store the lag sweep leaves, last: the arm's own handle updates keys drawn uniformly over the store, a store's worth (the divided count out of core), in batches, while one thread of its own reads keys drawn uniformly, every read and every commit timed; the reader takes the last commit before the read that follows it (`ThreadReader::fresh`, a new read transaction for LMDB and nothing for the engines whose every read takes the state standing), so each engine's reads see what its own handle would and no reader holds a writer's pages | reads/s, p50, p99 and p99.9 µs of a read; p99 and p99.9 µs of a commit; updates/s |
| `multi` | on a store of its own, keys of eight values each: `size` values over `size/8` keys, given a value a key a round over eight rounds, each round the keys in an order of its own and committed in the plan's batches, then uniform point reads of a key's every value. supdb appends a value to its key and reads a key whole (`Engine::appends`); an engine of one value a key keeps them in the form for keys of several values that read faster for it in this shape (`engines::multimap_form`): LMDB as the sorted duplicates of an `MDB_DUPSORT` database read by `MDB_SET` and `MDB_NEXT_DUP` where its values fit its key size, and RocksDB under the key and the round's four bytes, big-endian, read by a scan of as many entries from the first, the form its "Prefix Seek" page names multi-maps as the motivating case for read slower for it (below) (`multi.rs`) | values/s appended, the closing sync in the window; keys/s read whole; p99 µs of a key's read |
| `heldout` | the held-out workload: `multi`'s machinery over a shape no other workload has, random ids for keys, one to sixteen values a key and values of 8 bytes to 4 KiB drawn log-uniformly, inline and in value blocks both (`multi::HELDOUT`). In a release's row alone (`bench run --release`): no pairing and no other row runs it and no list of passes names it, so every default is chosen without it and read on it once, at the release | the same |
| `wal-floor` | framed 1,000-record batches appended to one file, one `fdatasync` each, no engine | ops/s |
| `scan-floor` | one `mmap` sequential walk of a file the top rung's size (capped at 4 GiB), no engine | bytes/s |
| `mem-floor` | one dependent load at a time around a permutation of a 64 MiB buffer's cache lines, no engine | chases/s |
| `page-floor` | one first touch per page of a fresh anonymous mapping of a thousand pages, the mapping held to the row's end; sampled with the other floors and again after every rep of every rung, no engine: the price of a page inside the pool every store is primed with (below) | pages/s |
| `seek-floor` | bounded rows only: 1,024 reads of one page at page-aligned uniform offsets of the scan floor's file, its pages dropped from the cache first (`posix_fadvise(DONTNEED)`) and the kernel's readahead asked off (`RANDOM`), each read timed on its own; sampled with the other floors and after every rep of every rung, no engine: the device's random read, which every out-of-core point read costs before an engine adds anything | p50 µs, p99 µs |
| `seek-floor-again` | the same offsets after a second drop | p50 µs, p99 µs |

Every timed pass lasts at least a tenth of a second, its count of
operations and then more of the same; a load is made again until its loads
have lasted it ("The minimum pass", below).

A read or a scan consumes what it returns: every value is copied out, into
the reading thread's own buffer, on every arm, in the workloads above and in
the mixes. A caller gets a value to use it, and a read that only measured the
length of what it was lent priced the lookup and nothing after it.

A load's cell ends where the arm's guarantee is met, at the engine's sync,
and what the engine still has running in the background then is not waited
for, as a comparator's compaction after its last write is not. For an arm
whose flush leaves partitioning to the background
(`Options::partition_on_flush` off), a merge in flight at the sync runs on
past the cell: the load's phases line says whether one was and its inputs'
size (`in_flight_at_sync`), and the lag sweep's first point, which syncs and
settles outside every timed window, pays it. The first row after the sync
stopped joining such a merge is a definition step for those arms' shuffled
load, banked on its controls.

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
- `long`: a namespace of forty-eight bytes every key shares
  (`workload::LONG_PREFIX`), then the numbered key's sixteen digits, what an
  application's composite keys -- tenant, region, table, row -- look like
  to a store. Neighbours agree for sixty bytes and more, so the bounds an
  engine keeps between its pieces of the key space are longer than any
  sixteen-byte key's, and the stored bytes a key are sixty-four. FASTER's
  arm takes sixteen-byte keys alone: a row of this shape runs the roster
  without it, and says so in its header line and in the row itself
  (`Row::left_out`), and a run or a pairing that names it is refused
  before anything is measured (`engines::takes_record`).

The workloads, the sizes and the quantities are the same over any shape. What
differs is what an engine can make of a key, which is part of what is
measured: a partition whose keys are a run of numbers can have its values
read by arithmetic on the key, and one of random ids cannot. So each shape
is a series of its own: a row of ids carries its shape (`Row::keys`; a row
of numbered keys says nothing of them, so the rows before the field read as
they did), its class ends in `/kids` (`/klong` for the long keys), the gate
holds it to rows of its shape on its machine and bound alone, and the figures draw it under its own class,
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

Under a bound the read-through is a trade between the mixes of a family,
since what the reads bring into the page cache something else leaves. For
the raw form alone at ten million keys under 1 GiB it takes C's major
faults from 0.25 an operation to 0.10 and A's from 0.056 to 0.034, and
raises E's from 0.21 to 0.23 and the scrambled E's from 0.90 to 1.1
(`SUPDB_REWARM=none` against unset, `bench ab --arms
supdb-nozpages,supdb-nozpages --size 10000000 --bound 1073741824 --passes
load,mixes,mixes-scrambled --ops-div 10 --reps 1`, at `5488cd3c`). So a
bounded row's E after the step reads more faults than its window before
it, and the engine's part is read with the step taken away: without it
the same arm's E and scrambled E fault 0.207-0.209 and 0.895-0.906 an
operation at `b3a043dc` and at `5488cd3c` alike, the two suites by turns.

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
  last cache the host names, so the two sides did not differ in what the
  premise sets apart at any size of churn tried.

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
a second failure refuses the cell with what both read: a control the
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

A refusal is a verdict on one cell, and the host can earn it as well as
the store. In about a fifth of the attempts at ten thousand keys here the
reader's warm reads cost near memory's price for the whole attempt: a
chase of the harness's own memory beside each round read 90-113 ns a step
where it read 36-55 in the other attempts, in step with the control's
rounds (r 0.87-0.94 by arm), on every vCPU, and in a third of the attempts
after the vCPUs had idled four seconds; the cold rounds read memory's price
either way. FASTER's cold get adds the fewest misses to the most fixed
work, so its first attempt failed most, 20 of 100 against supdb's 11 and
LMDB's 4, and its cell was refused most, where FASTER's own threads ran
0-0.8 ms across a cell and its reads were made cold in every cell whose
control was warm (`cold_sign supdb,lmdb-nosync,faster 10000 100`, with
`COLD_SIGN_CHASE=32768 COLD_SIGN_ROUNDS=1` for the chase and
`COLD_SIGN_SLEEP_MS=4000` for the pause, `examples/cold_sign.rs`). So the
premise's verdict is the cell's and never the run's: a refused cell is left
out of its row, named with both attempts' counts (`Row::cold_refused`), and
the run goes on, where the refusal had ended the run and every cell before
it. Placement is an attempt's, so the gate prints a refusal in some reps
of an arm's rung and fails the row on one in every rep, which is the
store's or the churn's, an engine change the churn no longer reaches as
much as a host (`gate::every_rep_refused`). And the churn itself is held to
evicting by a test of its own, since a churn broken outright reads every
cell refused and the run green: a ring of the harness's memory, chased in
the cell's order after the core's own walk and after the churn, reads the
slower after the churn by the same sign test (`run::churn_contrast`,
`the_churn_makes_memory_of_no_stores_cold`). Who ran across each side counts
the threads that lived across it alone: the process's clock books a
thread's last stretch at its exit, which for the churn's own threads came
after their join and inside the cold round, 17-59 ms over a cell's cold
rounds where every thread that outlived the cell ran under one, and it was
once read as the store's threads running.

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
row's read passes run a divided count of operations, never below a
thousand operations; its loads and bursts are whole. The divisor is the
rung's: a base of ten times the store's records over the bound, rounded
up, and the base itself for a store the bound holds (`Plan::at_rung`), the
same for every arm of the rung, and the row's audit records it beside the
ratio (`ops_div`, `store_to_bound`). A store ten times its bound waits on
the device at nearly every read, so its passes divide by a hundred and
run as long as a store at the bound's do by ten. `--ops-div` names a divisor
for every rung instead, as a pairing does. The rewrite beside the reads
(`beside`) makes a thousand commits at the least where the store holds
that many batches (`run::BESIDE_COMMITS`), so its p99.9 is of a
thousand; below that floor, at the quick rungs and a divided store of
under a million keys, the divided count binds. A tail is a quantile of
the samples it was taken over, and the row records the count of each:
every timed phase's operations (`ops`, with the phase's thread or lag
suffix), the loads' commits (`commits`), and the rewrite's reads and
commits (`reads`, `commits`). A figure draws a p99 only over a hundred
samples or more and a p99.9 over a thousand, in every rep, and a tail
whose row records no count is not drawn (`figures::tail_holds`); at ten
and thirty thousand keys a load's ten and thirty commits hold no p99, and
the rewrite's p99.9 is drawn where it made a thousand. The gate pairs every
cell as it stands; a count is judged by nothing. A phase that did no
operation in a rep refuses the row as a kill does (`gate::empty_phases`),
since its cell reads as one that did. Both loops of the rewrite are
closed: the writer times each commit as it makes it and makes the next
when it returns, and the reader times each read and reads again when it
returns, so a tail is of the operations that ran, and a stall shows as
the one operation it held up and never as the queue that would have
formed behind it in an open system with arrivals of its own. The row
says whether the store rewrote itself under those tails: the engine's own
rewrites inside the window (`rewrites`, supdb's seals and merges and
RocksDB's flushes and compactions, `Engine::rewrites`), where zero says
the tails were of a store that did not; LMDB and FASTER rewrite nothing in
the background, and record none. Ten and not thirty
because a divided pass has to outlast the engine's own adaptation: at
ten million keys a pass divided by thirty was some two seconds, and the
arm whose controller reads its faults to choose a form reached SUSPECT
as the pass ended.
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

A divided pass is a different pass, too, where its first commit pays for
what the passes before it wrote. A sync asks the device to flush its
write cache, and a flush covers every byte the device took since the
last one, whoever wrote it. On this host a sync that follows megabytes
written back with no flush asked takes 0.7 ms for each of them, 12 ms
after 16 MB, 35 after 48 and 100 after 145, in sixteen rounds of sixteen
half a second after the write, in three of four at seven and a half
seconds and in none of twenty at twenty seconds or more, the guest
having flushed nothing between: the host writes them out by itself, at a
moment the guest does not see (`python3 scripts/flushprobe.py DIR 145 7.5
12`, and the same at 16 and 48 megabytes and at waits of 0.5, 2, 12, 20
and 40 seconds, twice, at `616682e8`). The default arm's last form builds at ten
million keys leave 98 to 146 MB written so, seven seconds before B, the
first mix that writes, and B at a tenth of its operations is 0.10 to
0.17 s. B's first commit took 0.8 to 2.2 ms in eleven reps of twelve and
97 ms in the twelfth, which read 0.65 million operations a second beside
the others' 0.98 to 1.57 (`SUPDB_MIX_KINDS=1 bench ab --arms
supdb,lmdb-nordahead --size 10000000 --bound 1342177280 --passes
read,read-threaded,scan,scan-threaded,mixes --reps 3 --ops-div 10`, four
times, at `f3380150`, whose `commit_first_us` is that commit's time);
under `strace -f -T` at `5488cd3c`, both arms the default, it took 60 to
96 ms in five passes of six, the calls of the fast pass and the slow
ones the same and the device's flush time across the sync equal to the
sync's. With the
store's filesystem synced once a second beside the run (`sync -f`), no
rep of thirty read under 0.96 million a second, at `f3380150` and at
`5fea7c09` and `5488cd3c`, whose B is then one cell: 1.03 to 1.54 million a second in twelve reps
of the one and 0.96 to 1.47 in twelve of the other, the two binaries by
turns in two sittings and both orders, with LMDB's own B beside them at
0.35 to 0.44 and 0.25 to 0.39. So a bounded row's
cell for a mix that writes is read by its reps, and each rep by its first
commit, before its median, and two rows are not compared in such a cell
at all: the first commit paid in one rep in twelve of those runs and in
five passes in six under the trace an hour before them, on one host.
What it pays is the engine's,
since the engine's builds left the bytes, and it is the price of the
first commit after a wave of builds, which a mix of a sixth of a second
states as a third of itself.

A divided read pass's p99 is its first touches, where the arm reads
through a mapping. The reading thread of the held arm's pass takes about
5,730 minor faults at three million keys under 1.25 GiB whatever its
count of reads, and FASTER's none: 1.9% of the divided pass's 300,000
reads and 0.19% of a whole pass's three million. Divided, its p99 reads
2.6 to 3.5 µs beside FASTER's 0.83 to 0.96; whole, 0.83 to 0.96 beside
0.83 to 0.92 (`SUPDB_READ_TAIL=1 bench ab --arms supdb-heldpart,faster
--size 3000000 --bound 1342177280 --passes read --reps 3 --ops-div 10`,
and `--ops-div 1`, each twice, at `ee598891`, whose `readtail` line is
the pass's percentiles and its thread's faults). So a bounded row's read
p99 is read beside the pass's faults as a share of its reads before it
is called the read path's.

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

The device's bytes are two things in one count, and the row carries them
apart: what the process handed the kernel through its write calls across
the same window (`handed_bytes_per_byte`, `wchar` from `/proc/self/io`,
read between the two syncs that bound the device's count), and the rest
(`fs_bytes_per_byte`): the filesystem's own journal and metadata blocks,
less what the page cache folded, so `lmdb-nosync`, which rewrites pages
the device writes once, reads a remainder below zero. The bytes handed are
the store's files and the harness's own writes to the byte, every arm of
the quick roster, two loads each at ten thousand keys, held to the write
calls strace counts in the window (`strace -f -y -e
trace=write,pwrite64,writev,pwritev,pwritev2,syncfs` around `bench run
--scale quick --top 10000 --reps 1 --arms ARM --passes load`, at the commit
of this paragraph). FASTER writes its log and index by libaio, which the
count does not see, so its arm has no split and its total is judged whole
(`engines::Features::write_calls`). Where the platform keeps no count of a
process's write calls, as macOS keeps none, no arm has the split, and a
row there carries the device's bytes alone
(`env::IoCounters::handed_bytes`). The remainder moves in the device's
own steps, whole 4 KiB blocks, with when the journal commits: on the hosted
runners every sample of every supdb arm's load differs from the others by
whole blocks, a row one to six blocks above a window of three read worse
than it, and the files' bytes are the same in both loads strace counts. The
bytes handed agree to the byte between reps for every arm and rung but six
supdb arms below three hundred thousand keys, which differ by one 91-byte
write of the store's manifest slot: the store's upkeep thread writes it as
the load's `sync` ends, and it falls inside the window in some reps and
after it in others (`bench run --scale quick --reps 3 --passes load`).

The disk-byte quantities -- the device's bytes, the bytes handed and the
remainder, and the bytes on disk -- are an acceptable loss: disk bytes are
a price the design is willing to pay for its rates, so every row carries
them and the gate shows them and judges them by nothing, whichever way
they move (`gate::judged_by_nothing`). A change that writes more is read in
the row and the pairing, where a person weighs it against what it bought.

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

One barrier a sync is a price the durable ordered load is not asked to
pay twice. A run's markers each name the extent the last returned sync
of its file covered, so the claim reaches the device with the next
sync's data, and an open refuses a run wherever a later marker names more
than its walk reads. The commits of the very last sync before a crash
are named by nothing durable yet: damage among them reads as a torn
tail, the store opening at the last commit the walk reads whole, and
supdb is willing to lose that. The claim written after the sync returns
and synced again would close it, at a price two sittings have not
resolved: under `Always`, 2,000 commits of a hundred keys with the second
sync against one, the ordered load read 0.93x-1.06x of its own time and
the shuffled load, which takes no run and so makes no second sync, read
0.95x-1.14x, three alternated runs of each in each sitting
(`cargo run --release --example second_sync -- 2000 9 ordered`, and
`shuffled`, at 243d2b08, beside the example's build at 786db0ad). The
ordered pairing stands inside the control's lean in both.

The durable ordered load at the smallest rung was a margin supdb was
willing to lose for the same reason, measured while RocksDB's `sync` was an
fsync of a log already synced and its reads went through its memtable;
both engines' `sync` now make their files before it answers (the tuned
RocksDB arms, below), and the figures here are of that earlier shape. Its
`sync` drains: the run's trailer, ordered index and landing are made
before it answers, so the read passes after it answer from a routed
segment. At ten thousand keys supdb's commits are 1.2-2.3 ms shorter
than RocksDB's and the drain gives back 1.2-1.4 ms against RocksDB's
0.08-0.12: the load reads 0.99x-1.09x of RocksDB over the six orders of
three sittings, and 1.09x-1.22x with the drain priced at RocksDB's sync
(`sh scripts/pair.sh SUPDB_LOAD_PHASES=1 supdb rocksdb-tuned 10000
--passes load,read,read-threaded,scan,scan-threaded,mixes,scan-mixed,mixes-scrambled,lag,recover
--reps 48`, the phases of its `loadphases` lines, at `7da3b4a` and
`0118fd0`). No part of the drain is a tenth of the load. Each was priced
by taking it away in the suite's shape: the trailer's hashes and slots,
which a thread beside the commits could compose ahead, 0.09-0.14 ms of
the drain (`supdb` against an arm whose finish skipped both, 48 pairs a
sitting); the record ring, which makes the finish read the first
megabyte's keys back through the run's mapping, nothing (`supdb` against
`supdb-norecycle`, an arm of those commits, 48 pairs a sitting); the seal
thread's spawn 35-40 µs on this guest; and the commits' first touches,
which the populated window took 8% of, nothing by rate (`prefault`, an
option of those commits). The rest is
the segment itself -- the trailer's write and the head's copies, the
ordered index, the landing -- which is what the read passes are paid
in. At a hundred thousand keys both loads read ahead in every order of
the same sittings.

A state whose fences are past a word is searched by its fences' bytes,
two pointers and a compare from the first byte a step, and that is a price
the long keys pay for the short keys' read. A search that compared the
bytes every fence shares once and then words, with the bytes past a word
only where two tied, read 50.7 instructions fewer a read and a count over
twenty partitions of keys behind a namespace of 48 bytes (`sh
scripts/cost.sh a54478a work_long` at `fc6ab68`, which has the search); paired
against the byte search over the suite's long keys at three million (`sh
bench/scripts/pair.sh supdb supdb-fencebytes 3000000 --keys long --passes
load,read,read-threaded,scan,scan-threaded --reps 4`, at `8cac4d3`), its
point read read 1.04x and 1.07x in the two sittings, with the ordered
load, which no search reaches, leaning the same way by as much, and the
threaded reads and the scans with no direction. And every form of it --
the search inline in the read, out of its line, cold or not -- moved the
sixteen-byte keys' read, whose fences are words and never take it, by an
instruction an operation (`Reader::read_sources` in `cost`'s `work`), by
how the compiler gave the read its registers.

A name past what a directory takes is a price every store of a process
pays at the door once one is met. A partition's name carries its fences
in hex, so a store whose neighbouring keys agree past forty bytes or so
makes names longer than the 200 bytes the engine hands a directory as they
are, and the door gives such a file a short name of its own
(`vault::fitted`). From the first such name in a process, every call
through the door, for every store of it, adds a compare of the path's
length to its one load, and looks at the name only where the whole path is
longer than a name may be; where no store under a cipher or in one file is
open, every lookup of one is still answered on the load. Counted on the
writer's thread over the suite's round of 300,000 operations on
sixteen-byte keys, with a store of the long keys opened beside it first,
the door's look out of its line is no instruction over the round, where
taking every path apart into its directory and its name was 426, and the
lookups' 282 are 88 (`sh scripts/cost.sh a54478a work_beside`, at the
commit of this paragraph). What it buys: names of any length a fence can
make, in a directory that takes 255 bytes.

The log's page headers are a price supdb pays at every commit and every
replayed record. Every 4 KB page of a log file begins with sixteen bytes
naming the sequence below which every commit was synced, and a commit's
write raises the header of the page it begins in, in the same write, where
the header names less; a commit hands the file its frames and those headers
as slices and keeps the page it ends in, so that the next write can ride
from the page's start. What it buys: damage to a commit a sync covered is
refused at the open, where without the headers it read as a torn tail and
the open dropped that commit and every one after it; the last synced commit
alone still reads as a tear. Counted against the log before the headers
(`valgrind --tool=callgrind` over the commit probe of
`release/findings/wal-pages/commitprobe` at `ee0ae5fc`, `Db::log_commit`
inclusive, the engine at `b3a043dc` and `ee0ae5fc`), a synced commit of one 128-byte record pays 676
instructions against 432 (`probe DIR vda 128 1 3000`), and one of sixteen
1,578 against 1,612 (`128 16 500`); against the engine without the pages
(`COST_BASE=40c70e4d sh scripts/check.sh cost` at `ee0ae5fc`) the commit
probes read 0.16 an operation lower, the round of mixed work 3.74 higher and
the landing 10.40, the ride and the kept page. An open pays at its replay,
which walks the mapped file where it lies and steps over the headers: the
bookkeeping of which frame lies whole in its page and which crosses one is
32 instructions a replayed record, 222.9M instructions against 214.7M for
the open of a store killed over a shuffled load of three hundred thousand
keys, and the same time, 102-108 ms against 99-105 in the middle four of
six alternated runs each (`bench ab --arms supdb,lmdb --size 300000
--passes recover --reps 3`, the suite at `b3a043dc` against `3001060f`, and
`valgrind --tool=callgrind` toggled on `<supdb::db::Db>::open`;
`release/findings/recover-open.md` at `3001060f`). Under a cipher the open
reads each record from around the headers into the buffer it is opened in,
the one copy the log without pages made, and walks what the records open
to: 319.3M instructions against 312.5M with the library's copy taken out
of both, and the same time, 112-115 ms against 110-123 in four alternated
runs each (`bench ab --arms supdb-ingestcipher,supdb-ingest --size 300000
--passes recover --reps 3`, the suite at `b3a043dc` against `4485d54e`; the same
file at `4485d54e`). No pairing resolves the price in time,
the loads, reads and mixes alternated against the log without the headers
and against the header written in a write of its own, nor in the device's
bytes (`release/findings/wal-pages.md` at `1c46db23`). On disk the headers
are sixteen bytes of every 4,096 of a log file, which a store under a
cipher shows after its ordered load, since its load goes through the log
and the log stands when the load ends: its bytes on disk per byte stored
read 2.489 against 2.486 at ten thousand keys and 2.469 against 2.465 at
three hundred thousand, the segment and its ordered index byte for byte
the same (`bench/examples/store_size.rs SIZE
supdb-ingestcipher,supdb-cipher`, at `b3a043dc` and at `4485d54e`). The recovery opens
were not among those pairings, and paid most: the log walked a second time
for an empty file every store holds, copied out from around its headers,
and its headers read through a mapping of their own, 172-183 ms against
98-102, which no count of instructions showed and the first row taken
against the freeze did.

Three fixes are paid for in instructions beside it. Counted by function
against the tree before them (`sh scripts/cost.sh b3a043dc` at
`4485d54e`), every probe reads fewer instructions an operation than that
tree (4 fewer on a durable load, 74 on a point read, 357 on a scan), but
the shared table's point reads; and inside those totals three things
gained.
The bound on a key's and a value's length, tested at every write: 3.3 an
operation of a batch (`batch_fits`) and 2 of a single write, for the
refusal of a key a release build stored as another key and of a value
that cut the log. The scans' limit counted in keys that hold a value and
a page's answer of where the next begins: 7 an operation of the mixed
round in `Reader::scan` and 7 in `Reader::emit_unsealed`. And the shared
table's copy under its record's lock (`Options::shared_writers`, an
experiment), made of atomic accesses so that a read beside a writer is no
data race: 24 instructions a point read of a hundred-byte value and 34 of
values of mixed lengths, the one total that rose, with the update level.

Neither follows from the other. Ordered ingest cut supdb's device bytes
from 2.63 to 1.48 and left its 1.44 on disk exactly where it was, because
what went away was the WAL write and not a byte of the segment. The state
is also what the ladder's own top depends on, since `full` stops at the
rung where the store is 1.5x the machine's memory.

Both are read at one point, the moment the load's guarantee is met, so the
pair describes one moment rather than two. That is what an arm has on disk
when it says the load is durable and not what it settles to, so whatever an
engine leaves unmerged at that point -- a log tail, a memtable's worth not
yet sealed -- counts as a user would find it. `rocksdb-tuned` holds its
last memtable there unflushed, as the engine holds its live table, and has
waited out the compactions its earlier flushes queued, as the engine has
joined the merges its seals handed on.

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

The recovered store is then opened twice more, cold, outside the timed
recovery: closed, every file under it synced and dropped from the page
cache, the drop held to `mincore`'s count of what stayed and asked again
where it fell short, and opened under the arm's own options with the
process's device reads counted around the open (`cold_open`), then read
once, the last key committed, timed on its own: the first read a user of
a restarted store waits for, beside whatever the open left to the
store's upkeep. Each cold open opens a copy of the store of its own, so
that none opens what another's open wrote. A supdb arm
opens it twice more so, with the check of its key sections off
(`Options::key_check` at `KeyCheck::Never`) and with it made at a piece's
first read (`KeyCheck::AtFirstRead`): the three say what the check costs
an open where it is made at the open, and what an open reads where it is
not; which goes first turns from one recovery to the next. What these time and count is an open of the store
as the recovery's close left it on the device, its log included: the
bytes an open reads before it can answer anything, which a store sized
for its device pays at every restart.

The default checks the key sections at the open, and its cold open's bytes
are the price of that, accepted: a record lies inline in its key section, so
the section is most of the store, and the open reads all of it, where an open
checked at first read reads the ordered indexes' bytes (about eight a key,
checked at every open) and the sections' headers. What the price buys is the
reads after it. Checked at first read, a store's first reads ask for each
key-section piece they meet and hash it, and its
time to warm, the open to the settle that has verified every piece and
returned the segments to the plain mapping, is longer than the open that
read everything at once; the warm rate after the return is the same. Paired
in two sittings, the arms' order flipped, at three and ten million keys,
ordered and shuffled, cold, the open checked at the open read 455-462 MB in
181-280 ms at three million against 28-29 MB in 23-32 ms, and 1.51-1.57 GB
in 759-993 ms at ten million against 89-91 MB in 59-84 ms; the first
thousand point reads after it took 0.6-1.2 ms at three million and 0.8-1.3
at ten million against 190-232 ms (one of eight 583) and 234-313 ms, and
the time to warm 0.33-0.49 s against 0.52-0.60 s (one of eight 0.95), and
1.38-1.83 s against 1.88-2.26 s
(`RESTART_SHUFFLED=0|1 cargo run --release --example restart -- DIR SIZE 4
supdb:open supdb:first`, and the arms the other way, at `94af66bb`). An
open checked at first read is the store's for a restart whose reads are few
or late, and the default is the one whose reads come first.

A supdb arm's recovery also records what its open replayed: the log's
bytes it walked, the WAL's valid frames and the files of the runs of
ordered ingest it took, and the live table's bytes the replay rebuilt
(`Stats::open_replayed_log_bytes`), beside the seal threshold the reopened store holds
its live table to. The threshold grows with the store's data
(`Reader::seal_threshold`), and with it the table and the log a killed
store's open replays. That growth is the price of two levels, accepted: a
merge of level-0 pieces rewrites the partitions they reach, so a seal that
stayed one size as the partitions grew would rewrite more of the store for
each byte it took, and the threshold in step with the store is what holds
the bytes written a byte stored to a bound at every size. A third level
would let the seal stay one size and bound the replay with it, and the
recoveries at thirty million keys, after the ordered load and after the
shuffled one, are the rows that read what the price is.
Each cold open reads back the key the recovery's first read read, and an
answer that differs fails the pass.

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

One sync of the log and one of the directory are a price a durable arm's
shuffled recovery pays at its open, and supdb is willing to lose them.
Under `SyncPolicy::Always` an open returns with what it replayed durable:
the frames a dead process left are read back out of the page cache, a
handle of the opened store reads them as committed, and so the open
fdatasyncs each log file it replayed a frame of and fsyncs the directory
that names them before it returns. The ordered recovery made both syncs
already, where it takes its run, and a buffered arm's open makes neither:
its policy promises a commit at a sync, and what its open replayed is
promised there. Counted at the call, the durable arm's sixteen opens of
`strace -f -c -e trace=fsync,fdatasync bench ab --arms supdb,supdb --size
10000 --passes recover --reps 3` make 336 fdatasyncs and 112 fsyncs at
`8b555395` and 328 and 104 with `src/` as of `f0b9bbb6`, the commit
before: one of each more for each of the eight shuffled opens, on a file
its commits had synced already. What it buys: no reader of a store opened
under `Always` reads a commit a power cut can still take.

The workloads are the in-core scales'. A pairing or a bounded row runs
them only when asked (`--passes recover`), each being two loads more an
arm a rep.

The mixes run twice, as two families of six, and only the second is YCSB's.
The first, `ycsb-A..F`, takes YCSB's core proportions and not its key
distributions, and is the one every row so far carries: its Zipfian is
over the key space itself, so rank 0 is key 0 and the hot keys are the
lowest keys and contiguous, and its D reads uniformly over the loaded keys. The second, `ycsbs-A..F`, runs the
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
| durable per batch | `supdb` (default), `supdb-settle`, `supdb-nosnap`, `supdb-noadvice`, `supdb-nocache`, `supdb-cache256` | `lmdb`, `rocksdb-tuned`, and in the bounded roster `rocksdb-tuned-lz4` |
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
no scan workload, no mix E and no recovery workload, and its row has no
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
taking the writer in turn; and `supdb-heldsharedbig` is the arm whose every table is shared, with what a
shared table refuses turned off for the store's life. `supdb-heldhandle`
makes the arm's own updates a write at a time through such a handle, with
no batch behind a commit, which is the one isolation level FASTER has, and
never leaves the shared table. All three are for pricing.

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
does under every other policy; `supdb-heldnfnocache`, with no block
cache, files nothing at all.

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
(`Options::wal_hold_bytes`) where the arm takes the engine's; both are in
no roster.

The store is not a crate. `scripts/faster.sh` fetches its sources at the
commit `vendor/faster/PIN` names and installs the libraries they link, and
the build fails without them; the upstream repository is no longer
maintained, so the pin is its last commit. It is built on Linux x86-64
alone, the one platform the store supports that the suite runs on, and a
row from an ARM or macOS host has no `faster` cells.

A comparator runs one stated configuration in both groups, the two
differing in the sync alone: RocksDB at its defaults but where a quote of
its own pages or a pairing in the suite's shape says otherwise
(`rocksdb-tuned`, `rocksdb-tuned-nosync`, below), and LMDB as it opens, which in memory is how its documentation
configures it (past memory the bounded roster's LMDB has its readahead
off, below), loading in order with `MDB_APPEND`, the verb LMDB has for
keys that come in order, as a user who knows they do would set it: each
key goes at the tree's end with no search. What it saves is the search: a
plain put of the next key in order is split the same way, the full page
kept and the new key alone on the next (`mdb_page_split` biases a split
at a page's last place: "This yields better packing during sequential
inserts."). Every LMDB arm's ordered load takes
it, and the row's audit says it fired (`appended_per_record`, one), counted
by LMDB's own answer to each append, which refuses a key not above its
tree's last before it changes anything; a
row whose audit has no such count loaded LMDB by plain puts, a definition
step for its ordered loads. The buffered group ran
RocksDB as it ships (`rocksdb-nosync`: its 32 MB default block cache and
no Bloom filter) beside the tuned durable arm until the rows banked at
`b1bd544` on 31 October 2026, so every buffered cell against RocksDB in the
rows before is against a configuration no deployment would choose; that
series stops there and the tuned one starts. Every engine's own wait
for its background work is in one phase, the load's: `load` times the
arm's `sync` inside the load's window, and that `sync` is where supdb's
drain joins the merges its seals handed on and where RocksDB waits for
the flushes and compactions its writes queued; LMDB has no background
work to wait for.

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

What the suite's shape reaches in each engine. Every key of the series'
workloads but `multi` holds one 100-byte value, appended at the load and
replaced by a `put` after it, so every supdb value of a row of the suite's
shape lies inline in its index record (`Options::inline_bytes` is 256).
`multi` reads keys of eight values. A row of another value length is a
series of its own (`bench run --value-size 1024`, its class ending in
`/v1024`), whose every value is past `inline_bytes` and so in a value
block; a row of ids is one too (`--keys ids`), and the figures copy the
newest ids set beside the newest numbered one (`latest-ids/` beside
`latest/`), so every figure of numbered keys has its figure of ids at the
same name. The held-out workload reads both shapes at once, once a
release.

The tuned RocksDB arms (`Rocks::with`). A departure from RocksDB's
defaults stays on a quote from a named RocksDB page or on a pairing in the
suite's shape read by its rounds -- worse where most rounds go against it
in both sittings, level otherwise -- that shows RocksDB better with it on a
load and worse on none; anything else is RocksDB's default. Quoted, from
"Setup Options and Basic Tuning" (the wiki page as edited on 1 November
2022): a Bloom filter of `10` bits a key ("a good value is `10`"),
`cache_index_and_filter_blocks = true` and
`pin_l0_filter_and_index_blocks_in_cache = true` from its suggested
general options, `max_background_jobs = 6`, and a block cache of "about
1/3 of your total memory budget", which is a third of the bound under one
and 256 MB in core (`rocks_block_cache`). The pin was priced once: it read
RocksDB's single-threaded point reads 1.08x, its threaded reads
1.19x-1.27x and YCSB B, C and D 1.10x-1.17x, its loads 0.93x-0.94x in
one sitting and level in the other (`bench run --scale quick --reps 1
--passes load,read,read-threaded,mixes --arms
rocksdb-tuned,rocksdb-tuned-nosync` with and without a probe that turned
it off, six alternated rounds in each of two sittings, at `f9449a3c`).
Compression is off, which is RocksDB's default as the suite builds it,
with no Snappy linked; the page recommends LZ4, which `rocksdb-tuned-lz4`
runs. Paired: level 0 compacts at eight files where RocksDB's default is
four -- at three million keys, ordered and shuffled loads of both arms,
six rounds a sitting in two sittings of opposite orders, eight files read
1.06x-1.33x on six of the eight cells by most rounds and level on the
durable ordered load (0.984 with three rounds of six, then 1.063); the
level sizes scaled to the buffer (files of two buffers, a first level of
thirty-two) read the durable shuffled load 0.901 and 0.952 by most rounds
of both sittings and are RocksDB's defaults again (each with
`SUPDB_ROCKS_L0=8`, `SUPDB_ROCKS_MERGE=2` and `SUPDB_ROCKS_LEVELS=1`
against none, `bench run --scale quick --top 3000000 --bottom 3000000
--reps 1 --passes load --arms rocksdb-tuned,rocksdb-tuned-nosync`, the
options rotated within each round, at `b5213446`).
Keys of several values (`multi`) are kept in each comparator's faster
form. Each engine's own form -- LMDB's `MDB_DUPSORT` duplicates, and the
form RocksDB's "Prefix Seek" page (as edited on 3 August 2021) gives for
"representing multi-maps": a fixed prefix extractor of the key before its
round, prefix Bloom filters in the tables and the memtable, an iterator
bounded by `prefix_same_as_start` -- was paired against the composite keys
read by an ordered scan, both arms of each engine at every quick rung, six
alternated rounds in each of two sittings (`SUPDB_MULTI_FORM=own` against
`composite`, `bench run --scale quick --reps 1 --passes multi --arms
lmdb,lmdb-nosync,rocksdb-tuned,rocksdb-tuned-nosync`, at `7501efd7`). LMDB's
duplicates read faster by most rounds at a hundred and three hundred
thousand keys in both sittings (1.04x-1.20x) and level below, and LMDB
keeps them; a value past its key size, as the held-out workload's of up to
4 KiB are, keeps composite keys. RocksDB's prefix seek read slower by most
rounds of both sittings from ten to a hundred thousand keys (0.53x-0.93x)
and split at three hundred thousand, and RocksDB keeps the composite keys.

Two buffers merged at a flush, where RocksDB merges one, were paired again
beside level 0's eight: they read the durable shuffled load faster by most
rounds of both sittings and the buffered shuffled load slower by most
rounds of both (two rounds of six favouring them, then one), so RocksDB
merges one (`SUPDB_ROCKS_MERGE=2` against none, the same command, at
`d73932bc`). Level 0's slowdown and stop stand where RocksDB ships them
from its trigger, sixteen and thirty-two files past it, so 24 and 40: at
RocksDB's 20 and 36 over a trigger of eight, the buffered shuffled load
met level 0's slowdown in two runs of six at three million keys
(`shuffled_stalls_l0_delays` 1, `bench run --scale quick --top 3000000
--bottom 3000000 --reps 1 --passes load --arms
rocksdb-tuned,rocksdb-tuned-nosync`, at `26e8d67a`). The trigger is the
suite's departure; the headroom past it is RocksDB's.

The scale model. The suite's stores at quick are 1.16 to 34.8 MB, far below
the memory any engine is configured for in a deployment, and each engine
meets that as its own settings make it. RocksDB's write buffer is scaled by
the store: a thirty-second of its records, so a load flushes about
thirty-two of them whatever the rung, between four commits and 128 MiB
(`rocks_write_side`). Four commits is the floor because a buffer smaller
than one commit, the store's thirty-second at ten and thirty thousand
keys, had RocksDB stall its own writers inside the timed loads. The
batch is not scaled: a commit is a thousand records at every rung, for
every engine. RocksDB is given thirty-two buffers while they are small,
since every stall it took was its memtable limit -- a writer is delayed
once all but one buffer wait to flush -- and fewer as a buffer rises, so
their total never passes the four buffers of 128 MiB the rows before this
model ran, four at the cap and a third of the bound under one. With the
buffers merged alone, RocksDB's own stall time read zero in every rep of
both loads of both arms at every quick rung, in two sittings
(`load_stall_us` and `shuffled_stall_us` in the row's audit, RocksDB's own
count of the time `DelayWrite` held a writer; `bench run --scale quick
--reps 3 --passes load --arms supdb,rocksdb-tuned,rocksdb-tuned-nosync`,
at `b5213446`), where sixteen buffers left 12 to 26 ms in five reps of six
of the buffered ordered load at three hundred thousand keys (at
`8e4f869d`). supdb's seal is not scaled: its live table seals at 32 MiB at
least (`Options::seal_bytes`), so at every quick rung its shuffled load
never seals before the `sync` that ends it, and its ordered load goes to a
run's file directly. LMDB has nothing to scale but its map, sized at three
times the records. Each engine's `sync` makes the store the reads after it
read: supdb's default drains, sealing its live table, and answers once
the seal's segments are published (`Options::drain_answers_readable`),
with the seal's fsyncs, the directory's sync of their names and the
manifest slot still to come in the segment work, durability resting on
the log until that slot retires it (`load_seal_in_flight` and
`shuffled_seal_in_flight` record whether that work was standing; the arm
that waits for it, `supdb-drainstrict`, is in no roster); and RocksDB's
flushes its memtables, returning behind its tables' fsyncs, and waits out
the compactions they queue,
so the reads at every rung are of each engine's files and neither's
memory tables (`memtable_entries` in the audit, zero for both after every
load of those rows). A load's cell ends where the engine's `sync`
returns, and what the engine still runs there is recorded and not waited
for, for every engine alike: supdb's seal and merge in flight, RocksDB's
compactions and flushes running and the compaction bytes it estimates
pending, by load (`load_merge_in_flight`, `shuffled_running_compactions`
and the rest of the audit's `load_` and `shuffled_` names, read after the
`sync` and outside the clock, `Engine::background`); LMDB's commit does
all its work and FASTER's adapter starts none its writes do not finish,
so neither has any. The gate judges none of it. A load's bytes on disk are read after
the read pass, outside every clock: reads write nothing, so it is the
load's store, and the work its `sync` left standing has had the pass to
land (`read_seal_in_flight`, read with it, says whether any stood still).
Read straight after the `sync`, supdb's store at ten thousand keys read
1.31 in six reps of six with its seal in flight, and 1.3135, as
`supdb-ingest`'s does, once settled (`SUPDB_LOAD_SETTLE=1 bench run
--scale quick --top 10000 --bottom 10000 --reps 6 --passes load --arms
supdb,supdb-ingest` against the same without it, at `e215820a`); the first
row after the move is a definition step for that quantity alone. Its
device bytes are read where they were, after the `sync`, with the
journal's spread at ten thousand keys. The audit counts RocksDB's tree as well: the levels
holding a file and the files below level 0 (`sst_levels`,
`sst_files_below_l0`). A row without these counts ran RocksDB under
another write side -- a fixed 128 MB buffer, or a thirty-second of the
store merged two at a time with no floor -- and is a definition step for
every RocksDB cell.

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
  output, every segment of a reopened store (`Options::key_check` at
  `KeyCheck::AtOpen`, every arm's but `supdb-keyfirstread`'s, which
  checks a piece at the first read that touches it) -- and at no read; an ordered index's file carries a CRC, checked at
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
  0). A load's `sync` flushes, so every RocksDB store a quick pass reads
  is of table files: three after either load at ten thousand keys,
  thirty-eight after the ordered load at three hundred thousand and seven
  after the shuffled, forty-three and eight at three million
  (`check_reach SIZE rocksdb-tuned`, at the commit of this sentence); a
  block a read fetches from them past the block cache is one the option
  leaves unchecked, and out of core every block-cache miss is such a
  read.
- `rocksdb-tuned-enc`. The same, under an Env whose AES-256-CTR has no
  tag: a changed byte decrypts to a changed byte, and the block checksums
  over the plaintext, which would see it, are the ones its reads leave
  unchecked (`shim/rocks_enc.cc`). The arm authenticates nothing. Its
  tables are the plain arm's: thirty-eight after the ordered load at three
  hundred thousand keys and eight after the shuffled, forty-three and eight
  at three million (the same example in the encrypted build, `cargo run
  --release --no-default-features --features enc,cipher --target-dir target-enc
  --example check_reach -- SIZE rocksdb-tuned-enc`, at the commit that
  wrote this sentence).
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
number. The default keeps the range-read structure current at every commit
once a caller's handle is live, so a reader walks one structure.
`supdb-forms`, which kept it whether or not a handle was there, left the
roster once the default reached its shape: it opened the store as `supdb`
does, option for option (`engines::tests::no_two_arms_are_the_same`). Its
banked rows stand, and the first row after it is a definition step for the
roster, banked on its controls. `supdb-settle` files the writes at the commit with no forms, and
`supdb-nosnap` gives each handle a scan snapshot of its own instead of the
one the state publishes (`Options::share_snapshot` off). The pair prices the trade directly --
what the writer pays at its commits against what a scan past unsealed
writes costs -- and `scan-mixed`, the threaded scans on the store the mixes
leave, is the workload it was added for. A cache is matched like a guarantee: `supdb`'s block cache has no
bound, as LMDB's page cache has none but the machine's, and `supdb-cache256`
bounds it at the 256 MB `rocksdb-tuned` runs its block cache on in core,
so each comparator is read against the arm on the same memory. Under a
bound RocksDB's cache is a third of it (`engines::rocks_block_cache`), as
supdb sizes its own from the group it runs in. An option that is never better than the default on any machine class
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
and `supdb-cipherautolandmodel`, the controller pinned on with its
builds ahead at landing started by the
controller's budget alone (`Options::zpages_land_cache_pct` at zero),
where the engine starts them past a share of the store's own cache as
well. `supdb-cipherautomergeapart` is `supdb-cipher` with the controller
pinned on and
its merges asking nothing ahead of their walks of their inputs
(`Options::merge_read_ahead_cipher` at zero), the shape before, and
`supdb-cipherautomergestream` the same with its merges reading their
inputs beside the store's cache (`StoreCipher::merges_beside_cache`), and
`supdb-cipherautoaheadflat` the same with its merges asking ahead in one
window for every input and over their records alone
(`Options::merge_ahead_shares` off), the shape before. And three kept
in one file (`Options::one_file` beside the cipher), the store's
envelopes extents of its data file where the arms above keep each a
file of the directory: `supdb-cipheronefile` beside `supdb-cipher`,
and `supdb-ingestcipherautoonefile` beside `supdb-ingestcipher`, the
controller pinned on; the
plain store kept so is `supdb-onefile` beside `supdb`, and
`supdb-ingestonefile` buffered. And
two that force the compact form
there, each coding priced by itself: `supdb-cipherzpages`, every
partition's form file in the block coding, and `supdb-cipherzstride`,
every build asking for the stride form. That
cache follows the room the process has, read as the store runs, unless an
arm says otherwise, which at the suite's in-core rungs is a store that
fits it;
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
`--no-default-features --features enc,cipher`, since LMDB's two lines define
the same C symbols and one binary links one of them: in that build the `lmdb`
arms are refused by name and every other arm is as it is in the default
one, so a pairing against `supdb-cipher` or the plain arms is one process.
The engine's cipher (`cipher`) is in that build and in no default one: the
default binary links the engine as it ships, and refuses a cipher arm by
name (`engines::CIPHER_REFUSED`).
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

RocksDB is built with what its own build finds on the host. It reads the
platform from macros its build defines after testing the host
(`build_tools/build_detect_platform`, and the same tests in its CMake file),
and `librocksdb-sys` defines only some of them. On macOS it left out
`HAVE_FULLFSYNC`, so `rocksdb-tuned` synced its log with `fsync`, which on
macOS leaves the write in the drive's cache, while the engine (Rust's
`sync_data` and `sync_all` are `fcntl(F_FULLFSYNC)` on Apple), LMDB
(`MDB_FDATASYNC`) and the log floor flushed the drive at every commit: the
durable group was not matched on macOS. On Linux it left out the files'
preallocation, the range sync, the adaptive mutex, the caches' charge of the
bytes an allocation was given and the 128-bit arithmetic. `.cargo/config.toml`
gives RocksDB every macro its own build defines on the target, and
`scripts/rocksdb_platform.py`, in `lint`, holds that list to RocksDB's own
detection run on the host. On Linux the macros change no instruction of the
suite's RocksDB operations and no sync's cost (see the pull request that
brought them). The macOS rows before the change, the four from
`quick/20261203T023728Z-d01d0aa` to `quick/20261204T034539Z-a7408a6`, hold
RocksDB's durable cells with `fsync`: those cells are not the durable
group's, and its unsynced cells and LMDB's are unaffected. The first macOS
row after the change, `quick/20261204T061236Z-bcdbe9b`, is a definition step
for RocksDB's durable cells. On Linux the preallocation moves one
quantity: RocksDB allocates its files ahead (`fallocate` with
`FALLOC_FL_KEEP_SIZE`) and gives back what it did not write when it closes
one, so the store's blocks after the load, read while it is open, count
the whole allocation. Under a fixed 128 MiB buffer that was the live log's
1.1 times the buffer, 147,639,500 bytes at every rung. With the buffer
sized to the store and the memtables flushed at `sync`, the log after the
load holds nothing and the MANIFEST's 4 MiB is the allocation: at ten
thousand keys the store is 1,167,360 bytes of tables beside a MANIFEST of
4,194,304 bytes allocated and 511 written and an info log of 45,056, the
row's 4.67 bytes on disk a byte stored, and at three hundred thousand
34,869,248 of tables beside the same MANIFEST and 204,800 of info log,
1.13 (`check_reach SIZE rocksdb-tuned`, its list of the files beside the
tables, at the commit that wrote this sentence; the rows of `bench run
--scale quick --reps 1 --passes load,read,read-threaded,mixes --arms
rocksdb-tuned,rocksdb-tuned-nosync` at `f9449a3c` read 4.67-4.68, 2.23,
1.37-1.38 and 1.12-1.13 by rung). The quantity is the store as RocksDB
holds it open, preallocation and all, and falls toward the stored bytes
as the store grows past the MANIFEST's allocation.

## Scale

Three. `quick` gates a change; `full` is the number; `ooc` is the
out-of-core regime reached under a memory bound.

| scale | top of the ladder | reps | where |
|---|---|---|---|
| `quick` | 300 000 keys | 5 | every run of `ci`, on each of the three hosted platforms |
| `full` | the rung at which the store is at least 1.5× the machine's memory | 7 | on demand or scheduled, on a quiet machine |
| `ooc` | ten million keys, from three million, under `--bound BYTES`: each pass's process in a group of its own with that memory limit, made for the pass and joined before the process runs anything, the run's own process in none of them -- under cgroup v1 under a group the run makes and never enters, under cgroup v2 beside a leaf the run moves itself into in a delegated service (`systemd-run -p Delegate=yes -p MemorySwapMax=0`); a v2 group that is not delegated and has the limit on it is shared by the run and its passes, held to the bound | 3 | on demand, on a quiet Linux machine with the cgroup v1 memory controller writable (`scripts/ooc.sh`), or by hand on a hosted runner (`ooc-hosted.yml`), its own class |

Each scale's time has the minimum a timed pass lasts in it (below,
"The minimum pass"), and the minimum is paid where a pass is short: at
the small rungs, by the fastest arms. By the count over the rate of a
hosted row (`python3 scripts/pass_length.py cost
runs/quick/20261204T190351Z-f22b2fc.json`), a quick rep's timed phases
summed over arms and rungs are 168 s, and the minimum adds 132 s to them;
the loads' and the appends' builds made again add their opens and primes
beside that, untimed. A quick row of five reps is then some eleven minutes
longer than its 33-50 on a hosted leg (`quick-row`, 90 minutes allowed).
The quick gate's slices pay it in the head's process of each round: 21,
43 and 40 s a round on `low-lmdb`, `low-rocksdb` and `low-buffered`, whose
sittings took 34-80 minutes, and 4, 8 and 7 s on the top rung's three,
whose sittings took 102-167 (the `quick-slice` jobs of `ci` run
49964887318, at `7dc476a8`), so at twenty rounds the longest low sitting
is under 95 minutes and the longest top sitting under three hours, inside
the job's 250. A `full` row pays the same at its rungs to 300,000 keys and
little above, where its passes already last longer than the minimum. An
`ooc` row's passes are tens of seconds at its divided counts, and the
minimum reaches almost none of them.

A release's row is `bench run --scale full --release`, on a quiet
machine at the commit tagged: every workload of a `full` row and the
held-out one (`heldout`), which nothing else runs. A default is chosen on
the series and its pairings and never on the held-out workload, so its
cells say, once a release, whether what the defaults were tuned on is
what they are good at. A row with held-out cells banks under `runs/full/`
like any other, and the gate reads those cells against releases alone,
since no other row carries them.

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
everywhere else. That shape pays its shuffled load for its scans. With
the partitioning the flush is 2.4 to 2.9 s of a shuffled load of 4.1 to
4.5 at three million keys under 1.25 GiB, and without it 0.6 to 1.7 of
2.4 to 3.2: `supdb-heldpart` reads 0.66 to 0.73 million keys a second and
`supdb-held` 0.93 to 1.23, which beside FASTER, which has no ordered
scan, reads 0.94 to 1.16 against 0.91 to 1.01. At ten million keys the
two read 0.57 and 0.95, and `supdb-held` 1.17 and 1.30 beside FASTER's
1.07 and 1.11 (`SUPDB_LOAD_PHASES=1 bench ab --arms
supdb-heldpart,supdb-held --size 3000000 --bound 1342177280 --passes
load,read,scan,mixes --reps 2 --ops-div 10`, and `--arms supdb-held,faster
--passes load --reps 3`, each in both orders, and at `--size 10000000
--reps 1`, at `035e0e59`). The read, the scan and the mixes after the load
do not tell the two apart at three million keys, where the arm run first
leads by a tenth in either order. What the partitioning buys is the scans
a smaller bound leaves: at ten million keys under 1 GiB the lag sweep's
scan after the load reads 2.5 and 3.1 million entries a second with it and
0.27 and 0.30 without, at seven and thirteen times the major faults, and
the scan after the one-percent burst 7.9 and 8.2 million against 0.56 and
0.39 (`bench ab --arms supdb-heldpart,supdb-held --size 10000000 --bound
1073741824 --ops-div 10 --reps 1 --passes load,lag`, and in the other
order). So the shuffled load under a bound is a price the roster's held
arm pays FASTER for scans in order under that bound, and what the
partitioning itself costs is open (`ROADMAP.md`, "The held arm under a
bound beside FASTER"). The bound is chosen so that
the top rung is out of core for every engine: a store of ten million keys
is 1.3 GB in LMDB and 1.4 in supdb's raw form, so under 1.5 GiB LMDB's
fits and supdb's sits at the edge of its budget, and under 1.25 GiB both
read from the device, which is the regime the second form is for. What
sets the bound a row can run under is the process's anonymous memory at
the lag sweep's full rewrite, not the engine's live bytes, and three
things set that. The memtables' blocks came from the allocator's heap
and stayed there when their tables dropped, so the default arm held
1.3 GB at that point with the engine holding a third, until the engine
mapped its blocks from the kernel itself. The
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

Where the store is many times its bound, the full rewrite's burst runs
at the merges' pace, and the design is willing to lose that. A seal
leaves a piece in every partition, and a piece standing is a file the
kernel holds and a segment the heap holds, which no table's share of the
bound makes room for: a writer that outruns its merges takes the bound in
pieces. So once the pieces standing cost more than one table's share,
the writer waits for a merge's landing, or for the plan a landing is
owed, before it hands another seal (`Db::pieces_over`), parked holding
no state. The price is the burst's wall time. At thirty million keys
under 332 MiB, a store of ten times its bound, the full rewrite's burst
takes 430 s, 26 of them the writer's CPU, with 254 waits of 265 s
between them and at most 3,122 pieces standing (`SUPDB_MERGE_TRACE=1 SUPDB_LAG_MARK=1 SUPDB_LAG_COUNTERS=1 sh bench/scripts/ooc.sh 348127232 --arms supdb --top 30000000 --bottom 30000000 --reps 1 --ops-div 100 --passes load,lag`,
at `3164b391`). The pace is not one figure: the same burst has run in
198 s, and which a run takes follows the top its tables are left
(`room_top` at the pass's end, 15.7 MB in this run; `ROADMAP.md`, the
bounded rewrite's pace). The loads ahead of it in that run, the ordered
and the shuffled, take 26 and 74 s. What it buys is the pass: at
`80ca119` the same command is killed by the bound in the shuffled load.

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
`supdb-nocache` is the default with no block cache, the compact form
the controller's to choose (a
pass asks nothing of the form under the controller: what it builds and
reads through is its decision, carried by the `zpage_*` rows, and only a
form file out of service refuses the pass),
`supdb-nocacheordread` reads a point through the ordered index,
`supdb-nocachezpages` forces the compact second form for point reads and
counts (a pass refuses it unless every partition has its form file and the
reads went through the form files), and `supdb-nocachezpagesnodrop`,
`supdb-nocachezpagesnowarm`, `supdb-nocachezpagessettle`,
`supdb-nocachezpagesnomemo` and
`supdb-nocachezpagesprefetch` are that
arm with one of its options moved: the build's release of the raw
records off, the warm of a form file after its attach off, every
build left to the settle of the form rather than started as its
partition lands, the memo of decoded groups off, and a scan's prefetch
of the pages it will cross on; and
`supdb-nocacheautozpageseager` is `supdb-nocache` with the
controller buying the form at
SUSPECT on the model's prediction, once the sampler has priced it and the
partitions have stood for the settle, instead of after the ski rental's
wait; `supdb-cache64tofit` is `supdb-cache256tofit` with its bound at
64 MB, and `supdb-cache64tofitautozpages` is that arm with the compact
form the controller's to choose, the block cache's merged forms over the
hot blocks kept to fit beside the compact form for the rest of the
store, so that the pair against `supdb-nocache` prices the
cache under a bound: what the short scans of the Zipfian head gain from
the merged forms against what the point reads lose to the page cache the
cache displaces (a cache of 256 MB beside the form did not fit a 640 MiB
bound at five million keys: the cgroup killed the harness in the shuffled
load), and `supdb-cache128tofitautozpages` and `supdb-cache256tofitautozpages`
are the combined arm with the block cache's budget at 128 and 256 MB
(`Options::scan_cache_bytes`), where the combined arm's is 64;
`supdb-cache64tofitzpages` is the forced form with
the combined arm's block cache and budget, the form installed from the start
whatever the controller would decide; `supdb-nocachezpagesrecordraw` and
`supdb-cache64tofitzpagesrecordraw` are the two under the record coding with
every tail stored raw (`Options::zpages_raw_tails`), the heads front-coded
and the values the records' own bytes;
`supdb-cache64tofitzpagesdrop` is `supdb-cache64tofitzpages` with each
partition's raw file and ordered index unmapped and dropped from the page
cache once its form file serves it (`Options::zpages_drop_raw`), and
`supdb-cache64tofitzpagesrecordrawdrop` `supdb-cache64tofitzpagesrecordraw`
with the drop, the two sides of the fit line the drop moves;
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
`supdb-cache64tofitautozpagessettlebuilds` is
`supdb-cache64tofitautozpages`, which pins a commit near reads leaving a
batch under the backlog bound to the scans, with every such commit filing
its batch and building the blocks it filed into
(`Options::forms_settle_every`, `forms_settle_builds`);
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
`supdb-headsmapped` is `supdb` with the ordered indexes' heads read
through their mappings throughout, no copy of a raw-served partition's
held in the process's own memory out of core (`Options::heads_owned`
off);
`supdb-znopointkeys` is `supdb` with no table of where the keys read
through a form file's memo lie (`Options::zpages_point_keys` off);
`supdb-zbulknoahead` is `supdb` with the bulk walk through a form file
(`ZFile::scan_at`) asking for no group's lines ahead
of its open (`Options::zpages_bulk_ahead` off), and `supdb-zbulkaheadwithin` with its
ask made for the next group of a page as well as the next page's head
(`Options::zpages_bulk_ahead_within`); `supdb-settlebuildsfiled` and
`supdb-ingestsettlebuildsfiled` are `supdb` and `supdb-ingest` with a
burst's batch filed in the commit building the forms its settle filed into
(`Options::forms_settle_builds_filed`);
`supdb-convert16` and `supdb-ingestconvert16` are `supdb` and
`supdb-ingest` with the upkeep thread's fill converting a sparse form to a
copy only at the dense count, the shape before a light form of four deltas
or more converted (`Options::forms_convert_from`), and
`supdb-densefrom` and `supdb-ingestdensefrom` take the line from
`DENSEFROM`, with the reads a form takes first from `CONVREADS`
(`Options::forms_convert_reads`), 128 where it is unset, the value the
experiment measured, so that unset each is a shape of its own;
`supdb-zhotfillquiet` is `supdb` with
the hot-raw fill's quiet looks taking the growth share into their room
(`Options::zpages_hot_fill_quiet`);
`supdb-applydeaf` and `supdb-heldpartapplydeaf` are `supdb` and
`supdb-heldpart` with the upkeep thread's settle hearing the ask to give
its forms up only once a batch's writes are applied, the shape before it
heard it between them (`Options::settle_apply_looks` off). The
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

## The minimum pass

Every timed pass lasts at least a tenth of a second (`run::MIN_PASS_SECS`).
A pass's count of operations is its rung's -- a read a key, a sixth of the
keys a mix (`ycsb_ops`), `size` scans a thread -- and at the engines' rates
that is milliseconds at the small rungs and tens of them at the top: in the
hosted row `20261204T190351Z-f22b2fc`, by the count over the rate, 1,554 of
its 1,792 rate cells were passes under a tenth of a second, and supdb's
`ycsbs-B` at 300,000 keys lasted 20 ms. One stall of the host is then most
of a pass, and a rep at a fraction of the rate: that cell's five reps read
2.5M, 0.25M, 2.4M, 2.6M and 2.7M ops/s.

A tenth of a second is where the banked rows stop gaining from length. Over
the 107 quick rows banked before the minimum, each cell's slowest rep over
its median, binned by how long the pass lasted, reads at the ninety-ninth
percentile 3.2-4.5x for passes under ten milliseconds, 2.3-3.4x between ten
and a hundred, and 1.7-2.1x from a tenth of a second to ten seconds; at the
ninetieth, 1.6-1.8x, 1.5-1.6x and 1.35-1.46x (`python3
scripts/pass_length.py length` over the rows banked at `6889cc8e`). Past a
tenth what separates a cell's reps is the host's speed over the sitting,
which no length of pass takes away, and every tenth of a second more is
paid by every pass of every arm (above, "Scale").

A pass makes its count, as it always has, and then goes on with the same
operations, drawn on from where its count stopped, until it has lasted the
minimum (`run::stretch`). The clock is read only once the count is made,
and then after each chunk of half what is left at the pass's own rate
(`run::more_ops`), never inside one. A threaded pass's threads each make
their share and go on to the minimum from their own release. Its cell is
every operation over the whole window, and the row records both: the
phase's operations (`ops`) and its seconds (`secs`), under the phase's
thread or lag suffix.

Past its count a pass's reads and updates are of keys the store holds, so
the keys every pass after it meets are the count's, whatever the arm's
rate. An insert is the one operation that would change them, so a mix's
insert past its count (D's and E's, in both families) writes again a key
the count inserted, the oldest first: at ten thousand keys a tenth of a
second of D's inserts on the fastest arm would have been five times the
store. What the operations past the count do change is how much each arm
wrote: an arm that writes faster writes more in the minimum, and the pass
after it stands on a store with more of that arm's own work in it, unmerged
or compacted. That is the price of a pass that lasts long enough to read:
the store after a writing pass is the arm's own at its own rate, as it is
in a run of YCSB bounded by its time rather than its count.

A pass that builds a store cannot go on past its count, since its count is
the store: the ordered load, the shuffled load and the appends of keys of
several values (`multi`). Each is made again into a fresh store, primed as
every store a pass opens is, until the builds together have lasted the
minimum, and the last is the store the phases after it read
(`run::repeat_until_min`). Its rate is every build's keys over every
build's seconds, its commits' tail is over every build's commits, and the
quantities of a store -- the device's bytes, the bytes on disk, the
stalls, the background a load's `sync` left -- are the last store's. The
first build follows the pass before it, and the builds after it follow the
same arm's own, so the predecessor an arm's load has (bench/CLAUDE.md, a
predecessor every rep) is one build of several.

Two phases are timed and not held to it, because their length is their
definition (`run::min_pass_governs`). A lag point's burst is the point's
share of the store, once: a longer burst is another point. A cold read is a
round of a few hundred gets after a churn of the machine's caches
(`COLD_ROUND`), and a longer round reads warm. Their seconds are recorded
as every phase's are, and what would make their cells ride out a stall is
open (`ROADMAP.md`). The recovery workloads' opens and first reads are
single events, timed once each, and no pass; the floors are no arm's.

`bench gate` refuses a row with a pass the minimum governs that lasted less
than it in any rep, and a row that records seconds and has a rate cell
whose window's are missing (`gate::short_passes`), the way it refuses a
row with a phase that did no operation; the figures draw neither. A row
that records no seconds was made before the minimum and is read as it was
banked: as history, its passes the counts its rungs set. `--min-pass-ms`
lowers the minimum for a look that is not the series' and for the tests'
small stores, and a row made under it is refused. The first row after the
minimum is a definition step of every cell the minimum reached, banked on
its controls, and the quick gate's pairing of a head with it against a
base without it reads every such cell's change as the change's.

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

For each measurement, the interval is the order statistics' interval of the
median over its samples: the k-th smallest and the k-th largest, k the
largest whose coverage reaches 95% (`stats::median_ci`). Under six samples
no k reaches it, and the interval is the range, whose coverage is what the
figures say: three quarters at three reps, fifteen sixteenths at five and
sixty-three sixty-fourths at seven. It was a bootstrap of the median,
which over that few samples is the range by another name. It is coarse,
and true; it cannot see a tenth.

## The gate

A change is gated by pairing, below; the series' gate reads a row against
the rows before it and catches large drift, and in CI it is a report. Its
intervals are a few reps' ranges and its history is other runs: gated
against the ten rows before it, the median banked quick row had a seventh
of its engine cells below 0.9 of their window's median, after the row's
comparators' factor was taken out, from a fiftieth to more than half
across the 65 rows of the three largest classes (`python3
bench/scripts/window_spread.py quick`, at `a54478a`).

For each (class, workload, arm, size, quantity), take the last 10 rows at
the same scale in `runs/` for that class. The new row **regresses** if its CI lies
entirely on the worse side of every one of those rows' CIs. A row with a
regression fails. A row better than every prior CI is flagged, not failed:
it is either a win or a broken measurement, and a person should know which.

A cell is judged against a whole window and nothing less: one with fewer
than ten prior rows of its class behind it has no band. A row none of
whose engine cells has a band is not judged, whatever its floors and
comparators have: the report's last line says "not judged", with the rows
the class has, and `bench gate` exits 3, a code of its own, since a row
held to nothing has not passed. A row in which a control withheld an
engine cell's verdict answers 3 as well. A row with nothing
changed is the lowest of k+1 with chance 1/(k+1), a quarter against three
rows and an eleventh against ten, and replayed over the banked quick rows,
each from its class's eleventh on against the k rows before it, 16 of 44
had an engine cell worse than every row of three and 4 of 44 than every
row of ten. The window does not see a tenth, and is not asked to: the
pairing does that, and the window is a report of drift.

Replayed over the series, each row against only its last rows, of the 46
quick rows with ten before them a comparator, code no engine change
touches, read below every one of its last three rows in 20, of its last
five in 9 and of its last ten in 7 (`python3 scripts/band_depth.py`, at
`0a502e0`). The case that asked: two hosted sittings of one engine, each
failed against one class's three rows, on sixteen and fifteen of 2,288
quantities and no cell in both; the first's cells stood at 0.94-0.98 of the
three rows' median where the second read 1.03-1.08, and the second's rates
at 0.94-0.98 where the first had read 0.99-1.02 (`bench gate ROW` over the
`quick-row` artifacts of `ci`'s runs 47367585233 and 47412032200). A kill
fails the row at any depth.

A row with a pass killed under its bound fails whatever its cells read,
and the gate names each kill: its roster did not fit the bound, which is
the number to move. That holds a kill in a rep the run cut and took
again, which the row keeps beside the retake's cells.

### The machine is judged first

A class is the architecture, the CPU model, the core count, memory and
whether the host is virtualised — which does not pin the host a guest lands
on. So a row is read for its machine before it is read for its engine, from
three controls the row already carries.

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

**The comparators' share**, which is the rate. Of the cells that had a
window, the share of the comparators' cells below theirs is what this
machine and this window give code no change reaches. The engine's cells
have a verdict only where their share of cells worse is above it; where
it is not, the report says "no verdict", with both counts, and lists the
engine's cells that were worse by name, so a loss in a few cells on a slow
sitting is there to be read. With no comparator below its window the share
withholds nothing (`gate::Share`).

Any control withholds; none ever fails. A floor or a comparator below
its window is the machine, and the run did not choose its machine. The
disk-byte quantities are judged by neither the controls nor the window:
they are shown, an acceptable loss (above).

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

The thin band's price is a class's first ten rows, which get a report and no
verdict: a step lands unfailed where a class is new and is caught where one
is deep. A hosted runner's label has landed on five CPU models and none
holds ten rows, so that is where it is paid (ROADMAP, "A verdict on a hosted
class").

That is the whole rule. The window is the only parameter and it is stated
once, here.

### The pairing gate

A change is held to the suite built at its base by pairing the two builds
on one machine: two binaries alternated a process at a time, in two
sittings with the order flipped, as CLAUDE.md holds a pairing
(`bench/scripts/alternate.py`). A cell is an arm, a quantity and a rung;
its ratio is the head's over the base's in the direction the quantity is
good, a round at a time, and its interval is taken over every round of
both sittings. The family is the engine arms' cells, each interval at
1 - 0.05/m for its m cells, so two builds that differ in nothing are
called worse in some cell at most one time in twenty; the comparators and
the floors run in the same rounds as the control and are printed at the
same level. The rounds are fixed before the first and read once: a sitting
that stopped where its cells first resolved would have looked once a round,
and its intervals would cover less than they say.

- **Worse**, and the change fails: the interval lies wholly below one, and
  every sitting's median leans below one too. A loss of any size the
  rounds can see is worse.
- **Within a tenth**: the interval lies above 0.9.
- **Unresolved**: anything else, printed with its half-width, the smallest
  loss the rounds could have seen there.

Every cell is printed, worst median first, with its interval, its rounds
and its half-width. The count line after them counts the cells held within
a tenth and gives the median and the widest half-width of the unresolved
ones, and the verdict's line follows it. A pass claims that the rounds saw
no loss, and a tenth only of the cells the count line holds. Where no cell
is worse and not one engine cell was held within a tenth, or better by
more, the pairing judged nothing: it is not judged to a tenth and fails
as a check that did not run, however narrow its unresolved cells. A build against itself, the red input's
control, is held to no cell reading worse and claims a tenth of none.

A sitting that did not run fails, as a verdict the check has not earned.
So does a row that holds a phase that did no operation or a load whose
count of bytes read none, in either build, as a row with a killed pass
does; and so does a pairing of one build with itself, by the binaries'
contents as each sitting records them and by the base's commit where the
builds are made: a run on the branch its base is taken from pairs nothing.
The base is built in a worktree outside the head's tree, since cargo lays
the configuration of every directory above a build over the build's own,
and a base built under the head's `bench/` would carry the head's flags. An arm only the head names is new and an arm only
the base names is removed: each is printed and judged by nothing, having
no build to be paired with.

The comparators are the pairing's control while they are one code in
both builds, and a change that redefines a comparator's arm ends that.
With one rep a round every arm's ordered load, its first timed phase, runs
straight after one other arm's whole pass in every round of both builds
(`run::rep_order` at rep one is the plan's order, as the warmup's is, and
the first arm follows the last's warmup), so the two builds hand the arm
after a redefined comparator a different machine. Where a comparator has a
cell worse at a rung, the read says in words that the comparators are no
control of this pairing, and the ordered load's cells of the engine arm
that follows that comparator in the order the sitting recorded are
withheld at that rung: printed with their intervals, named with the
comparator, counted apart on the count line, and judged neither way. The
exit is the judged cells'. Nothing else is withheld: the same cell with no
comparator moved, a later phase, an arm further down the order and a
comparator moved at another rung are judged as ever, and a sitting that
recorded no order withholds nothing and says so. A cell withheld is
covered by the arm paired alone, where it has no predecessor. The rule's
case: with RocksDB's arm redefined, `supdb-settle`'s ordered load at three
hundred thousand keys read 0.62x in the slice that runs it after
`rocksdb-tuned`, forty rounds, where the four other arms on the same load
path in that slice read 0.98-1.00x (the `quick` job of `ci` run
48640187922, at `8684b536`), and alone it read 1.02x with 0.62 far outside
its interval (`alternate.py run BASE HEAD OUT --first base|head --rounds 20
-- run --scale quick --reps 1 --top 300000 --bottom 300000 --arms
supdb-settle`, both orders, at `6f5c131b` against `283d193e`).

A sitting of the quick gate runs what both builds run. Each build says its
passes in its refusal of one nobody has, and where the head names a pass
the base does not, the head's rounds run its row less that pass (`bench run
--without`) and the base's run its row; the read names each pass left out,
and a sitting whose record shows its head run otherwise is no verdict. The
row less some passes is said by what it leaves out and never by a list of
names: a list turns on what it names and nothing else, the threaded mixes
for every arm among the names and the row's own, for the arms of FASTER's
guarantee, among none, and the first version, which handed both builds the
names they shared, ran the threaded mixes for every arm in every round, a
slice twice as long and a phase before `recover` no row has. A pass the base
alone names cannot be taken out of a base, and is refused. A
pass one build alone runs has no cell to pair, and it changes what stands
before the phases both run: the head's `multi`, a store loaded, dropped and
removed straight before the ordered `recover`, where the base went there
from the threaded mixes. With it in the head's rounds alone the ordered
recovery's cold opens read worse in four cells of one hosted run and one of
the run before, never the same cell twice, one of an arm's three cold
opens of one store at a time, and no cell of `recover-shuffled`, the same
code after the same pass in both builds (the `quick` jobs of `ci` runs
48640187922 at `8684b536` and 48696080353 at `26ffb003`).

A cell's half-width says what judges it. A loss wider than the half-width
reads worse here. What is narrower than it is held by the cost gate's
count of what a store in the clear pays an operation, by function
(`scripts/check.sh cost`), and by the two-sitting pairing of the change on
a quiet machine before it merges (`scripts/check.sh pair`), which is this
gate's statistics on a machine whose cells resolve further.

The quick gate (`scripts/check.sh quick`, `bench/scripts/quick-gate.sh`) is
this pairing over the quick row: each round's process is a quick row of
one rep of every arm, `bench run --scale quick --reps 1`, so the pairing
holds every arm and every rung the row does. The row is split into slices
of arms and rungs (`bench/scripts/quick-slices.txt`), each paired in CI
twenty rounds a sitting, each sitting on a runner of its own, and read as
one family: within a sitting both builds alternate on one host, so the
host's speed is common to both sides of every round's ratio, and the read
holds the two sittings to lean the same way;
the slices are held first to being the whole row, by the arms and rungs
each build's own run plans (`bench run --print-plan`). The head's rounds,
as one row, are then read against the banked rows by the series' gate, a
report of drift, and the figures are drawn from them. On the hosted
runners, with both builds running the threaded passes, a round of a slice
took from 1.8 minutes (`low-buffered`, the lower rungs) to 8.3
(`top-lmdb`, the top rung, where the durable LMDB arm is about 200
seconds a process, inferred as the slice's time less its supdb arms',
which the other slices time there as a Firecracker guest does, and not
timed alone), one process of each build, and a sitting is about
twenty-one rounds, so the longest sitting is under three hours and a
job's limit is 250 minutes (the `quick-slice` jobs' logs of `ci` run
48835100437, at `8ed9de9d`, each sitting's `alternate: round N of 20`
lines). The durable LMDB arm's forty rounds at the top rung are longer
than a job allows, which is why a slice's two sittings are two jobs.

A cell's interval is the signed-rank interval of the centre of its
rounds' log ratios over both sittings. Its level is exact for the rounds
it has where its premise holds, a distribution symmetric about one with
nothing changed, and the pairing makes that premise from two assumptions:
that the rounds are independent of one another, and that whatever going
first does to a build it does the same in either order, so that the
second sitting, the first with the order flipped, mirrors it. An order
effect that differs between the orders, or rounds that drift together,
is not covered, and a cell it moved reads as the change's. Paired head against itself on this guest at the quick gate's
shape, the slice `low-lmdb` at twenty rounds a sitting, its half-widths
over the 423 engine cells were 21.8% at the median and 44.1% at the
ninetieth percentile, where the order statistics' interval of the median
gave 27.6% and 57.4%, and no cell read worse (`QUICK_SLICE=low-lmdb sh
bench/scripts/quick-gate.sh slice`, with the head's binary as both builds
under `quick-gate/bin`, then `python3 bench/scripts/alternate.py widths`
over its two sittings, at `133b9e32`).

The pair group (`scripts/check.sh pair`, `bench/scripts/pair-gate.sh`)
is the same read over `bench ab` tables, for the arms, passes, rungs and
bound a change names. Its red input runs first: a build that reports its
engine arms a tenth slower and its comparators as measured (feature
`liar`, `run::LIAR_SCALE`, in the harness, so the engine reads nothing of
it) has to read worse with not one engine cell within a tenth, and the
head against itself has to pass, at a hundred thousand keys over the
point reads. The quick gate's red input runs the fewest rounds its family
can be read at, where a cell's interval is the range of its 2n pooled
ratios, and a sound gate fails it by chance at a rate its line prints: the
head against itself reads a cell worse where all 2n ratios lie under one,
and a cell of the liar, which sits on the tenth itself, reads within where
all 2n lie above its own centre, each at most m x 2^-2n over the m cells
(35 cells and six rounds a sitting: 0.85% each half). More rounds would
raise it toward a fortieth each half, the level the interval is built to.
A red input whose read did not run is reported as that, and not as
worse. Variables the suite reads from the environment are given to
both builds alike (`PAIR_SETS`), every other `SUPDB_` one scrubbed from
both, and a bound to both (`PAIR_AB`). The two builds run the same
passes, named (`--passes`), wherever one has a pass the other lacks: the
engine's counters a pairing reads (`count ...`) sum over the whole pass,
and a head whose default passes added `beside` and `multi` read them up
to ten times its base's with nothing changed.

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
- A vertical rule where the store crosses `mem_total_kb`, labelled *memory*.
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
- A cell is a workload's quantity at a rung within a guarantee, and its
  verdict against a comparator is read over its rounds. A round is a rep,
  in which every arm ran once, and a round's factor is the engine's
  sample against the comparator's in the direction the quantity is good.
  Won: ahead by more than 5% on average, the geometric mean of the
  rounds' factors, and behind by more than 5% in no round. Lost is the
  mirror, the two arms exchanged. Otherwise level. Where the two arms'
  samples are not the same rounds (they hold different counts, or one
  holds fewer than the reps it ran, as after a cold cell refused) the
  cell is unpaired and has no verdict. The titles word a comparator by
  the verdict (ahead, level, behind, and no word for an unpaired one),
  the factor beside the word the ratio of the two medians, and `bench
  cells` lists it at every rung and counts it by comparator, both from
  one function (`cells::standing`) over the same rows. The disk's bytes,
  which the gate judges by nothing, are prices there: listed by their
  factors and counted apart, in no count of won, level or lost.
- A figure is a comparison: in the memory guarantee, whose two arms do
  not run the same workloads, a cell one arm has alone is drawn nowhere.
- One typeface, two sizes. Black on white. A palette that reads in
  greyscale and to a colour-blind reader.

The rules are Doumont's: maximise the signal-to-noise ratio, put the message
where the eye lands first, and remove anything the reader would not miss.
Every figure is SVG, drawn from `runs/` by one program, so a figure that
disagrees with the data is a bug in that program and not a stale file.

The set it draws is committed under `docs/figures/<scale>/<class>/`, each
guarantee's figures from the class's newest row that draws any: a row is
of the arms it ran, and a row of some of the roster's is the newest of
the guarantees it carries and of no other. `latest/` is a copy of each
guarantee's figures from the class whose row of them is the newest, so
a document can embed a figure by a path that survives a change of host,
and the checks hold the committed set to the rows:
`bench/scripts/figures.sh --check` (the `figures` group) draws the set
again and fails where the committed one differs, or where a figure a
document embeds is not in it (`scripts/embeds.py`), so a committed figure
is never older than its rows and never edited by hand. A row's banking
commit redraws them
(`sh bench/scripts/figures.sh`), and a change to the renderer redraws
every one, which is the diff that shows what the change did.

One figure is drawn across rows rather than from one: a bounded point
read against the store's records over its bound
(`ooc-read-reads_per_s-by-ratio.svg`), x the ratio on a log axis and a
curve per arm, from the rows of one machine and one shape of keys and
values at the newest row's commit, a point at every rung of each row's
bound (`figures::render_ratios`). A row's bound is its class, so the
rungs of one row reach a ratio or two and the bounds of a set of rows
reach the rest. The one below is drawn from the two rows of numbered keys
at `5488cd3`, under 1 GiB and 1.25 GiB, the store at 0.26 to 1.08 times
its bound; no row of values that do not compress is banked, so no `-c0`
figure is drawn beside it. Rows at two, five and ten times their bounds,
at the suite's values and at `--compress 0`, are open work (`ROADMAP.md`).

Four of the set, from the newest row of each scale, on the host class
each names:

![Point reads across the ladder, durable](../docs/figures/full/latest/full-read-reads_per_s-durable.svg)

![Ordered loads across the ladder, durable](../docs/figures/full/latest/full-load-ops_per_s-durable.svg)

![Shuffled loads across the ladder, durable](../docs/figures/full/latest/full-load-shuffled-ops_per_s-durable.svg)

![Point reads against the store's ratio to its bound](../docs/figures/ooc/latest/ooc-read-reads_per_s-by-ratio.svg)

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
