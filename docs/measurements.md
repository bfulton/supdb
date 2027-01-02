# Measurements

What each decision of [the design](design.md) stands on, under the same
section names: the choice, the figures that settled it, and the command and
commit that reproduce them. The figures are of those commits. Where the engine
stands today is in the committed rows (`cargo supdev cells`).

**Reading a figure.** A ratio is a rate over the rate of the shape it is set
against, one for each of the two orders a pairing runs, so above one is
faster; a time is given as a time. How a pairing is run and what resolves a
cell are in [`bench/DESIGN.md`](../bench/DESIGN.md#what-holds-a-change).

**Running a command.** Main is merged by squash, so a cited commit is in its
pull request's history, which `git fetch origin
'+refs/pull/*/head:refs/remotes/pull/*'` brings to a clone. Build `bench` at
that commit, since an arm may have left the suite since. A commit older than
`00c5af0b` holds no `bench/scripts/pair.sh`: run today's with `BIN` set to that
commit's `bench`. In the commands:

- `$ROW` is
  `load,read,read-threaded,scan,scan-threaded,mixes,scan-mixed,mixes-scrambled`.
- `--bound` is in bytes: 671088640 is 640 MiB, 1073741824 is 1 GiB and
  1342177280 is 1.25 GiB. A store larger than its bound is *out of core*.
- The variables that only print counts are left out. A count of the lag sweep
  is printed under `SUPDB_LAG_COUNTERS=1 SUPDB_SCAN_OPS=1`, one of the mixes
  under `SUPDB_MIX_KINDS=1 SUPDB_MIX_COUNTERS=1`, and the controller's steps
  under `SUPDB_ZPAGES_TRACE=1`.
- A mix, A to F, is in the proportions of YCSB's workload of that letter and
  commits a hundred writes at a time. The bare letter A, or the plain A, is
  `mix100-A`, whose hot keys are the lowest ones, and that family's D draws
  uniformly. The scrambled A is `mix100s-A`, whose keys are drawn as YCSB draws
  them. The README and the tables here call the second *mix A* and the first
  *mix A with adjacent hot keys*.
- The *full rewrite* of the lag sweep is as many updates as the store has keys,
  drawn with repeats at the commits cited here before `84e2f1306`, which wrote
  63% of them, and each key once from there.
- "Swapped" is the same command with its two arms the other way round, and "in
  the row's order" is the same with `--passes $ROW,lag`. `--ops-div N` runs one
  Nth of a pass's operations.
- `pair.sh` unsets every `SUPDB_` variable the shell exported. One goes before
  the arms, as in `pair.sh SUPDB_LAG_COUNTERS=1 A B SIZE`.
- An arm is a `supdb-` name. [`bench/ARMS.md`](../bench/ARMS.md) says what the
  suite's arms are, and `bench/src/engines.rs` at the cited commit has the rest.
  The *buffered arm* is `supdb-ingest`, and the *held arm* `supdb-heldnoframes`.
- An arm may set an option that a program cannot. These of the options named
  here are public behind the `testing` feature alone: `ahead_in_core_scans_div`,
  `ahead_out_of_core_scans`, `merge_chains`, `merge_chains_writes`,
  `merge_parallel`, `rebase_recuts_sparse`, `recycle_wal`, `scan_cache_auto`,
  `scan_cache_auto_room`, `scan_cache_copies_fit`, `scan_forms_off_stale_writes`,
  `upkeep_inline_bursts`, `zpages_ahead_builders`, `zpages_attach_eager`,
  `zpages_build_at_finish`, `zpages_hot_raw`, `zpages_land_scans_far` and
  `zpages_point_part`. Others the crate's documentation leaves out
  (`#[doc(hidden)]`): they are the suite's too, and may change in any release.

## The segment

### Key section checksums verified four pieces at a time

The open reads the whole key section, and one CRC stream leaves the core's
multiplier idle, so its 16 KiB pieces are checked four at a time
(`block::crc32_x4`). Over 418 MB of key section in memory that takes 38 ms
against 70-71 a piece at a time.
`cargo run --release --example verify_rate -- 3000000 9`, at `5091257`; a
piece at a time is the same example built over the engine at `b3a043d`.

## Writing

### Recycled log files, written ahead a run of small commits at a time

A sync of a log that overwrites blocks it already has changes no file size, so
nothing goes through the journal. A retired log file is therefore taken again
(`Options::recycle_wal`), and a run of small commits writes a mebibyte of zeros
ahead of itself (`Options::wal_ahead_bytes`). A commit over 32 KiB appends.

- The device: a log written ahead takes commits of 4-24 KB at 1.4-1.8x of an
  appended one, 32-40 KB at 1.1-1.3x, 56-64 KB at 0.92-0.97x, and 80 KB and up
  at 0.59-0.85x. `cargo run --release --example walsync` in `bench/`, two
  sittings, at `f50d31e`.
- Recycling: A, F and their scrambled forms read 1.1-2.1x at three and ten
  million keys, B and D 1.06-1.16x, and the reads and scans level.
  `bench ab --arms supdb,supdb-walappend --size 3000000 --bound 1342177280
  --passes $ROW,lag --ops-div 10 --reps 2`, swapped, and `--size 10000000
  --reps 1`, at `91bf79f`.
- The rule by runs: 1.23-1.76x on A, F and their scrambled forms at a hundred
  and three hundred thousand keys, and nothing resolved at ten thousand.
  `bench ab --arms supdb,supdb-walappend --size N --reps 12`, at `f50d31e`.
- Writing ahead of every commit instead costs B 0.32-0.57x at ten to thirty
  thousand keys and the full rewrite's burst 0.76-0.86x. The same command at
  `f33f68b`.

### A log held in the process

Under `SyncPolicy::Explicit` a commit's frames stay in the process until a
`sync`, a rotation, the cap (`Options::wal_hold_bytes`) or the drop, and frames
a seal made durable are never written. Against the same store that writes its
log and syncs nothing, no cell is outside 0.84-1.13x.
`bench/scripts/pair.sh supdb-held supdb-ingest SIZE --reps 6 --passes
load,read,read-threaded,mixes,mixes-scrambled` at ten, a hundred and three
hundred thousand keys, at `03a59d7`.

### No log

Under `SyncPolicy::Unlogged` (`supdb-heldnoframes`) a `sync` is a `flush`, and a
drop loses what no drain covered, as a drop of
[FASTER](https://www.microsoft.com/en-us/research/project/faster/)'s store loses
what came after its last checkpoint. `Explicit` holds a log.

- An update counts 597 instructions against 808 with frames. `point_ops
  supdb-held 100000 1 zipf 1` under callgrind toggled on
  `point_ops::phase_updates`, at `f0f01e6`.
- D, F and the scrambled A, D and F read 1.06-1.31x, A and the update bursts
  1.12-1.14x. `pair.sh supdb-heldnoframes supdb-held 300000 --reps 4 --passes
  load,read,read-threaded,mixes,mixes-scrambled,lag`, at `f0f01e6`.

### An update in one reservation, from a pool of blocks

`MemTable::put` takes one reservation and the slot its probe found, and its
blocks come from a pool the store owns (`blocks::BlockPool`), so an update
pays for no fresh page.

- It counts 801 instructions, against 978 as a tombstone with a value laid over
  it. `point_ops ARM 100000 1 zipf 1` under callgrind toggled on
  `point_ops::phase_updates`, at `88705d0` and at `33d6e8c`.
- The pool reads the scrambled A 1.11x and 1.33x and resolves nothing else.
  `pair.sh supdb supdb-nopool 300000 --reps 6 --passes
  load,read,read-threaded,mixes,mixes-scrambled`, at `1ef6f05`.

### A put above every key is written as an append

A put of a key above the store's greatest needs no delete ahead of it, which
one compare establishes (`Options::direct_puts`), so it goes where an append
goes: into the run of ordered ingest and never through the log. A load by put in
key order reads 1.4-1.6x of the load that logs each put, with the p99 of a
commit at a third to a half, 1.5x RocksDB's and 1.1-1.2x LMDB's.
`bench/scripts/pair.sh supdb supdb-putlog 300000 --passes load,load-put --reps
7`, `1000000 --reps 5`, and `supdb rocksdb-tuned` and `supdb lmdb` at `300000
--reps 5`, at `650e6be1`.

### The seal lays runs a batch at a time

A seal of keys that each hold one inline value lays 64 KiB of records at a time
(`Options::seal_lays_runs`). The shuffled load's drain takes 3.9 ms against
4.1-4.4 at ten thousand keys and 44-47 against 48-49 at a hundred thousand; the
load itself does not resolve.
`bench/scripts/pair.sh SUPDB_LOAD_PHASES=1 supdb supdb-sealputone SIZE
--passes load --reps 24` at `7da3b4a`.

### A live table every handle writes

Under `Atomicity::Write` a handle's first write, or a put of the writer's, makes
the writer's next commit install a shared table. Every handle writes it with no
lock but the key's own, and a seal goes back to the one writer's table where
neither a handle nor the writer has written lately.

- Against the one writer's table the threaded mixes read 1.4x to 9.5x on two and
  three threads, the read-modify-write mixes on one 2.3x to 4.1x, and A on one
  0.87x to 1.12x. `pair.sh supdb-heldnoframes supdb-heldnoshare SIZE --passes
  $ROW,lag,recover,mixes-threaded --reps 4` at ten, a hundred and three hundred
  thousand keys, at `2c0a1b1`.
- A table installed for a handle's writes is populated then, which takes A
  569-576 page faults against 1,342-1,349 at three hundred thousand keys. `bench
  run --scale quick --top SIZE --bottom SIZE --reps 5 --arms
  supdb-heldnoframes,supdb-heldnopopulate,faster --out DIR` under
  `SUPDB_THREADED_COUNTERS=1`, at `2c0a1b1`.
- A replaced range is used again by epoch, which reads the scrambled A on three
  threads 1.62x and 1.85x (`pair.sh supdb-heldshared supdb-heldsharednorecycle
  300000`, at `7b895b9`), and a same-length put is written in place, which reads
  the uniform read-modify-write on three 1.24x (`pair.sh supdb-heldsharedbig
  supdb-heldsharedbignoinplace 300000`, at `80bf367`).
- A scan that finds the table idle closes it (`Reader::settle_idle`), so the
  sixth pass after the writes reads 557-1,167 thousand scans a second against
  84-122 with it left standing. `SHARE_LEFT_KEEP=1 share_left
  supdb-heldnoframes,supdb-heldnoshare SIZE 2 2 6`, at `6e5f487`.

### The shared table's operations

A key whose chain is one put is read by one lookup from its slot, with the
record's next lines asked for there (`MemTable::ask_record`).

- On one thread a get takes 184-191 ns, a put 204-209 and a read-modify-write
  200-271, against FASTER's 210-217, 224-233 and 228-240. `shared_ops ARMS
  300000 15 zipf`, three sittings, at `c75da23`. They count 442, 464 and 488
  instructions against 378, 416 and 483, under callgrind toggled on
  `shared_ops::phase_gets`, `phase_puts` and `phase_rmws`.
- A read that falls through to the sealed store counts 696 against FASTER's 371.
  `SHARED_OPS_SPLIT=1 SHARED_OPS_ONLY=gets shared_ops ARM 300000 1 zipf`, at
  `9fb49d9`.

## Compaction and routing

### Two merges in flight

Two merges run at once over disjoint ranges (`Options::merge_parallel`), so a
burst's debt is paid sooner. At ten million keys under 1.25 GiB the pass after a
full rewrite reads 1.56x and 1.88x of one merge's and the bursts 0.82-1.32x; at
three million every pass reads 1.13-1.80x and the bursts 1.05-1.11x.
`bench ab --arms supdb,supdb-mergeone --size 10000000 --bound 1342177280
--passes load,lag --ops-div 10 --reps 2`, swapped and in the row's order, at
`7bc2e15`.

### The merge chain runs through a burst's writes

Out of core a merge's landing plans the next (`Options::merge_chains`) through a
burst's writes too (`Options::merge_chains_writes`), so a full rewrite leaves
few pieces for the pass after it: 33-36 against 104. In one sitting of each
command that pass reads 3.12x and the burst pays 0.74x; over the row's whole
order (`$ROW,lag`) they read 2.95x and 0.68x; and undivided (`--ops-div 1`) the
pass reads 1.47x, the burst 0.73x, and the sweep's weighted sum is level. `bench
ab --arms supdb,supdb-chainwrites --size 10000000 --bound 1342177280 --passes
load,lag --ops-div 10 --reps 2`, at `05008c0`.

### A third merge in quiet stretches

A third merge may start while the writer's commits see no read and the compact
form is installed (`Options::merge_parallel_quiet`).

- At all times it costs: the passes after the ten- and one-percent bursts read
  0.71-0.95x over random ids under 1 GiB. `pair.sh supdb-boundsleanmerge3
  supdb-boundslean 10000000 --bound 1073741824 --keys ids --reps 2 --ops-div
  10`, swapped, at `58d2e11`.
- In quiet stretches the full rewrite's pass over ids under 1.25 GiB reads 1.21x
  and 1.11x of LMDB's. `pair.sh supdb-boundsleanquiet3
  lmdb-nordahead 10000000 --bound 1342177280 --passes load,lag --keys ids --reps
  2 --ops-div 10`, at `4d6eef0`.

### Seals and merges at the normal I/O class

Under a bound, a merge's reads are the readers' own work deferred, so the
threads keep the normal class (`Options::background_io`). In the idle class the
full rewrite's pass takes 31.8-32.0 s against 10.4-11.2, with 160 pieces
standing against 6.
`bench ab --arms supdb,supdb-bgidle --size 10000000 --bound 1342177280 --passes
load,lag --ops-div 1 --reps 2` at `f473092`.

### A merge keeps the records it rewrites in the cache

A merge's inputs are read by every scan until it lands, so it drops none of
their pages. Dropping them takes the full rewrite's burst from 20.9 s to 14.2
and its pass from 0.38 s to 6.0.
`bench/scripts/pair.sh supdb supdb-mergedropsrecords 10000000 --bound
1342177280 --passes load,lag --ops-div 10 --reps 1`, at `e32e2ec`.

## Reading

### A point read placed by the state

A read asks for its sources in the order of their cost (`Reader::read_placed`):
the partition's slot and the pieces' filters as soon as the key is hashed, then
the live table, the frozen tables, the pieces and the partition.

- A get of a written store counts 838 instructions against 1,052 over the layers
  as one, and 497 for a store just loaded. `POINT_OPS_LAND=1 point_ops ARM
  100000 1 zipf 1` under callgrind toggled on `point_ops::phase_reads_dirty`, at
  `95d2404`.
- The scrambled B, C, D and F read 1.05-1.21x and A 0.98x and 1.08x.
  `bench/scripts/pair.sh supdb-ingest supdb-ingestlayersasone 300000 --reps 6
  --passes load,read,read-threaded,mixes,mixes-scrambled`, at `95d2404`.

### A record asked for at its slot

A segment read waits on three loads: the slot, the record's header and the
value. Once the slot names the record its next lines are asked for
(`FlatIndex::ask_record`).

- The header's load holds 107 of a read's 225 samples, the value's 61 and the
  slot's 34. `perf record -e cpu-clock -F 4999 -k CLOCK_MONOTONIC` over `bench ab
  --arms supdb-heldnoframes,faster --size 300000 --reps 1 --passes
  load,read,mixes,mixes-scrambled`, at `2ce2ccf`.
- With the ask the read pass reads 1.18x and 1.31x and the mixes but A
  1.04-1.44x; A reads 0.88x and 0.95x, unresolved. `pair.sh supdb
  supdb-norecordahead 300000 --passes load,read,scan,mixes,mixes-scrambled
  --reps 8`, at `2c110bf`.

### What filing a write costs

The upkeep's settle (`Reader::maintain_forms`) sorts a batch once by its keys'
prefix words, and writes a put over a packed copy in place. A store nothing has
scanned files nothing.

- Filing 111,000 writes counts 3,400 instructions a write, against 3,900 for a
  settle that sorts by the keys' offsets. `valgrind --tool=callgrind
  --collect-atstart=no --toggle-collect='<supdb::db::Reader>::maintain_forms'
  bench/target/release/examples/lag_only ARM 100000 1`, at `3f4f23f`.
- Against that settle the held arm's weighted lag time is 0.71-0.86x at ten to
  three hundred thousand keys, and the pass after a full rewrite reads 1.19-2.67x.
  The buffered arm's time is 0.88-1.02x. `pair.sh supdb-heldnoframes
  supdb-heldsettlefat SIZE --passes load,read,mixes,mixes-scrambled,lag --reps
  5`, and `supdb-ingest supdb-ingestsettlefat`, at `3f4f23f`.

### A copy identified by its keys

A merge whose output holds the keys its input partition held passes on the
partition's key sequence (`Seg::keyseq`, `Options::identity_by_keys`), so a
copy keeps its place across the merge and a patch or a scan starts at a rank.
Without it a quarter to a third of the patches, and a third of the starts,
search. The settle is a sixth to a fifth shorter, and the burst is faster in
both orders in memory and under both bounds.
`bench/scripts/pair.sh supdb supdb-identityblob 3000000 --reps 3 --passes
load,lag`, and with `--bound 1073741824` and `--bound 1342177280` at `--reps 4
--ops-div 10`, at `d317c79`.

### Packed copies

A copy whose keys share one length, and whose values share one, is one stream of
fixed-size records (`Options::copy_packed`), a fifth smaller than three buffers.

- The pass after a full rewrite reads 1.15-1.58x, E 1.09-1.17x and the scrambled
  E 1.10-1.31x at ten and thirty thousand keys, the bursts level.
  `bench/scripts/pair.sh supdb-ingestcopypacked supdb-ingest 300000 --passes
  load,lag --reps 10`, the same of `supdb-copypacked supdb`, and at 10000 and
  30000 with `--reps 8`, at `eb589ec`.
- A, C and F are level, 0.97-1.00x. `bench/scripts/pair.sh supdb-ingest
  supdb-ingestcopythree 30000 --passes load,mixes --reps 24`, at `001781d`.

### A settle's conversion leaves the fill its walk

A settle that converts a form its batch made dense marks the table for the fill
(`Options::settle_convert_fills`), so the fill converts the light forms beside
it. The scrambled E at ten thousand keys reads 1.34x durable and 1.11x and 1.28x
buffered, at thirty thousand 1.13x and 1.00x, and above that level.
`pair.sh supdb-settleconvertquiet supdb 10000 --passes $ROW --reps 16`, and the
rungs above with `--reps 12`, `16` and `8`, at `3b419ea9`.

### The snapshot built at the scan, not kept at the commits

Where the store has given its block cache's forms up (*Scan forms given up where
blocks are not reused*), the first scan after a burst sorts the burst's unsealed
keys. A snapshot kept current at the commits would hold memory the bound gives
the page cache. Kept so, the pass after the full rewrite reads 0.82x and 0.84x
under 1 GiB and 0.62x and 0.44x under 1.25 GiB, with 70-80 MB more anonymous
memory. `bench/scripts/pair.sh supdb-snapkept supdb 10000000 --bound 1073741824
--reps 3 --ops-div 10 --passes load,lag`, and under 1342177280, at `8876f01`.

### The builder ahead, started by the scans it serves

In memory the builder ahead starts once a state's scans number an eighth of its
blocks (`Options::ahead_in_core_scans_div`); out of core once they pass a
hundred thousand (`Options::ahead_out_of_core_scans`), and only over partitions
the cache holds.

- Started at a state's first scan, it takes the pass after a ten-percent burst
  at three million keys under 1.25 GiB from 13-20 ms to 20-32 in seven of
  twelve. `bench ab --arms supdb,supdb-noahead --size 3000000 --bound 1342177280
  --passes load,lag --ops-div 10 --reps 6`, swapped, at `f50d31e`.
- In memory, E without the builder reads 0.82x at a million keys, and the lag
  passes are level. `bench ab --arms supdb,supdb-noahead --size N`, at
  `cbfbaee`.
- Out of core E does not resolve, 0.98-1.10x in four sittings. `bench ab --arms
  supdb,supdb-aheadooc --size 10000000 --bound 1342177280 --passes load,mixes
  --ops-div 1 --reps 2` at `1f4d2b2`, and `--arms supdb,supdb-aheadincore` at
  `016ee12a`.

### Sparse forms recut across a merge

As a merge lands, each sparse form is recut against the new partition and kept
(`Options::rebase_recuts_sparse`), so a full rewrite builds no form twice: 47,000
builds a burst against up to 100,000 at three million keys under 1.25 GiB, and
the pass after it in 15-41 ms against 15-136.
`bench ab --arms supdb,supdb-rebasedropsshed --size 3000000 --bound 1342177280
--passes load,lag --ops-div 10 --reps 6`, swapped, at `ac36b0b`.

### The settle's asks ahead

The settle asks for what its next steps touch: the stride of heads a search
reads (`Options::settle_seek_ahead`), the form's header
(`settle_form_ahead`), a copy's patch by the key's cut (`settle_patch_at_cut`),
the value's lines (`settle_value_ahead`) and the block table's
(`settle_table_ahead`). Together they take its step from 7.8-8.2 s to 4.9-5.0 at
three million keys under 1.25 GiB, and the bursts read 1.12-1.21x in both
orders. Taken away alone, none moves the burst by a tenth, which one pairing does
not resolve: 1.07x for the search's ask, 1.02-1.03x for the patch's, and less for
the other three.
`bench ab --arms supdb,supdb-settlenoahead --size 3000000 --bound 1342177280
--passes load,lag --ops-div 10 --reps 5`, swapped, at `4b8ff45`.

### A commit made near reads files its batch, and builds what it filed into

A commit made [near reads](glossary.md#readers-and-publishing) files its batch
into the blocks' forms (`Options::forms_settle_every`), and its fill builds the
blocks that held no form (`Options::forms_settle_builds`) while the bound leaves
room for them (`SettleRoom`).

- Under 1.25 GiB the scrambled E reads 1.20-1.56x at three and ten million keys
  and E 1.05-1.29x; the scrambled A pays 0.81-0.86x and the one-percent burst at
  ten million 0.68x. `bench ab --arms supdb,supdb-settlebuilds --size 10000000
  --bound 1342177280 --passes $ROW --ops-div 10 --reps 3`, swapped, `--size
  3000000 --reps 4`, and with `lag`, at `0e3f284`.
- In memory it does not resolve, the scrambled D and E leaning 0.84-0.97x.
  `bench ab --arms supdb,supdb-settlelate --size N --reps 12` at ten, a hundred
  and three hundred thousand keys, at `f33f68b`.

### Scan forms given up where blocks are not reused

Out of core the writer counts how often a scan starts in a block a recent scan
started in, and below an eighth it gives its forms up and scans by a merge
(`Options::scan_forms_off_unreused`), taking them back past a quarter.

- At ten million keys under 1.25 GiB the full rewrite's pass reads 2.2-2.6x, the
  passes after ten and one percent 1.3-2.2x and the bursts 1.05-1.2x; the
  scrambled E pays 0.89-1.01x over five sittings. `bench ab --arms
  supdb,supdb-formson --size 10000000 --bound 1342177280 --passes load,lag
  --ops-div 10 --reps 2`, and `$ROW,lag` at `--reps 3`, at `d422a8a`.
- A run of 512 writes in commits of under 256 each, with no scan between, takes
  them back as well (`Options::scan_forms_off_stale_writes`); left off through
  it, E's scans build 14,500 forms themselves. `bench ab --arms
  supdb,supdb-formsoffkept --size 10000000 --bound 1342177280 --passes $ROW
  --ops-div 10 --reps 1`, at `3ff359e`.

### The fill gives the upkeep back

The fill hands the writer its upkeep back at the next block, and is left for a
later pass while the writer has posted a newer commit
(`FormsState::fill_owed`).

- Handing it back at once keeps E level and takes its scans' waits from 788 ms
  to 60. `bench ab --arms supdb,supdb-fillholds --size 10000000 --bound
  1342177280 --passes load,mixes --ops-div 1 --reps 2`, at `1f4d2b2`.
- Leaving it reads the pass after one percent 1.12-1.84x at three million keys
  under 1.25 GiB, its burst 1.16-1.63x, and the two-thread scans beside the
  mixes 0.85-0.99x. `bench ab --arms supdb,supdb-fillposted --size 3000000
  --bound 1342177280 --passes $ROW,lag --ops-div 10 --reps 2`, three sittings,
  swapped, at `d22c2ad`.

### Block boundaries placed by the ordered index's heads

A walk places a boundary by its head, and reads the record only on a tie
(`Options::bounds_by_heads`); a landing leaves its pieces' bounds where nothing
stands to read them (`Options::land_bounds_read`). Without both, a full rewrite
over random ids at ten million keys under 1 GiB is killed in every rep.
`bench ab --arms supdb,supdb --size 10000000 --bound 1073741824 --passes load,lag
--keys ids --reps 1 --ops-div 10`, at `b1ffdf6`. Each alone leaves a pass slow,
0.46-0.81x of LMDB's, that both together bring level.
`pair.sh A B 10000000 --bound N --keys ids --reps 2 --ops-div 10`, swapped, over
`supdb-boundslean`, `supdb-boundsheads`, `supdb-landboundsread`, `supdb` and
`lmdb-nordahead`, at `00745f1`.

## Forms

### The compact form, out of core and in core

The compact form holds a partition's records in groups, LZ4-compressed into 4
KiB pages, with a resident fence and filter. A new store never starts in it. The
controller enters it, because it wins every read cell out of core and loses
every one in memory to the decode.

- Ten million keys under 1 GiB: scans 6.1-10.4x, point reads 2.7-5.1x, C 4.3x, B
  and D 2.3-4.0x, A and F 1.4-1.6x, E 1.12x, the loads 0.74-0.79x. `pair.sh
  supdb-nocache supdb-nocachezpages 10000000 --reps 6 --bound 1073741824
  --passes load,read,read-threaded,scan,scan-threaded,mixes --ops-div 10`, at
  `18c3a30`.
- Three million keys in memory: scans 0.25-0.30x, point reads 0.17-0.19x, the
  mixes 0.19-0.74x. The same at `3000000`, with no bound.

### Form files built as partitions land

Under `ZPages::Always`, which is not the default, a background thread builds a
partition's form file as it lands (`Options::zpages_eager`), so the sync that
ends a load does not: the ordered load reads 1.2-1.3x, its sync about 0.5 s
against 1.6. The shuffled load is level, with 4-8 builds of 25 thrown away.
`pair.sh supdb-nocachezpagessettle supdb-nocachezpages 3000000 --reps 6 --passes
load --ops-div 10`, at `18c3a30`.

### The handle's memo of decoded groups

Each reader handle keeps up to 8 MiB of decoded groups (`Options::zpages_memo`).
A group enters it at its second touch; a first touch decodes only as far as the
read goes (`Options::zpages_point_part`), and a handle remembers where its keys
lay (`Options::zpages_point_keys`).

- The memo reads the Zipfian C about 1.5x and E about 3x in memory at three
  million keys, uniform reads level. `pair.sh supdb-nocachezpages
  supdb-nocachezpagesnomemo 3000000 --reps 6 --passes load,read,mixes --ops-div
  10`, at `18c3a30`.
- The partial decode reads the read pass 1.39x and 1.24x and C 1.38x and 1.21x
  over a whole decode, and the key table C 1.02-1.19x. `bench ab --arms
  supdb,supdb-zpointwhole --size 10000000 --bound 1342177280 --passes $ROW
  --ops-div 10 --reps 3` and the same of `supdb,supdb-znopointkeys`, swapped, at
  `f0093bd`.
- A walk's partial decode opens 0.65-0.88 groups a scan in part, at 58-59% of
  their bytes; its rate does not resolve. `bench ab --arms supdb,supdb-zwalkwhole
  --size 10000000 --bound 1342177280 --passes $ROW --ops-div 10 --reps 1`, at
  `3ff359e`.

### The fence's seek and the cursor's walk

A covered partition is searched by its form's fence, and a walk holds its group
across unsealed keys through one cursor (`ZCursor::walk_until`).

- The fence reads the scan pass 1.2x on one thread and 1.1x on two, against the
  ordered index's heads. `pair.sh supdb-nocachezpages supdb-nocachezpagesheads
  10000000 --reps 6 --bound 1073741824 --passes load,scan,scan-threaded,mixes
  --ops-div 10`, at `18c3a30`.
- The cursor reads E 1.8-1.9x in memory and 1.6x out of core, against a walk by
  rank. `pair.sh supdb-nocachezpages supdb-nocachezpagesrankwalk 3000000 --reps 6
  --passes load,scan,mixes --ops-div 10`, and the first command's bound and
  passes, at `18c3a30`.
- Asking at every walk for its pages ahead (`Options::zpages_scan_prefetch`)
  stays off: it reads the first scan pass 1.2x and the warm ones 0.94-0.98x. A
  handle asks by itself while its scans fault. The first command with
  `supdb-nocachezpagesprefetch`, at `18c3a30`.

### The block cache reads through the form

The block cache builds from the form file where a partition has one, because a
second form pays only if the other paths leave the records alone.

- Reading raw records beside the form loses every read cell at five million keys
  under 640 MiB, the mixes at 0.2-0.65x. `pair.sh supdb-nocacheautozpages
  supdb-cache64tofitautozpages 5000000 --reps 3 --bound 671088640 --passes
  read,read-threaded,scan,scan-threaded,mixes --ops-div 10`, at `3df2036`.
- Through the form every mix beats the store with no cache, E at 1.4x and 1.8x.
  The same command at `642840f`.
- Copies of often-walked blocks are not made beside the form: they read E
  0.7-0.8x. `pair.sh supdb-cache64tofitautozpages
  supdb-cache64tofitautozpagespromote 5000000`, the same options, at `436040c`.

### The controller

[The design](design.md) gives the rules of `ZPages::Auto`, the default.

- In memory it does nothing: no cell resolves, and no build, sample or install
  happens. `pair.sh supdb supdb-autozpages 100000 --reps 12`, and at 300000, two
  sittings, at `ed734a8`.
- At five million keys under 640 MiB it installs the form in every rep, 30-45 s
  after the first read, and is level with the forced form from then on. `pair.sh
  supdb-nocachezpages supdb-nocacheautozpages 5000000 --reps 3 --bound 671088640
  --passes load,read,read-threaded,scan,scan-threaded,mixes --ops-div 10`, at
  `9f24e20`.

### Builds ahead at the landings

Once the raw records pass half the memory for file pages (*the budget* from here
on, and *M_p* in the design; `Options::zpages_land_pct`) form files are built as
partitions land, the oldest first and never beside a merge, and wait while scans
are near (`Options::zpages_land_scans_far`). Buying the form is then an attach
(`Options::zpages_attach_eager`).

- At five million keys under 640 MiB the form is in 2.2 s after the load against
  40-80: the read pass reads 1.31-1.39x, threaded reads 6.3-7.9x and scans
  7.9-8.8x. The ordered load pays 0.85-0.89x, and the shuffled one reads
  0.99-1.04x. `pair.sh
  supdb-cache64tofitautozpagesdropland50 supdb-cache64tofitautozpagesdrop 5000000
  --reps 3 --bound 671088640 --passes
  load,read,read-threaded,scan,scan-threaded,mixes --ops-div 10`, at `5971f16`.
- Waiting while scans are near reads the pass after ten percent 2.2x and 1.4x at
  ten million keys under 1.25 GiB. `bench ab --arms supdb,supdb-landnearscans
  --size 10000000 --bound 1342177280 --ops-div 30 --reps 1`, at `5648ab5`.
- Two builders (`Options::zpages_ahead_builders`) read C 1.46x and 1.39x over
  one. `bench ab --arms supdb,supdb-zahead2gap --size 10000000 --bound 1342177280
  --passes load,mixes --ops-div 1 --reps 2`, swapped, at `671ed1d`. Beside a
  load the second starts only once the first leaves landings waiting.

### Form files built at a merge's finish

A merge's thread starts a build of each output it renames in
(`Options::zpages_build_at_finish`), where the store is past the share above, so
the form covers what merges write. At ten million keys under 1.25 GiB every pass
of the sweep but the full rewrite's is faster in all eight pairs (the clean
store's 2.4-3.0 s against 3.5-3.8), with the bursts within 6%.
`bench ab --arms supdb,supdb-zfinish --size 10000000 --bound 1342177280 --passes
load,lag --ops-div 1 --reps 2`, swapped, at `4dc34f1`.

### The hot partitions served raw

The budget's spare room goes to the hottest partitions' raw records
(`Options::zpages_hot_raw`): one half again hotter than the median is released
from its form once nine tenths of its raw pages are resident, and goes back in
the same two steps.

- In memory the form answers a point read at 2.6x the raw form's time and a scan
  of fifty at 2.5x, which is what there is to win. `bench ab --arms
  supdb,supdb-cache64tofitzpages --size 3000000 --passes load,mixes --reps 2`, at
  `49a7551`.
- At ten million keys under 1.25 GiB the policy reads E 1.34x and 1.38x and F
  1.08-1.22x. `bench ab --arms supdb,supdb-znohotraw --size 10000000 --bound
  1342177280 --passes load,read,read-threaded,scan,scan-threaded,mixes --ops-div
  10 --reps 2`, at `b23ee73`.
- Going back in two steps reads the scrambled E 1.72x, and 1.21x in a second
  sitting with the arms swapped and the lag sweep after the mixes. `bench ab --arms
  supdb,supdb-zbacknow --size 10000000 --bound 1342177280 --passes $ROW --ops-div
  10 --reps 2`, at `05008c0`.

### Groups in a page, and the codec

A form page holds up to sixteen groups of 2 KiB of records
(`zpages::ZGROUP_BYTES`), each compressed alone, so a point read decodes one.
They are [LZ4](https://github.com/lz4/lz4) by the engine's own coder
(`db::zlz4`), because no other codec pays at this size.

- A page as one group decodes in 3.6 µs; as four it takes 1.0 µs and 6% more
  bytes, as eight 0.55 and 12%, as sixteen 0.32 and 24%. `cargo run --release
  --features lz4-c --example zdecode -- --size 300000 --split 1,2,4,8,16,32` in
  `bench/`, at `02c2d64`.
- LZ4's fast parse stores 0.593 of the records. Zstandard stores 0.51-0.58 and
  decodes 1.5-2.3x slower; Snappy decodes 1.2x slower; LZAV takes 0.89 of the
  time for 1.3x the encoder's CPU. `cargo run --release --features codecs
  --example zcodec -- --size 300000` in `bench/`, at `cd2ee19`.
- The engine's decoder counts 3,355 instructions a group against
  [`lz4_flex`](https://github.com/PSeitz/lz4_flex)'s 4,112 and liblz4's 3,438.
  `cargo run --release --features lz4-c --example zdecode -- --size 1000000
  --rounds 11`, at `16b6893`.
- The fence is searched by words before keys (`ZFence::above_by_word_wide`), 3.9%
  of E's thread against 6.3%. `perf record -e cpu-clock -F 499` over `bench ab
  --arms supdb,supdb-fencekeys --size 10000000 --bound 1342177280 --passes
  load,mixes --ops-div 1 --reps 1`, at `016ee12`.

### The coding is the selector's

A form file is coded in blocks, or by record with its values left raw where the
model says those fault nothing within the fill share of the budget
(`zselect::choose_coding`, `FORM_FILL` 85%). It names its own coding, and the
controller does not recode a file it serves.

- Chosen at the whole budget, one pass of four builds 29 raw files that do not
  fit, and C takes 8.8 s against 3.2-3.4. `bench ab --arms supdb,supdb-mergeahead
  --size 10000000 --bound 1342177280 --passes load,mixes --ops-div 1 --reps 2`,
  at `cb4f02a`; at the fill share all four pick blocks, at `a12f8a2`.
- At five million keys raw values are picked at 720 MiB, and read 1.2-7.7x at 736
  MiB. `pair.sh supdb-cache64tofitautozpagescodingfixed
  supdb-cache64tofitautozpages 5000000 --reps 5 --bound N --passes
  read,read-threaded,scan,scan-threaded,mixes --ops-div 10`, N 671088640,
  754974720 and 771751936, at `04f1808`.
- Coding hot partitions again reads E 0.87x, in one sitting. `bench ab --arms
  supdb,supdb-zrecodeauto --size 10000000 --bound 1342177280 --passes load,mixes
  --ops-div 1 --reps 2`, at `bd6d9f4`.

### The raw files dropped once a form serves

Once a form serves a partition its raw file and ordered index are dropped from
the page cache (`Options::zpages_drop_raw`), and the index again a second later
(`Options::zpages_drop_again`), for the pages the first drop left, under
writeback or held by another. A drop that finds pages still dirty by the
kernel's count is owed again, six times at most.

- The drop frees 123 MiB beside a form of 373, and reads the read pass
  1.07-1.10x. `pair.sh supdb-cache64tofitzpages A 5000000 --reps 5 --bound
  671088640 --passes read,read-threaded,scan,scan-threaded,mixes --ops-div 10`, A
  each of `supdb-cache64tofitzpagesdrop` and `supdb-cache64tofitzpageshot4drop`,
  at `90530a9`.
- The second reads B, C and D 1.07-1.23x and the scrambled A and D 0.88-0.92x
  under 1.25 GiB; under 1 GiB B 0.91x and 0.94x and the scrambled E 1.19x and
  1.13x. `pair.sh supdb-zdropagain supdb 10000000 --bound N --passes $ROW --reps
  3 --ops-div 10`, at `585f4e4`.

### The stride form

Where a partition's keys are a fixed prefix and a run of numbers, each with one
value of one width, the stride form holds the values alone, so a point read
computes its value's place and reads one or two pages. A build asks for it where
the values and the level-0 pieces fit the budget, or are past it by no more than
the block form's decodes are worth, where the block form is no smaller, and
where no budget can be read (`Options::zpages_stride_room`), and the segment work
converts a partition once the saving would repay it
(`Options::zpages_stride_convert`).

- At ten million keys under 1.25 GiB, against the block form alone, every cell
  taken but the ordered load read ahead in both orders of the arms: reads
  2.16-3.8x, scans 1.79-2.24x, C 3.77x and 2.42x, D 2.63x and 2.76x, A 1.22x and
  1.15x, E 1.13x, the scrambled mixes 1.23-3.07x. `pair.sh
  supdb-zstridealldropagaincdrop supdb 10000000 --bound 1342177280 --passes $ROW
  --ops-div 10 --reps 4`, at `9e47454`.
- Neither load is told apart from the block form's there: the ordered 0.97x
  [0.93, 1.01] and the shuffled 0.97x [0.94, 1.00], at 95% over the pairs, each
  behind in 12 of 16 pairs. The processor time an operation is 0.64x in order,
  and 0.99x and 0.92x shuffled. The bytes on disk, read after the ordered load
  alone, are 1.12-1.13x, the difference all form files. `pair.sh supdb
  supdb-zloadend 10000000 --bound 1342177280 --passes load --ops-div 10 --reps 8
  --pairs load`, two sittings with the arms swapped in the second, at
  `cf6f8ed23`.
- At three million keys under 1.25 GiB, where every form fits, it reads point
  reads 1.2-1.85x of the raw form, C 1.9-2.2x and D 1.5-1.7x, and A and E
  0.7-0.8x. `pair.sh A B SIZE --bound BYTES --passes $ROW --reps 1 --ops-div 10`,
  A and B among `supdb-cache64tofitzstridedrop`, `supdb-cache64tofitzpagesdrop`,
  `supdb-cache64tofit` and `supdb-nozpages`, at `3a99f41`.
- Converting in after a load of block forms (`ZStride::Chosen`) is worse, C 0.90x
  and 0.59x. `pair.sh supdb-zstrideconv supdb 10000000 --bound 1342177280
  --passes $ROW --reps 1 --ops-div 10`, at `52c6d51`.
- In memory no form is built. The first command at `300000`, `100000` and
  `10000` with no bound.

### The load's end: dropped files asked back, the crossing's raw ask

A form file its build dropped is asked for whole where it is taken into use
(`Options::zpages_ask_dropped`), and as a load crosses the budget the raw pages
of partitions with no form file are asked for first
(`Options::zpages_cross_asks_raw`).

- The first read pass after a load of ten million keys under 1.25 GiB takes 3,550
  major faults against 26,407, of which 22,067 were in two form files. `perf
  record -e major-faults -c 1 -d -k CLOCK_MONOTONIC` over `bench ab --arms
  supdb-zstrideroomconv,supdb --size 10000000 --bound 1342177280 --passes
  load,read --reps 1 --ops-div 10`, at `c24b7cd`, and `--arms
  supdb-zstrideroomconvaskhot,supdb-zaskdropped` at `1e7ba94`.
- That pass reads 1.33x and 1.24x under 1 GiB and level under 1.25 GiB. `pair.sh
  supdb-zloadend supdb 10000000 --bound 1073741824 --passes $ROW --reps 3
  --ops-div 10`, and `--bound 1342177280`, at `aef7a0a`.
- The lag sweep takes 0.92x and 0.75x of the time. `pair.sh supdb-zloadend supdb
  10000000 --bound 1342177280 --passes load,lag --reps 3 --ops-div 10`, at
  `585f4e4`.

### The settle names a covered key's block by the top level

The settle finds a covered key's block from the ordered index's top level, in
memory (`OrdIndex::floor_stride`), and asks the form only on a tie. The pass after
one percent reads 1.46x and 1.72x at ten million keys under 1.25 GiB, its first
scan 36-106 ms against 129-212, and after ten percent 1.04x and 1.19x.
`bench ab --arms supdb-settlespan,supdb --size 10000000 --bound 1342177280
--passes load,lag --ops-div 10 --reps 2`, and swapped in the row's order, at
`9a9f812`.

### The sparse stride form, an arm

For numbers with gaps, a stride form holds the values at their stride and each
key's number beside them (`Options::zpages_stride_sparse`). It is off. Asked at
every build over ten million random ids, it reads the read pass 1.38x and 1.96x
and the scrambled E 0.53x and 0.66x under 1.25 GiB, and overshoots under 1 GiB,
the read pass at 0.68x and 0.60x (`pair.sh supdb-zsparse supdb 10000000 --bound N
--passes $ROW --keys ids --reps 3 --ops-div 10`, at `6d692f4`). Asked within the
fill share it moves four to six partitions under 1.25 GiB and none under 1 GiB
(the same at `529a062`).

## Threads and publishing

### Bursts lent to the upkeep thread under the held log

Under `SyncPolicy::Explicit` and `SyncPolicy::Unlogged` a burst's batches go to
the upkeep thread, and the first scan after files what the thread had not
(`Options::held_bursts_lend`). A buffered commit made near reads files its own
(`Options::upkeep_inline_bursts`).

- Lent, a burst at three hundred thousand keys takes 100 ms and the pass after it
  84; filed by the commits, 297 and 9.4. `bench ab --arms
  supdb-heldnoframes,supdb-heldfiles --size 300000 --passes load,lag --reps 4`, at
  `3f413cd`.
- At a hundred and three hundred thousand keys the bursts read 1.9-3.6x and the
  passes after them 0.70-0.92x, 0.31-0.58x and 0.09-0.18x after one, ten and a
  hundred percent; the sweep's weighted time is 0.78-0.92x. `pair.sh
  supdb-heldnoframes supdb-heldfiles SIZE --passes
  load,read,mixes,mixes-scrambled,lag --reps 5`, at `3f413cd`.
- For buffered commits, filing keeps the passes 1.8-3.5x faster and gives up
  bursts 1.4-4x faster and a weighted sum of 0.43-0.90x. `pair.sh supdb-ingest
  supdb-ingestlendbursts SIZE --passes load,lag --reps 8`, at `37ea8f2`.

### The pass after a lent burst

The upkeep work has one holder at a time, so nothing else files writes while a
scan holds it, and the first scan files all that the thread left. Filing only
what the scans walk would still be most of that: a pass of random scans walks
1-1/e of the keys (0.632), and at three hundred thousand keys 0.630 of the
writes left were to those. `LAG_TRAIL=1 LAG_PCTS=0,100
bench/target/release/examples/lag_only supdb-heldnoframes SIZE 4`, at `c57cda5`.
Given a tenth of a second first, the pass is level with a filed store's, 6.0-9.3
ms against 7.2-9.6 (`LAG_WAIT_MS=W` before the same command).

### A syncing commit paced in core

In memory, a syncing commit made near reads returns once the upkeep thread
trails by at most a quarter of a percent of the keys, or by one batch where that
is more (`Options::upkeep_pace_syncs_bp`). A commit that has waited fifty
milliseconds returns with at most four times that behind. Where a scan is the
likelier next operation it waits for the whole of its batch, a small one too. In
all the commits are held for one second and a quarter of the time and no more
(`PaceLeft`).

A burst over one, ten and a hundred percent of three million keys, behind
the writer's own scans, is held for up to 0.40, 0.16 and 1.7 s where nothing
bounds it, and at any of its commits for at most 0.54 s past a quarter of its
time so far, so the bound lets none of them go: the first scan after the
full rewrite takes at most 2.1 ms with it and without. At ten million keys the
bursts are held for up to 0.79, 1.0 and 3.7 s, and at most 0.58 s past the
quarter: what comes back grows with the burst's time, so the second does not
have to.
`pace_probe 3000000 burst DIR` in `bench/`, and 10000000, three runs a side by
turns, the bound's side at `47cfe35c6` and the other at `92d8ef64d` with the
probe laid in.

Beside a handle that scans without a pause no burst ends. Three shuffled
passes over three million keys under a memory limit of 1,024 MiB, no memory
stated, four runs a side by turns. `eee5b8bca` has the pace without the bound
and gives it up for the compact form early in the load:

| | `eee5b8bca` | `92d8ef64d`, no bound | the bound |
|---|---|---|---|
| values that do not compress, s | 20-23, one killed | 69-114 | 20-21 |
| of them held, s | 6-8 | 52-80 | 5 |
| scanned beside, million entries/s | 2-22 | 77-87 | 69-85 |
| values all alike, s | all four killed | 41-120 | 25-56 |
| of them held, s | | 19-79 | 5-6 |
| scanned beside, million entries/s | | 8-19 | 5-6 |

The bound is bought with those scans: where they are short and at random
places they read about a third of what they did, by the medians.

Over the same passes in the keys' own order the pace holds the commits for
about 2 s in all three, and the bound costs and buys nothing: 8.3-11.1 s with it
against 9.0-9.6 at `92d8ef64d` and 9.3-9.8 at `eee5b8bca` where the values do
not compress, two runs a side, and 10.2-17.9 against 9.6-13.7 and 11.0-11.4
where they are all alike, nine runs a side and two at `eee5b8bca`, medians 10.9
and 10.4 s; the scans read 176-187 million entries/s against 188-223 and
158-167, and 6.7-14.7 against 6.9-12.0 and 6.2-7.9.
`pace_probe 3000000 random DIR`, `alike`, `random-ordered` and
`alike-ordered`, the same commits, each run in a memory group of its own.

- At three million keys under 1.25 GiB the pass after a full rewrite reads 3.29x
  and 2.43x, and the bursts pay 0.70-0.86x. With no bound, at a million and three
  hundred thousand keys, the pass reads 1.43x and 1.20x and the burst 0.83x and
  0.91x. `bench ab --arms supdb-nopacesyncs,supdb --size 3000000 --bound
  1342177280 --passes load,lag --ops-div 10 --reps 3`, and swapped in the row's
  order, at `71554b8`.
- The pace holds until the compact form comes in. Stopped at the first sign of
  pressure instead, the pass takes 37-392 ms against 15-25. `bench ab --arms
  supdb,supdb-pacesyncsraw --size 3000000 --bound 1342177280 --passes $ROW,lag
  --ops-div 10 --reps 3`, swapped, at `ac7a816`.

### A small batch settled at its commit

With a scan since the last commit, a commit that does not sync settles a small
batch itself, so that the next scan finds it done, but only where the upkeep
thread has filed all it was lent before (`Lend::caught_up`). Behind, the thread is
most often in a pass, and the commit would wait that out and then settle
everything the thread was behind by. The batch is lent there instead.

A million keys, a burst of twenty thousand writes, a scan, a commit of a hundred
writes and the next scan of 500 entries, three runs a side by turns: the small
commit takes 4 µs against 52-56 ms, and the scan after it 49-51 µs against
88-97. `pace_probe 1000000 behind DIR` in `bench/`, at `9aa391dae` and at
`146963a90`, before the condition, with the probe laid in.

A commit that seals hands its upkeep over a second time as one that does not
sync, so a store that syncs every commit gains too. Three shuffled passes over
three million keys with values all alike, beside one scanning handle under a
memory limit of 1,024 MiB, five runs a side by turns:

| | before | with the condition |
|---|---|---|
| commits waited for a pass, s | 0.5-4.7 | 0.0 |
| commits over 200, 400 and 600 ms, in all | 12, 5, 4 | 16, 1, 0 |
| longest commit, ms | 181-946 | 182-518 |
| time in all, s | 18-39 | 19-44 |

At a million keys under 330 MiB beside four handles it buys nothing that shows:
9.4 s at the median before and 10.3 with it, the longest commit 1.0 and 1.2 s,
three of 22 runs killed on each side. The commits there wait for merges.
`pace_probe 3000000 alike DIR` and `pace_probe 1000000 alike DIR 4`, the same
commits, each run in a memory group of its own.

## Crashes

### An open checks its segments on up to eight threads

An open under `KeyCheck::AtOpen` checks each segment's key section, most of the
store, on a thread a core, eight at most, and a store under 16 MiB on one. At
three million shuffled keys a cold open reads its 462 MB in 163-199 ms against
253-268 on one core. The rest of a cold open is the device's.
`RESTART_SHUFFLED=1 cargo run --release --example restart -- DIR 3000000 2
supdb:open`, and under `taskset -c 0`, at `650e6be1`.

### A run finished in place at the open

An open finishes a run of ordered ingest in its own file, writing the index
behind the records (`SegmentWriter::resume_run`). It counts 180 million
instructions against 754 for one that copies the run, and takes 62-75 ms against
190-290.
`bench/examples/reopen.rs`, whose head has the steps, at `072d722` and at
`c7fc5ce`.

## Memory

### The frozen tables bounded by bytes

A commit whose seal would freeze past an eighth of the available memory waits for
the oldest seal to land (`Options::frozen_bytes`). At ten million keys under 1
GiB a bound by count alone is killed in three sweeps of twelve and this one in
none of 24, and the clean store's pass reads 1.02-2.1x.
`bench/scripts/pair.sh supdb-heldpart supdb-heldpartfrozencount 10000000 --bound
1073741824 --reps 3 --ops-div 10 --passes load,lag`, twice, at `a22f7eb`.

### The upkeep pass gives up its forms when asked

The settle looks between writes for the writer's ask
(`Options::settle_apply_looks`), so in a full rewrite out of core it gives its
forms up at once instead of holding them through the burst. Deaf to it, a rewrite
of ten million keys under 1.25 GiB is killed in one rep of eight (`bench run
--scale ooc --bound 1342177280 --arms supdb-heldpartapplydeaf --bottom 10000000
--reps 8`, at `d682bb7`). With the look none is, and the peak is 638-802 MB (the
same of `supdb-heldpart`, at `09e3bc5`).

### The engine's blocks and jobs' arrays mapped from the kernel

Blocks, indexes and a job's vectors of 128 KB or more are mapped from the kernel
(`blocks::MAP_FROM`, `blocks::BigVec`), so dropping one returns its memory and no
ended thread's arena keeps it.

- Left to glibc as it ships, the process holds 150-620 MB more than it uses
  through the lag sweep, against 0-135 with large blocks mapped.
  `GLIBC_TUNABLES=glibc.malloc.mmap_threshold=1048576:glibc.malloc.trim_threshold=4194304
  bench ab --arms supdb,supdb-nocache --size 10000000 --passes load,lag --reps 1
  --ops-div 10`, and without it, at `f2381c3`.
- Mapping the jobs' arrays reads the pass after a full rewrite 1.16-1.62x at ten
  million keys under 1 GiB, and holds 21-30 MB after a load of three million
  against 45-108. `bench/scripts/pair.sh supdb-jobsmapped supdb 10000000 --bound
  1073741824 --reps 2 --ops-div 10`, and at three million with `--reps 6 --passes
  load,lag`, at `ca2306e`. In memory the loads are level (`pair.sh
  supdb-jobsmapped supdb 300000 --reps 6`, at `c7570a9`).

### The allocator's threshold is the process's

The library sets no allocator threshold (`Options::malloc_mmap_threshold` zero),
since the allocator is the host's.

- One would pay over random ids: at ten million keys under 1 GiB the scrambled
  mixes read 1.05-1.45x and the scans after them 1.34-1.43x. `pair.sh
  supdb-mmapthr supdb 10000000 --bound 1073741824 --passes $ROW --keys ids --reps
  2 --ops-div 10`, swapped, at `b1ffdf6`. Over numbered keys the one-thread reads
  gain 1.42x and 1.29x and A and B lose 0.90-0.94x (without `--keys ids`, at
  `585f4e4`).
- A handle's memo in one mapped slab (`Options::zpages_memo_slab`) divides the
  same way: over ids the scrambled mixes read 1.19-1.85x, and over numbered keys
  the scrambled C and F 0.81-0.91x. `pair.sh supdb-zmemoslab supdb 10000000
  --bound 1073741824 --passes $ROW --reps 2 --ops-div 10`, with and without
  `--keys ids`, swapped, at `b1ffdf6`.

### The log drops synced frames from the page cache

The log drops what a sync covered from the page cache, a megabyte at a time
(`drop_synced`). At ten million keys under 1.25 GiB it holds 2 MiB there against
101-102, the form stays resident, and E reads 1.53x and 1.22x; the write mixes'
commits take 2-10% longer.
`bench ab --arms supdb,supdb-waldrop --size 10000000 --bound 1342177280 --passes
load,mixes --ops-div 1 --reps 2`, swapped, at `7389614`.

### The group's kernel memory

A memory group is charged for kernel memory too, and a page cached because it was
written carries a buffer head a block, where one read back carries none. So a
conversion drops its file as it writes it and asks for it back
(`Options::zpages_convert_drops_output`): the group's kernel memory falls from
14-22 MB to 9.3-9.7, and the two-thread reads read 1.30x and 1.19x.
`pair.sh supdb-zstridealldropagaincdrop supdb-zstridealldropagain 10000000
--bound 1073741824 --passes $ROW --reps 6 --ops-div 10`, at `9e47454`, read by
today's `python3 scripts/groupmem.py`, whose head has the steps.

### Forms fitted when the store is short of memory

The segment work asks once a second whether the partitions' raw bytes exceed the
budget, and fits the forms only where they do (`Options::forms_fit_when_short`).
A look that finds it short starts the trim thread, where nothing has before. At
ten million keys under 1.25 GiB E reads 1.11x and 1.31x and the point mixes do
not resolve. `bench ab --arms supdb,supdb-fitshort --size 10000000 --bound
1342177280 --passes load,mixes --ops-div 1 --reps 2`, at `6658da4`.

### A store loaded beside scans in a container

Three million keys of 100-byte values, some 350 MB of records, in a memory group
of the size named and no swap. In the first row the keys are written three times
over at full speed, a commit a thousand, beside two handles that scan without a
rest. In the other two they are loaded once and settled, and then keys drawn at
random are written at full speed for 50 seconds, a commit two hundred, beside
two handles that rest a millisecond between scans. So the first row is not to be
compared with the others. The first two state nothing
(`Options::memory_budget`), and the third states 128 MiB. Medians, with the
range, over the runs that finished; the peak is of the process's own memory,
anonymous and shared. `bench/examples/beside_scans.rs`, the first row at
`4b7543413`, and the other two by turns at `bab8981e4`:

| Group | Options | Runs | Killed | Peak, MiB | Commits/s | Scans/s | Longest commit, s |
|---|---|---|---|---|---|---|---|
| 1,024 MiB | `passes 3000000 3 0 DIR 1000 2 0 0` | 24 | 0 | 804 (688-968) | 594 (479-698) | 8,899 (4,318-23,954) | 0.074 (0.052-0.378) |
| 276 MiB | `writes 3000000 50 0 DIR` | 24 | 4 | 247 (216-270) | 612 (381-768) | 215 (173-451) | 0.50 (0.43-0.74) |
| 276 MiB | `writes 3000000 50 128 DIR` | 24 | 5 | 258 (188-269) | 1,010 (863-1,165) | 90 (79-185) | 0.44 (0.10-0.57) |

None killed in 24 runs still allows a rate of up to about one in eight. Under
276 MiB a statement is not shown to change how often a run is killed: earlier
sittings of 24 runs lost none with nothing stated, at `4b7543413`, and three
with 128 MiB, at `bab8981e4`. It does move the work: the writer commits 1.65
times as fast, and the scans run at 0.42 of the rate.

Three hundred thousand of the same keys, some 35 MB of records, written ten
times over at full speed, a commit a thousand, beside two handles that scan
without a rest, nothing stated, at `d6f4368b`:

| Group | Options | Keys a scan | Runs | Killed | Peak, MiB | Commits/s | Longest commit, s |
|---|---|---|---|---|---|---|---|
| 192 MiB | `passes 300000 10 0 DIR 1000 2 0 0` | 500 | 12 | 0 | 147 (136-161) | 388 (263-429) | 0.117 (0.069-0.148) |
| 192 MiB | `load 300000 10 0 DIR` | 200,000 | 12 | 0 | 153 (142-170) | 455 (423-484) | 0.152 (0.093-0.237) |
| 128 MiB | `load 300000 10 0 DIR` | 200,000 | 12 | 0 | 106 (90-120) | 531 (417-612) | 0.112 (0.071-0.182) |

Of what the writer replaces, a scan long by its limit keeps what stood as it
began, and a bounded part of the block cache, however long it takes
(`Reader::scan`).

### The block cache's budget grows into the room

The block cache, which holds merged results of scans, takes an eighth of the
memory available (`Options::scan_cache_auto`),
grows into the room the partitions leave (`Options::scan_cache_auto_room`), and
takes the raw records' place where a copy of every block fits and no point read
is near (`Options::scan_cache_copies_fit`).

- An eighth alone takes the pass after a full rewrite 433 ms at three million keys
  under 1.25 GiB, against LMDB's 27, and no limit at all 36-38. `bench ab --arms
  supdb,lmdb-nordahead --size 3000000 --bound 1342177280 --passes load,lag
  --ops-div 10 --reps 1`, at `6ae0570`, and `--arms supdb,supdb-cachenoauto` at
  `034edc8`.
- Grown into the room the pass takes 45-80 ms against 304-525 (`--arms
  supdb,supdb-cacheeighth --reps 2`, at `7310dd0`), and with copies fitted 14-27
  in 11 of 12 against 64-832 (`pair.sh supdb-copiesfitchain supdb` in the same
  shape, at `e57fc5c`).
- A store is near the `Db`'s own point reads for as many writes as there were of
  them, a sixteenth of its keys at the least and two stores' at the most, and
  near a handle's for two stores' whatever their number (`PointsNear`). Held
  near for two stores' after the `Db`'s own too, three hundred thousand of them
  before a full rewrite of three million consecutive numbers under 1 GiB kept
  the records' place from the copies through all of it, and the pass after it
  ran at a tenth of LMDB's. By their number it runs at 1.98 and 2.08 times
  LMDB's: `pair.sh supdb lmdb-nordahead 3000000 --bound 1073741824 --passes lag
  --ops-div 10 --reps 6`, at `6ad03f8a6`. After as many point reads as the
  rewrite writes it runs at 0.23 and 0.37: `--passes read,scan,lag --reps 2` and
  no `--ops-div` ([open](../ROADMAP.md#cells-a-comparator-wins)).
- The copies then hold the memory the records had, and the point reads after the
  scans wait for the records to be read back. Over three million consecutive
  numbers they ran beside a rewrite at 0.94 million a second against 1.26 where
  the store stays near for two stores' worth, six runs of seven reading 110 to
  137 bytes an operation from disk, against one of seven. The full rewrite
  before them took 3.5 s against 4.3, and the scans between ran at 32 million
  entries a second against 1.6. `bench run --scale ooc --bound 1073741824 --arms
  supdb --bottom 3000000 --top 3000000 --reps 1 --passes load,lag,beside`, at
  `2e3f4535d` and `15b5e3a39` by turns, medians of seven each.

### Copies a rewrite keeps

The copies of the blocks scans walked are kept current while the store is
written over, and under a memory limit they have the records' place. A landing
then waits for the device on their account: it places each block's bounds in the
piece that lands by the keys' heads, and where the key a block begins at was
written again the heads tie and the key is read from its record (*Block
boundaries placed by the ordered index's heads*). A full rewrite of three million
random ids read some fifty thousand of them, on the one thread every landing goes
through. The merges fell behind, and the scans after the rewrite read the pieces
they had not come to. What the landings wait for those records now counts against
the copies as what the reads wait for theirs does, and the store gives the copies
up once the two come to what making every copy again would take
(`Db::unscanned_look`).

| Keys | Limit, GiB | Counted | Stores | Kept the copies | Slow scans | Full rewrite, s | 3,000 scans after, s |
|---|---|---|---|---|---|---|---|
| random ids | 1 | yes | 192 | 7 | 0 | 3.85 | 0.163 |
| random ids | 1 | no | 192 | 101 | 60 | 4.46 | 0.368 |
| random ids | 1.25 | yes | 40 | 8 | 0 | 3.81 | 0.155 |
| random ids | 1.25 | no | 40 | 7 | 0 | 3.71 | 0.161 |
| consecutive numbers | 1 | yes | 180 | 178 | 1 | 4.97 | 0.102 |
| consecutive numbers | 1 | no | 180 | 177 | 0 | 4.99 | 0.101 |
| consecutive numbers | 1.25 | yes | 40 | 38 | 0 | 4.58 | 0.103 |
| consecutive numbers | 1.25 | no | 40 | 38 | 0 | 4.57 | 0.103 |

Means. Scans are slow where each reads three pages or more from the device. The
bursts of one and ten percent before the rewrite, and the scans after them, are
level. `bench ab --arms supdb,supdb --size 3000000 --keys ids --bound 1073741824
--ops-div 10 --reps 1 --passes lag`, two equal stores a run, without `--keys
ids` for the consecutive numbers, at `9b51af65`, by turns with the same program
made to leave the landings' waits uncounted
(`handover/look/look3.patch`, `look.sh`, at `28e3aca5`): on six machines for
random ids under 1 GiB, on two for consecutive numbers there, and on one under
1.25. At ten million keys (`--size 10000000`, five runs of each for both kinds
of key under both limits), the copies go as the rewrite begins, by the writer's
lead (*The upkeep pass gives up its forms when asked*), counted or not, and the
two are level.

### Heads held in memory for partitions left raw

A partition left to the raw form has its ordered index's heads copied into the
process and the mapping's pages let go (`Options::heads_owned`), once the store's
files pass the fill share of the budget.

- The settle's step takes 3.3-3.4 s against 4.5-4.6 at three million keys under
  1.25 GiB. `bench ab --arms supdb,supdb-headsmapped --size 3000000 --bound
  1342177280 --passes load,lag --ops-div 10 --reps 8`, swapped, at `7b90eb8`.
- With packed copies, the pass after a full rewrite reads 1.32x and 1.34x in the
  row's order and E 1.13x and 1.17x. `bench/scripts/pair.sh
  supdb-copypackedheads supdb 3000000 --bound 1342177280 --reps 6 --ops-div 10
  --passes $ROW,lag`, at `a71258f`.

### Files asked back for the scans

Out of core, scans that come back after a quarter of a second without one have
the form files under nine tenths resident asked for whole, those that fit, on a
thread of their own, once no merge is in flight. The raw files are asked for
within the group's room, at a `settle` and where the block cache gives up its
blocks.

- Of the 11,939 major faults of a pass, 11,600 are in the form files (`perf record
  -e major-faults -c 1 -g -d` between the pass's marks, at `52b488c`). Asked back,
  the passes after one and ten percent read 1.21-1.81x at ten million keys under
  1.25 GiB. `bench ab --arms supdb-norewarm,supdb --size 10000000 --bound
  1342177280 --passes load,lag --ops-div 10 --reps 2`, and in the row's order, at
  `cd01ed1`.
- Raw files asked back and mapped read the clean store's pass in 12-15 ms against
  121-201 at three million keys under 1 GiB. `bench/scripts/pair.sh
  supdb-zrewarmrawmaps supdb 3000000 --bound 1073741824 --reps 8 --ops-div 10
  --passes load,lag`, at `4c0e886`.
- The allocator is not trimmed first (`Options::zpages_rewarm_trims`). Trimmed,
  the full rewrite's pass reads 1.29x and 1.12x, and the pass after ten percent
  0.80x and 0.73x. `bench ab --arms supdb-rewarmtrim,supdb --size 10000000
  --bound 1342177280 --passes load,lag --ops-div 10 --reps 2`, swapped, at
  `0f23188`.

## Beside the comparators

The committed rows hold every cell against each comparator. Here is what they do
not say: why a cell stands where it does, and a shape they do not hold.

### Beside RocksDB and LMDB in memory

What one read costs each engine at a million keys, over the store its ordered
load leaves: a point read, a scan of a hundred entries, and a scan of fifty after
the updates of mixes B, A and F, whose hot keys are adjacent. The instructions,
the loads and stores and the misses of a 48 KiB first-level cache are
callgrind's; the time is of one run without it.

| | Supdb | LMDB | RocksDB, memtable kept | RocksDB, flushed |
|---|---|---|---|---|
| Point read, instructions | 546 | 2,064 | 10,257 | 10,102 |
| loads and stores | 225 | 817 | 5,570 | 5,583 |
| first-level misses | 4 | 20 | 36 | 36 |
| nanoseconds | 333 | 1,022 | 2,865 | 2,935 |
| Scan of 100, instructions | 8,190 | 17,260 | 136,371 | 141,963 |
| loads and stores | 3,297 | 7,206 | 79,213 | 82,312 |
| first-level misses | 219 | 224 | 279 | 317 |
| nanoseconds | 2,538 | 3,407 | 13,286 | 14,093 |
| Scan of 50 after the updates, instructions | 4,152 | 9,774 | 577,738 | 657,547 |
| loads and stores | 1,821 | 4,073 | 301,954 | 342,823 |
| first-level misses | 80 | 82 | 1,298 | 1,391 |
| nanoseconds | 846 | 1,199 | 64,043 | 69,846 |

RocksDB's own counters say what the instructions are spent on, here with the
memtable kept. A point read compares 20 keys. A scan of a hundred seeks 3 sorted
sources and compares 215 keys, two an entry. After the updates a scan of fifty
steps over 313 entries, takes 264 steps in a memtable, seeks a source 83 times
and compares 1,974 keys.

The instructions give the direction of each factor and not its size. RocksDB
takes 19, 17 and 139 times Supdb's and 9, 5 and 76 times the time; LMDB 3.8, 2.1
and 2.4 times and 3.1, 1.3 and 1.4. On the scan of a hundred the three miss the
first level about as often, so what a miss costs is a like part of each and the
instructions are the rest.

`valgrind --tool=callgrind --cache-sim=yes --collect-atstart=no
--toggle-collect='read_cost::measured' target/release/examples/read_cost ARM
1000000 get 20000`, and `scan 2000` and `mix 2000`, and each without valgrind, at
`804436a97`. RocksDB's counters are on in its columns, and the example links
RocksDB without the suite's optimisation across its files.

### Beside FASTER in memory

`supdb-heldinplace` over `faster` on one thread but where a row says more, the two
sittings of a pairing, above one where Supdb is ahead; for a commit's p99 it is
FASTER's latency over ours. Each side shows a write by itself as it is made, and
of a process that dies keeps what its last `sync` or checkpoint covered:

| | 10,000 keys | 100,000 | 1,000,000 | 3,000,000 |
|---|---|---|---|---|
| Ordered load | 5.07–5.20 | 1.57–1.63 | 2.46–2.53 | 2.42–2.62 |
| Shuffled load | 2.73–2.76 | 0.76–0.77 | 1.25–1.31 | 1.37–1.49 |
| Ordered load, commit p99 | 0.85 | 1.16–1.53 | 1.65–1.71 | 1.36–1.37 |
| Shuffled load, commit p99 | 0.56–0.59 | 0.44–0.45 | 0.66–0.75 | 0.78–0.83 |
| Point reads, 1 thread | 1.24–1.25 | 1.29–1.38 | 1.06–1.09 | 0.94–0.97 |
| Point reads, 2 threads | 1.14–1.17 | 1.29–1.34 | 0.98–1.10 | 0.97–0.99 |
| Point reads, 3 threads | 1.18 | 1.22–1.24 | 1.05–1.08 | 0.98 |
| Point reads, cold caches | 0.92–0.95 | 0.70–0.72 | 0.67–0.68 | 0.71–0.73 |
| Mix A, hot keys adjacent | 0.98–1.02 | 0.99–1.06 | 0.91–0.98 | 0.94–0.95 |
| Mix B, hot keys adjacent | 0.90–0.91 | 1.00–1.02 | 0.89–0.95 | 0.87–0.90 |
| Mix C, hot keys adjacent | 0.94–0.95 | 1.10–1.18 | 1.00–1.03 | 0.94–0.97 |
| Mix D, hot keys adjacent | 1.09–1.10 | 0.91–0.97 | 0.96–1.01 | 0.91–0.93 |
| Mix F, hot keys adjacent | 0.93–1.00 | 0.97 | 0.83–0.93 | 0.84 |
| Mix A | 1.03–1.06 | 0.87–0.89 | 0.99–1.02 | 0.95–0.96 |
| Mix B | 0.94–0.96 | 1.01–1.02 | 0.85–0.91 | 0.87 |
| Mix C | 0.81–0.89 | 0.97–1.10 | 0.97–0.98 | 0.85–0.88 |
| Mix D | 1.04–1.05 | 0.95–1.00 | 0.77–0.80 | 0.74–0.75 |
| Mix F | 0.95–1.04 | 0.89–0.94 | 0.83–0.93 | 0.88–0.89 |
| Updates of 1% of the keys, then scans | 0.12 | 0.46–0.48 | 0.67–0.69 | 0.66–0.74 |
| of 10% | 0.42–0.47 | 0.65–0.72 | 1.02–1.04 | 0.90–0.96 |
| of every key | 0.73–0.74 | 0.77–0.89 | 1.08–1.10 | 0.92–0.95 |

`bench/scripts/pair.sh supdb-heldinplace faster SIZE --passes
load,read,read-threaded,read-cold,mixes,mixes-scrambled`, with `--reps 12`, `10`,
`10` and `6` from the smallest size to the largest, at `957ef50be`; and the updates
`--passes load,lag`, with `--reps 6`, `4`, `3` and `2`, at `ae05b088d`.

`supdb-heldinplace` stops the clock of its shuffled load with a merge still
running. The suite's arm beside FASTER, `supdb-heldpartinplace`, writes its
partitions at the flush and has that work inside the clock ([its
arm](../bench/ARMS.md#supdb-under-fasters-guarantee)).

**The size of a page.** FASTER's index and log are on pages of 2 MiB, put there
from outside it ([its arm](../bench/ARMS.md#supdb-under-fasters-guarantee)).
Supdb reads files through the page cache, which keeps a file in pages the size of
the writes that made it, and a run of ordered ingest was written a commit at a
time. Written in whole pieces of 2 MiB by the thread behind it
(`Options::held_runs_whole`), against each commit written as it returns, it loads
at 1.21 to 1.34 times the rate and is read at 1.10 to 1.18, at a hundred thousand
keys and at a million, and the shuffled load, which writes no run, is level:
`pair.sh supdb-heldnoframes supdb-heldrunout SIZE --passes load,read`, `--reps 15`
and `5`, at `6ad03f8a6`.

**A get from cold caches.** A get misses twice in turn, its index slot and then
its record, and the processor begins the next get's first miss while the last
one's second is on its way, where all that lies between fits its window. Over
several partitions it does not: some 510 instructions lie between, and each get
waits for the one before. A get that follows another at once takes Supdb 383 and
406 ns at a million keys, in two sittings, and 440 and 451 at three million
(`cold_curve supdb-heldnoframes,faster SIZE 256 100`, the first arm's last
bucket, at `61e1152a8`).

A read that found its partition in fewer instructions and asked for the slot as
soon as the key's word there was known took three tenths less at a million keys
here, and 5 to 30% less at three million (the same command, at `7456ffed6`
against `7a941a424`). It is not the store's: the suite read no better for it,
and on AMD's processors other reads were slower. On an EPYC 9V74 a get at a
hundred thousand keys was slower by 1 to 4%, and one of an absent key at three
hundred thousand by 2 to 13% (`PERF_BASE=15b5e3a39 sh bench/scripts/duet.sh all
supdb:read:100000 supdb-settle:read-absent:300000`, at `d1f52ccc8`). Kept from
the stores of one to three partitions, it still cost an absent key at a million
4 to 10% on a 9V74 and a 7763 (`PERF_BASE=15b5e3a39 sh bench/scripts/duet.sh all
supdb:read-absent:1000000`, at `d33ef7df4` with `.github/look/topask.patch` laid
in).

The suite's pass writes a key out before each get, which is past the window
again, and follows the mixes, which leave a live table and pieces over the
partitions for every get to ask.

**Updates between scans.** The scans of a store no handle writes have the table
its writes went to written out, so each round of updates begins with a table of
its own. Its pages come as they are written, and its index is for the writes of a
few seals. Zeroing two megabytes for the first record, a block of entries whole
and an index for the whole store, the updates of one percent ran at 0.05 of
FASTER's rate at ten thousand keys and 0.33 at a hundred thousand, by the table's
pairing at `5a8db69c8`.

**The mixes.** A store that takes each write by itself (`Atomicity::Write`) puts
straight into the table every handle writes, over the value a key had where the
two are of one length. Beside the held arm, which keeps each batch, F reads
1.46 to 1.75 times at a hundred thousand keys and 1.09 to 1.19 at a million, and A
1.13 to 1.28 and 0.98 to 1.23; B and C are not resolved. `pair.sh
supdb-heldinplace supdb-heldnoframes SIZE --passes mixes,mixes-scrambled`,
`--reps 6` and `3`, and at a hundred thousand keys `--passes mixes-scrambled
--reps 8`, at `838493b47`.

What is left to FASTER is instructions: at ten thousand keys a get counts 431
against 281, and a put 392 against 265. `valgrind --tool=callgrind
--toggle-collect=FN bench ab --arms supdb-heldinplace,faster --one-process --size
10000 --reps 1 --passes mixes`, `FN` each arm's `Engine::get` and
`Engine::update_batch`, at `957ef50be`.

### Beside LMDB and RocksDB at four times the bound

Ten million keys of 116 bytes are 1.16 GB, 4.3 times a bound of 256 MiB. The
suite's values are half a repeated phrase, which the compact form compresses, so
the comparison is made twice: at those values, and at values that do not
compress (`--compress 0`). Each cell is supdb over the comparator, the geometric
mean of six rounds in two sittings, above one where supdb is ahead; for the p99
it is the comparator's latency over ours.

| | LMDB | RocksDB | RocksDB, LZ4 | LMDB, `--compress 0` | RocksDB, `--compress 0` | RocksDB, LZ4, `--compress 0` |
|---|---|---|---|---|---|---|
| Point reads, 1 thread | 0.90 | 1.39 | 1.32 | 1.01 | 1.45 | 1.45 |
| Point reads, 2 threads | 1.02 | 1.75 | 1.63 | 1.01 | 1.65 | 1.68 |
| Point reads, 3 threads | 1.06 | 1.91 | 1.70 | 1.00 | 1.70 | 1.70 |
| Point read p99 | 1.03 | 1.28 | 1.23 | 0.95 | 1.18 | 1.25 |
| Scans of 100, 1 thread | 1.49 | 1.30 | 1.27 | 1.18 | 0.90 | 0.97 |
| Scans of 100, 2 threads | 1.82 | 1.53 | 1.45 | 2.43 | 1.97 | 1.95 |
| Scans of 100, 3 threads | 1.78 | 1.49 | 1.36 | 2.38 | 1.89 | 1.91 |
| Mix A, hot keys adjacent | 3.52 | 1.80 | 1.69 | 3.55 | 1.76 | 1.77 |
| Mix B, hot keys adjacent | 1.31 | 1.79 | 1.72 | 1.27 | 1.69 | 1.75 |
| Mix C, hot keys adjacent | 1.12 | 1.58 | 1.56 | 1.17 | 1.66 | 1.72 |
| Mix D, uniform | 1.00 | 1.64 | 1.56 | 1.06 | 1.67 | 1.78 |
| Mix E, hot keys adjacent | 1.19 | 3.28 | 3.50 | 1.20 | 3.35 | 3.26 |
| Mix F, hot keys adjacent | 1.85 | 1.83 | 1.65 | 1.97 | 1.88 | 1.85 |
| Mix A | 2.79 | 1.70 | 1.67 | 2.81 | 1.52 | 1.71 |
| Mix B | 1.00 | 1.77 | 1.70 | 1.10 | 1.74 | 1.80 |
| Mix C | 0.96 | 1.79 | 1.84 | 1.06 | 1.87 | 1.85 |
| Mix D | 1.08 | 1.57 | 1.73 | 1.09 | 1.45 | 1.55 |
| Mix E | 1.09 | 1.25 | 1.30 | 1.07 | 1.16 | 1.19 |
| Mix F | 1.69 | 1.74 | 1.78 | 1.76 | 1.74 | 1.78 |

The first pass of reads, on one thread, runs beside the form builds the load
left. At the suite's values supdb reads 262 to 391 MB in the background during
it, its faults wait 40 to 55 µs against LMDB's 28 to 36, and its rate is behind
LMDB's in all six rounds. At values that do not compress it reads 473 to 603 MB
there and is level, so the builds are not shown to be the whole cause
(`ROADMAP.md`). A read takes fewer major faults than LMDB's at either value,
0.78 and 0.80 against 0.84. The p99 is taken in a pass after it, and beside LMDB
is resolved at neither value.

One-thread scans of values that do not compress are behind `rocksdb-tuned`'s in
four rounds of six, from 0.67 to 1.18, which is not resolved.

`sh bench/scripts/ooc.sh 268435456 --top 10000000 --bottom 10000000 --reps 3
--arms supdb,lmdb-nordahead,rocksdb-tuned,rocksdb-tuned-lz4 --passes
read,read-threaded,scan,scan-threaded,mixes,mixes-scrambled`, and with
`--compress 0`, each run twice, at `4b7543413`.

### Beside LMDB over random ids

Over random 64-bit ids (`--keys ids`) no dense stride form can be built, so the
block form serves, and hot partitions served raw are what is left for a skewed
mix. In the newest row of ten million ids under 1.25 GiB
(`bench/runs/ooc/20270101T033918Z-6bee8d8.json`) point reads alone run at 0.53,
0.86 and 0.92 of LMDB's rate on one, two and three threads, and scans alone at
0.71, 0.73 and 0.71. Mix C with adjacent hot keys is level on average and behind
in two rounds of three; every other mix is ahead, and so are the threaded scans
after the mixes. At three million ids the pass after a full rewrite is behind,
at 0.13 and 0.14 under 1 and 1.25 GiB. With a bound of 1.5 GiB, which no row of
ids holds, the one-thread scan pass read 0.28x and 0.54x, the threaded scans
after the mixes 0.64-0.77x and the scrambled C 0.79x and 0.92x. `pair.sh supdb
lmdb-nordahead 10000000 --bound 1610612736 --passes $ROW --keys ids --reps 2
--ops-div 10`, swapped, at `aa1f2cb`.

### The buffered scrambled E beside LMDB in memory

At the small sizes the cell is the first scan and the commits. The scans after the
first are level with LMDB's, 1.00 ms against 1.05 for 1,585 of them at ten
thousand keys. A commit takes 70-95 µs against 27-42, and the first scan 41-242
against 2.4.
`pair.sh supdb-ingest lmdb-nosync N --passes $ROW --reps 8`, at `16d68eb`.

### Bytes the device writes beside RocksDB

The bytes the device wrote for a byte of keys and values given it, every
commit durable, against RocksDB's tuned arm (`device_bytes_per_byte`,
`bench/scripts/pair.sh supdb rocksdb-tuned SIZE --passes load,beside
--reps 3`, at `ed701d3a`). A second sitting's figure is given where it
differs.

| Workload | Keys | Supdb | RocksDB |
|---|---|---|---|
| Every key updated once, in a random order (`beside-rewrite`) | 300K | 6.1 | 2.1 |
| | 1M | 6.5 | 3.1 |
| | 3M | 5.1 | 3.7 |
| Loaded shuffled (`load-shuffled`) | 300K | 3.7 | 2.1 |
| | 1M | 3.8 | 2.1 |
| | 3M | 5.7 to 6.1 | 2.7 |
| Loaded in order (`load`) | each | 1.4 | 2.1 |

## The build

### The engine under a dependent's profile

A program that sets no release profile builds the engine without link-time
optimization, in sixteen codegen units. Its rates over those of the profile the
suite measures under, the geometric mean of the runs of a duet; at a hundred
thousand keys the two sittings are given apart:

| | 100K keys, 12 runs | 100K keys, 12 more | 1M keys, 8 runs |
|---|---|---|---|
| Ordered load | 0.83 | 0.83 | |
| Shuffled load | 0.81 | 0.84 | |
| Point reads | 0.99 | 0.98 | 0.98 |
| Scans | 0.91 | 0.91 | 0.89 |
| Mix A | 0.93 | 0.92 | 0.96 |
| Mix B | 0.92 | 0.90 | 0.95 |
| Mix C | 0.92 | 0.91 | 0.96 |
| Mix D | 0.90 | 0.89 | 0.90 |
| Mix E | 0.86 | 0.91 | 0.89 |
| Mix F | 0.87 | 0.83 | 0.85 |

A hundred thousand keys' loads and mix E spread by a tenth between runs. Both
builds are for the suite's machine level, so what the baseline level costs
beside this is not in the table. The second build turns link-time optimization
off whole (`LTO=off`), where cargo's default still optimizes within a crate.

Two builds of the suite at `1e3c10ca`, each linked in forty orders as
`bench/scripts/duet.sh` links them, the second with
`CARGO_PROFILE_RELEASE_LTO=off CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16`, then
`python3 bench/scripts/duet.py collect BASE HEAD OUT --runs 12
supdb:load:100000 supdb:read:100000 supdb:scan:100000
supdb:mixes-scrambled:100000`, again with `--start 12`, and `--runs 8` of the
last three at 1000000.
