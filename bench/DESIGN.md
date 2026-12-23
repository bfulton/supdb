# How the suite measures

One question: how fast is supdb against what people would use instead, on the
workloads that matter, on the machines people actually run, and is that getting
better or worse.

The suite is a time series of measurements. There are no claims, no expected
states, and no thresholds anyone typed. A run appends a row; a regression is a
row outside the error bars its neighbours drew.

The suite measures supdb against [LMDB](https://github.com/LMDB/lmdb),
[RocksDB](https://github.com/facebook/rocksdb) and
[FASTER](https://www.microsoft.com/en-us/research/project/faster/) on
ordered and shuffled loads, point reads, ordered scans,
[YCSB](https://github.com/brianfrankcooper/YCSB)'s core workloads, and mixes
in their proportions that commit a hundred writes at a time, over a
ladder of store sizes in memory and under a memory bound set on each pass's
process, and against floors that read the host with no engine in the way.
Every comparison is matched in what it guarantees, durable against durable
and buffered against buffered. A run writes one row of raw samples. `bench
figures` draws every figure from the committed rows. `bench gate` reads a
row against the last rows of its machine class. A change is held by `sh
scripts/check.sh perf`, which runs the engine at the change against the
engine at its base ([The pairing gate](#the-pairing-gate)).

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

A row's class is the runner's CPU model, and the hosted runners rotate
between several, so the series reads a row against its class once ten rows
of it are committed ([Machines](#machines)).

## Workloads

Each workload yields one or more quantities, and each runs at every rung of
a ladder of store sizes. Rates are operations a second. Every value is 100
bytes unless a row says otherwise.

| workload | shape | quantities |
|---|---|---|
| `load` | n keys in key order, a commit a batch under the arm's guarantee | ops/s; p99 of a commit; device bytes written and bytes on disk, each per byte stored |
| `load-shuffled` | the same keys in shuffled order | ops/s; p99 of a commit; device bytes per byte stored |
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
| `scan-lag` | a burst of updates until 0, 1, 10 and 100% of the keys have been written again, none twice, then scans at each, with no sync between | entries/s of each point's scans; updates/s of its burst |
| `snapshot-hold` | every key updated with nothing held, then again under a held snapshot | what the snapshot kept: bytes on disk and anonymous bytes, per byte stored |
| `recover`, `recover-shuffled` | a store whose writer was killed, opened again ([Recovery](#recovery)) | open ms; first read µs; batches lost; a cold open's ms and bytes read |
| `beside-rewrite` | one thread reads while the writer updates every key once, in a random order (`beside` among the passes) | reads/s; updates/s; p50, p99 and p99.9 of a read; p99 and p99.9 of a commit; device bytes per byte updated |
| `beside-10k`, `beside-30k`, `beside-100k` | the same reads while the writer is offered that many updates a second (`beside-paced` among the passes) | reads/s; p50, p99 and p99.9 of a read; p99 of a commit from when it was due, at 100,000 |
| `multi` | keys of eight values: appended a value a round, then read whole, and read again with each read timed (`multi-latency`) | values/s; keys/s; p99 of a key's read |
| `memory` | an ordered load, point reads, scans and mix A in a process of their own ([Memory](#memory)) | peak anonymous bytes and page cache at each |
| `heldout` | random ids, one to sixteen values a key, 8 bytes to 4 KiB a value; in a release's row alone | the same |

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
  db_bench's keys. A store's keys are a dense run of numbers.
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
cannot where they are ids, so every figure of numbered keys has its figure
of ids beside it (`latest/` and `latest-ids/`), drawn wherever a row of ids
is banked at the scale.

A row of another value length is a series of its own too (`--value-size
1024`). At 100 bytes every supdb value lies inline in its index record
(`Options::inline_bytes` is 256); at 1,024 every one is in a value block.
Such a row asks whether the engines' order holds for larger values. It is
`bench run --scale full --top 1000000 --value-size 1024`: it stops at a
million keys, a gigabyte of values, for the hours a larger store would take.
FASTER is not in it, since its binding takes values of 100 bytes alone.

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
RocksDB flushes and waits out the compactions its flushes queued, LMDB has
none and FASTER takes a checkpoint. What an engine still runs then is
recorded in the row's audit and not waited for, for every engine alike
(`Engine::background`).

Supdb's loads give their keys to `append`, in either order. LMDB's ordered
load uses `MDB_APPEND`, its call for keys that come in order, and every other
load puts. RocksDB's call for sorted keys, an `SstFileWriter`'s file ingested,
puts nothing in the store until a finished file is ingested, and the load
commits every thousand records, so RocksDB loads by its write batches.
`load-put` makes the ordered load by `put` on every engine.

Two byte quantities are read when the guarantee is met.

- **Device bytes per byte stored** is a flow, the write amplification: what
  the device wrote across the load, from the device's own counter
  (`env::DeviceWrites`). The filesystem is synced before the first batch and
  after the last, outside the clock, so the window holds this load's writes
  and nothing else's. For the shuffled load the window closes once the
  merges in flight have ended, so an engine that answers before its merges
  is charged for them. Where the store has no such device the quantity is
  omitted, never taken from another counter: the process's own
  `write_bytes` counts pages dirtied, which is not what the device wrote.
- **Bytes on disk per byte stored** is a state: every file under the store's
  directory, in allocated blocks. RocksDB's includes what it allocated ahead
  ([`ARMS.md`](ARMS.md)).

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

### Answers

Every measured read and scan, on one thread or several, is held to what the
store holds. The pass sums the bytes it was handed and compares them once its
clock has stopped (`answered`), and a pass that differs fails the run: an
engine that ended its scans early or missed a key would post a higher rate
for it.

`threads` runs on a store loaded fresh for it, each thread's updates
committed a hundred at a time. Its two mixes are among the four of FASTER's
own benchmark, which takes no checkpoint between its load and its run where this
store is synced first, so an in-core row runs it for the arms of FASTER's
guarantee, and `--passes mixes-threaded` for every arm. Every other workload
writes from one thread, so no counted write against RocksDB or LMDB is one of
several threads', which RocksDB's group commit is for. A read-modify-write
is atomic where the engine has one, as supdb and FASTER have (`Reader::rmw`,
`Rmw`); elsewhere it is a get and a put.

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

A mix named alone, as *mix A* or *the scrambled A*, is of the second family.
*Mix A with adjacent hot keys*, or *the plain A*, is of the first.

Before each family the store is read through by the arm's own reads, outside
the clock (`run::rewarm`). FASTER has no ordered scan, so its first mix would
follow its point reads where every other arm's follows threaded scans that
have pushed the store's index out of the last-level cache. The step brings
every arm to the state the arm with no scans already begins in, and
[`EVIDENCE.md`](EVIDENCE.md) has what it moves.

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

`read-absent` reads keys the store does not hold (`absent.rs`). The store has
gaps: it holds every other key of the middle of a range. Half the draws fall
in a gap, a quarter below the first key and a quarter above the last. The
second half can be answered from an engine's bounds, and the first only by
what the engine keeps for the purpose or by a search.

Each engine has what it ships for it, as its arm has in every pass: RocksDB a
Bloom filter of ten bits a key in each table; supdb the same on each level-0
piece, and in its partitions, which have none, the eight bits of a key's hash
in each slot of their index; FASTER the hash bits its index keeps. LMDB ships nothing and searches its
tree. The one-thread cell reads through a handle as the threaded ones do. A
read that finds a value fails the pass.

### Memory

`memory` is an arm and a rep in a process of its own, on a store of its own
(`memory.rs`): the ordered load and its sync, the point reads, the scans, and
mix A of the second family. At the end of each it records two quantities.

- `anon_peak_bytes_*`: the most anonymous memory (`RssAnon`) the process held
  across the phase, sampled every five milliseconds. The harness's own few
  megabytes are in it, alike for every arm.
- `cache_bytes_*`: the page cache charged to the process's group, from its
  `memory.stat`, as the phase ends, and at its most across the mix.

An engine that maps its files is answered for by the second, and one that
reads them into a cache of its own by the first, so they are read together.
In memory the group's limit is the machine's memory. A host that lets the run
make no group has no cell of the page cache. Both are recorded beside the
bytes on disk, and neither is a cell or judged by the gate.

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

- The engine's background work is joined after each batch of a rewrite: a
  snapshot keeps what each merge beside it replaced, and one merge more or
  fewer is another figure.
- One entry is scanned before the process's memory is read. Supdb keeps the
  tables a rewrite replaced until its upkeep looks at them, which a scan
  brings, so the figure is of a store that is scanned as well as written.
- Pages of its file an engine may write again are not counted as its store's.
  LMDB takes a rewrite's pages from its free list, and its file can keep its
  length while the snapshot keeps the whole store it replaced.

Where the last two rewrites with nothing held differ, or the held one added
less than they did, the quantity is left out and the row says why
(`left_out`).

`beside-rewrite` reads the last commit at every read. Both of its loops are
closed: a stall shows as the one operation it held up, not as the queue an
open system would have formed behind it. A rewrite that ends inside the
minimum pass goes through the keys again. The row records whether the engine
rewrote itself inside the window (`rewrites`).

The writer of `beside-rewrite` goes as fast as its engine lets it, so the
times of each arm are taken beside a different number of updates: they are
diagnostics, as are the bytes read an operation, and the device's bytes an
update are the pass's cell. A row
without the offered rates below is counted by the times too.

The reads are compared where every arm reads beside the same updates:
`beside-10k`, `beside-30k` and `beside-100k` offer the writer that many a
second, a batch of a thousand at a time, each due at its own moment. A
commit is timed from when it was due, so a stall is in the time of every
commit it kept waiting. Each begins once the store owes no merges, and lasts
half a second, the last a whole one, on a store read through since the
merges ended. The reader stays a closed loop: a stall is one slow read of it,
so its tails are of the reads it made and not of reads arriving at a rate. At
these rates the tuned RocksDB fills no write buffer, so its reads are beside
commits alone; Supdb and the RocksDB arms of small buffers seal, flush and
merge beside the reads, and the row's `rewrites` says how often. An arm that takes under 95%
of the rate in any rep has not held it, and is named in the row with what it
took (`left_out`), with no read, tail or byte read of that rate in the row. The
cell goes to the arm that held the rate where the
other did not, and where neither did there is none.

A tail is drawn only over enough samples in every rep, a hundred for a p99
and a thousand for a p99.9: of the offered rates only `beside-100k` makes a
hundred commits, and none a thousand. The row records the count of each.

### Recovery

The writer is a process of its own, killed with SIGKILL where its last batch
was acknowledged and one more is staged. That is a process's death and not a
machine's: what it handed the kernel is there, synced or not. The store is
then opened under the arm's own options. It is timed after both loads,
because they leave different things: the ordered load a run's file to walk,
the shuffled load a log to replay. RocksDB replays its log, and LMDB's file
is consistent at every commit.

Outside the clock the opened store is held to what was acknowledged. The
batches it holds are a prefix of those acknowledged, each whole, every key of
it with the bytes written for it (under a memory bound its first and its last
key), and no key of the staged batch is there; anything else fails the run. A durable arm
holds every batch. A buffered arm's loss is a quantity
(`unrecovered_batches`).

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
| `wal-floor-rung` | the rung's own records the same way over a file already as long, once a rep of each rung: the figures' reference, which the gate shows and does not judge the host by |
| `scan-floor` | a sequential walk of a mapped file the top rung's size, 4 GiB at most |
| `chase-floor` | dependent loads round one cycle through every line of a 64 MiB buffer (a banked row's `mem-floor` went round 26 MiB of it) |
| `page-floor` | the first touch of each page of a fresh anonymous mapping |
| `seek-floor`, `seek-floor-again` | bounded rows alone: single-page reads at random offsets of the scan floor's file, dropped from the cache first |

A fresh page's price moves within a row, with what was freed before and how
long ago, so `page-floor` is taken after every rep of every rung and its pages
are held to the row's end. For the same reason the runner touches and frees
512 bytes a key, between 16 and 512 MB, before every store opens: each load
then meets a pool larger than its footprint, whichever arm ran before it.

### Under a bound

A bounded row (`ooc`) carries counts beside every timed phase, each per
operation: `read_bytes_per_op` and `majfaults_per_op` of the operating
threads, `bg_read_bytes_per_op` of everything else in the process, and
`refaults_per_op`, the file pages reclaimed under the bound and read back.
`read_us_per_io` is the device's time for one read. None is a sum of any two,
so the engine's reads, the kernel's readahead and a comparator's compaction
can be told apart. An operation of `beside-rewrite` is a read or an update,
and its reader and its writer are both operating threads. They are costs, and move with the machine.

Its read passes run a divided count of operations, never under a thousand.
The divisor is ten times the store's size over the bound, the same for every
arm of a rung and recorded in the row (`Plan::at_rung`, `ops_div`). Loads and
bursts are whole, and `beside-rewrite` updates the divided count of keys, a
thousand commits at least. A divided pass is a different pass in three ways, and a
bounded row is read with them in mind:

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
minute. `bench long` runs one workload for ten minutes and records every
second of it (`long.rs`, `line.rs`). Its rows are its own, under `runs/long/`:
no gate judges them, and they are in no count of cells.

| workload | shape |
|---|---|
| `mix100s-A`, `mix100s-E` | the suite's mixes, a hundred writes a commit |
| `updates-uniform` | uniform updates of the loaded store, the suite's batch a commit |
| `ycsb1-A` | mix A with a commit a write |
| `moves` | a store whose best layout changes under it |

A second is its operations, its slowest call, and the p99 of its reads and of
its commits. A call that spans seconds is counted in the second it ended in,
so a stall is seconds with nothing in them. A second is of the run's own
clock, from its first operation, and the last part of one is dropped. Every
commit is timed and one read in sixteen (`line::READS`), alike for every arm,
so the slowest read of a second is the slowest of those. The clock's price is
why: beside one read timed in 1,024, every read timed added 85 to 260 ns to
Supdb's point reads of a store in memory, 13 to 78 in a hundred, and at most
115 ns to LMDB's; one in sixteen was inside the spread of three runs for both
(`bench long --workloads moves --arms supdb,lmdb --size 1000000 --secs 2
--runs 1 --every N` at `088aedda`, N of 1, 16 and 1,024). A run is said
by its mean rate, its median second and its worst, the share of its seconds
under half the mean, the longest run of them with nothing done, and the
device's bytes. The share is of the mean and not of the median, since an
engine that stalls for more than half its seconds has a median of nothing.

A run is refused where its engine was not asked for what the workload's name
says: the kinds of operation in their shares, the records of a commit, and an
end by the clock (`long::did_its_work`). A phase of `moves` is held to its
kinds, to the whole of its writes, to no commit handed over before its time,
and to its length (`moves::did`).

What an engine owes at the end is measured one way: the bytes the device took
from the stop until the engine has nothing left to do by its own rules, and
the time that took. For supdb that is its `sync` and `settle`, for RocksDB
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
clock of the process that started it, and the figure says so.

A sitting stops anywhere and is taken up by `--row ROW`, which runs what the
row lacks of `--runs`. A workload is taken whole on one machine, and the
workloads can be shared out, a row each (`--workloads`): a row takes no run of
another machine's class.

A tenth of the way in, a run whose store has grown at a rate the disk has no
room for stops and says how much it would need.

Beside each second are the engine's own counts, as marks:

| mark | supdb | RocksDB |
|---|---|---|
| flush | seals joined (`Db::seal_waits`) | the `Comp(cnt)` of level 0 in `cfstats` |
| merge | merges joined (`Db::seal_waits`) | the `Comp(cnt)` of the levels below |
| stall | the writer's waits on a seal and on frozen bytes | the stall micros of `dbstats` |
| layout switch | the controller's installs and exits (`Db::zpage_counts`) | none |

LMDB and FASTER start no work in the background, so they have no mark.

Each run is a process of its own, in a group of its own where it is under a
limit. The runs are drawn apart and never averaged, each with its own marks,
and the figure says how many a line stands on. The limited sitting is at a quarter of the store's
records. FASTER is in none at ten million keys: with no index at all, its two
overflow pages and its smallest log take more than the limit. An arm
that cannot run a workload is named in the row and has an empty panel in the
figure, each with why.

`moves` prices the choice of layout. One store grows past the limit, turns
from point reads to scans and back, and shrinks by deletes, in phases kept to
the clock, so that every arm's store holds the same keys at the same second.
It runs under the default and under each layout held from the start
([`ARMS.md`](ARMS.md)). A held layout's sum is the time it would need for the
operations the default made in each phase, over the time the default took:
under one it was the better choice in advance, and over one the worse. The
default is ahead in a run where every held layout's sum is over one or its run
was killed, and the figure counts such runs, of those every held layout has a
run beside. A phase begins where the arm has
finished its writes, inside a second as a rule, so its rate is of its own
operations over its own time.

What each phase is expected to favour, written before its first run under a
limit was read:

| phase | expected | because |
|---|---|---|
| `small-reads` | the stride form | the fifth fits in memory in every form, and the stride form finds a value by arithmetic with the fewest bytes touched |
| `grow` | the raw form | it builds nothing beside the segments the inserts already write |
| `reads`, `reads-again` | a compact form | the store is past the limit, a read is a fault or it is not, and the smallest form keeps the most of it resident |
| `scans` | the compact form | a page read from the device holds the most entries |
| `shrink` | the raw form | as `grow`, the deletes being writes |
| `small-again` | the stride form | as `small-reads`, once the deleted keys are merged away |

`bench long --show ROW --figures DIR` prints a row's tables and draws its
figures.

## Arms

An arm is a shipping supdb configuration or the comparator a user would
otherwise pick, and every comparison is of one guarantee.

| guarantee | a commit survives | the engine's arm |
|---|---|---|
| durable per batch | a machine's crash | `supdb`, the default |
| buffered | its process's death | `supdb-nosync` |
| in memory | nothing until a checkpoint | `supdb-heldnoframes`; `supdb-heldpart` under a limit |

[`ARMS.md`](ARMS.md#the-rosters) names every arm of the rosters. It has each
arm's configuration, the reason or the measurement behind each setting, what
each engine verifies, and the arms that exist for pairings alone.

**A group is matched on its features.** Each arm reports what it promises
from the options it was opened with (`Features`): durability, checksums,
ordered scans, reopening. A run refuses a group whose arms differ on any
axis, but for the differences written down by arm and by axis
(`engines::ALLOWED_GAPS`): FASTER has no ordered scan, and its arm does not
reopen a store. Such an arm has no
cell in those workloads. Block checksums are matched downward, since LMDB has
none: every arm that can leave them off at a read does.

**A comparator runs one stated configuration**, the same in both groups but
for the sync and what a sync decides. LMDB runs as it opens, writing through
its map where commits are not synced, and loads in order with `MDB_APPEND`.
RocksDB runs at its defaults except where its own tuning guide, or a pairing
in the suite's shape, says it does better. Where one setting serves its
loads and another its reads, as its write buffers' size does, an arm beside
it in the row runs the other. FASTER runs at its own benchmark's index and a
log of four times the records, more than its benchmark's 2.9, and under a
bound its index, its overflow and its log divide it, with an arm beside it
that gives a third of the log's memory to its read cache. Every engine is asked
one operation at a time on each thread, so FASTER's asynchronous reads of the
device are waited for one by one. `faster`'s read cache and log compaction
are off, as it ships them, and F2 is not run.
`rocksdb-plain` is RocksDB's own form for a store that is all in memory,
PlainTable files. `lmdb` alone stands for LMDB there.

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
RocksDB is given every platform macro its own build would define. Each row
records the flags, and a build the file did not reach refuses to run.

**The comparators' cells are held to their own tools** by a workflow run by
hand (`comparators.yml`), where a change moves a comparator's version, its
options or its build flags: db_bench, built from the source the suite links
and run with the options the tuned arm's own code prints (`bench
db-bench-flags`) and told to flush after its load as the arm's `sync` does,
and a C program against the same LMDB, over the quick
ladder. The suite's cell must be at least 0.7 times the tool's on the load,
the point reads and the scans at every rung, or the job fails. The two are
run once, one after the other, so a quantity is believed under the margin
where it is under in run after run.

**All arms run in one sitting, a rep at a time,** so a machine that drifts
drifts across all of them: seven reps in one process in memory, and three
under a bound, where each arm's rep is a process of its own in a group of its
own. Each rep takes the arms in an order of its own
(`run::rep_order`), since what a pass leaves is a variable of the pass after
it. Every shipping option is an arm because a user can choose it, and no two
arms open the store alike.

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
the memory line. The banked full rows are stopped at three million keys, in
memory. A rung's time grows faster than its keys, and by a
different factor for each engine, so a run is sized from the arm slowest at
the rung wanted. A release's row is `bench run --scale full --release`, on a
quiet machine at the commit tagged.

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
  the page cache first to make that room.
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
memory, RocksDB tuned, with write buffers sized to the store, and with LZ4
under blocks of 16 and 4 KiB, and FASTER with and without its read cache
beside `supdb-heldpart`. It runs under 1.25 GiB at three and ten
million keys, and under 1 GiB at ten million: under the first LMDB's file at
ten million keys is at the edge of fitting, where a few megabytes move its
rates by half, and under the second it is clearly out of core.

A bound with no room for FASTER's index and six pages of its log leaves its
arm out of the roster, and the row says why (`engines::no_room`).

Where the store is many times its bound, the full rewrite's burst runs at the
merges' pace ([Acceptable losses](#acceptable-losses)).

A killed pass is diagnosed from outside it: `scripts/groupmem.py` samples the
group's memory, `scripts/stallwatch.py` each thread's stack at the limit, and
`SUPDB_BLOCKS_WATCH` prints the engine's mapped blocks at each new peak.

### Runs and resumption

A run writes what it measures to a ledger as it goes, under
`runs/inflight/`, and composes its row from it. `bench run --resume DIR`
takes a cut run up from its last whole rep, with the same binary, class and
bound. A rep cut between two arms is taken again whole, and its kills are
kept for the row. The floors are taken again at every sitting, and the row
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
  instrument's. Over three dozen quantities a test at one in twenty marks one
  or two by chance, so a quantity is marked once at p < 0.05 and twice only
  where Holm's step-down holds it for the whole table. A single mark is a
  place to look (`--pairs`), not a result.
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
  A store reopened under `EveryN` or `Explicit` reads damage among the commits
  it replayed so too, until a commit stands behind its first sync.
- **The durable ordered load's drain.** Supdb's `sync` makes the run's
  segment and ordered index before it answers, a share of the load's time at
  small sizes. It buys the reads after it, which answer from a routed
  segment.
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
  for every reader.
- **The cold open's bytes under the key check.** The default reads and checks
  every key section at the open. It buys the reads after it, whose first
  thousand would otherwise each wait on a check. `KeyCheck::AtFirstRead` is
  the store's choice for a restart whose reads are few or late.
- **The replay's length.** The seal threshold grows with the store, and with
  it the log a killed store's open replays. It buys a bound on the bytes
  written a byte stored.
- **The durable shuffled recovery's two syncs.** An open under
  `SyncPolicy::Always` makes durable what it replayed before it answers. It
  buys readers that never read a commit a power cut can still take.
- **The held log's scan after a lent burst.** The scan straight after a burst
  pays for the block forms the burst did not file. It buys the burst at the
  writer's own rate.
- **The bounded held arm's shuffled load.** `supdb-heldpart` partitions at the
  flush, most of its shuffled load under a bound. It buys the scans a smaller
  bound leaves ([`ARMS.md`](ARMS.md#supdb-under-fasters-guarantee)).
- **The bounded full rewrite's pace.** Where the store is many times its
  bound, a writer waits for its merges once the pieces standing cost more
  than one table's share (`Db::pieces_over`). It buys the pass, which the
  bound kills without it.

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

One file per run: `runs/<scale>/<utc>-<engine-sha7>.json`. Nothing in it is
derived; everything is what was read or measured.

The file is written when each rung finishes, not once at the end, and every
write replaces the last — so the row on disk always holds the rungs that
have completed. A rung past the memory line takes days, which is long
enough that the rungs below it must not depend on it. The file is JSON;
this is its shape in outline:

```
utc, sha, rustc, build, scale
machine:
  arch, cpu_model, cpus, mem_total_kb, page_size,
  cache_line, cache_line_detected, l1d, l2, l3,
  kernel, governor, thp, smt_on, pmu_available, aslr_disabled,
  virtualised, filesystem, device
keys, value_size, compress, commits, fresh_process
measurements[]:
  workload, arm, size, quantity, unit, samples[]
```

`size` is the ladder rung in keys. The floors carry no size.

`build` is the flags every engine was compiled with: the Rust flags cargo
passed and the C and C++ flags the comparators' builds read. A resume is held
to it as it is to `sha` and `rustc`.

`samples` is the raw per-rep values — three, five or seven floats. Median,
confidence interval (CI) and spread are computed when the series is read,
so a change to the statistic recomputes history rather than stranding it.

`machine` is read, not classified. The class — which rows are comparable —
is derived when reading `runs/`, from `arch`, `cpu_model`, `cpus`,
`mem_total_kb` and `virtualised`. Change the classifier and history
re-buckets. `virtualised` is what DMI names the product, or the kernel its
hypervisor (`firecracker`, `kvm`, `qemu`, `hyper-v`, `xen` and the clouds'
own), `hypervisor` where cpuinfo's flag says only that there is one, and
`none`. A noisy VM is a class like any other. `filesystem` and `device` are
what the stores are on. Stores in memory are refused, on a filesystem there
(`tmpfs`, `ramfs`) or on a RAM-backed block device: a durable commit to one
is no commit to a disk.

`commits` is the operations a commit holds, in the loads, the mixes of each
family and the threaded mixes; a sentence or a figure about a durable rate
says it. `fresh_process` is whether each arm's rep had a process of its own.
A row from before a field existed is read as it was run (`src/row.rs`).

Beside each timed phase is `cpu_us_per_op`, the CPU time of every thread of
the process inside the phase, over its operations. A rate is one thread's, or
the callers'; what the engine's own threads spend beside it is here and
nowhere else. A phase that builds a store counts the builds alone, as its
seconds do. The cold reads and the rewrite beside reads have none: the first
walk the caches over between their reads, and the second is reads and updates
at once. It is a record, and no cell.

Rows are committed like any other change. `main.yml`'s `perf-record` jobs on
the hosted runners publish theirs as artifacts, and the next request's first
commit takes them into the series
([how](../CONTRIBUTING.md#how-a-change-lands)); a row that is not history is
named once, with why, in `runs/left-out.txt`. Bands come from whatever is in
`runs/`.

## Error bars

For each measurement, the interval is the order statistics' interval of the
median over its samples: the k-th smallest and the k-th largest, k the
largest whose coverage reaches 95% (`stats::median_ci`). Under six samples
no k reaches it, and the interval is the range, whose coverage is what the
figures say: three quarters at three reps, fifteen sixteenths at five and
sixty-three sixty-fourths at seven. It is coarse, and true; it cannot see
a tenth.

## The gate

A comparison is made within one row or one pairing, never between two
separate runs, and no two timing runs share a machine. A change is gated
by pairing, below; the series' gate reads a row against
the rows before it and catches large drift, and in CI it is a report. Its
intervals are a few reps' ranges and its history is other runs, so it does
not see a tenth.

For each (class, workload, arm, size, quantity), take the last 10 rows at
the same scale in `runs/` for that class. The new row **regresses** if its CI lies
entirely on the worse side of every one of those rows' CIs. A row with a
regression fails. A row better than every prior CI is flagged, not failed:
it is either a win or a broken measurement, and a person should know which.

A cell is judged against a whole window and nothing less: one with fewer
than ten prior rows of its class behind it has no band. A row none of whose
engine cells has a band is not judged, whatever its floors and comparators
have: the report's last line says "not judged", with the rows the class
has, and `bench gate` exits 3, a code of its own, since a row held to
nothing has not passed. A row in which a control withheld an engine cell's
verdict answers 3 as well. A row with nothing changed is the lowest of k+1
with chance 1/(k+1), a quarter against three rows and an eleventh against
ten. The window does not see a tenth, and is not asked to: the pairing does
that, and the window is a report of drift.

A cell of the engine's that every one of those ten rows holds and the new
row does not fails it, by name: a cell that is not there is judged by nothing
else. A change that takes a cell away names it in `gate::TAKEN_AWAY`.

A row with a pass killed under its bound fails whatever its cells read,
and the gate names each kill: its roster did not fit the bound, which is
the number to move. That holds a kill in a rep the run cut and took
again, which the row keeps beside the retake's cells. A kill in the `memory`
pass of a row under a limit is named and fails nothing: what an arm holds is judged by nothing.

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
rule cannot serve a floor: a floor's samples range over a factor of two
inside one run, so its CI overlaps the window on a host that has moved.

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
they are shown (`Acceptable losses`).

The price is a verdict withheld when the machine dips and the engine is
fine, and a class's first ten rows, which get a report and no verdict: a
step lands unfailed where a class is new and is caught where one is deep.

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
more, the pairing judged nothing: it is not judged to a tenth and fails as
a check that did not run, however narrow its unresolved cells. A build
against itself, the red input's control, is held to no cell reading worse
and claims a tenth of none.

A sitting that did not run fails, as a verdict the check has not earned. So
does a row that holds a phase that did no operation or a load whose count
of bytes read none, in either build, as a row with a killed pass does; and
so does a pairing of one build with itself, by the binaries' contents as
each sitting records them and by the base's commit where the builds are
made: a run on the branch its base is taken from pairs nothing. The base is
built in a worktree outside the head's tree, since cargo lays the
configuration of every directory above a build over the build's own, and a
base built under the head's `bench/` would carry the head's flags. An arm
only the head names is new and an arm only the base names is removed: each
is printed and judged by nothing, having no build to be paired with.

Both builds run one suite, so that they differ in the engine alone
(`pair-gate.sh`, `one_suite`): two suites over one engine read the shuffled
load up to thirteen in a hundred slower, for what one of them did around it
outside the clock. It is the head's, its committed `bench/` over the base's engine, or,
where that does not compile because it calls what only the head's engine
has, the base's over the head's engine. A head whose suite has changes not
committed is refused, its suite no commit's. Where each compiles over its
own engine alone the read holds the pairing to two suites (below), and a
duet, which has no comparator to hold it by, does not run.

With one suite in both builds the comparators are one code in both, and
whatever their cells read is the sitting's. An engine cell is held to the
lean of the comparators in its pass: the lowest median of the comparators'
cells of its workload, its rung and its direction, a rate apart from a
latency, read in the same sittings, since a slice's sittings are its own
machines'. A cell whose interval lies below one and not below that lean is
leaned: printed with the comparator's cell it leaned no further than,
counted apart on the count line and judged neither way, as an effect no
larger than its control's lean is unresolved (`CLAUDE.md`, "Measuring").
A cell wholly below the lean is worse.

With two suites, the comparators are the pairing's control while they
are one code in both builds, and a change that redefines a comparator's
arm ends that.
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
covered by the arm paired alone, where it has no predecessor.

A cell's half-width says what judges it. A loss wider than the half-width
reads worse here. What is narrower than it is held by the cost gate's
count of what a store in the clear pays an operation, by function
(`scripts/check.sh cost`), and by the two-sitting pairing of the change on
a quiet machine before it merges (`scripts/check.sh pair`), which is this
gate's statistics on a machine whose cells resolve further.

A cell's interval is the signed-rank interval of the centre of its
rounds' log ratios over both sittings. Its level is exact for the rounds
it has where its premise holds, a distribution symmetric about one with
nothing changed, and the pairing makes that premise from two assumptions:
that the rounds are independent of one another, and that whatever going
first does to a build it does the same in either order, so that the
second sitting, the first with the order flipped, mirrors it. An order
effect that differs between the orders, or rounds that drift together,
is not covered, and a cell it moved reads as the change's.

The pair group (`scripts/check.sh pair`, `bench/scripts/pair-gate.sh`)
is the same read over `bench ab` tables, for the arms, passes, rungs and
bound a change names. Its red input runs first: a build that reports its
engine arms a tenth slower and its comparators as measured (feature
`liar`, `run::LIAR_SCALE`, in the harness, so the engine reads nothing of
it) has to read worse with not one engine cell within a tenth, and the
head against itself has to pass, at a hundred thousand keys over the
point reads. Variables the suite reads from the environment are given to
both builds alike (`PAIR_SETS`), every other `SUPDB_` one scrubbed from
both, and a bound to both (`PAIR_AB`). The two builds run the same
passes, named (`--passes`), wherever one has a pass the other lacks: the
engine's counters a pairing reads (`count ...`) sum over the whole pass,
so a pass one build alone runs would move them with nothing changed.

## The duet

`scripts/check.sh perf` says whether the engine as it stands is slower than
its base, on a shared machine, and `perf 5m` says it in five minutes of
measuring. A neighbour on the same physical core halves a rate for seconds
at a time, so two runs one after the other differ by more than the change
does. A duet runs the two at once: both builds are held to one CPU, where
the kernel alternates them every few milliseconds, they meet at the start
of each pass, and neither ends it before both have made theirs
(`src/duet.rs`). What the host takes from one it takes from the other, and
the ratio of their rates stands. The method is that of Bulej et al., *Duet
Benchmarking* (2020), with one CPU for their two.

- **A test** is an arm, a pass and a size, run alone, so that one that failed
  can be run first. A run is one rep of it, without the machine's floors.
- **One suite** is over both engines: the head's, or the base's where the
  head's calls what the base's engine lacks. Where neither builds over the
  other's engine `perf` did not run, and exits 2: what the base's suite calls
  is taken out of the engine in a change of its own.
- **The order of the functions** is another in every run. An edit moves what
  lies after it in the binary, and three lines that do nothing, in a function
  no scan calls, read as scans three in a hundred slower on one CPU model and
  five on another. So each build is linked in forty orders
  (`scripts/cc-layouts.sh`), which costs seconds, and every function starts
  on a cache line (`scripts/duet.toml`), which the shipped build's do not.
- **The verdict** is read after 8, 12, 18, 27 and 40 runs, by Student's t over
  the runs' log ratios: slower at one in a hundred thousand and by two in a
  hundred at least, or not slower by three in a hundred at one in a hundred.
  Slower has to hold by the runs' signs as well, which takes 18: of one build
  either side is as likely the lower, so the share of all choices of signs
  that sum as low is exact whatever the ratios' shape. Two sides that wait on
  one device part by a quarter, either way, and Student's t alone took eight
  such runs that fell alike for a loss.
- **A second sitting** follows a test that reads slower, a minute or more
  later and of runs of its own, and it fails only if it reads slower there
  too, at one in a thousand. Now and then something on a host favours one
  side for a quarter of a minute: identical code read three in a hundred
  slower over 27 runs that agreed, where 200 runs on each of twelve machines
  were level, and nothing counted inside such a stretch can tell it from a
  loss. A test that reads slower once and not again is printed. The clock
  does not cut a second sitting while no test has failed.
  A rate that is neither is run again, and after 40 is printed as not
  settled: a loss of three in a hundred was not ruled out. That fails
  nothing. A rate that reads slower on code that did not move is deleted.
- **Counts** are judged beside the rates and are the same at every run of one
  build: the bytes a load hands to the files and those it leaves there, and
  the bytes an open reads and replays. One that grew by a hundredth is the
  change's. One that was not the same at every run is the change's by the
  signs, clear where no run or no more than half of them grew by a hundredth,
  and otherwise not settled, as a rate is. What that can see is a matter of how
  far one build's runs part. Of a thousand sittings drawn for each
  (`python3 bench/scripts/duet.py chances`), a count that grew by twice its
  spread read slower in 99 of 100 or more, whether the spread was one, three or
  ten in a hundred; one that grew by its spread read clear in 2 of 100 at a
  spread of ten, 6 at three, and 72 at one, where the growth is the hundredth
  that is let pass; and one that grew by half its spread mostly read clear or
  not settled. So a clear count is no word on growth within its spread, and one
  that says not settled in run after run judges nothing.
- **The CPU** each operation took, over every thread of its process, is printed
  beside the rates of the workloads a test judges. The sides share a CPU, so a
  thread one of them runs beside its pass slows both alike, and the ratio of
  their rates does not see it. It fails nothing: `duet.py run --judge-cpu`
  judges it as a rate is, and what one build reads against itself there over
  every test says where that can stand. A burst's, and that of readers and
  writers together, is left out. Where a side's suite does not record it the
  run says of how many tests.
- **Times** are judged by the same rule, less being better and printed as the
  rate they make, so twice the time is -50%: the open of a store a run left
  (`recover open_ms`) and the slowest hundredth of a load's commits
  (`commit_p99_us`). One run of either says less than a rate's does, so what
  is ruled out before it is settled is ten in a hundred of an open and
  twenty-five of a tail (`TIMES`, `scripts/duet.py`).
- **The passes** are the suite's (`Passes::NAMES`), each timed or left out by
  name with its reason, and the self-test fails on one that is neither.
- **The order** is the tests that failed on GitHub most recently (each failed
  run leaves their names as its annotations), then those that failed most
  before there was that record (`scripts/duet-seed.txt`), then the rest, the
  smallest stores first. The clock ends a length of `perf`, and the test it
  cuts has no verdict. `main` runs them all, on twelve machines that each
  take every twelfth test (`PERF_SHARD`).
- **A loss that is meant** is a line of `scripts/slower.txt`, in the change
  that makes it: the test, the rate, the loss as `perf` printed it, and what
  it buys. The rate is then judged as if the base were that much slower, by
  the same rule, so a change that loses more than it declared still fails.
  The line counts only while the base lacks it, and is spent once the base
  has it, since the loss is in the base by then. `perf` prints each line it
  counted with what its rates came to, and under a failure the line that
  would declare it.
- **What it cannot see**: threads that contend across cores, since they share
  one; the rate of readers beside a writer, which on one CPU is the
  kernel's division of it, and the tails there; a cold read, a cold open and
  the first read after an open, which are the device's answer; the tail of a
  read; a burst of updates too short to share; a write made by a call of its
  own (`Db::put`, `Db::append`), since the suite writes in batches; YCSB's own
  mixes, whose every write is a sync of the one device; and the
  comparators, which the builds leave out. The `cost` group counts the
  instructions of the writes made one a call (its `work` probe) on `main`.

## Figures

A figure states one thing, and the thing is its title — a sentence, not a
label: *Point reads stay ahead of LMDB until the store leaves memory*, not
*Read throughput vs. keys*.

The form is a curve per arm over the size ladder. Never a bar chart of one
size: a bar hides the knee, and the knee is the finding.

- x is store size in keys, log scale, ticks at the ladder rungs and nowhere
  else. y is the quantity; linear from zero unless the range forces log.
- One curve per arm, and one colour an engine in every figure: Supdb blue,
  LMDB orange, RocksDB green and FASTER magenta, an engine's arms told apart
  by dash. The palette passes a normal-vision and a colour-blind separation
  check, every mark at 3:1 against the surface (`bench/src/figures.rs`). Each
  curve is labelled at its right end in its own colour. There is no legend.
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
  verdict against a comparator is read over its rounds, and a round's factor
  is the engine's sample against the comparator's in the direction the
  quantity is good. Won: ahead by more than 5% on average, the geometric mean
  of the rounds' factors, and behind by more than 5% in no round. A mixed win:
  ahead by more than 5% on average, with a round behind by more than 5%. Lost
  and a mixed loss are the mirrors, the two arms exchanged. Otherwise level:
  the average within 5% either way. The rule takes no account of chance: how
  often it calls one of two arms that do the same work the better is counted
  in [the suite's README](README.md#what-the-readme-counts), with how far the
  cells of one round move together, which is why a verdict rests on the rounds
  and not on how many cells agree. The bytes a held snapshot keeps are read as
  a hundredth of a byte stored where they are fewer, so a cell where both arms
  keep next to nothing is level. Where the two arms' samples are not the same
  rounds (they hold different counts, or one holds fewer than the reps it ran,
  as after a cold cell refused) the cell is unpaired and has no verdict. A
  cell of a rate offered that one arm alone held is that arm's, its factor the
  updates the two made. The
  titles word a comparator by the verdict (ahead, level, behind, a mixed one
  "on mixed rounds", and no word for an unpaired one), the factor beside the
  word the rounds' mean, and `bench cells` lists it at every rung and counts
  it by comparator under the six words, both from one function
  (`cells::standing`) over the same rows. Where a row holds the first
  version's arms (`cells::FIRST`), `bench cells` reads it in today's cells by
  the same rule, against the same comparator at the same rung, through its arm
  of the cell's guarantee; a cell where it has no such arm or no samples is
  one it cannot run. It prints both engines' counts by comparator and the
  share of the cells each won, from the one row (`cells::shares`): a mixed win
  is not a win there, the shares are over the cells the first version ran, and
  the count it could not run is said beside them. The row the README's two
  shares are read from runs today's roster and both arms of the first version
  under a limit of five seconds on a mix, so it is no row of the series, and
  is kept beside it (`runs/first-version`, `cells::FIRST_RUNS`).
- The default is held to itself with a choice fixed as well: `bench cells
  --fixed ROW.json...` reads `supdb` against each arm that fixes one
  (`cells::FIXED`, with what each fixes), by the same rule, the times apart
  from the amplifications, and lists the times it loses to one by more than a
  tenth. It then reads the default against the best fixed layout of each cell
  as a regret: the time the default takes over the best's, at the median and
  the 90th percentile. The best is picked for each round by the other rounds
  (`cells::best_fixed`). Picked by the rounds it is read by, the best of
  several equal arms would be ahead of the default by chance; so picked, equal
  arms read 1.00x. It is a strict bar still, since no one arm is the best of
  every cell. An arm that fixes no layout is counted and is in no best. `bench
  cells --encrypted ROW.json` reads a row of the encrypted roster, each store
  under a cipher against the encrypted comparators and its own plain twin.
  `bench cells --beside ROW.json MINE.json` sets one row beside another
  machine's (`band`): by kind of measure, how many cells both hold, how many
  are ahead on one and behind on the other, how many have another verdict,
  and the ratio by which their factors moved.
- The README's results are written by `bench readme --print` from the rows the
  README names, and `bench readme`, in the `figures` group, refuses a passage
  that is not what those rows count, and a figure or a comparator's name in
  those sections that no passage holds. The README has the factors by
  workload, the counts, and what is lost in a line a comparator. How the rows
  were run, how a cell is read and what chance decides are passages of
  `bench/README.md`, *What the README counts*, and every kind of cell lost is
  in *What Supdb loses* there, held the same way. So is *Checking a claim*: a
  line for each passage of the README, with its rows and what another machine
  should give, a line for each row, with the command that takes it again, and
  how far a cell moved between the machines that measured one commit (`band`),
  which the README's `band` comment names. A passage with no line is refused,
  and so is a percentage, a factor or a time in milliseconds anywhere in the
  README outside every passage. How far behind a cell is is said as it was
  measured, and every rate and latency behind by over ten times in a cell is
  named, on mixed rounds too. The README says what the keys' shape changes
  only of rows that one processor took over both shapes.
- The cells are the times (rates, and the latencies of operations) and
  three amplifications. Read amplification is every byte the device
  reads an operation, on every thread, the background's included: a
  bounded row's `read_bytes_per_op` and `bg_read_bytes_per_op` summed
  round by round, derived where the row is read
  (`device_read_bytes_per_op`). Write amplification is the device's
  bytes written a byte stored over the load (`device_bytes_per_byte`),
  and space amplification the store's files a byte stored
  (`bytes_on_disk_per_byte`, and `kept_disk_bytes_per_byte` under a held
  snapshot). Stored bytes are a cell like any other: the design may
  spend them for its rates, an acceptable loss, and the cell still reads
  lost. Write amplification is counted of `beside-rewrite`'s updates as well,
  the device's bytes an update. The list is of the cells (`cells::diagnostic`): a quantity is a
  cell only as a time, named as a rate or a duration, or as one of the
  three, and anything else is a diagnostic, so a quantity the suite
  gains is one until it is named a cell. The diagnostics today: which
  thread read, the faults, the refaults, the device's latency an I/O,
  the two parts of the load's device bytes, the memory a held snapshot
  kept, the batches a kill took, the bytes an open read, the records, the
  rate a paced pass was offered and, in a row that holds paced passes, the
  reads, the updates and the tails of `beside-rewrite`. Those leave the count
  because each engine makes its own number of updates there, and the paced
  passes ask the same question at one rate; a row with no paced pass is
  counted by them, as before. A diagnostic is recorded and drawn, has no verdict and is in
  no count, and its figure's title says what it shows and names no
  comparator. Read amplification under one byte an
  operation is read as one byte, so a cell both arms read next to
  nothing in is level.
- The README's counts, and the shares `bench cells` prints, are against the
  arms that stand for their engine (`cells::stands_for_engine`). An arm that
  prices one setting of a comparator, as `rocksdb-tuned-smallbuffers`,
  `rocksdb-tuned-lz4-block4k` and `faster-readcache` do, is in the roster as
  a price: `bench cells` reads it a line of its own and no count holds it.
- A figure is a comparison: in the memory guarantee, whose two arms do
  not run the same workloads, a cell one arm has alone is drawn nowhere.
- One typeface, two sizes. Black on white. A palette that reads in
  greyscale and to a colour-blind reader.

The rules are Doumont's: maximise the signal-to-noise ratio, put the message
where the eye lands first, and remove anything the reader would not miss.
Every figure is SVG, drawn from `runs/` by one program, so a figure that
disagrees with the data is a bug in that program and not a stale file.

The figures the documents embed are committed under `docs/figures/`, and no
other: `bench figures --runs runs --out DIR --scale SCALE` draws the rest,
one directory a class, each guarantee's figures from the class's newest row
that has any. `latest/` is a copy of each guarantee's figures from the class
whose row of them is the newest, so a document can embed a figure by a path
that survives a change of host. The checks hold the committed set to the
rows: `bench/scripts/figures.sh --check` (the `figures` group) draws it
again and fails where the committed one differs, or where a document embeds
a figure the rows do not draw, so a committed figure is never older than its
rows and never edited by hand. A row's banking commit redraws them (`sh
bench/scripts/figures.sh`).

The overview is the durable engines over the ladder, a panel a workload,
from the newest full row that holds every rung for each of them, so that it
is of one machine and one sitting. Its mixes are YCSB's own workloads
(`ycsb1-*`) where the row holds them whole, and the mixes drawn as YCSB draws
(`mix100s-*`) where it does not, and its second line says what a commit holds:

![Supdb, LMDB and RocksDB over the ladder, every commit durable](../docs/figures/full/latest/full-overview.svg)

The same panels over random ids, from the newest such row of theirs, drawn
into `latest-ids/`. A picture is of its row's commit, and the two are of
different ones: the ids row's RocksDB had four write buffers of 128 MiB and
no flush after a load, so up to a million keys its reads are of its memtable
and its open after a crash replays the whole load, where the numbered row's
had buffers sized to the store and flushed. What differs between the
pictures' RocksDB panels is that before it is the keys:

![Supdb, LMDB and RocksDB over the ladder of random ids, every commit durable](../docs/figures/full/latest-ids/full-overview.svg)

One figure is drawn across rows rather than from one: a bounded point
read against the store's records over its bound
(`ooc-read-reads_per_s-by-ratio.svg`), x the ratio on a log axis and a
curve per arm, from the rows of one machine and one shape of keys and
values at the newest row's commit, a point at every rung of each row's
bound (`figures::render_ratios`). A row's bound is its class, so the
rungs of one row reach a ratio or two and the bounds of a set of rows
reach the rest. The one below is drawn from the two rows of numbered keys
at the commit its caption names, under 1 GiB and 1.25 GiB, the store at 0.26 to 1.08 times
its bound; no row of values that do not compress is banked, so no `-c0`
figure is drawn beside it.

![Point reads against the store's ratio to its bound](../docs/figures/ooc/latest/ooc-read-reads_per_s-by-ratio.svg)

## Machines

The series is columns, one per class. Nothing is the canonical machine. A
figure is drawn per class from the class's rows, stamped with its engine
commit and date.
