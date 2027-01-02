# How the suite measures

One question: how fast is supdb against what people would use instead, on the
workloads that matter, on the machines people actually run, and is that getting
better or worse.

The suite is a time series of measurements. A run appends a row, and nothing
in a row is an expected value or a claim.

The suite measures supdb against [LMDB](https://github.com/LMDB/lmdb),
[RocksDB](https://github.com/facebook/rocksdb) and
[FASTER](https://www.microsoft.com/en-us/research/project/faster/) on
ordered and shuffled loads, point reads, ordered scans,
[YCSB](https://github.com/brianfrankcooper/YCSB)'s core workloads, and mixes
in their proportions that commit a hundred writes at a time, over a
ladder of store sizes in memory and under a memory bound set on each pass's
process, and against floors that read the host with no engine in the way.
Every comparison is matched in what it guarantees, durable against durable
and buffered against buffered. A run writes one row of raw samples, `bench
figures` draws every figure from the committed rows. A change is held by
`scripts/check.sh perf`, which runs the engine with it against the engine
without it ([What holds a change](#what-holds-a-change)).

[`ARMS.md`](ARMS.md) has each arm's configuration, and
[`EVIDENCE.md`](EVIDENCE.md) the measurements the method's choices rest on.

## Reproducing a row

The quick ladder runs on a hosted runner from a fork, with no toolchain
installed anywhere:

1. Fork the repository.
2. Under Actions, run the `main` workflow by hand on a branch. Its `arms`
   input takes a comma-separated list, `supdb,lmdb` for instance, and runs
   those arms alone; empty, it runs every arm. Its `keys` input runs the
   ladder over random ids. Its `base` input names the commit the `perf` jobs
   run the engine against.
3. When the `perf-record` jobs end, download their artifacts, one row of
   every arm on each hosted platform (`perf-record-<runner>`): the raw
   samples of every quantity, the machine as the row records it, and the
   figures drawn from them.

A row's class is the runner's CPU model (on ARM Linux, which names no model,
two kinds of machine share a class), and the hosted runners rotate between
several, so the series reads a row against its class once ten rows
of it are committed ([The series' gate](#the-series-gate)).

## Workloads

Each workload yields one or more quantities, and each runs at every rung of
a ladder of store sizes. Rates are operations a second. Every value is 100
bytes unless a row says otherwise.

| workload | shape | quantities |
|---|---|---|
| `load` | n keys in key order, a commit every 1,000 records under the arm's guarantee | ops/s; p99 of a commit; device bytes written and bytes on disk, each per byte stored |
| `load-shuffled` | the same keys in shuffled order, committed alike | ops/s; p99 of a commit; device bytes per byte stored |
| `load-put` | `load` again on a store of its own, by the call that replaces a key's value | ops/s; p99 of a commit |
| `read` | uniform point reads over the loaded keys, on one thread and on several | reads/s for each thread count |
| `read-absent` | uniform point reads of keys that are not there, on a store of its own ([Absent keys](#absent-keys)) | reads/s for each thread count |
| `read-latency` | point reads on one thread again, each timed, a million at most | p99 of a read |
| `scan` | scans of 100 entries from uniform starts, on one thread and on several | entries/s for each thread count |
| `ycsb1-A..F` | YCSB's six core workloads, one operation a commit, on stores of their own ([YCSB](#ycsb)) | ops/s for each |
| `mix100-A..F` | mixes in YCSB's proportions, a hundred writes a commit, the hot keys the lowest and contiguous ([Mixes](#mixes)) | ops/s for each mix |
| `scan-mixed` | the threaded scans again, on the store the mixes leave | entries/s for each thread count |
| `mix100s-A..F` | the same mixes with YCSB's key distributions | ops/s for each mix |
| `read-cold` | point reads with every core's caches emptied first ([Warm and cold reads](#warm-and-cold-reads)) | reads/s |
| `threads` | gets and updates (`A`) or read-modify-writes (`RMW`) from several threads, scrambled Zipfian or uniform | ops/s for each thread count |
| `scan-lag` | a burst of updates until 0, 1, 10 and 100% of the keys have been written again, none twice, then scans at each, with no sync between; the arm beside FASTER scans at the last alone | entries/s of each point's scans; updates/s of its burst |
| `snapshot-hold` | every key updated with nothing held, then again under a held snapshot | what the snapshot kept: bytes on disk and anonymous bytes, per byte stored |
| `recover`, `recover-shuffled` | a store whose writer was killed, opened again ([Recovery](#recovery)) | open ms; first read µs; batches lost; a cold open's ms and bytes read |
| `beside-rewrite` | one thread reads while the writer updates every key once, in a random order (`beside` among the passes) | reads/s; updates/s; p50, p99 and p99.9 of a read; p99 and p99.9 of a commit; device bytes per byte updated |
| `beside-10k`, `beside-30k`, `beside-100k` | the same reads while the writer is offered that many updates a second (`beside-paced` among the passes) | reads/s; p50, p99 and p99.9 of a read; p99 of a commit from when it was due, at 100,000 |
| `multi` | keys of eight values: appended a value a round, then read whole, and read again with each read timed (`multi-latency`) | values/s; keys/s; p99 of a key's read |
| `memory` | an ordered load, point reads, scans and mix A in a process of their own ([Memory](#memory)) | peak anonymous bytes, page cache and memory files at each |
| `heldout` | random ids, one to sixteen values a key, 8 bytes to 4 KiB a value; in a release's row alone | `multi`'s |

A read or a scan consumes what it returns: every value is copied into the
reading thread's own buffer, on every arm and in every workload. A read that
only measured the length of what it was lent would price the lookup and
nothing after it.

A point read's rate is taken with no clock read between the reads, whose own
cost would be in it. How long a read takes is a pass of its own, over the same
store.

`heldout` is the check on tuning. No pairing runs it, no list of passes
names it and no other row carries it, so every default is chosen without it
and read on it once, at a release (`bench run --release`,
`multi::HELDOUT`).

### Keys

A row is of one shape of key (`bench run --keys`), and each shape is a series
of its own.

- `numbered`, the default: sixteen decimal digits of the key's index,
  as text. A store's keys are a dense run of numbers.
- `ids`: sixteen hex digits of a 64-bit id, what an application's own
  identifiers look like to a store. The ids are spread as independent uniform
  draws are, which a test holds (`workload::Ids`). They ascend with the
  index, so a load in key order is still one. A key inserted after the load
  falls anywhere among the loaded keys, so an insert is never an append.
- `long`: forty-eight bytes every key shares, then the numbered key's digits:
  an application's composite keys. FASTER's arm takes sixteen-byte keys
  alone, and a row of this shape says it was left out.

What an engine can make of a key is part of what is measured. Supdb reads a
value by arithmetic where a partition's keys are a run of numbers, and
cannot where they are ids. So a row of numbered keys is read beside a row of
ids of the same engine where one is banked, and `bench figures` draws the two
apart (`latest/` and `latest-ids/`).

A row of another value length is a series of its own too (`--value-size
1024`). At 100 bytes a supdb value lies inline in its index record, but in
`multi`, whose eight values a key pass the limit together (`Options::inline_bytes`,
256 for all of a key's); at 1,024 every one is in a value block. Such a row asks
whether the engines' order holds for larger values. It is `bench run --scale
full --top 1000000 --value-size 1024`: it stops at a million keys, a gigabyte of
values, for the hours a larger store would take. FASTER is not in it, since its
binding takes values of 100 bytes alone.

### Sizes

The ladder is 1, 3, 10, 30 ... × 10⁴ keys up to the scale's cap. A number is
a point on a curve, and the curve shows where an engine's behaviour changes,
above all where the store passes the machine's memory. A geometric ladder
costs about 1.5 times its largest rung. `--bottom` starts it higher, and
such a row records the points it took.

### Loads

A load's clock stops where the arm's guarantee is met, at the engine's
`sync`. That `sync` is where each engine waits for the work its writes
queued: supdb seals its live table and joins the merges its seals handed on,
RocksDB waits out the flushes and compactions its writes queued, LMDB has
none and FASTER takes a checkpoint. Where a durable or buffered load of supdb's
has sealed nothing before it, as at a hundred thousand keys and fewer, the
`sync` answers ahead of its segment's fsyncs, the load's commits being durable
by then ([`ARMS.md`](ARMS.md#buffers-seals-and-what-a-load-ends-with)). The
RocksDB arms not named for keeping their memtable (`-memtable`) flush it there
first. `supdb` partitions what it sealed before it answers, and so does the arm
beside FASTER; `supdb-ingest`, which leaves that to the background, stops a
shuffled load of more than one seal, from three hundred thousand keys on, with a
merge running. What an engine still runs then is read as the clock stops, before
anything waits for it, and recorded in the row's audit and not timed, for every
engine alike (`Engine::background`). After a shuffled load the store is settled,
and the audit has how long that took (`shuffled_settle_us`).

Supdb's loads give each commit's keys to one `append_batch`, in either order.
LMDB's ordered load uses `MDB_APPEND`, its call for keys that come in order, and
every other load puts. RocksDB's call for sorted keys, an `SstFileWriter`'s file
ingested, puts nothing in the store until a finished file is ingested, and the
load commits every thousand records, so RocksDB loads by its write batches.
`load-put` makes the ordered load by `put` on every engine. RocksDB and FASTER
have one call for a new key and for a value replaced, so to them it is `load`
over again.

Two byte quantities are read outside the clock, the device's once the load is on
it and the files' after the read pass.

- **Device bytes per byte stored** is a flow, the write amplification: what
  the device wrote across the load, from the device's own counter
  (`env::DeviceWrites`). The filesystem is synced before the first batch and
  after the last, outside the clock, so the window holds this load's writes
  and nothing else's. For the shuffled load the window closes once the
  merges in flight have ended, so an engine that answers before its merges
  is charged for them. Where the store has no such device the quantity is
  omitted, never taken from another counter: the process's own
  `write_bytes` counts pages dirtied, which is not what the device wrote.
- **Bytes on disk per byte stored** is a state: every file under the
  store's directory, each at the lesser of its blocks and its length (*The
  bytes on disk*, under *Memory*).

The row splits the device's bytes in two: what the process handed the kernel
(`handed_bytes_per_byte`) and the rest, the filesystem's journal and metadata
less what the page cache folded (`fs_bytes_per_byte`).

### Threads

`read` and `scan` run on one thread, then on two, doubling, up to one fewer
than the machine's cores: two and three on four cores. A pass with as many
readers as cores shares them with the harness, the engines' own threads and
the host, and reads the scheduler for every engine.

Every thread reads through a handle of its own (`Db::reader`, an LMDB read
transaction, RocksDB's shared handle), draws its own keys and runs as many
operations as one thread does. The threads are released together, and the
rate is all their operations over the span from the first release to the
last finish. An engine's background threads are its own: the count is of
threads reading.

`threads` runs on a store loaded fresh for it, each thread's updates
committed a hundred at a time. Its two mixes are among the four of FASTER's
own benchmark, which takes no checkpoint between its load and its run where this
store is synced first, so an in-core row runs it for the arms of FASTER's
guarantee, and `--passes mixes-threaded` for every arm. Every other workload
writes from one thread, so no counted write against RocksDB or LMDB is one of
several threads', which RocksDB's group commit is for. A read-modify-write
is atomic where the engine has one, as supdb and FASTER have (`Reader::rmw`,
`Rmw`); elsewhere it is a get and a put.

### Answers

Every measured read and scan, on one thread or several, is held to the bytes
the store holds for it. The pass sums the bytes it was handed and compares
their count once its clock has stopped (`answered`), and a pass that differs
fails the run: an engine that ended its scans early or missed a key would post
a higher rate for it.

A count does not see a value of before, which is as long as the value that
replaced it. So a row reads some hundreds of keys back and compares their
bytes with the value last written under each, for every engine alike, and one
that differs fails the run (`src/wrote.rs`). It does so after the mixes, the
updates of the lag sweep, the updates beside a reader, the mixes of several
threads and YCSB's workloads. The keys are the last 256 written and about 256
of all the store's, those of them that a pass wrote; after several threads'
writes only the second, each held to be some thread's last. Each write's value
is drawn from a pool of some eight million, and the draws are made again after
the clock, so no pass records what it writes. The reads stand where they can
warm no phase: before a read-through of the store, or after the last count
taken of it. A pass of `bench long` and the mix of the memory passes are held to
their counts alone.

### YCSB

`ycsb1-A..F` are YCSB's core workloads as YCSB runs them (`src/ycsb.rs`). They
run in core.

- **Keys.** A key is YCSB's hash of its number, as sixteen hex digits, whatever
  shape the row's other keys have. The store is loaded in the numbers' order,
  so its keys arrive in none.
- **Draws.** A, B, C, E and F draw from the scrambled Zipfian, D from the
  latest distribution. E scans one to a hundred entries, every length as
  likely as another.
- **Commits.** Every update and every insert is a commit of its own under the
  arm's guarantee. F reads a key and then updates it.
- **Order.** A, B, C, F and D run on one store, and E on one loaded for it,
  the sequence YCSB asks for.
- **Length.** A workload makes as many operations as the store has records, or
  as many as a quarter of a second holds, and the row records which (`ops`,
  `secs`). For a durable arm it is most often the second, since each commit is
  a sync of the device: those cells read the device and how few syncs an
  engine asks of it.

A record is one value of the row's size, where YCSB's default is ten fields of
a hundred bytes, so an update replaces the record and not a tenth of it.

### Mixes

Six mixes run as two families. Both have YCSB's core proportions, and neither
is YCSB: a commit holds a hundred writes, a scan is of fifty entries, and the
keys are the row's. They read an engine whose application batches its writes.

- `mix100-A..F` draws from a Zipfian over the key space itself, so the hot keys
  are the lowest keys, side by side, and D reads uniformly. It is what an
  unscrambled key space gives an engine with a sorted layout, and it is not
  YCSB's distribution.
- `mix100s-A..F` draws as YCSB does: its scrambled Zipfian for A, B, C, E and F,
  so the hot keys are spread over the store, and its latest distribution for
  D. It runs on the store the first family and `scan-mixed` leave.

In D and E of both, each new key takes the number after the greatest. Over
numbered keys, the default, it so lands above every other key, the shape an
append path serves. Under `--keys ids` it falls among the loaded ones.

A mix named alone, as *mix A* or *the scrambled A*, is of the second family.
*Mix A with adjacent hot keys*, or *the plain A*, is of the first.

Before each family, and before each burst of the lag sweep that writes, the
store is read through by the arm's own reads, outside the clock (`run::rewarm`):
as many point reads of keys drawn at random as the read pass is planned to make.
FASTER and `rocksdb-plain` have no ordered scan, so their first mix would follow
their point reads where every other arm's follows threaded scans that have
pushed the store's index out of the last-level cache, and their bursts a burst
where every other arm's follow scans. So Supdb's arm beside FASTER scans behind
its last burst alone (`run::scanned_at`); the arms beside `rocksdb-plain` scan
between theirs. The step brings every arm to the state the arms with no scans
already begin in, and [`EVIDENCE.md`](EVIDENCE.md) has what it moves.

`scan-mixed` has two shapes on `supdb-nocache` at the small rungs: a rep whose
segments the first family left merged into the partitions reads several times
one with a sealed segment still beside them, and which of the two a rep meets
is where the last merge fell ([the count](EVIDENCE.md#the-two-shapes-of-scan-mixed)).

A row from before the families had these names calls them `ycsb-A..F` and
`ycsbs-A..F`, and is read under these (`Row::read`): the cells are the same.

### Warm and cold reads

A row carries point reads in two states. The warm one is C: a store just read
through, which is what a store a process is serving looks like. The cold one
is `read-cold`: what a get costs when the machine's caches hold none of the
store. It is timed last, on the store the mixes leave (`run::cold_reads`):

1. The store is read through.
2. Thirty-two rounds of 256 gets (of a sixty-fourth of the keys where that is
   fewer), each after the reading core's own caches are walked over. These are
   the control and are not in the rate.
3. Thirty-two more rounds, each after every core's caches are churned by
   memory of no store's, as much as the last-level cache holds, walked twice.
   These are the cell.

No key is read twice. A round is short because a store warms under its own
reads. The cell stands only if the churned rounds read slower than the
control's by a sign test over the rounds. A failed attempt is taken again
once, and a second failure leaves the cell out of the row, with what both
attempts read (`Row::cold_refused`); a cell refused in every rep fails the
row. There is no cell where the host names no last-level cache, or under a
bound.

### Absent keys

`read-absent` reads keys the store does not hold (`absent.rs`). The store
holds every other key of a range, and every draw is of the gap after one of
them, so a read is answered by what the engine keeps for the purpose or by a
search. A key past either end of the store, which an engine can refuse from
its bounds, is another read and is not timed.

Each engine has what it ships for it, as its arm has in every pass: RocksDB a
Bloom filter of ten bits a key in each table; supdb the same on each level-0
piece, and in its partitions, which have none, seven bits of a key's hash in
each slot of their index; FASTER the hash bits its index keeps. LMDB ships
nothing and searches its tree. The one-thread cell reads through a handle as the
threaded ones do. A read that finds a value fails the pass.

### Memory

`memory` is an arm and a rep in a process of its own, on a store of its own
(`memory.rs`): the ordered load and its sync, the point reads, the scans, and
mix A of the second family. At the end of each it records three quantities.

- `anon_peak_bytes_*`: the most anonymous memory (`RssAnon`) the process held
  across the phase, sampled every five milliseconds. The harness's own few
  megabytes are in it, alike for every arm.
- `cache_bytes_*`: the page cache charged to the process's group, from its
  `memory.stat`, as the phase ends, and at its most across the mix.
- `shmem_bytes_*`: the memory files charged to it, as the phase ends, which
  the kernel cannot take back: the plain text of a store under a cipher, and
  the indexes of a store in the clear whose files are still to be written.

An engine that maps its files is answered for by the second, and one that
reads them into a cache of its own by the first, so they are read together.
Where a row the README names has the pass, `bench readme` prints a table that
gives each engine the anonymous bytes and the files in memory, the page cache
and the memory files together, of one arm in one row, the pair with the
greatest sum, at the largest store in memory and under each limit.
All are recorded beside the bytes on disk, and none is a cell or judged by
the gate. The kernel's own memory, page tables among it, is in none of them,
though a limit counts it. A row banked by a build that left a cell of none out
has in `shmem_bytes_*` the reps that held some alone.

**The bytes on disk** are the store's files, each at the lesser of the
blocks the filesystem gave it and its length (`engines::held_bytes`), so
that neither what an engine allocates ahead of its writes nor a map it has
not filled counts, for any engine: it is what a file holds once the store is
closed. Bytes an engine has written ahead, as zeros, count. RocksDB's figure
leaves out its retired logs, and of one it is writing over what stands past
its last record. A row banked by a build that counted the blocks alone has
in RocksDB's figure what RocksDB allocated ahead, and is no series with a
later one in this quantity.

In memory the group's limit is the machine's memory. The run makes it for its
memory passes and removes it at its end. A run has no cell of the page cache
where the host lets it make no group, where its passes share its own group,
whose page cache is every arm's, and where under cgroup v2 it asked for no
bound and other processes are in its group, since it moves none.

### Lag, snapshots and tails

`scan-lag` times each burst beside the scans after it. One engine converts a
burst's writes into the form its scans read while it takes them, and another
leaves that to its scans. Either quantity alone would hide the work. The keys
come in a random order that repeats none, so a point's share is exact and the
last has written every key. What an engine merges during a burst or a scan is
its own. A row whose points are named `_lag<N>pct` drew its updates with
repeats, and its last point left more than a third of the keys as they were:
those are cells of their own.

`snapshot-hold` runs in core, on Linux, for the arms that have a snapshot.
Every key is rewritten with nothing held until two rewrites in a row no longer
grow the store's files, six rewrites at most, and then once under a held
snapshot. The cell is what the held rewrite added to the store's files and to
the process's memory, less what the last one before it added.

- The engine's background work is joined after each batch of a rewrite: what a
  store holds as it is read is what its merges have left, and one merge more or
  fewer is another figure.
- One entry is scanned before the process's memory is read. Supdb keeps the
  tables a rewrite replaced until its upkeep looks at them, which a scan
  brings, so the figure is of a store that is scanned as well as written.
- Files a store removed count while it still holds them, and are counted once it
  gives no more of them back: supdb's own thread lets go the last mapping of a
  file a merge replaced, and a settle does not wait for it. Where files are
  still going after a tenth of a second the quantity is left out.
- Pages of its file an engine may write again are not counted as its store's.
  LMDB takes a rewrite's pages from its free list, and its file can keep its
  length while the snapshot keeps the whole store it replaced.

Where the last two rewrites with nothing held differ by more than a twentieth of
a byte a byte stored on disk, or half a byte in memory, or the held one added
less than they did by as much, the quantity is left out and the row says why
(`left_out`).

`beside-rewrite` reads the last commit at every read. Both of its loops are
closed: a stall shows as the one operation it held up, not as the queue an
open system would have formed behind it. A rewrite that ends inside the
minimum pass goes through the keys again. The row records whether the engine
rewrote itself inside the window (`rewrites`).

The writer of `beside-rewrite` goes as fast as its engine lets it, so the
times of each arm are taken beside a different number of updates: they are
diagnostics, as are the bytes read an operation, and the device's bytes a byte
updated are the pass's cell. A row without the offered rates below is counted by
the times too.

The reads are compared where every arm reads beside the same updates:
`beside-10k`, `beside-30k` and `beside-100k` offer the writer that many a
second, a batch of a thousand at a time, each due at its own moment. A
commit is timed from when it was due, so a stall is in the time of every
commit it kept waiting. Each begins once the store owes no merges, and lasts
half a second, the last a whole one, on a store read through since the
merges ended. The reader stays a closed loop: a stall is one slow read of
it, so its tails are of the reads it made and not of reads arriving at a
rate. At these rates `rocksdb-tuned` fills no write buffer, so its reads are
beside commits alone, and the arm that keeps its memtable fills one at most.
Supdb and the RocksDB arms of small buffers seal, flush and merge beside the
reads too, the more often the higher the rate and the smaller the store, and the
row's `rewrites` says how often. An arm that takes under 95% of the rate in any
rep has not held it, and is named in the row with what it took (`left_out`),
with no read, tail or byte read of the reps it missed in the row. The cell goes
to the arm that held the rate where the other did not, so one missed rep of
three, five or seven decides it, whatever the reads of the others; where neither
held it there is none.

A tail is drawn only over enough samples in every rep, a hundred for a p99
and a thousand for a p99.9: of the offered rates only `beside-100k` makes a
hundred commits, and none a thousand. The row records the count of each.

### Recovery

The writer is a process of its own, killed with SIGKILL where its last batch
was acknowledged and one more is staged. That is a process's death and not a
machine's: what it handed the kernel is there, synced or not. The store is
then opened under the arm's own options. It is timed after both loads,
because they leave different things: the ordered load a run's file to walk,
the shuffled load a log to replay. Supdb finishes the first as a segment and
keeps the second in its live table. RocksDB replays its log and, as it ships,
writes what it read to a table file before it answers
(`avoid_flush_during_recovery`). LMDB's file is consistent at every commit.

Outside the clock the opened store is held to what was acknowledged. The batches
it holds are a prefix of those acknowledged, each whole, every key of it with
the bytes written for it (under a memory bound its first and its last key), and
no key of the staged batch is there; anything else fails the run. A durable arm
holds every batch. A buffered arm's loss is a quantity (`unrecovered_batches`).

The recovered store is then opened cold: closed, its files synced and dropped
from the page cache, the drop checked against `mincore`, and opened from a
copy of its own. The time, the bytes read from the device and the first
read's time are what a restarted service waits for. A supdb arm is opened so
under each of its three key checks (`Options::key_check`).

### Floors

The floors read the host with no engine in the way. They are the gate's
control over it, and the figures draw two of them beside the engines. The
log's is a reference and not a bound: a device's speed moves between the floor
and a load, and an engine may write less than every record's frame.

| floor | what it reads |
|---|---|
| `wal-floor` | 1,000-record batches of numbered keys appended to a fresh file, an `fdatasync` each, at the sitting's start |
| `wal-floor-rung` | 100,000 records of the rung's shape the same way over a file already as long, once a rep of each rung: the figures' reference, which the gate shows and does not judge the host by |
| `scan-floor` | a sequential walk of a mapped file the top rung's size, 4 GiB at most |
| `chase-floor` | dependent loads round one cycle through every line of a 64 MiB buffer (a banked row's `mem-floor` went round 26 MiB of it) |
| `page-floor` | the first touch of each page of a fresh anonymous mapping |
| `seek-floor`, `seek-floor-again` | bounded rows alone: single-page reads at random offsets of the scan floor's file, dropped from the cache first |

A fresh page's price moves within a row, with what was freed before and how
long ago, so `page-floor` is taken after every rep of every rung and its pages
are held to the row's end. For the same reason the runner touches and frees
512 bytes a key, between 16 and 512 MB, before every store opens: each load of
the quick ladder then meets a pool larger than its footprint, whichever arm ran
before it; a larger load, or one under a bound, does not.

### Under a bound

A bounded row (`ooc`) carries counts beside every timed phase, each per
operation: `read_bytes_per_op` and `majfaults_per_op` of the operating
threads, `bg_read_bytes_per_op` of everything else in the process, and
`refaults_per_op`, the file pages reclaimed under the bound and read back.
`read_us_per_io` is the device's time for one read. None is a sum of any two,
so the engine's reads, the kernel's readahead and a comparator's compaction
can be told apart. An operation of `beside-rewrite` is a read or an update,
and its reader and its writer are both operating threads. They are costs, and
move with the machine.

Its read passes run a divided count of operations, never under a thousand. The
divisor is ten times the store's size over the bound and never less than ten,
the same for every arm of a rung and recorded in the row (`Plan::at_rung`,
`ops_div`). Loads and bursts are whole, and `beside-rewrite` updates the divided
count of keys, a thousand commits at least. A divided pass is a different pass
in three ways, and a bounded row is read with them in mind:

- An engine that builds a structure at first use, or chooses one by its
  faults, spends more of a short pass doing so. A cell that trails is read
  beside an undivided rung of the same size.
- A mix's first commit flushes what the passes before it wrote, so a mix that
  writes is read by its reps, each with its first commit's time beside it.
- A p99 may be the reading thread's first touches of a mapping. It is read
  beside the pass's faults as a share of its reads.

[`EVIDENCE.md`](EVIDENCE.md) has the counts behind each.

### Long passes

A pass of a row lasts seconds, and says nothing of what an engine does by the
minute. `bench long` runs one workload for ten minutes, `moves` for seven phases
of three, and records every second of it (`long.rs`, `line.rs`). Its rows are
its own, under `runs/long/`: no gate judges them, and they are in no count of
cells.

| workload | shape |
|---|---|
| `mix100s-A`, `mix100s-E` | the suite's mixes, a hundred writes a commit |
| `updates-uniform` | uniform updates of the loaded store, a hundred a commit |
| `ycsb1-A` | mix A with a commit a write |
| `moves` | a store whose best layout changes under it |

`mix100s-E` inserts what the suite's count of operations inserts, a twentieth
of a sixth of the loaded keys, and from there on each insert writes one of
those keys again. So no arm's store grows past that count, and a fast arm
spends more of its run on updates of those few keys than a slow one, which may
not come to them. The second a run's inserts ended in is in the row
(`Line::inserts_ended`) and the table, and is a mark in the figure.

A second is its operations, its slowest timed call, and the p99 of its reads and
of its commits. A call that spans seconds is counted in the second it ended in,
so a stall is seconds with nothing in them; a read that is not timed looks at no
clock, and is counted in the second of the last call that was. A second is of
the run's own clock, from its first operation, and the last part of one is
dropped. Every commit is timed and one read in sixteen (`line::READS`), alike
for every arm, so the slowest read of a second is the slowest of those. The
clock's price is why: beside one read timed in 1,024, every read timed added 85
to 260 ns to Supdb's point reads of a store in memory, 13 to 78 in a hundred,
and at most 115 ns to LMDB's; one in sixteen was inside the spread of three runs
for both (three times each, `bench long --workloads moves --arms supdb,lmdb
--size 1000000 --secs 2 --runs 1 --every N` at `088aedda`, N of 1, 16 and
1,024). A run is said by its mean rate, its median second and its worst, the
share of its seconds under half the mean, the longest run of them with nothing
done, and the device's bytes. The share is of the mean and not of the median,
since an engine that stalls for more than half its seconds has a median of
nothing.

A run is refused where its engine was not asked for what the workload's name
says: the kinds of operation in their shares, the records of a commit, and an
end by the clock (`long::did_its_work`). A phase of `moves` is held to its
kinds, to the whole of its writes, to no commit handed over before its time,
and to its length (`moves::did`). A layout held from the start is held to
having been read (`moves::served`): each partition of its first store has its
form file, or is under the size the engine makes one for, and in each phase
that only reads, by the engine's own counts, that form answered more than the
raw form was read for want of a file and the other form's files answered
together. A scan's count does not tell the two second forms apart. The raw form
held is to have had no answer from a form file. A form file out of service when
the clock stops refuses the run of any arm.

What an engine owes at the end is measured one way: the bytes the device took
from the stop until the engine has nothing left to do by its own rules, and
the time that took. For supdb that is its `sync` and `settle`, and then the
form files its controller has begun or goes on to begin, waited for until the
engine's own counts have stood still for three seconds, which are not in the
time (`Engine::rest`); for RocksDB it is
`WaitForCompact` after a flush, for LMDB its `sync` alone. FASTER has a
checkpoint, which the suite asks for and its arm's promise does not: what it
writes is what a user who asked would wait for. The engine's own word of what
stood over it at the stop is in the row beside it (`Engine::standing`).
The stop is read once the filesystem is synced, and an engine's own threads go
on through that sync, so a merge under way at the stop is partly counted as
the pass's: the sync's seconds are in the row (`stop_sync_secs`).

The device's bytes are the whole device's. A sitting counts them over ten idle
seconds before its first run, and the row holds the count (`idle_bytes`).

A run its limit killed is a result: the row has the seconds it had run, by the
clock of the process that started it, what it had last finished (its load, the
read through its store, a phase of `moves`, or the pass itself, whose line the
row then keeps) and what its group held a tenth of a second or so before it
died, and the figure says so. The kernel's count tells a kill for want of
memory, the group's or the whole machine's, from any other, which fails the
sitting.

A sitting stops anywhere and is taken up by `--row ROW`, which runs what the row
lacks of `--runs`. A workload is taken whole on one machine, and the workloads
can be shared out, a row each (`--workloads`): a row takes no run of another
machine's class, nor of another device or filesystem.

A tenth of the way in, a run whose store has grown at a rate the disk has no
room for stops and says how much it would need.

Beside each second are the engine's own counts, as marks:

| mark | supdb | RocksDB |
|---|---|---|
| flush | seals joined (`Db::seal_waits`) | the `Comp(cnt)` of the high priority in `cfstats`, which the flushes alone run at |
| merge | merges joined (`Db::seal_waits`) | the `Comp(cnt)` of all jobs less those |
| stall | the writer's waits on a seal, those the frozen tables' bytes make among them, and its commits' holds for the upkeep thread (`Db::upkeep_counts`) | the stall micros of `dbstats` |
| layout switch | the controller's switches: its installs of a second form and its exits to the raw one; and, apart, the partitions converted between the compact and the stride form (`Db::zpage_counts`) | none |

LMDB starts no work in the background. FASTER writes its log's pages by
asynchronous requests and gives no count of them. So neither has a mark. The
writer's waits to take its upkeep back from the thread are in no mark: the
engine counts a commit's with a scan's.

Each run is a process of its own, in a group of its own where it is under a
limit. The runs are drawn apart and never averaged, each with its own marks, and
the figure says how many a line stands on. In memory the arms are `supdb`,
`lmdb`, `rocksdb-tuned-memtable`, `supdb-heldpartinplace` and `faster`
(`long::ARMS`). The limited sitting is at a quarter of the store's records, and
its arms are those the bounded roster draws: `supdb`, `lmdb-nordahead`,
`rocksdb-tuned-lz4`, `supdb-heldpartinplace` and `faster` (`long::LIMITED_ARMS`).
FASTER is in none at ten million keys: with no index at all, its two overflow
pages and its smallest log take more than the limit. An arm that cannot run a
workload is named in the row and has an empty panel in the figure, each with
why. That is FASTER's alone: where a workload scans, where the values are not of
a hundred bytes, where the limit has no room for it, and where the build is
without it (`long::cannot`). Supdb's arm of the same promise is then left out
too, since its rate would stand by those of arms that promise more. The figure's
panels and the table's lines stand by what a commit survives, each group named,
and a sitting's arms are matched within their group as a row's are
(`engines::check_matched`).

`moves` prices the choice of layout, and is run under a limit: in memory the
default serves the raw form and has nothing to choose, so `bench long` takes a
run without one only by `--no-limit`. One store grows past the limit, turns from
point reads to scans and back, and shrinks by deletes, in phases kept to the
clock, so that every arm's store holds the same keys at the same second. The
first store is a twelfth of the keys, whose records are a third of the limited
sitting's limit: a layout that keeps a second form beside the raw one takes
about twice its records on the disk, and the process has the rest. A run whose
first store is larger on the disk than its limit is refused, whatever the layout
(`moves::load`). Under a limit the group's charge, the room above it, its
refaults, its major faults and the bytes the process read are taken as each
phase begins and ends, and a run is refused whose `small-reads` read more than
its store's files back once, or whose `reads`, `scans` or `reads-again` read
nothing back (`moves::in_state`). The other three phases are held to no state,
and the row's table has what each of the seven read back. The first limited run
began on a fifth of the keys, and the default read 3.5 times slower than the
stride form in both small phases; the first store is smaller since, so that
every layout fits. It runs under the default and under each layout held from the
start ([`ARMS.md`](ARMS.md)). A held layout's figure is the geometric mean over
the phases of its time for the default's operations over the default's own:
under one it was the better choice in advance, and over one the worse, and a
layout twice as fast in one phase and half as fast in another is level. The
default is ahead in a run where every held layout's figure is over one or its
run was killed, and the figure counts such runs, of those every held layout has
a run beside. A phase begins where the arm has finished its writes, inside a
second as a rule, so its rate is of its own operations over its own time.

What each phase is expected to favour, written before its first run under a
limit was read:

| phase | expected | because |
|---|---|---|
| `small-reads` | the stride form | the first store fits in memory in every form, and the stride form finds a value by arithmetic with the fewest bytes touched |
| `grow` | the raw form | it builds nothing beside the segments the inserts already write |
| `reads`, `reads-again` | a compact form | the store is past the limit, a read is a fault or it is not, and the smallest form keeps the most of it resident |
| `scans` | the compact form | a page read from the device holds the most entries |
| `shrink` | the raw form | as `grow`, the deletes being writes |
| `small-again` | the stride form | as `small-reads`, once the deleted keys are merged away |

`bench long --show ROW --figures DIR` prints a row's tables and draws its
figures.

## Arms

An arm is a Supdb configuration or the comparator a user would otherwise pick;
`supdb-settle`, `supdb-nosnap` and `supdb-cache256tofit` set an option the
documentation hides. Every comparison is of one guarantee: what a commit
survives, and whether a batch is seen whole or each write by itself.

| guarantee | a commit survives | a batch is seen | the engine's arm |
|---|---|---|---|
| durable per batch | a machine's crash | whole | `supdb`, the default |
| buffered | its process's death | whole | `supdb-nosync` |
| in memory | nothing until a checkpoint | a write at a time | `supdb-heldpartinplace` |

[`ARMS.md`](ARMS.md#the-rosters) names every arm of the rosters. It has each
arm's configuration, the reason or the measurement behind each setting, what
each engine verifies, and the arms that exist for pairings alone.

**A group is matched on its features.** Each arm reports what it promises
from the options it was opened with (`Features`): durability, isolation,
checksums, ordered scans, reopening. A run refuses a group whose arms differ on any
axis, but for the differences written down by arm and by axis
(`engines::ALLOWED_GAPS`): FASTER and `rocksdb-plain` have no ordered scan, and
FASTER's arms and the first version's do not reopen a store for writing. Such an
arm has no cell in those workloads. Block checksums are matched downward, since
LMDB has none: every arm that can leave them off at a read does.

**A comparator runs one stated configuration**, the same in both groups but for
the sync and what a sync decides. LMDB runs as it opens, writing through its map
where commits are not synced, and loads in order with `MDB_APPEND`. RocksDB runs
at its defaults except where its own tuning guide, or a pairing in the suite's
shape, says it does better. For its write buffers, whose size serves its loads
or its reads, an arm beside it in the row runs the other. The pin of level 0,
from its guide, costs it scans and mix A at a million keys and gains it reads on
several threads ([`EVIDENCE.md`](EVIDENCE.md)). Under a memory limit it has one
heap of glibc's ([`ARMS.md`](ARMS.md#lmdb-and-rocksdb)). FASTER runs at its own
benchmark's index and a log of four times the records, more than its benchmark's
2.9, and under a bound its index, its overflow and its log divide it, with an
arm beside it that gives a third of the log's memory to its read cache. Every
engine is asked one read or scan at a time on each thread, so FASTER's
asynchronous reads of the device are waited for one by one. A commit's puts are
one call to Supdb and to RocksDB, and one each to LMDB, to FASTER and, in
`threads`, to `supdb-heldpartinplace`. `faster`'s read cache and log compaction
are off, as it ships them, and F2 is not run. `rocksdb-plain` is RocksDB's own
form for a store that is all in memory, PlainTable files. `lmdb` alone stands
for LMDB there.

**A cache is matched like a guarantee.** Supdb reads through the kernel's page
cache, as LMDB does. Its [block cache](../docs/glossary.md) holds merged
results of scans and no disk blocks, starts at an eighth of the machine's
memory, and grows into what the store's files leave free. It has no bound
where the memory cannot be read. RocksDB reads through its block cache, a third
of the machine's memory in core, more than any store of the quick ladder.
`supdb-cache256` holds Supdb's to 256 MB. Under a bound each takes its share of
the bound, FASTER's log the whole of its own, with no read cache.

**Every arm is one build** (`.cargo/config.toml`): one machine level and one
code-generation policy for the engine's Rust and the comparators' C and C++.
On x86-64 Linux RocksDB and FASTER are optimised across their files at the
link, as the engine is, and LMDB is not, which is slower so
([ARMS.md](ARMS.md#one-build)); on ARM and macOS the engine alone is.
RocksDB is given every platform macro its own build would define. Each row
records the flags, and a build the file did not reach refuses to run.

**LMDB's and RocksDB's cells are held to their own tools** by a workflow run by
hand (`comparators.yml`), where a change moves a comparator's version, its
options or its build flags: db_bench, whose keys are the index in binary, built
from the source the suite links and run with the options the tuned arm's own
code prints (`bench db-bench-flags`) and told to flush after its load as
`rocksdb-tuned`'s `sync` does, and a C program against the same LMDB, over the
quick ladder. The suite's cell must be at least 0.7 times the tool's on the
load, the point reads and the scans at every rung, or the job fails. The two are
run once, one after the other, so a quantity is believed under the margin where
it is under in run after run. The arm held is the one that flushes, so that both
are read from their files; the one that keeps its memtable is opened with the
same options and differs in its `sync`. The check does not pass reliably yet,
and FASTER has none ([ROADMAP.md](../ROADMAP.md#evidence)).

**All arms run together, a rep at a time,** so a machine that drifts
drifts across all of them: five or seven reps in one process in memory, and
three under a bound, where each arm's rep is [a process of its
own](#the-bounded-scale). Each rep takes the arms in an order of its own
(`run::rep_order`), since what a pass leaves is a variable of the pass after
it. An option whose price a reader would ask for is an arm, and no two of
Supdb's arms in a roster open the store alike.

## Scale

| scale | top of the ladder | reps | where |
|---|---|---|---|
| `quick` | 300 000 keys | 5 | every run of `main.yml`, on each of the three hosted platforms |
| `full` | the rung at which the store is at least 1.5 times the machine's memory | 7 | on demand, on a quiet machine |
| `ooc` | ten million keys, under a memory bound (`--bound BYTES`) | 3 | on demand: `scripts/ooc.sh` on a quiet Linux machine, or `ooc-hosted.yml` by hand |

A rep is one run of every workload by one arm at one rung. The reps taken
together, one of each arm, are a round. Where the arms share a process one
warmup round is discarded.

`full`'s top is by default a function of the machine, so that its curve crosses
the memory line. The committed full rows were stopped at three million keys, in
memory. A rung's time grows faster than its keys, and by a different factor for
each engine, so a run is sized from the arm slowest at the rung wanted. A
release's rows are those `scripts/final_rows.py --list` prints, `held-out`
among them, each taken on a quiet machine at a commit whose engine is the
release's, and on a filesystem whose syncs flush the device's cache: on one
mounted `nobarrier` no commit is durable, and every engine's looks cheaper than
it is.

### The bounded scale

`ooc` reaches the out-of-core regime on a machine whose memory a `full`
ladder cannot pass.

- **The bound is the pass's.** Each arm's rep is a process of its own, in a
  cgroup made for it with `--bound` bytes, which it joins before it runs
  anything. The run's own process is in none. Under cgroup v2 the run needs a
  delegated service (`systemd-run -p Delegate=yes -p MemorySwapMax=0`).
- **It is checked.** Each pass records what its group held at its start and
  the least room any limited group above it had (`bound-start`), and the run
  names a pass that began with less than its bound. `scripts/room.sh` drops
  the page cache first to make that room. Under cgroup v1 a run refuses to
  start beside the group of another that is alive.
- **It is the row's class.** A bounded row is read against rows of its bound
  alone, and lives under `runs/ooc/`.
- **A pass the kernel kills is a cell of the row**, named by the phase it fell
  after, and the run goes on. Such a row is written under `runs/killed/`.
- **A kill in the `memory` pass is that pass's alone.** The arm's own pass has
  stood by then, so the row is the series' with every cell of it, the kill is
  named (`Row::memory_killed`), and the table of memory says "killed" for the
  arm at that size, whatever its other reps held. With no limit on the row it
  is the machine's kill, and fails the row as any other does.

The roster is the default, the options whose difference is what a read past
the page cache costs (`supdb-nocache`, `supdb-cache256tofit`,
`supdb-noadvice`), the raw form alone (`supdb-nozpages`), LMDB with its
readahead off, which its documentation says may help a store larger than
memory, four of RocksDB (tuned, the same with write buffers sized to the store,
and with LZ4 under blocks of 16 KiB and of 4), and FASTER with and without its
read cache beside `supdb-heldpartinplace`. It runs under 1.25 GiB and under 1 GiB,
each at three and ten million keys. At ten million LMDB's file is at the edge of
fitting under the first, where a few megabytes move its rates by half, and
clearly out of core under the second.

A bound with no room for FASTER's index and six pages of its log leaves its
arm out of the roster, and the row says why (`engines::no_room`).

Where the store is many times its bound, the full rewrite's burst runs at the
merges' pace ([Acceptable losses](#acceptable-losses)).

A killed pass is diagnosed from outside it: `scripts/groupmem.py` samples the
group's memory, `scripts/stallwatch.py` each thread's stack at the limit, and
`SUPDB_BLOCKS_WATCH` prints the engine's mapped blocks at each new peak.

### Runs and resumption

A run writes what it measures to a ledger as it goes, under `runs/inflight/`,
and composes its row from it. `bench run --resume DIR` takes a cut run up from
its last whole rep, with the same binary, class and bound, on the same device
and filesystem. A rep cut between two arms is taken again whole, and its kills
are kept for the row. The floors are taken again at every sitting, and the row
records where each began (`Row::resumptions`), since a resume cannot make two
sittings one host.

One arm's store stands at a time, but for a cold open's copy of it, so a run's
peak on disk is one store and what its engine keeps while it is rewritten,
under a held snapshot above all. A rung whose peak the filesystem cannot hold
is refused before it starts: three times the rung's records, or seven where
the held rewrite runs, and 128 MiB for logs.

### Choosing between two arms

`bench ab` is the instrument for an option; the series is for a commit. It
runs two arms in one process, swaps their order every other rep, pairs them
rep by rep and reports a sign test over the pairs. It also reports what the
engine counts, since a count is exact where a rate is not.

- `--arms supdb,supdb` is its control: every difference it reports is the
  instrument's. A test at one in twenty marks up to one quantity in twenty by
  chance, so a quantity is marked once at p < 0.05 and twice only where Holm's
  step-down holds it for the whole table. A single mark is a place to look
  (`--pairs`), not a result. What a pass records of itself (its operations,
  seconds and commits, the priming, the audit) is printed and marked by
  nothing. A table of a hundred quantities wants 12 pairs before one can be
  marked twice; the default is 16, and a pairing of too few says so.
- `--len` sweeps the scan's length and separates what a scan pays once from
  what it pays an entry.
- `scripts/zram.sh` runs it with the stores on a RAM-backed device, for a
  question whose answer is a count. Its rates mean nothing, and `run` refuses
  such a device, so no row comes from one.

## Acceptable losses

A quantity the design is willing to lose is a price paid for something. Each
is listed with what it buys, and [`EVIDENCE.md`](EVIDENCE.md#the-prices-counted)
has the counts. None is a verdict that the quantity cannot be won: a cell a
comparator wins is an open target in `ROADMAP.md`.

- **Disk bytes.** A segment keeps its key section, ordered index and filter
  beside the records, and past memory the compact form's files stand beside
  the raw ones. That is the price of the reads those structures serve. Every
  row carries the bytes, and the gate shows them and judges them by nothing
  (`gate::judged_by_nothing`).
- **The last sync's commits under one barrier a sync.** Damage among the
  commits of the very last sync before a crash reads as a torn tail, not as
  damage. It buys the durable ordered load a second sync it does not make.
  A store reopened after that crash reads damage among those commits so too,
  under every `SyncPolicy`, until a commit of its own is on the device: the
  page header written with that commit names every commit the open replayed.
- **The durable ordered load's drain.** Supdb's `sync` makes the run's segment
  and ordered index before it answers. It buys the reads after it, which answer
  from a routed segment.
- **The long keys' fence search.** Fences longer than a word are searched
  byte by byte. It buys the short keys' read, which every other form of the
  search slowed.
- **The door's look at a long name.** Once a store has made a file name too
  long for its directory, every call that opens a file compares a length. It
  buys names of any length a key can make.
- **The log's page headers.** Sixteen bytes of every 4 KB of a log file, and
  the instructions to write and step over them. They buy an open that refuses
  a store whose synced commits are damaged, where it would otherwise read
  the damage as a torn tail and drop every commit after it.
- **The checks of a write's length and a scan's limit.** A few instructions an
  operation, for the refusal of a key or value the format cannot hold.
- **The cold point read at ten thousand keys.** Supdb's cold get makes three
  dependent loads where FASTER's makes two: the live table, the partition's
  slot and its record. It buys an open that builds nothing, and one format
  for every reader. At more keys than that it is [an open
  cell](../ROADMAP.md#cells-a-comparator-wins).
- **The cold open's bytes under the key check.** The default reads and checks
  every key section at the open. It buys the reads after it, whose first
  thousand would otherwise each wait on a check. `KeyCheck::AtFirstRead` is
  the store's choice for a restart whose reads are few or late.
- **The replay's length.** The seal threshold grows with the store, and with
  it the log a killed store's open replays. It buys a bound on the bytes
  written a byte stored while the table can grow, which is to a store of about
  9 GiB ([Amplification](../docs/design.md#amplification)).
- **The recovery's syncs.** An open makes durable what it replayed before it
  answers, under every `SyncPolicy`: a buffered arm's open after a kill
  writes out the log its load left unsynced. It buys readers that never read
  a commit a power cut can still take, and an open that can tell damage to a
  synced commit from the log's end.
- **The open after a kill.** An open after a process's death has the device take
  what that process left of its log and reads it back from there, before it
  believes a page of it (`supdb:recover` and `supdb-ingest:recover`, declared in
  `bench/scripts/slower.txt`). It buys an open that never answers as kept a commit
  the device refused. It is to be won back, by the [two
  items](../ROADMAP.md#cells-a-comparator-wins) on the reopening of a store that
  synced nothing and of one that synced.
- **The held log's scan after a lent burst.** The scan straight after a burst
  pays for the block forms the burst did not file. It buys the burst at the
  writer's own rate.
- **The bounded held arm's shuffled load.** `supdb-heldpartinplace` partitions
  at the flush, most of its shuffled load under a bound. It buys the scans a
  smaller bound leaves ([`ARMS.md`](ARMS.md#supdb-under-fasters-guarantee)). In
  memory, where no bound takes those scans, its shuffled load is [an open
  cell](../ROADMAP.md#cells-a-comparator-wins).
- **The bounded full rewrite's pace.** Where the store is many times its
  bound, a writer waits for its merges once the pieces standing cost more
  than one table's share (`Db::pieces_over`). It buys the pass, which the
  bound kills without it.
- **The bursts and the update mix that keep scans ready.** Near scans, a
  commit files its writes into the block cache and builds the blocks they
  fell in (`Options::forms_settle_builds`), and in memory a syncing commit
  waits for the upkeep thread to come close behind
  (`Options::upkeep_pace_syncs_bp`). The scrambled A mix and the update
  bursts run slower for it. It buys the scans after them
  ([measured](../docs/measurements.md#a-syncing-commit-paced-in-core)).
- **The ordered load's builds ahead.** Past half the store's memory budget, a
  load also builds compact form files (`Options::zpages_land_pct`), a tenth to a
  sixth of its time
  ([measured](../docs/measurements.md#builds-ahead-at-the-landings)), and a
  store that then stays in memory has no use for them. It buys the reads
  straight after a load that does outgrow memory.
- **The scrambled E mix past memory.** A writer whose scans rarely return to a
  block keeps no block forms (`Options::scan_forms_off_unreused`), and that mix
  is about a twentieth slower. It buys the scans after bursts
  ([measured](../docs/measurements.md#scan-forms-given-up-where-blocks-are-not-reused)).

## The minimum pass

Every timed pass lasts at least a tenth of a second (`run::MIN_PASS_SECS`). A
shorter one is mostly whatever stall of the host it met, and past a tenth
what separates a cell's reps is the host's speed over the sitting, which no
length of pass takes away.

A pass makes its rung's count of operations, then goes on with the same
operations until it has lasted the minimum. The clock is read only once the
count is made, and then between chunks. Its cell is every operation over the
whole window, and the row records both (`ops`, `secs`).

- Past its count a pass's reads and updates are of keys the store holds, and
  an insert writes again a key the count inserted, so the keys every later
  pass meets are the same whatever the arm's rate. YCSB's workloads insert new
  records throughout, and D and E end their stores. An arm that writes faster
  does write more, as in a run of YCSB bounded by its time.
- A pass that builds a store is made again into a fresh one until the builds
  together have lasted the minimum. Its rate is over every build, and a
  store's own quantities are the last one's.
- A lag point's burst and a cold read are not held to it, because their
  length is their definition. The recoveries' opens are single events.

`bench gate` refuses a row with a pass shorter than the minimum, as it refuses
one with a phase that did nothing. `--min-pass-ms` lowers it for a look that
is not the series'.

`--pass-limit SECS` sets the most a mix may run for, for an arm that would
otherwise take hours. A mix it stops is named in the row (`Row::cut`), and
such a row goes under `limited/` and fails the gate.

## Rows

One file a run: `runs/<scale>/<utc>-<engine-sha7>.json`. It holds what was
read and measured, and nothing derived:

```
utc, sha, rustc, build, scale
machine:
  arch, cpu_model, cpus, mem_total_kb, page_size,
  cache_line, cache_line_detected, l1d, l2, l3,
  kernel, governor, thp, smt_on, pmu_available, aslr_disabled,
  virtualised, filesystem, device, read_ahead_kb, rotational, write_cache,
  mem_limit_bytes
keys, value_size, compress, commits, fresh_process, opened
asked, min_pass_secs, pass_limit_secs, cut, left_out, resumptions
killed, memory_killed, cold_refused, rocksdb_keeps
measurements[]:
  workload, arm, guarantee, size, quantity, unit, samples[]
```

- `size` is the rung in keys; a floor has none, but for `wal-floor-rung`.
  `samples` is each rep's value. The median, its interval and the spread are
  computed when the series is read, so a change of statistic recomputes history.
- `asked` is the ladder and the reps the run was asked for. `bench gate` exits
  4, for no whole measurement, for a row that falls short of them.
- `build` is the flags every engine was compiled with. A resume is held to
  it, to `sha` and to `rustc`, and to the machine's class, device and
  filesystem. `machine` is the first sitting's, and `resumptions` has each
  later one's.
- `machine` is read, not classified. The class, which says what rows are
  comparable, is derived at reading from `arch`, `cpu_model`, `cpus`,
  `mem_total_kb` and `virtualised` (`kvm`, `firecracker` and their like by name,
  `hypervisor` where only its presence is known, or `none`), with the bound and
  the shape of keys and values where they are not the suite's own. No machine is
  the canonical one, and a noisy virtual machine is a class like any other.
- `filesystem` and `device` are what the stores are on. Stores in memory are
  refused, on `tmpfs` or `ramfs` or on a RAM-backed device: a durable commit
  to one is no commit to a disk.
- `commits` is the operations a commit holds, in the loads, each family of
  mixes and the threaded mixes. `fresh_process` is whether each arm's rep had a
  process of its own. A row from before a field existed is read as it was run
  (`src/row.rs`).

Beside each timed phase is `cpu_us_per_op`, the CPU time of every thread of
the process inside the phase, over its operations: what the engine's own
threads spend beside a rate is here and nowhere else. The cold reads and the
rewrite beside reads have none, since the first walk the caches over between
their reads and the second is reads and updates at once. It is no cell. For a
point of `lag` it is the CPU of every thread over the scans made, so where the
store's background work runs inside the pass, as it does with every key of
100,000 rewritten, it moves with how many scans shared that work. A scan's own
cost there is the scanning thread's, which `SUPDB_SCAN_OPS=1` prints
(`lagops`).

The file is written again as each rung finishes, so a run that is cut leaves
the rungs it completed.

Rows are committed like any other change. The `perf-record` jobs of
`main.yml` publish theirs as artifacts, and the next request's first commit
takes them into the series (`scripts/hosted_rows.py`), each read by `bench
gate` first and the figures redrawn (`scripts/figures.sh`). A row that is not
history is named once, with why, in `runs/left-out.txt`.

## Error bars

The interval of a cell is the order statistics' interval of its median: from
the k-th smallest sample to the k-th largest, k the largest whose coverage
reaches 95% (`stats::median_ci`). Under six samples no k does, and the
interval is the range, whose coverage is three quarters at three reps and
fifteen sixteenths at five; seven reps cover sixty-three sixty-fourths. It is
coarse, and cannot see a tenth.

## What holds a change

No verdict that gates a change is read between two separate runs, and no two
timing runs share a machine. Three reads hold a change, and one of them gates
it:

| | compares | when | effect |
|---|---|---|---|
| [the duet](#the-duet) | the engine with the change and without it, at once on one CPU | every push to a request, and in full on `main` | a slower rate fails |
| [the pairing gate](#the-pairing-gate) | two builds alternated on a quiet machine | by hand | a worse cell fails |
| [the series' gate](#the-series-gate) | a row and the last ten of its machine class | as a row is banked | a report of drift |

### The duet

`scripts/check.sh perf` says whether the engine is slower than its base, on a
shared machine; `perf 20m` says it in twenty minutes of measuring. A
neighbour on the same physical core halves a rate for seconds at a time, so
two runs one after the other differ by more than a change does. A duet runs
the two at once. Both builds are held to one CPU, where the kernel alternates
them every few milliseconds; they meet at the start of each pass, and neither
ends it before both have made theirs (`src/duet.rs`). What the host takes from
one it takes from the other, and the ratio of their rates stands. The method
is that of Bulej et al., *Duet Benchmarking* (2020), with one CPU for their
two.

An open and a load are the passes whose two sides run one after the other
(`TURNS`, `scripts/duet.py`), on the same CPU, the base first in one run and
the head in the next, because what they wait for is the device. An open starts
with a wait for its log to be written back, and two that open at one moment ask
one device for it: the side served second waits for both writes, and one build
against itself reads as two shapes, one below level and one above. A load
syncs: beside another it waits out the other's bytes with its own, so the two
end together whichever of them wrote more, and what the head writes more than
the base is in neither's time. The load written as puts (`load-put`) meets its
other side as every other pass does.

By turns, what the host takes from one side it does not take from the other,
and a stall in one of the two stays in that run's ratio. So on a host whose
disk stalls one side alone in more than a tenth of the runs, a loss of a fifth
mostly ends unsettled, which fails nothing. A load by turns finds next to
nothing on a machine whose disk swings from run to run, and on a steady one
seldom a loss under three in a hundred. Neither reads slower for it: one build
against itself is not taken for a loss.

Both leave their meeting alike: once both have come they sleep to one moment
and wake by turns, one first in one round and the other in the next. The side
that came last, were it to go straight on, would start its clock with the rest
of its turn on the CPU and then wait out a whole one of the other's.

The point reads' pass follows the load, and the two stores share one cache: the
side that ended its load last has pushed the other's store out of it, so a
faster load would read as slower reads. So each side first reads as many keys
as the pass does, and four hundred thousand at least, beside the other, and its
count and clock start at the end of those with no second meeting, after which
the side that came last would again have had the cache to itself. What stays of
it is under one in a hundred, on some processors, and still goes against the
cheaper load. A duet's rate of point reads is thus of a store in use: what a
load leaves the first reads after it, it does not see. A row's pass follows its
load at once.

A load, each of its commits and an open last a few turns or less, so where the
two sides meet the clock of each leaves out what its thread waited for the CPU,
able to run, by the kernel's own count (`/proc/thread-self/schedstat`). By the
wall, one part in twenty more of work can read as twice the time. What the
thread waits for the device or for another thread stays in. A pass of two
hundred milliseconds or more has the turns of both in it and is timed by the
wall.

A rate found slower is printed run by run, and `pair.yml` makes named tests
again on machines of their own (`duets`, `machines`): what is one processor's
reads so there, and what is the engine's reads so on each.

- **A test** is an arm, a pass and a size, run alone. A run is one rep of it,
  without the floors.
- **One suite** is over both engines: the head's, or the base's where the
  head's calls what the base's engine lacks. Where neither builds over the
  other's engine `perf` did not run, and exits 2.
- **The order of the functions** is another in every run. An edit moves what
  lies after it in the binary, and three lines that do nothing, in a function
  no scan calls, read as scans three in a hundred slower on one CPU model and
  five on another. So each build is linked in forty orders
  (`scripts/cc-layouts.sh`), and every function starts on a cache line
  (`scripts/duet.toml`), which the shipped build's do not.
  The forty link orders move where a function stands, not what is inside it:
  the distances within one function's code and its frame are the same in every
  order, so a loss that lies there is the same in all of them and is not
  averaged out.
- **Where memory lies** is another in every run too, and on both sides alike. A
  block lies where the ones before it left off, the same in every run of one
  build and elsewhere in the next, which can read slower for that alone. So
  both sides are started by paths of one length, and each gives up a block of
  every heap before it does anything, as long as the run says
  (`duet::scatter`). A block the allocator maps on its own is at one place of
  its page in every run. The buffer a value of more than 256 bytes is copied
  into starts where the run says too (`duet::place_sink`): a copy across the
  end of a page is slower, and so are some distances between the value's place
  in its page and the buffer's. Outside a duet it starts where the rep says,
  the same for every arm. The draw does not reach a value of 256 bytes or less,
  the suite's own among them: its buffer is a fixed one whose place is the
  build's, clear of a page's end in the three builds looked at. To sample a layout as one samples a rate is
  Curtsinger and Berger's, *Stabilizer* (2013).
- **One heap** for every thread of both sides in a pass that opens store after
  store in one process (`ONE_HEAP`, `scripts/duet.py`: `multi`), by
  `MALLOC_ARENA_MAX=1`. glibc gives a new thread a heap that an ended thread
  left, and which one hangs on the order the last store's threads ended in. One
  whose pages went back to the kernel has the seal fault them in again: 140
  faults in one store's seal and 280 in another's, by nothing the store being
  timed does, and 240 in every one's in one heap (`perf record -e page-faults
  -c 1 bench run --scale quick --reps 1 --min-pass-ms 300 --arms supdb --top
  10000 --bottom 10000 --passes multi` at `78a6f2aee`, without the variable and
  with it). A change that has a store's threads end in another order moves how
  often each comes, and read slower for that alone. Every other pass has the
  heaps a user's program has: with one lock for every thread it would be
  another program.
- **The verdict** is read after 8, 12, 18, 27 and 40 runs, by Student's t over
  the runs' log ratios. *Slower* is by two in a hundred at least, at a chance
  of one in a hundred thousand, and has to hold by the runs' signs as well,
  which takes 18 runs. *Not slower* rules out a loss of three in a hundred, at
  one in a hundred. A rate that is neither after 40 runs is printed as not
  settled, with the least loss its runs do rule out and, where they are of two
  shapes or more, how many are of each, and fails nothing.
- **A second sitting** follows a test that reads slower, a minute or more
  later and of runs of its own, and the test fails only if it reads slower
  there too, at one in a thousand. Something on a host now and then favours
  one side for a quarter of a minute, and nothing counted inside such a
  stretch can tell it from a loss. The first sitting goes on until every rate
  of the test is slower, not slower or out of runs, so that one slower by luck
  hides no other.
- **A cell that one side has no value for** in a run, by its row's own word, is
  not measured in that run. One that a build alone lacks run after run ends
  `perf` as a check that did not run.
- **Counts** are judged beside the rates: the bytes a load hands to the files
  and those it leaves there, the bytes an open reads and replays, and those a
  held snapshot keeps on disk. One that grew by a hundredth fails. One that was
  not the same at every run is held to the signs, and is otherwise clear or not
  settled. The log an open replays follows time, since the writer is killed now
  before a seal lands and now after. A clear count says nothing of growth within
  its own spread between runs (`scripts/duet.py chances`).
- **The CPU** each operation took, over every thread of its process, is printed
  beside the rates. The sides share a CPU, so a thread one of them runs beside
  its pass slows both alike, and the ratio of their rates does not see it. A
  load's is judged as a rate is, the ordered, the shuffled and the one of puts
  (`LOADS_CPU`). Any other's fails nothing, but under `duet.py run
  --judge-cpu`. A load's counts the thread that loads and every helper alike,
  for as long as the load is timed. Work a load leaves running when its clock
  stops is in no load's CPU. A load that hands work to a helper and ends sooner
  reads slower here where the two together took more, whatever its rate says.
  Where that is meant it is declared as any loss is, its rate
  `load cpu_us_per_op`, its loss as `perf` printed it (4% more CPU is -3.8%),
  and its reason the time it bought.
- **Times** are judged by the same rule, less being better, and printed as the
  rate they make, so twice the time is -50%: the open of a store a run left
  (`recover open_ms`) and a load's `commit_p99_us`. One run says less of either
  than of a rate, so the loss to rule out is ten in a hundred of an open and
  twenty-five of a tail (`TIMES`, `scripts/duet.py`).
- **The passes** are the suite's (`Passes::NAMES`), each timed, or left out by
  name with its reason.
- **The order** is the tests that failed on GitHub most recently, then a list of
  those that failed most before that record began (`scripts/duet-seed.txt`),
  then the rest, the smallest stores first. The clock ends a length of `perf`,
  and the test it cuts has no verdict. The first test is carried to its end
  whatever the clock says, and a later one is begun or gone on with only where
  its next look can come before the clock ends. A test that ends unsettled is
  printed with the loss it does not rule out and the one it does, a count with
  the first alone. Only a run in which no test came to its end has judged
  nothing, and exits 2; the last line counts the tests that settled, that ended
  unsettled and that the clock cut. `main` runs them all, a twelfth on each of
  twelve machines (`PERF_SHARD`).
- **A loss that is meant** is a line of `scripts/slower.txt`, in the change
  that makes it: the test, the rate, the loss, and what it buys. The rate is
  judged as if the base were that much slower, so a change that loses more
  than it declared still fails. The line is spent once the base has it.
- **What it cannot see**: threads that contend across cores, since they share
  one; which heap a new thread is given where a process opens store after
  store, about a tenth of a millisecond a store; the rate of readers beside a
  writer, which on one CPU is the kernel's
  division of it, and the tails there; a cold read, a cold open and the first
  read after an open, which are the device's answer; the tail of a read; a
  burst of updates too short to share; a write made by a call of its own
  (`Db::put`, `Db::append`), since the suite writes in batches; YCSB's own
  workloads, whose every write is a sync of the one device; and the
  comparators. The `cost` group's `work` probe counts the writes made one a
  call, on `main`.

A rate that reads slower on code that did not move is deleted.

### The pairing gate

`scripts/check.sh pair` (`scripts/pair-gate.sh`) holds a change to its base
on a quiet machine, for the arms, passes, rungs and bound a person names.
Two binaries alternate a process at a time, in two sittings with the order
flipped (`scripts/alternate.py`). The rounds are fixed before the first and
read once.

A cell is an arm, a quantity and a rung. Its ratio is the head's over the
base's, a round at a time, in the direction the quantity is good. Its
interval is the signed-rank interval of the centre of the rounds' log ratios
over both sittings, at 1 - 0.05/m for m engine cells, so two builds that
differ in nothing are called worse in some cell at most one time in twenty.
That level assumes that the rounds are independent, and that going first does
the same to a build in either order.

- **Worse**, and the change fails: the interval lies wholly below one, and
  every sitting's median leans below one too.
- **Within a tenth**: the interval lies above 0.9.
- **Unresolved**: anything else, printed with its half-width, the smallest
  loss the rounds could have seen there.

Every rate and every time is printed, the worst median first; the bytes are
printed and judged by nothing. A pass claims that the rounds
saw no loss, and a tenth only of the cells counted within one. A pairing in
which not one engine cell was held within a tenth judged nothing, and fails
as a check that did not run. So does a sitting that did not run, a row that
holds a phase that did nothing, and a build paired with itself.

**One suite is in both builds**, so they differ in the engine alone
(`one_suite`, `scripts/pair-gate.sh`): two suites over one engine read the
shuffled load up to thirteen in a hundred slower. It is the head's committed
`bench/` or, where that does not compile over the base's engine, the base's. The
comparators are then the control: an engine cell whose interval is below one,
but no lower than the lowest median of the comparators in its pass, is printed
as *leaned* and judged neither way. Where each suite compiles over its own
engine alone, each build keeps its own, the read says so, and the ordered load
of the arm that runs straight after a comparator that moved is withheld at that
rung ([the counts](EVIDENCE.md#the-arm-after-a-redefined-comparator)). A duet,
which has no comparator, does not run then.

**Its red input runs first**: a build that reports its engine arms a tenth
slower has to read worse (feature `liar`), and the head against itself has to
pass.

### The series' gate

`bench gate ROW` reads each cell against the last ten rows of its class and
scale that hold its arm at its size, since a run may be taken in parts. A
cell **regresses** if its interval lies wholly on the worse side of every one
of theirs. One better than all of them is flagged: it is a win or a broken
measurement, and a person should know which. It sees large drift and not a
tenth ([what it can see](EVIDENCE.md#what-the-series-gate-can-see)).

A row is history to another only where the passes of both were held to the
same [minimum](#the-minimum-pass), or of neither to one: a longer pass writes
more, and every pass after it on that store reads what it wrote. And only where
a sync did the same in both, by the options of the mount the stores were on: on
one with `nobarrier` it has the device flush nothing, and each synced commit
costs less. A row that lists no options is read with those. A cell the row lacks
is looked for in the class's last ten, whatever they were. A cell with fewer
than ten rows behind it that are its history has no band. A row none
of whose engine cells has a band is *not judged*, and `bench gate` says how many
more it wants and exits 3, as it does where a control withheld an engine cell's verdict. A row with a pass
killed under its bound fails whatever its cells read, but for a kill in the
`memory` pass, which is named and fails nothing. So does a row that holds fewer
sizes than its run was asked for, or an arm of it with fewer reps at a size,
where no kill says why (`Row::falls_short`), one that lacks the arm that stands
for RocksDB (`cells::rocksdb_missing`), and one that lacks an engine cell all
ten hold, unless the change that takes it away names it in `gate::TAKEN_AWAY`.
With `--cut`, for a row that is some of a run's sizes or arms by plan
(`scripts/final_rows.py`), the cells of a size and an arm it holds nothing of
are not looked for, RocksDB's among them, and the pass limit named beside it
with `--pass-limit` fails nothing. A memory cell is not missed where a kill of
that arm's `memory` pass left none of them at the rung, nor one of the page
cache where the row reads it of no arm. A row that is no whole measurement, by a
cell or a RocksDB it lacks, fewer sizes or reps than asked for, an empty or a
short pass, or cold reads refused in every round, exits 4, and any other failure
1.

**The machine is judged first**, since a class does not pin the host a guest
lands on. Three controls withhold a verdict, and none fails a row:

- **The comparators.** They run in the same process over the same data, and no
  engine change reaches their code. Where one is below its own window, an
  engine cell of that workload and quantity has no verdict.
- **The floors.** Where a floor's median is below every prior median, no
  quantity that moves with the machine has a verdict. A seek floor above its
  window withholds as well, since then the host serves the device's reads
  from a cache the guest cannot see.
- **The comparators' share.** The engine's cells have a verdict only where
  more of them are worse, as a share, than of the comparators'
  (`gate::Share`).

The disk bytes of a load and of the rewrite beside reads are shown and judged by
nothing ([Acceptable losses](#acceptable-losses)); those a held snapshot keeps
are judged as any cell is.

## Figures

A figure states one thing, and the thing is its title: a sentence, not a
label. *Point reads stay ahead of LMDB until the store leaves memory*, not
*Read throughput vs. keys*. The form is a curve an arm over the ladder, never
a bar chart of one size, which would hide the knee.

- x is the store's size in keys, on a log scale, with ticks at the rungs. y is
  the quantity, linear from zero unless its range forces a log scale.
- One curve an arm, and one colour an engine in every figure: Supdb blue, LMDB
  orange, RocksDB green and FASTER magenta, an engine's arms told apart by dash,
  each curve labelled at its right end. The first three colours stand apart to a
  colour-blind reader, and FASTER's curve is told by its dash and its label.
  There is no legend. The [overview](#the-committed-figures) is drawn otherwise:
  panels under one key, with gridlines, no label at a curve and no title over
  them all.
- The interval is a light band behind the curve. Rules mark where the store
  crosses the machine's memory, and a floor where one applies. Two axes and
  nothing else: no frame, gridlines, fill or shadow.
- The title gives supdb's factor against each comparator at the top rung,
  whichever way it falls. The two lines under it give the context, the machine
  class, the engine's commit, the date and the reps.

The rules are Doumont's: maximise the signal-to-noise ratio, put the message
where the eye lands first, and remove what the reader would not miss.

### Cells

A cell is a workload's quantity at a rung within a guarantee, and its verdict
against a comparator is read over its rounds. A round is one rep of
each arm, and its factor is the engine's sample over the
comparator's in the direction the quantity is good.

- **Won**: ahead by more than 5% on average, by the geometric mean of the
  rounds' factors, and behind by more than 5% in no round.
- **Mixed win**: ahead by more than 5% on average, with a round behind by more
  than 5%.
- **Lost** and **mixed loss** mirror these.
- **Level**: otherwise. The bytes a held snapshot keeps are read as a
  twentieth of a byte stored where they are fewer, the measure's own slack
  (`kept_disk_bytes_per_byte`; a hundredth in the rows from before it,
  `held_disk_bytes_per_byte`), so a cell where both keep next to
  nothing is level.
- **Unpaired**: the two arms' samples are not of the same rounds, as after a
  refused cold cell. It has no verdict.

A cell of a rate offered that one arm alone held is that arm's, and has no
ratio, since the two were not measured beside the same writes: it is counted,
and is in no mean, no range and no figure of how far a cell moves.

`bench cells` lists and counts them, and the figures' titles are worded by them,
from one function (`cells::standing`). The rule takes no account of chance:
three, five or seven rounds that agree by a little over 5% are a win. How often
it calls one of two arms that do the same work the better is counted in [the
suite's README](README.md#what-the-readme-counts).

The cells are the times, rates and latencies alike, and three amplifications
(`cells::diagnostic`): every byte the device reads an operation, on every
thread; the device's bytes written a byte stored over a load; and the bytes on
disk a byte stored, at rest and under a held snapshot. The device's bytes a
byte updated by `beside-rewrite` are one too. Read amplification
under one byte an operation is read as one byte, so a cell in which both arms
read next to nothing is level. Any other quantity is a diagnostic: recorded,
drawn, and in no count. In a row that holds the offered rates, so are the times
of `beside-rewrite`, beside which each engine makes its own number of updates.

The counts, and the shares `bench cells` prints, are against the arms that stand
for their engine (`cells::stands_for_engine`). An arm that prices one setting of
a comparator, as `rocksdb-tuned-smallbuffers` does, has a line of its own there
and is in no count. RocksDB is stood for in memory by the arm that keeps its
memtable after a load, since nothing asks RocksDB to flush it, and by
`rocksdb-tuned`, which flushes it from `7e479bd4b` on, under a memory limit and
in the rows of a build without the first, as a row says of its own
(`cells::rocksdb_in`). The other of the two is run beside it, and `bench readme`
prints how many cells more would be lost if the better of them
stood in each. A row without the arm that stands for a guarantee is named and is
in no count against RocksDB of that guarantee, and a page is not written from it.

**The first version** is read by the same rule from one row that holds its
arms beside today's (`cells::FIRST`, `runs/first-version`), taken under a
limit of five seconds on a mix, so it is no row of the series. The shares each
won are over the cells the first version ran, and `bench cells` prints how many
it could not.

**The default against itself with a choice fixed** is `bench cells --fixed
ROW...`: `supdb` against each arm that fixes one (`cells::FIXED`), by the same
rule, with the times it loses by more than a tenth. It then reads the default
against the best fixed layout of each cell, the best picked for each round by
the other rounds, so that equal arms read 1.00x (`cells::best_fixed`): the time
it takes over the best's, at the median and the 90th percentile. It is a strict
bar still, since no one arm is the best of every cell. An arm that fixes no
layout is counted and is in no best. `bench cells --encrypted ROW` reads a row
of the encrypted roster, each store under a cipher against the encrypted
comparators and its own plain twin. `bench cells --beside ROW MINE` sets one
row beside another machine's (`band`): by kind of measure, how many cells both
hold, how many are ahead on one and behind on the other, how many have another
verdict, and the ratio by which their factors moved.

**The README's results** are written by `bench readme --write` from the rows it
names. `bench readme`, in the `figures` group, refuses a passage that is not
what those rows count, and a figure or a comparator's name there that no
passage holds. How the rows were run, how a cell is read and what chance decides
are passages of [What the README counts](README.md#what-the-readme-counts), and
every kind of cell lost is in [What Supdb loses](README.md#what-supdb-loses),
held the same way. So is [Checking a
claim](README.md#checking-a-claim): a line for each passage of the README, with
its rows and what another machine should give, a line for each row, with the
command that takes it again, and how far a cell moved between machines that
measured one commit. A passage with no line is refused, and so is a percentage,
a factor or a time in milliseconds anywhere in the README outside every passage.

### The committed figures

The figures the documents embed are committed under `docs/figures/`, and no
other. `bench figures --runs runs --out DIR --scale SCALE` draws the rest, a
directory a class; `latest/` is a copy of the newest. The `figures` group
(`scripts/figures.sh --check`) draws the committed ones again and fails where
one differs from its rows. The commit that banks a row redraws them.

The overview is the durable engines over the ladder, a panel a workload, from
the newest full row that holds every rung for each of them, so it is of one
machine. Each round is of one sitting; a run that was taken up again has its
rounds from more than one, and the caption says of how many. A size measured
in a row of its own is not in it. Its
mixes are YCSB's own workloads (`ycsb1-*`) where the row holds them whole, and
otherwise the mixes drawn as YCSB draws (`mix100s-*`). Its second line says
what a commit holds:

![Supdb, LMDB and RocksDB over the ladder, every commit durable](../docs/figures/full/latest/full-overview.svg)

The same panels over random ids, from the newest such row of theirs, drawn
into `latest-ids/`:

![Supdb, LMDB and RocksDB over the ladder of random ids, every commit durable](../docs/figures/full/latest-ids/full-overview.svg)

One figure is drawn across rows: a bounded point read against the store's
records over its bound (`figures::render_ratios`), from the rows of one class of
machine, one shape of keys and values and one commit, which its caption names,
with the sittings of a row that was taken up again. A line joins the sizes of
one row and never two rows, which may be of two machines of the class, so marks
with no line between them are compared within a row alone. Where two rows hold a
size, the newer's is drawn. The store is at 0.26 to 1.08 times its bound here,
and no row of values that do not compress is banked:

![Point reads against the store's ratio to its bound](../docs/figures/ooc/latest/ooc-read-reads_per_s-by-ratio.svg)
