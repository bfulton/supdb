# Supdb roadmap

Open work on the engine, by priority and then by area, and after it the
[chores](#chores) of its tests, tools and source. An item is what is open, why
it matters and when it is done. High priority is a wrong answer, an interface or
format that is harder to change later, a number not yet fair to publish, a
store the memory bound kills, or a cell a comparator wins by more than a
tenth.

`cargo supdev cells` lists every cell of the committed rows against each
comparator, so an item that names a loss gives its size and not its table. "The
full rows" are those at `6bee8d8` in `bench/runs/full/`, and "the bounded rows"
the newest in `bench/runs/ooc/` of each size and key shape at both bounds, 1 and
1.25 GiB. The key shapes are consecutive numbers and random ids.

A note cited under `release/findings/` or `scratch/` is in the tree of the
commit named with it, which a clone [fetches](CONTRIBUTING.md#the-suite).

## High priority

### Cells a comparator wins

- **The slowest commits beside a reader.** While another thread reads, a full
  rewrite's commits have a longer tail than `rocksdb-tuned`'s: in memory a p99
  of 1.1 to 2.6 times its, longest at 100,000 keys, and below three million keys
  a p99.9 of up to three and a half times. At three million keys under 1 and
  1.25 GiB the p99.9 is 3.9 and 2.4 times its over consecutive numbers, and 5.8
  and 4.2 times over random ids. In memory Supdb's writer runs at 1.25 to 2.6
  times `rocksdb-tuned`'s rate, level with `rocksdb-tuned-smallbuffers`'s to
  100,000 keys, and its reader at three to eight times `rocksdb-tuned`'s, at
  every size. Part of the tail is the blocks kept current for scans that never
  come: without the block cache (`supdb-nocache`) the p99 is the shorter at
  300,000 keys. Each side taking a write by itself, FASTER's commits there have
  half to four fifths of Supdb's p99 from 100,000 keys, and its reader is faster
  by 15 to 23% from a million. Done when the p99 and p99.9 of a commit read
  level or ahead of `rocksdb-tuned`'s in both orders, in memory and under both
  bounds, with the reader and the writer no slower.
- **The reader beside a writer under a bound.** At three million keys under 1
  GiB, after a burst of updates, the default's point reads beside a rewrite are
  0.71 and 0.67 of `supdb-nocache`'s in two sittings, 0.47 in the worst pair of
  each, and its commits' p99.9 is 1.14 and 1.17 times that arm's (`sh
  bench/scripts/pair.sh supdb supdb-nocache 3000000 --bound 1073741824 --passes
  load,lag,beside --reps 24` at `4b7543413`). Its updates are 0.91 in both,
  unresolved. Without the burst before them no loss of reads is resolved
  (`--passes beside`, 1.02 and 0.99, and `--passes load,beside`, 1.04). Beside
  `lmdb-nordahead` in the same shape, in six pairs, they are 1.46 and 1.00,
  unresolved. Most of the loss to `supdb-nocache` is the page form's: with it on
  each merge reads about 40 MB of its inputs from the device, and with it off
  (`supdb-nozpages`) next to nothing, and the default's reads are 0.66 of that
  arm's. That arm still reads at about 0.9 of `supdb-nocache`'s, with a quarter
  to a third of the pairs far slower (`bench ab --arms supdb,supdb-nozpages
  --size 3000000 --bound 1073741824 --passes lag,beside --reps 12`, and `--arms
  supdb-nozpages,supdb-nocache`, at `4b7543413`). Why the form costs the merges
  their inputs, and what those pairs pay for, is not shown: a build that keeps
  the records behind the form was tried, and changed neither the merges' reads
  nor the reader's. Done when both are named by a count, and the reads and
  tails are level with `supdb-nocache`'s in two sittings.
- **An open that reads what it needs.** An open after a crash is slower than
  LMDB's at every size, by about two hundred times at three million keys after
  an ordered load and nearly three hundred after a shuffled one. It is faster
  than `rocksdb-tuned`'s at every size, by more than twice to a million keys and
  by 12 to 90% at three million. Beside RocksDB with write buffers sized to the
  store it wins 8 of the 24 cells of each key shape, with commits synced and
  without, is level in 1 and loses 15: from 100,000 keys it is two to five times
  slower than `rocksdb-tuned-smallbuffers`'s. A cold open of a closed store
  trails LMDB's at every size and RocksDB's from 30,000, because it checks every
  key section (`Options::key_check`). The check at first read opens three to
  eleven times faster at ten million keys under 256 MiB and then reads at 0.88
  to 0.91 of the rate, and at 0.70 to 0.73 on mixes A, B and C (`sh
  bench/scripts/ooc.sh 268435456 --top 10000000 --bottom 10000000 --reps 3
  --arms supdb,supdb-keyatopen --passes
  read,read-threaded,scan,scan-threaded,mixes,mixes-scrambled,recover` at
  `a863b79`, where it was the default). A merge held at its landing by the crash
  adds half again, and no test bounds an open's time or its reads. Candidates:
  reads verified from what the background verify read ahead, and an open that
  checks the key section's headers and leaves the rest to a verify paced behind
  the reads. Done when its phases are stamped, a recovery is in a bounded row,
  the check of an unnamed segment reads what it needs and not the whole file,
  and both opens read level with RocksDB's, with small write buffers too,
  growing with what the log holds and not with the store.
- **The wait for the device at the reopening of a store that synced nothing.**
  An open after a process's death writes what that process left of its log to
  the device, reads it back (`vault::drop_pages`) and syncs it before it
  answers. A store killed with nothing synced so reopens slower than it must.
  Sealing the replayed table as the open ends, and resting nothing on the log
  until that seal's slot lands, would take the wait out. What it has to keep: a
  commit an earlier life synced is named by the life after it; a log file
  replayed so is relied on by nothing again, and the log goes on in a new file;
  every word that says a sync covered something starts from the sequence the
  slot covers or what the walk found named, whichever is greater; the directory
  is fsynced before the first slot; and a commit whose sync is due has the seal
  made before it logs its batch. An open that takes a run, `SyncPolicy::Always`
  and a log too small to be worth a segment keep today's step. The log's syncs
  are begun beside the manifest slots' own (`LogSyncs`), so what is left of the
  wait is what they take past those, and the whole of it where no log file's
  end shows the kill: a recycled one (`Options::recycle_wal`) whose last bytes
  are still another file's, or one the kill cut a write into. Reading the pages
  again cannot be spared on their being dirty: one append dirties its whole
  folio, over bytes whose first write failed. The extent map (`FIEMAP`) shows
  such a block as unwritten, but not one written over in place. Done when
  `supdb-ingest:recover`, shuffled, reads no slower from ten thousand keys to
  three hundred thousand than an open that takes the log from the page cache,
  with a power cut at each step between the open and the slot, and a changed
  bit in a synced commit's record refused after a life that synced nothing.
- **The log read back at the reopening of a store that synced.** Under
  `SyncPolicy::Always` an open after a process's death writes back, drops and
  reads again a log that process had synced (`vault::from_device`): nothing
  tells the open so, and a cached page may hide a writeback that failed.
  `bench/examples/open_killed.rs` times one such open, with the megabytes it
  reads again. Done when `supdb:recover` at 10,000 and 30,000 keys, in both
  orders, reads no slower than an open that takes the log from the page cache,
  with every refused writeback of `tests/power.rs` still found by the open.
- **The mixes beside FASTER.** Each side showing a write as it is made, Supdb
  runs the point mixes in memory at 0.67 to 1.19 of FASTER's rate: on average
  level to 300,000 keys and behind from a million, where nearly every mix is.
  Furthest behind are the reads of the newest keys (D): 0.67 to 0.81 at every
  size with an operation a commit, and 0.67 to 0.81 from a million keys with
  scattered hot keys ([paired](docs/measurements.md#beside-faster-in-memory)).
  At 10,000 keys a get counts 431 instructions against 281, and a put 392
  against 265. A read of a key the live table holds one append of asks the older
  sources at every read, though a key they lack they lack for as long as the
  table lives. Candidate: the record keeps that a read found nothing below it.
  Done when each mix reads level or ahead in both orders at 10,000, 100,000 and
  1,000,000 keys.
- **The forms stood down through point operations.** Where a batch is kept whole
  the scans' forms are kept current beside every commit and a put appends: at
  100,000 keys `supdb-heldnoframes` runs mix F at 0.57 to 0.68 of
  `supdb-heldinplace`'s rate and A at 0.78 to 0.84, and at a million F at 0.84 to
  0.92 (`bench/scripts/pair.sh supdb-heldinplace supdb-heldnoframes SIZE --passes
  mixes,mixes-scrambled`, `--reps 6` and `3`, at `838493b47`). Done when the two
  read level in both orders at 100,000 and 300,000 keys, with E and the scans no
  slower.
- **Point reads from cold caches beside FASTER's.** The suite's pass reads at
  0.72 of FASTER's rate at a hundred thousand keys and 0.59 to 0.67 from three
  hundred thousand on ([paired](docs/measurements.md#beside-faster-in-memory));
  from warm caches Supdb is ahead to a million and at 0.95 to 0.98 at three
  million. Three parts are known. The pass follows the mixes, whose writes leave
  a live table and pieces over the partitions, and a store that is then only
  read never folds them. About a tenth of a mapped file's pages have a page
  table entry of 4 KiB each, where FASTER's index and log are on pages of 2 MiB:
  with every file on pages of 2 MiB the pass gains about four in a hundred. And
  more instructions lie between one get's last miss and the next one's first
  than the processor holds. Two shorter searches for the partition were tried:
  one cost reads on AMD's processors, and a table of 1,024 slots, one look in
  place of the search, cost 2 to 11% at two partitions on every processor and
  gained nothing at three million keys. Candidate for the first: a store folds
  the pieces its reads keep asking, at a stated cost in bytes written, which the
  pass earns back after some eight reads a key. Done when the pass reads level
  at every size.
- **A bound beside FASTER.** At three million keys under 1 GiB FASTER leads the
  shuffled load by about two and a half times and the p99 of its commits by
  nearly four, where the ordered load leads both; the mixes by up to a third, B
  with scattered keys and F the most; and point reads by up to an eighth (`bench/scripts/pair.sh supdb-heldpartinplace faster 3000000 --bound
  1073741824 --ops-div 10 --reps 3 --passes
  load,read,read-threaded,mixes,mixes-scrambled`, at `5a8db69c8`). At ten million
  it leads the full rewrite's burst. The load's part is the partitioning at the
  flush, an [acceptable loss](bench/DESIGN.md#acceptable-losses) for what it
  buys; the bursts and the mixes are not decomposed. Done when each reads level
  or ahead under both bounds, or is stated as a price.
- **Absent keys beside FASTER near the limit.** At ten million random ids under
  1.25 GiB reads of keys the store does not hold run at 0.09, 0.45 and 0.57 of
  FASTER's rate on one, two and three threads. Done when they read level on
  each.
- **Reads and commits beside a paced writer.** Beside updates offered at 10,000
  to 100,000 a second, a thousand at a time, each side taking a write by itself,
  FASTER's reader leads Supdb's by 10 to 24 in a hundred from a million keys and
  is level below on average, and beside 10,000 a second at three million its
  p99.9 is a quarter of Supdb's. The p99 of Supdb's commits is 2.0 to 2.9 times
  FASTER's beside 10,000 a second and 1.1 to 1.9 times beside 100,000, at every
  size. Done when each reads level in both orders.
- **Small bursts between scans.** Where each write is taken by itself, FASTER
  takes a burst that updates one percent of the keys, after scans, at eight
  times the rate at 10,000 keys, twice at 100,000 and 1.2 to 1.4 times from a
  million; one of ten percent at two and a half times the rate at 10,000 keys
  ([paired](docs/measurements.md#beside-faster-in-memory)). A scan has the table
  written out and the burst begins with a new one: at 10,000 keys, where the
  smaller burst takes about a third of a millisecond, the kernel gives the new
  table's index its pages and takes the last table's back. Candidate: the index
  of the table that goes is zeroed by the thread that writes it out and kept for
  the next. Done when each burst reads level in both orders at every size. And
  a handle's first write behind a scan has the handles' next table made whole,
  every page of it touched (`MemTable::populate_shared`), so one put between two
  scans takes the longer the larger `Options::shared_table_bytes` is. Candidate:
  after a scan's close the handles' table starts small and grows as it fills, as
  the `Db`'s does.
- **The sync that ends a scattered load.** `sync` under `SyncPolicy::Unlogged`,
  which is a `flush`, after 100,000 scattered keys takes 28 ms, twice FASTER's:
  4 to sort the table, 9 to copy it for the readers of a flush answered early,
  near half of that first touches of the copy's pages, 14 to write the file, and
  under one for every sync and rename (`SUPDB_DRAIN_STEPS=1`, `load_only
  supdb-heldinplace 100000 10 shuffled` of the suite's examples with `--features
  supdb/testing`, at `a25ae09fb`). Without the copy it is 15% shorter at 10,000
  keys, 6% at 100,000, level at 300,000 and 9% longer at a million. Candidate:
  two threads share the sort and the file's writing where the machine has them.
  Done when the load with its sync reads level at 100,000 keys.
- **The shuffled load beside FASTER in memory.** Under `SyncPolicy::Unlogged`
  with `Atomicity::Write` (`supdb-heldpartinplace`) it trails FASTER's from
  100,000 keys up: 0.53 of its rate at three million consecutive numbers and
  0.38 over random ids, where the ordered load leads at every size. The load
  ends with its partitions written, inside the clock. Left to a merge behind it
  (`Options::partition_on_flush` off, `supdb-heldinplace`) the load alone is 2.8
  and 3.7 times as fast there, and the merge runs on past the clock (`bench run
  --scale full --bottom 3000000 --top 3000000 --reps 1 --arms
  supdb-heldinplace,supdb-heldpartinplace,faster`, and with `--keys ids`, four
  rounds of each at `2a8b72d9a`). Done when it reads level at every size.
- **The longest commits of a scattered load.** One commit in a hundred takes
  Supdb longer than FASTER's at every size: 2.3 times as long at 100,000 keys,
  up to four times at 300,000, and up to twice at a million and half again at
  three. Beside the reader of a full rewrite it takes 1.3 to 2 times as long
  from 100,000 keys. At 100,000 keys the longest are the doublings of the
  table's index, each inside one commit; a full table's successor begins with
  half its index, and what is left of the larger sizes' is not named. Done when
  it is, and each reads level.
- **Scans after many point reads.** A store is near the `Db`'s own point reads
  for as many writes as there were of them, a sixteenth of its keys at the least
  and two stores' at the most, and near a handle's for two stores' whatever
  their number (`PointsNear`). While it is, the block cache does not take the
  records' place, and under 1 GiB at three million consecutive numbers the pass
  after a full rewrite with as many point reads before it runs at 0.23 and 0.37
  of LMDB's
  ([measured](docs/measurements.md#the-block-caches-budget-grows-into-the-room)).
  With fewer before it the copies have the place, and the point reads after the
  scans run at three quarters of their rate while the records are read back.
  Done when scans count toward it, and that pass reads level, with the point
  reads after it no slower.
- **A rewrite in memory with no read before it keeps the scans' copies.** Without a sync a
  full rewrite of three million keys takes 4.3 to 4.5 s while the copies scans
  read are kept current, and 1.1 to 1.3 s where the store gives them up, as it
  does once point reads came first (`Db::unscanned_look`). Made again, they
  cost the first thirty thousand scans after it half a second
  (`bench/scripts/pair.sh SUPDB_REWARM=none supdb-nosync supdb-nosync 3000000
  --passes lag --reps 5`, and without the variable, at `c3a1673fe`). Done when a
  rewrite gives them up by what it is writing, whoever read before it, with the
  scans after a small burst no slower.
- **Buffered bursts.** In memory RocksDB without a sync leads the burst that
  updates ten percent of the keys, after scans, at nearly every size, by up to
  three quarters, and the burst of one percent from 30,000 keys, by up to three
  times at three million. Supdb's full rewrite is level with
  `rocksdb-tuned-nosync`'s or ahead but over random ids to 100,000 keys, and
  trails RocksDB's with small write buffers by up to 2.3 times to a million
  keys. The durable arm's bursts are level with `rocksdb-tuned`'s or ahead but
  for the one of one percent over random ids from a million keys, 0.72 and 0.73;
  at 10,000 keys those of one and ten percent run at 0.54 to 0.82 of
  `rocksdb-plain`'s. Done when both arms' are level or ahead.
- **The buffered arm against LMDB without sync.** LMDB leads the ordered load up
  to a million keys, by up to three tenths, and the p99 of its commits at every
  size, Supdb's 1.4 to 2.2 times as long. Beside a rewrite the p99.9 of Supdb's
  reads is two to eleven times LMDB's to 300,000 keys, its rate and its p99
  ahead at nearly every size. LMDB leads the scans after a full rewrite of three
  million keys, where Supdb's run at 0.36 of its rate, and at 0.33 over random
  ids. Supdb leads the shuffled load and its tail at every size. Done when each
  is won in both orders.
- **A commit an operation beside RocksDB's small write buffers.** With commits
  synced, `rocksdb-tuned-smallbuffers` runs mix F at 1.5 to 1.8 times Supdb's
  rate at 10,000 and 30,000 keys, and mix A at 1.6 times at 100,000, and at
  300,000 over consecutive numbers. Done when each reads level over both key
  shapes.
- **The durable ordered load.** LMDB leads it on average at 10,000 keys, by
  about a tenth, and leads the p99 of its commits at ten million consecutive
  numbers under both bounds, by more than half again. The shuffled load leads
  LMDB's at every size, its p99 with it. Part of the loss at 10,000 keys is the
  [drain](bench/DESIGN.md#acceptable-losses). Done when the rate and the p99
  read level.
- **The first read pass past memory beside the load's builds.** At four times
  the bound the first pass of reads runs while the store finishes the form
  builds its load left. At the suite's values its one-thread rate is 0.90 of
  LMDB's, and level at values that do not compress, where the builds read more
  ([measured](docs/measurements.md#beside-lmdb-and-rocksdb-at-four-times-the-bound)).
  At ten million random ids under 1.25 GiB the point reads alone run at 0.53,
  0.86 and 0.92 of LMDB's rate on one, two and three threads, the first at three
  times its CPU a read; `supdb-noadvice` reads the same. Candidates: builds
  paced by what the foreground's faults leave of the device, and builds finished
  as the load writes. Done when the pass's rate and p99 are level or ahead of
  every comparator, with the load and the passes after it no slower.
- **One-thread scans past memory of values that do not compress.** At four times
  the bound they read 0.90 of `rocksdb-tuned`'s, behind in four rounds of six
  and [not
  resolved](docs/measurements.md#beside-lmdb-and-rocksdb-at-four-times-the-bound).
  On two and three threads they lead. Done when they read level or ahead in two
  sittings.
- **Scans over random ids near the limit.** At ten million random ids under 1.25
  GiB scans of 100 records run at 0.71 to 0.73 of LMDB's rate on one to three
  threads. Done when they read level or ahead in every round.
- **Mix E under a bound.** At ten million consecutive numbers under 1.25 GiB it
  is mixed beside LMDB: 0.92x scrambled and 0.98x with adjacent hot keys on
  average, each with a round near 0.77. Under 1 GiB Supdb leads at 2.99x and
  2.25x. Done when it reads ahead under both.
- **The pass after a full rewrite under a bound.** Over random ids the scans
  after it run at 0.13 and 0.14 of LMDB's rate at three million keys under 1 and
  1.25 GiB, at 0.70 at ten million under 1.25 GiB, and at 0.8 to 0.9 there under
  1 GiB in two single reps (`bench ab --arms supdb,lmdb-nordahead --size
  10000000 --bound 1073741824 --keys ids --ops-div 11 --reps 1` at `6755bf0a7`).
  The forms a scan reads are given up during the rewrite, where its writes
  outrun the thread that keeps them current (`Db::ask_abandon`) or where waiting
  for them has cost the writer, the point reads and the landings more than making
  them again would (`Db::unscanned_look`), and the scans after it make them
  again. At ten million the merges the rewrite left are read beside it as well.
  Done when it is ahead of LMDB in every round of three under both, at both
  sizes.
- **Keys of several values, and keys with gaps.** Keys of eight values (`multi`)
  read at 1.4x to 2.1x of `lmdb-nordahead` at ten million keys under both
  bounds, in one sitting of single reps (`bench ab --arms supdb,lmdb-nordahead
  --size 10000000 --bound 1073741824 --keys ids --ops-div 11 --reps 1` at
  `6755bf0a7`, and at 1342177280 and over `numbered`). In the rows from
  `6bee8d8` on, in memory to three million keys, under both bounds at three
  million and under 1.25 GiB at ten million random ids, Supdb leads LMDB in
  every round, its p99 with it. Those of ten million consecutive numbers, at
  `31ad7f1`, are older than that sitting and have it behind, at 0.59 and 0.46 of
  LMDB's rate. The stride form holds one value of one width a key, so everything
  else reads raw, or compact where every key of a partition holds at most 256
  bytes of values, which `multi`'s eight of 100 do not. A form for these is
  designed in `docs/runs-form-design.md` at `6889cc8`. Done when it is built,
  and rows hold `multi` and random ids level with LMDB or ahead, tail included,
  under both bounds.
- **A second layout for larger values.** Supdb chooses a layout, and a write
  path, only for keys whose values take at most `Options::inline_bytes`
  together, 256 by default. Both forms decline a partition that holds one key
  with more, and a longer value goes through the log, so at the 1 KB records of
  YCSB every read is of the first layout. Only the held-out workload (`heldout`,
  in rows under `bench/runs/quick/`) has values of another length. Done when a
  partition with value blocks takes a form, a run of ordered ingest takes larger
  values, and rows at `--value-size 1024`, in memory and under both bounds, read
  level with the comparators or ahead.
- **A snapshot's hold against the comparators.** A snapshot held across a
  rewrite keeps 1.3 to 1.4 bytes on disk a byte stored at every size, where
  RocksDB keeps 1.0 and LMDB 1.8 to 1.9. It keeps 0.8 to 2.6 anonymous bytes a
  byte stored to 100,000 keys, where either comparator keeps next to none;
  above, the full rows mostly leave the cell out, since the store still grew
  with nothing held. What is kept is the store as the snapshot sees it: its pin
  holds nothing published after it (`Pins::holds`). Done when the cell is level
  at every size, or the hold is stated as a price.
- **A snapshot's second walk of a whole store.** A handle that holds a snapshot
  and walks a million keys twice takes about a third longer for the second walk
  than a handle that holds none: it makes blocks of its own, where the other
  reads the published ones, which are copies. No pass of the suite times it.
  Candidate: the end a long scan has, which holds the published blocks
  (`Reader::scan_ends`), for a snapshot and a lone cursor too. Done when a pass
  times it and the two read level.

### Evidence

- **The layouts the store picks against the best it could have.** Against the
  best fixed layout of each cell, picked for each round by the other rounds, the
  default takes 1.04 times the time at the median and 1.43 at the 90th
  percentile (`bench cells --fixed` over the rows README names). Those rows hold
  the default beside the uncompressed records alone, never beside the compressed
  copy or the plain array kept from the start, and compressed blocks behind the
  block cache as the only form are unpriced. Done when both rosters hold the
  default with `ZPages::Always` in each coding and nothing else moved; the
  second copy is kept or stated as a price; the figure of `bench long
  --workloads moves` is committed, of a store that outgrows its limit, turns
  from point reads to scans and back, and shrinks again; and the median is 1.00,
  with no cell lost to a fixed layout by more than a tenth in two sittings.
- **The default on a small store under a limit.** In the row of the store that
  moves, by the medians of three runs, the default's point reads run at 0.76 of
  the rate they have with the stride form held from the start while the store is
  small, and at 0.46 of it once it has shrunk again
  (`bench/runs/long/20270101T072319Z-6bee8d8.json`). Done when the default is
  within a tenth of the best layout held in both phases.
- **Rows the defaults were not chosen on.** The rows behind the README, over
  consecutive numbers, which Supdb has a layout for, and over random ids, all
  hold 100-byte values, one a key, which it keeps inside the record, but in
  `multi`, eight a key, which it does not. Done when a row of 1 KB values, in
  memory and under both bounds, is committed at the engine the README quotes.
- **The first version's row stops a mix at five seconds.** The series does not,
  so a mix the first version runs in longer has the rate of its first five
  seconds. Done when that row runs each mix in full.
- **The release before.** The gate holds a commit to `main`'s and the series to
  its own past, so what many changes took together since a release shows
  nowhere: a pairing of 0.2.0 with 0.1.0 by hand, both engines in one binary,
  found cells behind that no check had named. Done when `bench ab` holds the
  last release as an arm, fetched by its commit as the first version is, and a
  pairing with it is read before a tag.
- **What the suite does not run.** Only the long row of a store that moves
  deletes keys, and of Supdb's arms alone; no workload of a row replays a trace
  of a real application, and no row has several threads commit durably at once
  (`--passes mixes-threaded` runs them and is kept out of the rows). Done when
  each is a workload with a row, beside every comparator that can run it.
- **Where the factor over RocksDB comes from.** At a million keys in memory
  Supdb's point reads on one thread run at 6.5 times RocksDB's rate, or 2.1
  times that of its form for a store all in memory (`rocksdb-plain`), and mix E
  with adjacent hot keys at 75 times
  (`bench/runs/full/20270101T033739Z-6bee8d8.json`). The instructions, the
  misses and the keys RocksDB steps over are
  [counted](docs/measurements.md#beside-rocksdb-and-lmdb-in-memory), and give
  each factor's direction and not its size. Done when the bytes each engine
  copies stand beside them (`bench/examples/read_cost.rs` runs each read alone),
  and the parts give the measured ratio or the text says what is left.
- **A row from one dedicated machine.** The rows come from virtual machines of
  three CPU models, with no hardware counters and no more than three reader
  threads. Most of their stores in memory are smaller than the host's shared
  cache, and `full`, specified to reach 1.5 times the machine's memory, stops
  at three million keys. Done when a full row is taken on one dedicated
  machine of sixteen cores or more, over a ladder that passes its last-level
  cache and, with no limit set on it, its memory.
- **The bounded figure across what it turns on.** The bounded rows hold stores
  of 0.26 to 1.08 times their bound, of values that compress by half. At ten
  times it Supdb is killed in the pass that updates beside a reader (`sh
  bench/scripts/ooc.sh 348127232 --arms supdb --top 30000000 --bottom 30000000
  --reps 1`, at `f4ea9119`). Done
  when the bounded roster is committed at twice the bound at ten million keys
  and at five and ten times it at thirty million, each at the suite's values
  and at values that do not compress.
- **A row of 30M keys under 1 GiB.** The largest store of the final rows under a
  limit is of 10M keys (`bench/scripts/final_rows.py`), since one repetition of
  the bounded roster over 30M takes more than five hours on a 2.10 GHz Xeon. The
  first five arms, Supdb's, took 2 h 54 min. LMDB's shuffled load had committed
  21.3M of its 30M pairs when it was stopped at one hour, at about 2,700 a
  second. RocksDB's four arms, FASTER and the arm beside it are unmeasured there,
  and the stores took 17.5 GB at most (`sh bench/scripts/ooc.sh 1073741824
  --bottom 30000000 --top 30000000 --reps 1`, at `14b280ceb`). The entry above
  asks for more at this size and waits on this one. To be taken the row is split
  by engine over machines of one processor model, with `supdb` on each to show
  that they read alike. Done when a row says that it is one part of several, a
  cell of one round has no verdict, the pages read the parts as one row, and the
  parts are committed, of one commit and with every arm of the roster in them.
- **The comparators beside their own tools.** The check that holds LMDB and
  RocksDB to `lmdb_bench` and `db_bench` (`comparators.yml`) does not pass
  reliably: RocksDB's load and LMDB's one-thread reads have each fallen under
  its margin. Done when both tools run what the suite's arms run, and five
  runs in a row pass.
- **FASTER beside its own benchmark, and with many reads pending.** Nothing
  holds FASTER to its own tool. Its arm also waits for each read before the
  next, so past memory it has one device read in flight a thread, where its
  interface is made for many. Done when a check holds it to its benchmark, and
  an arm that issues reads in batches stands beside it in the bounded rows.
- **RocksDB under a small limit, on one heap.** The long row of uniform updates
  under 276 MiB holds three kills of RocksDB that glibc's setting of one heap
  ends ([RocksDB](bench/ARMS.md#lmdb-and-rocksdb)), so it has no rate of RocksDB's to read
  Supdb's beside. Done when that row is taken with one allocator setting for every
  arm, under which each ends its runs.
- **RocksDB under a bound, read directly.** Its block cache and the page cache
  can hold a block twice. Done when an arm with `use_direct_reads` is priced
  against the tuned one.
- **LMDB's form for several values of one length.** The suite keeps them as
  sorted duplicates; `MDB_DUPFIXED` read by `MDB_GET_MULTIPLE` is unpriced. Done
  when an arm with it is paired against `lmdb` and `lmdb-nosync-writemap` over
  the passes that read several values of a key, and the pairing has said which
  form stands.
- **Comparators' settings not paired yet.** RocksDB's merge operator for a key's
  several values and its memtable on pages of 2 MiB, and LMDB 1.0.2 under
  `lmdb-nosync-writemap` and `lmdb-nordahead` ([ARMS.md](bench/ARMS.md)). Done
  when each is paired against the arm it would change.
- **A larger-than-memory B-tree in the roster.** LMDB is the only B-tree here,
  and it reads through a mapping. Done when one with a buffer pool of its own,
  such as WiredTiger, is a bounded comparator, or the owner turns it down.
- **F2 as an arm under a memory limit.** [F2](https://arxiv.org/abs/2305.01516)
  is FASTER's successor for skewed data several times the size of memory: a log
  of the records being written and a second of the rest, each under an index of
  its own, with a read cache before the first. Its code is `core/f2.h` at the
  commit `bench/vendor/faster/PIN` names, and has not been compiled here. Done
  when an arm runs it in the bounded roster, or a pairing says why not.
- **The shuffled load's bytes on disk.** The rows hold the bytes the device
  takes for a shuffled load, beside the [model](docs/design.md#amplification).
  Bytes on disk are read after the ordered load alone, where LMDB fills its
  pages. Done when a full row has them after the shuffled load for every engine.
- **Latency past one quantity.** The full rows carry the p50, p99 and p99.9 of
  a read and the p99 and p99.9 of a commit beside a rewrite. Done when they
  are drawn as figures.
- **FASTER's group in the full row.** Done when it is read against the quick
  rows, and a move of FASTER's own rates between rows is laid to the host.
- **A burst and a cold round that ride out one stall.** Both are shorter than
  the [minimum pass](bench/DESIGN.md#the-minimum-pass), since their length is
  their definition, so one stall of the host can be most of a cell. Done when
  neither can be, by its length or its statistic, and `bench gate` holds it.

### Correctness and durability

- **The rest of the unsafe code under Miri.** The `miri` group runs the key
  index, the block decoder and a segment's reads. Not run under it: `reserve`,
  `crypt`, `ordindex`, `block`, and in the store the radix index, the memtable
  without locks and the index of puts. Done when the group runs the tests of
  each that map no file.

### Encryption

- **A form builder under a cipher out of the foreground's cores.** It runs in
  the normal scheduling class, since one of the idle class held the cache's
  evictor back, and scans after a burst, D and E lean slower for it. The
  owner's rule: nothing the evictor or a read waits on is held by a thread of
  the idle class. Done when the builder reads its segment into a buffer of its
  own under no hold, in the idle class, and those cells read level with the
  store that builds nothing.
- **A store under a cipher under a bound.** A seal's output and a run's file
  reach the cache's room unannounced, and a run of the lag sweep was killed
  once at ten million keys under 1.25 GiB. Done when ten sittings of the sweep
  and the mixes kill nothing at three and ten million keys under both bounds.
- **A store at rest that reads a second layout.** The store's own thread sleeps
  until it is woken while the store reads its first layout. While it reads a
  [second](docs/design.md#forms) that thread wakes a hundred times a second for
  as long as the store is open, used or not, to find the controller's next step
  by the clock (`Maint::idle_now`). Done when a store that nothing reads or
  writes wakes it once a second at the most.
- **A store under a cipher at rest.** The thread behind its cache wakes fifty
  times a second and looks at the memory in five of them, whether or not the
  store is used, so a process's idle time grows with the stores it keeps open.
  Done when a store at rest costs none, and its cache still gives way within a
  fiftieth of a second to memory the process takes elsewhere, and to its own
  fills.
- **A scan under a cipher beside an unmerged piece that holds a deleted key.**
  Where such a piece holds more records than a scan may pass between two rests,
  every scan goes through the merge that counts what it passes
  (`Reader::rest_keys`). Done when the forms' own walk stops at its bytes, or a
  piece says how many of its records hold no value, and the scan is within a
  tenth of the unbounded one.
- **An open reads a piece's keys within the cache.** An open walks each level-0
  piece's keys for its filter under one hold of the plaintext cache, and rests
  between pieces. A piece of 398,000 deletes with 107-byte keys held 48 MB
  while it opened under a cache of 4 MB. Done when the walk rests by the bytes
  it has read, and an open under a cache of N holds no more than N and a rest's
  4 MiB, with the chunks and units they lie in, whatever a piece holds.
- **A rotation of a cipher store's own key.** `cipher_rewrap` changes the
  caller's key and not the store's, so an old key and an old copy of the
  marker read the store from then on. Done when a rotated store opens under
  the new keys alone, with each step's crash window tested.
- **A mark that names a history.** `Db::cipher_mark` names a store and a
  sequence, so a copy of a history the store left, past the mark, [opens under
  it](docs/encryption.md#what-is-not-detected). Done when each open that writes
  draws a value, kept in the slot under the store's tag and named by the mark,
  and an open refuses a copy of another history; and until then a test holds
  that such a copy opens.
- **Two copies of a running store under a cipher.** A virtual machine's snapshot
  resumed twice can encrypt two records [under one
  nonce](docs/encryption.md#what-is-not-detected). Done when no two copies can
  on any kernel the store opens on, or the owner turns it down.
- **An envelope that commits to its key.** AES-GCM's tag does not say which key
  sealed a chunk, so one file can be built to open under two keys, to
  different bytes. Wanted: a keyed hash of the header, from a vetted crate, in
  a new envelope version. Done when such a file is refused under each key.
- **A cipher the crate supplies.** Every caller writes an adapter to a cipher,
  against requirements the trait does not all write down. Wanted: a feature,
  off by default, that gives a store its cipher from a key alone, by a vetted
  crate. Done when a store opens with a key and nothing else, the contract is
  on the trait with known answers to test an adapter by, and the suite has an
  arm of it.
- **An export and an import in a standard format.** A release reads the store
  formats back to `STORE_FORMAT_OLDEST`, and past that, or to another engine,
  crossing is the caller's own scan and load. Wanted: every key and its values
  as JSON Lines, streamed, with the first line saying how each column is
  encoded. Done when a file one release exported is imported to an equal store
  by every later one.
- **The page layer.** A cipher reaches the engine as an envelope a file, a
  memory file while it is written and a sealed record in the log, each a
  special case. Wanted: one module that stores a page of plaintext as one
  page, its tag apart. Done when `supdb-cipher` is that shape. Design:
  `scratch/onefile/design.md` at `5b81772`.
- **An envelope written beside its segment.** An envelope binds its file's
  length, so a segment is encrypted once finished. Done when a file the cache
  has no room for is written with no memory file, by a layout whose last chunk
  says it is last.
- **An envelope whose chunks are whole pages.** A chunk is a page less its tag,
  so a form page is two pages of ciphertext to a cold read. Done when the
  compact form reads ahead of the raw form under a cipher and a bound.
- **An ordered run under a cipher as its own log.** Its records are written
  twice, to the log and to the envelope. Done when the run writes no log
  frame, and its torn states are tested as a plain run's are.
- **The ordered load under a cipher.** It trails encrypted LMDB and encrypted
  RocksDB at small sizes. Done when it leads both from 30,000 keys. The two
  items above and the next are its levers.
- **A log file retired off the drain.** A drain frees the log files behind it
  before it answers, a device round trip each. Done when none stands ahead of
  the answer, priced over the phases that inherit it.
- **The loads with the controller on under a cipher.** Its builds take them to
  0.79-0.92x of the store with it off. Done when they read level at every
  bound.
- **The lag sweep with the controller on under a cipher.** The store reads as
  out of core, so the writer gives up its block forms and the sweep's scans
  run slower by up to five times. Done when each point reads level with the
  store with it off.
- **The pass after a full rewrite under a cipher, under a bound.** It trails
  encrypted RocksDB in some reps. Done when it is ahead in every rep.

### Performance in memory

- **A burst of updates pays for the block cache.** From three hundred thousand
  keys up in memory the update bursts of the lag sweep run at 0.48 to 0.69 of
  `supdb-nocache`'s rate, but for the one-percent burst at three hundred
  thousand, and at three million under a bound at 0.36 to 0.56 in five cells of
  six (`bench cells --fixed` over the rows README names). Done when the default
  is level with it or ahead in every such cell.
- **The first read after an ordered recovery.** It is some 0.6 µs of 4 slower
  than at `80ca119`, at the same count of instructions and cache lines, and
  only in the microseconds after the open. Done when what it waits on is named
  by a stamp and fixed.
- **The buffered arm's first burst at a hundred thousand keys.** The hosted
  runners read it at 0.95x of an earlier engine, and no count of
  instructions, faults or events tells the two apart. The cell is a
  millisecond long. Done when the cause is named, or the cell is long enough
  to carry its statistic and reads level.
- **The instructions the fixes for calls inside a callback added, taken back.**
  `Reader::scan`, `Reader::refresh_snapshot_to`, `Blob::open_with` and
  `Db::seal_table` count more than before them. Done when
  `COST_BASE=bbe924ff sh scripts/check.sh cost` reads none of the four above
  bbe924ff's count.
- **A plan's look for ranges to promote reads every due range's pieces.**
  `Maint::promote_ranges` takes most of half a second a plan with some
  thousands of pieces standing, and promotes nothing. Done when a plan takes
  no longer than its list of due ranges.
- **A seal's plan starts one merge.** A merge's landing starts as many as may
  run, a seal's one. Done when a seal's fills the room as a merge's does.
- **A large first table is written twice.** A table sealed over an empty store
  is written as one segment. One that fits a partition becomes the first
  partition as it stands (`Maint::promote_unpartitioned`); a larger one is
  written again by the merge that splits it. Candidate: the seal writes the
  partitions. Done when such a table is written once, with the reads after it no
  slower.
- **A second flush a commit while its run is short.** On a filesystem that
  flushes the device at a sync, a commit that makes its log file longer costs
  two flushes, its bytes' and the journal's, and one written over blocks the
  file already has costs one. The log is written ahead (`wal_ahead_bytes`) only
  once a run of small commits has written 1 MiB itself, so the first thousands
  of a run pay both, as LMDB's and RocksDB's commits do: at 10,000 keys with an
  operation a commit, two flushes a commit by the device's own count (`bench ab
  --arms supdb,supdb-nosync --size 10000 --reps 1 --passes load,ycsb`, less the
  same with `--passes load`, beside the log's `fdatasync`s under `strace -f -y`,
  at `b5b2d8000`). Candidate: a run writes ahead as much as it has written, up
  to the reach. Done when such a commit counts one flush but for a few, a log's
  file is written at most twice, and the mixes with an operation a commit read
  no slower at any size.
- **The room's top asked by the test a commit already makes.** Each commit
  loads and tests a word of its own for the memory left. Done when the table's
  own full mark carries it, for a shared table as well.
- **The upkeep thread's alertness beside point writes.** Backed off, the thread
  costs A a sixth less, and E an amount not resolved. Done when E's price is
  counted and the alertness follows what E needs.
- **Scans on a store with unsealed keys spread through it.** A few unsealed
  keys in a partition take its scans off the bulk walk, a fifth to a quarter
  slower. Done when they read level with the scans of a settled store, over
  ids and numbered keys.
- **The ordered load beside the builds ahead.** It reads 0.78x to 0.99x of
  `supdb-nozpages` at ten million keys, with its p99 commit at 1.05x to 1.54x,
  and the shuffled load 0.81x to 1.04x (`bench ab --arms supdb,supdb-nozpages
  --size 10000000 --bound 1073741824 --keys ids --ops-div 11 --reps 1` at
  `6755bf0a7`, medians of three rounds, and so at 1.25 GiB and `numbered`; what
  each build [buys](docs/measurements.md#builds-ahead-at-the-landings)). Done when
  it reads level, or the [price](bench/DESIGN.md#acceptable-losses) is chosen
  again beside `supdb-noland` in the roster.
- **A build's flush left to the next commit.** A form build that keeps its file
  in the page cache leaves up to 146 MB for the next commit's sync, which then
  takes a tenth of a second ([the
  count](bench/EVIDENCE.md#the-first-commit-of-a-mix)). Candidate: one flush
  where the builders' queue empties. Done when the first commit after a wave of
  builds costs what the others do, with the loads level.
- **A scan pass that reads at a third with every count the same.** Three reps of
  sixty of the lag sweep's first scans at three million keys under 1.25 GiB,
  with no fault, refault or byte read to tell them apart. Done when the stall
  is named, or a hundred passes at a row's own length show none.
- **The crossing off the landings' thread.** The asks made as the store passes
  its memory run on the thread every landing goes through. Done when they run
  off it, and the read pass after the load reads one shape.
- **The memos of decoded groups in slabs.** `zpages_memo_slab` gives their
  memory back and is off, since another policy draws its room from what the
  slab moves. Done when it does not, and the slab is priced again.
- **The shared table's in-place update.** It reads 4-5% slower than at
  `1701c3f`, and a point read counts 24 instructions more
  (`release/findings/unsafe.md` at `07dec03b`). Done when the update pairs
  level and the read counts no more, with ThreadSanitizer green.
- **A large value in a shared table made whole at its install.** A value over
  half a block is laid past the blocks made ahead
  (`ByteArena::reserve_shared_large`), which cover the table's cap, and the
  table's one tail moves there. The blocks behind it are never used, and one
  such value can end the table. Done when large ranges have a tail of their own
  and a large value costs a table made ahead no more than its own bytes.
- **A scan every few hundred commits.** A store that scans once in three
  hundred commits of a hundred writes updates at about half to four fifths
  the rate of one with no cache where a handle or the writer scans under
  `SyncPolicy::EveryN`, and at under a half through a handle under
  `SyncPolicy::Explicit`, read by a probe in one sitting. The first commit after nearly every such scan
  waits for the upkeep thread's pass to end so as to take the upkeep back
  (`Upkeep::wait_ns`), and no balance is charged with that wait: `Unscanned`
  counts the commits' holds, and the reads' and the landings' faults. Charged with it, the
  store under `Explicit` regained a part of it and the one under
  `EveryN` that scans itself lost more, since the forms stood down were
  built again for the next scan. Done when the suite has the shape as a
  pass, the wait is charged or taken away, and the default reads within a
  tenth of the arm with no cache there while its scans keep their rate.

### Performance past memory

- **A bounded ordered load's commits wait on the compressed copy.** At ten
  million keys the default's p99 commit is about twice `supdb-nozpages`'s under
  either bound, and its rate 0.86. Done when both are level.
- **The default trails a fixed cache in the mixes past memory.** Where the mixes
  A, B, D and F, which commit a hundred writes at a time, are lost to
  `supdb-nocache` or `supdb-cache256tofit`, they read 0.48 to 0.83 of it under
  1.25 GiB, and 0.90 under 1 GiB. Under 256 MiB at three million keys the block
  cache loses them: every scrambled mix, the read-only C and the scanning E
  included, is 0.54 to 0.66 of `supdb-nocache`, which differs in the cache
  alone, with 1.9 to 2.5 times its major faults. With the hot keys adjacent B, D
  and F are 0.70 to 0.81 of it, A and C are not resolved, and E is 1.48 times
  it. The page form wins every mix there (`sh bench/scripts/ooc.sh 268435456
  --top 3000000 --bottom 3000000 --reps 8 --arms
  supdb,supdb-nozpages,supdb-nocache --passes
  load,read,read-threaded,scan,scan-threaded,mixes,scan-mixed,mixes-scrambled`
  at `4b7543413`). Done when the default is within a twentieth of the best fixed
  layout of each, with E's lead at adjacent hot keys kept.
- **The full rewrite of a store ten times its bound at the writer's pace.** The
  writer waits for merges once the pieces standing cost more than a table's
  share (`Db::pieces_over`), and a rewrite of thirty million keys under 332 MiB
  takes some ten times the writer's CPU. The planner's look for promotions and
  one merge in flight where three may run are most of it. Done when it is
  within twice.
- **A commit waits for a whole merge where the pieces are over their allowance.**
  A commit that seals waits in `Db::land_seal` until a merge lands
  (`Db::pieces_over`), all of it at once. With a million keys written three
  times over under 330 MiB beside four scanning handles, 19 runs that lived had
  37 commits over 400 ms and 13 over 600, the longest 1.2 s (`pace_probe
  1000000 alike DIR 4` in `bench/`, at `9aa391dae`, in a memory group of that
  size); the longest of them wait there. The merges are at work meanwhile. That
  they are slow because the scans take the cores and the file cache is
  suspected, not shown. To try: the hold spread over the commits, as the pace's
  is (`PaceLeft`). Done when no commit of that load waits 400 ms for a merge.
- **The bounded rewrite's pace moves two and a half times between runs.** The
  room left for tables is computed from a maximum that only rises
  (`Room::stepped`), so one early peak slows the whole run. The pace was read
  with a second such maximum in, which `475a904d8` took out, and not since.
  Done when ten runs of ten read the fast pace and none is killed. Letting the
  step go after 32 to 64 landings was tried (`fd6b28137`) and taken out: three
  million keys under 276 MiB beside two scanning threads were killed four times
  of four, against two of four with the step kept.
- **A commit's sync that waits most of a second in the ten-percent burst under a
  bound.** The writer waits in one `fdatasync` for a seal's writeback in some
  passes of a store of ten million keys. Done when its rate is resolved and
  the change that brought it named, or it is shown to be the host's.
- **A landing's boundary keys read from the raw file.** A landing reads the key
  a block begins at from its partition's raw file (`raw_key_into`), though the
  compact form serves that partition's reads and the store has dropped the raw
  file's pages from memory: a read of the device for a key it may hold in the
  form. The scans' copies are given up for those waits (`Db::unscanned_look`),
  which cures the merges' delay and not the reads, and not under
  `Upkeep::Inline`, where nobody looks at what the landings waited. Done when a
  landing over a partition its form serves reads no page of the raw file
  (`Reader::raw_touches`).
- **A burst of one percent under a bound.** At three million consecutive numbers
  under 1 GiB a synced rewrite of one percent of the keys takes about a third
  longer than it did in 0.1.0, and over random ids about an eighth. The commit
  waits there for the thread that builds the copies scans read, whose processor
  time for a write is up by more than a quarter. `7e479bd4b` was level with
  0.1.0 and `60ed0fcf4` was not. The scans after it are as fast. Done when the
  burst reads level with 0.1.0's, in one binary (*The release before*).
- **A kill beside a rewrite, to be counted again.** Under a 256 MiB bound one
  run in twenty-eight of three million keys was killed in `beside-rewrite`,
  the group's anonymous memory going from 83 to 252 MB in 0.58 s (`sh
  bench/scripts/ooc.sh 268435456 --arms supdb --top 3000000 --bottom
  3000000 --reps 1` at `bfec7abd5`). No segment writer held a byte of
  records or blocks there, over the 328 outputs of one run that finished.
  The pass alone was not killed, in twenty-five runs. The kill at thirty
  million keys under 332 MiB (*The bounded figure across what it turns
  on*) is in the same pass. The thread that builds blocks ahead kept every
  table the writer replaced while it built, a long scan did while it ran, and
  an upkeep pass did while it made a handle's table. Since `d6f4368b` the first
  two keep none, and the pass gives up within 64 keys of being asked to: of
  `bench/examples/beside_scans.rs passes 300000 10 0 DIR 1000 2 0 0` under 192
  MiB six runs of twelve were killed at `7762c564f` and none of twelve at
  `d6f4368b`. The command above has not been run since. Another candidate is the
  cached blocks an upkeep pass copies under a reader's pin, counted once it
  publishes. Done when fifty runs of it in a row end.
- **A small stated memory is passed by the store's own count.** At 64 MiB and
  under (`Options::memory_budget`), a cache that a handle grew and then left
  idle is kept, two tables at the least size they are cut to take what is left
  and more, and the store counts more than was stated. Two ways: a table whose
  first blocks are smaller under a small statement, or a cache that grows only
  into what two such tables leave. Done when a test over every size from 24 MiB
  up counts nothing past the statement.
- **Commits of whole seconds beside a long scan under a small stated memory.**
  What a caller's pin holds of the tables replaced is left out of the next
  tables' room (`Standing::replaced`). Beside a scan that stood long the tables
  were cut at the floor of 1 MiB, the pieces piled up, the scan over them was
  longer and held more, and a commit waited on the seals: with 128 MiB stated
  and no limit on the group the longest was 2.4 to 11.0 s over six runs, past 3
  s in five (`bench/examples/beside_scans.rs load 3000000 3 128 DIR`, at
  `f41445e5b`). Over six runs each it was 0.10 to 0.18 s at `7762c564f`, and
  0.11 to 0.19 at `d6f4368b`, where a long scan's pin holds the tables that
  stood as it began and none made since (`Reader::scan_ends`). In the second
  load below, with 128 stated, all
  130 commits over 200 ms of twelve runs waited for a seal to land, the longest
  0.73 s, by stacks sampled with a program that is not in this tree (at
  `bab8981e4`); what the seal waits for was not sampled. The term cannot simply
  go: under a real limit of 276 MiB on the group more runs of `writes 3000000 50
  STATED DIR` are killed without it. Killed as it is and as changed, by an
  earlier program of the same load at `392940ff4` and, with nothing stated,
  `30db09af8`: with the term gone, 10 and 19 of 24 with nothing stated; with the
  tables held to a quarter of the room, 6 and 15 of 24, the longest commits 0.94
  and 0.91 s; with it gone under a stated memory alone, 0 and 5 of 6 with 120
  stated, 8 and 12 of 12 with 140; with it gone beside a pin that has stood 100
  ms, 6 and 11 of 11 with 140, though that left no commit past 0.24 s in the
  first load. The pin's age does not part the two loads: near the limit the
  files leave the page cache, and a scan of 500 keys stands 0.3 to 1 s too. What
  parts them is whether memory is short, which a store of a stated memory does
  not read. With the block pool in the room's sum the term is to be priced
  again, since the pool gives back the memory the term stands for. Done when one
  tree has no commit past 1 s in the first load and no more runs killed in the
  second than with the term, at 140 stated and at none.
- **A handle's first scan behind a writer pays for the writes before
  it.** Out of core a scan by a caller's handle may wait up to about 0.2 s for
  its settle, of the whole store's pending writes whatever range it asks for:
  5 settles over 100 ms in 7 runs, with 190 to 601 major faults each, at
  `7f5797def`. Each run was three minutes of a writer and scanning handles
  over a store in a memory group of 3,000 MiB, two seeds in turn, by a program
  that is not in this tree. What is left is the writes over forms that a settle
  resolves up to `HANDLE_EXACT_MOST` and, guessed and not counted, the keys
  whose heads tie a sample's (`OrdIndex::floor_stride`), which no bound covers.
  Done when no scan of such a run takes over 100 ms for its settle, with the
  shape in the suite.
- **The commit that freezes a table for a seal takes 65 to 137 ms beside
  scans.** A writer that never pauses, beside two scanning threads, has one
  such commit in about 2,200, where the median is under 2 ms. Some 80 ms of it
  is outside the pace's wait (`Db::hold_within`) and is no sync the writer
  issues. Done when each part of that commit is named by a count, and none is
  over 60 ms.
- **A writer waits while the allocator's freed memory goes back.** `heap::trim`
  calls `malloc_trim`, which gives an arena's pages back under that arena's
  lock, and a writer that allocates in it waits. Under `strace`, which makes
  each call longer, four runs of five at a million keys held the writer 87 to
  306 ms in a `futex`. With no tracer, by stacks sampled in the process with a
  program that is not in this tree, 7 commits of 8.6 million took over 200 ms in
  nine ten-minute runs of mixed reads and writes under 3.5 GiB, the longest 411,
  and each waited on it (at `4b7543413`). Of the 377 commits over 60 ms in
  twelve runs of the shape of `bench/examples/beside_scans.rs writes 3000000 50
  128 DIR` under 276 MiB none did (at `bab8981e4`). Done when no commit waits
  over 60 ms by it, counted by a program in this tree, or the price is stated in
  `bench/DESIGN.md`.
- **The look for a landing's room waits for frees handed over before it.** The
  trim thread frees what it was given, unlinked files among it, and then looks
  (`trim_loop`). Done when the ask and the look are stamped at a landing under a
  limit, and the forms go first if the wait is worth it.
- **Scans beside a writer that never pauses lose about a twelfth to the pace.**
  With the forms published before the fill the writer commits 44% more and the
  scans run 8% slower, one run a side. Done when it is read by three runs a
  side and either cured or stated as the price in `bench/DESIGN.md`.
- **The writer's wait for its upkeep is as long as the pass's settle.**
  `Lend::take_back` waits for the pass in flight, and a scan and most publishes
  ask for it. The fill gives way at its next block, and the settle files every
  write it was lent first. Read at 30 to 65 ms for the first scan after a burst
  at three million keys, and once at 255 ms (`finish_hand`). A settle that
  asked between its steps moved the work to the scan, and is out of the engine.
  Done when no such wait is over 60 ms, with no write left half settled and the
  scan after it no slower.
- **The step the room holds back counts a block cache's grant.**
  `Room::stepped` takes for the others' growth whatever is held more than at
  the last reading, what the caches are promised with it, so a grant given and
  filled between two readings is held back for the store's life as if a
  neighbour had grown by it. Leaving out every rise of what is promised hides
  the others' growth where a landing drops a cache's forms under an old grant.
  Done when what each cache holds past its own budget is counted and taken out
  at both readings.
- **A block's build asks the kernel for what it has just been told.** Out of
  core each piece a block's build reads is asked for ahead of the read
  (`Reader::pieces_willneed`), and each ask first looks whether the piece's
  first page is there (`resident_at`, a `mincore`). Beside a writer over three
  million keys under 1,024 MiB the scanning thread made some seven looks a scan
  of 500 keys, 6% of its samples, at `b9eddd396`: every look of the thread's,
  not split by who asked, in a program that is not in this tree. The asks are
  there for a block whose updates lie in many pieces after a burst, where each
  page not there is a device round trip taken alone. A build with none of them
  is unresolved. Done when a page found there is not looked for again at every
  build, the scans beside a load held at one rate are faster for it, and the
  first scans after a burst out of core take no more major faults than now.
- **A scan that writes through its own handle keeps all it replaces.** A write of
  a handle's, or an isolation set, while its long scan runs or its cursor stands
  takes the end of its pin away until they are over (`Reader::move_to`). So a
  thread that rewrites a store as it scans it, through one handle under
  `Atomicity::Write`, keeps every table it fills in memory and every file merged
  away on disk until the scan ends; through a second handle it keeps what the
  scan began at alone. Closing the pin again after each move bounds nothing: its
  epoch stays the scan's start, and each write raises the end. Candidate: a slot
  of its own for the view the handle moved to, as a look has one
  (`Reader::reach`), with the scan's pin and its end left as they are. Done when
  such a scan keeps no more than one beside another handle's writes, held by a
  test that counts what waits.

### API and bindings

- **Writes seen one by one under the policies that keep a log.**
  `Atomicity::Batch` is taken with every `SyncPolicy`, and `Atomicity::Write`
  with `Unlogged` alone, since nothing logs a handle's write. Three pairs are
  refused, and each is worth opening only for what it would make faster:
  - `Always`: a write is durable when its call returns, and the threads that wait
    share one sync, where today each commit waits for a sync of its own. To
    decide: whether the writers share a log, or each has one of its own, and
    whether a read may see a write before its sync has returned, which under
    `Batch` only a handle at `Isolation::Dirty` does.
  - `Explicit`: a `sync` writes the log since the last one, where under
    `Unlogged` it writes the live table into segments. The price is a frame a
    write, and an overwrite in place now costs none.
  - `EveryN`: a write outlives a killed process, so its frame reaches the
    kernel before the call returns. That is a system call a write unless
    several threads' frames go in one, so it may offer nothing over `Batch`
    with a commit a write.

  A log several threads write has to keep each key's writes in the order they
  took effect, and a crash has to leave a set of writes the guide can state.
  Done when each pair is priced against `Batch` with a commit a write, at one
  thread and at several, `Always` beside RocksDB's group commit and `Explicit`
  beside FASTER's checkpoints too, and is then opened, documented and held to its
  crash states as the others are, or stays refused with its price recorded.
- **The modes' older names.** `Options::respell` takes the four hidden options
  the suite set before the modes were public (`put_in_place`, `share_on_write`,
  `shared_fall_always`, `held_frames`) for the modes they stood for, so that the
  suite of the base a change is timed against opens both engines. Done when that
  base's suite names the modes, and the four, `respell` and their two tests are
  gone.
- **The store in one file.** Segments, indexes and form files can be extents of
  one file (`Options::one_file`, off). Left: the log, the manifest's slots and
  the open run in the file, a checkpoint by copy, and a store made at a path
  the caller names. Done when the default is set where the suite reads it
  better, or the layout is refuted. Design: `scratch/onefile/design.md` at
  `5b81772`.
- **`flatindex`'s in-place variants out of the public API.** `plan`,
  `plan_inline`, `encode` and `encode_inline` take slack for updates in place
  that no engine path writes. Done when they are the crate's own.

## Low priority

### Correctness and durability

- **A file that says which store it is of.** No log, run or segment in the clear
  carries its store's identity, so a file of another store, or of a forked line
  of the same one, under a name the store uses is taken without an error where
  its range and place fit. A slot that held the checksum of its log's first
  frame would tell another store's log, but not a fork's that begins the same.
  Done when a new version of the format has an identity in each, and an open
  refuses a file of another store by its name.
- **A log file a slot covers goes without the segments that cover it read
  whole.** A kill between a landing's slot and the retirement of its log file
  leaves the file, and the next life removes it at its first landing. Where a
  value block of the segment was damaged since, the file held the other copy.
  The older manifest slot, with the log behind it, is a second way to the newest
  seal's records as well, until that same landing writes over the slot. The
  segment's sync has returned by then, so what is at stake is damage after it,
  which the read that meets it answers as an error. The open that takes an older
  version's store does read them whole where the older slot leads to the store.
  Any other open would have to know the file's first sequence before the replay.
  Done when such a file goes only once the segments that cover it have been read
  whole, held by a test that damages a block between the two lives, or it is
  chosen to leave it.
- **One walk of the log at an open over a run.** An open with a run of ordered
  ingest beside a log walks the log three times: to decide which runs are the
  store's, to place them, and to replay. Beside a noted range alone, or with
  something to remove and no run, it walks it twice. Done when it walks it once
  before the replay, counted, and reads no slower than the same log with no run.
- **What a guard does not cover.** The writer's failed directory barrier is
  made good by guards ([Crashes](docs/design.md#crashes)). The segment work's
  own, a seal's landing and the rename's publish, stops the seal queue instead
  and leaves `dir-lost`: every write stays durable, and the store takes none
  until it is reopened. Done when those names are guarded too, a cipher's
  envelopes and a promotion's renames included, with a test at each crash window.
- **A one-file build's reads bounded to its own extent.** In the one data file
  the kernel reads past a build's own extent into the next file, so its form
  file is checked page by page instead of trusted. Done when every read a build
  makes is bounded to its extent, and the one-file arm's builds are priced with
  it.
- **A merge's inputs in one file go at the open with their output unread.** In a
  store of files an open after a crash reads a merge's output whole before it
  removes the inputs; in one file their room is given back first, and a damaged
  output then has no other copy. Done when both read it first, held by one test
  over both.
- **A store in one file asks once more for room before it refuses.** The ranges
  of a merge's inputs come back when the trim thread drops them, and an ask that
  finds none meanwhile is kept as a failure. The ask is made under the table's
  lock, which the frees take too, so the second ask belongs to its callers. Done
  when a seal that fits what waits to be freed is not refused.
- **No key or value can panic or stall the store, as a contract.** Done when
  the crate docs promise it and the fuzz draws from the whole of the key and
  value space under it.
- **An open on a full disk can refuse for room that files of nobody's hold.** Temp
  names go before an open's first step that needs room. A log file kept as a
  spare goes only once both manifest slots stand, and segments no manifest names
  only once the named ones check out, so an earlier step can be refused for the
  room these hold. Done when an open refused for room has first removed every
  such file no earlier step rests on, or names those it left.
- **An open past one damaged segment.** One segment whose key section fails its
  checksum refuses the whole store. Done when an open sets a segment aside on
  the caller's word and names what it leaves out, held by a test.
- **The log's last page without its first sector.** A log whose last page lost
  its first sector, with nothing written after it, opens without the commits of
  that page. Every earlier page is named by a later one, so the same damage there
  is refused. Two cures have a price: a frame whose later sectors say what the
  first held, which is a new format, or a second block written with each
  acknowledged append. Done when one is built and priced, or the owner takes the
  loss as stated in [the guide](docs/rust.md#damage).
- **A run's last two commits under one lost sector.** In a run of ordered ingest
  a commit's marker says which commits before it a sync had covered, under one
  checksum with the commit's own records. So a sector lost across the end of the
  last commit but one and the start of the last leaves a marker that no longer
  checks, and both read as the end, the acknowledged one with them. A checksum
  of the marker's own words would tell that a commit is missing, and is a new
  format. Done when it is built and priced, or the owner takes the loss as
  stated in [the guide](docs/rust.md#damage).
- **A partition that holds a record with no value, under a slot that says none
  does.** A forged file can hold one, and `Reader::scan` then counts a key it
  handed nothing for. Done when it answers no count above the keys it handed
  over, with a forged partition as the red input.
- **A failed barrier the rules call kept.** `CLAUDE.md` names a failed barrier
  among the failures that are kept, and the store makes one good with guards
  first. Done when the owner's rule and the source say the same.
- **A slot forged with its checksum.** A manifest slot changed and given its
  checksum again can still be taken where it names a covered sequence that is
  too high, or, in a store kept in one file, wrong places for its files. Done
  when it is decided what an open holds each to and at what price, and a test
  forges both.
- **A segment's checksum in the slot.** A manifest slot names a segment by its
  file name, which for a partition or a piece gives its key range, and in a store
  kept in one file by its length and its first page's checksum too. A checksum of
  the segment's key section beside the name would tell two segments of one range
  apart. It is a change of the format. Done when the next format has it and an
  open holds each named segment to it.
- **A failure told twice, or by nobody, as a store closes.** A manifest slot whose
  write fails is kept (`Maint::slot_failed`) and left for a call to answer as
  well, so a `close` tells of it twice. A merge's failure met by the ask that finds
  the seal queue stopped gives way to the stop's (`Db::heard`), and that of a seal
  still with the store's thread as it ends (`Maint::run`) is dropped. Done when
  each is told once, held by a test of each.
- **A file put there with a number near the limit.** An open takes a log file, or a
  run's, numbered under `NUMBER_END` for the store's own and counts on from it, so
  one at the limit's edge, which nothing but a hand puts there, has the store
  write commits into a file the next open refuses. Done when an open refuses a
  number nothing before it leads to, with the directory as found.
- **A seal refused for want of a resource ends the store's writes.** A seal
  whose step is refused a mapping or a descriptor before anything of it is
  published is kept as a failed sync is, though nothing on the device is in
  doubt. Done when it stays at the front of the queue, its table and log
  standing, and is tried again at the next commit, with the steps past the first
  publish kept as they are.

### Encryption

- **The layer's rule for a sync in flight, held beside a kernel's.** The tests'
  file layer models what a failed sync loses while another is in flight, and
  `tests/kernel.rs` has no such case, since it needs a device that stalls one
  write and fails another. The layer also owes a failure by descriptor number,
  where a kernel owes it by description. Done when the case is there and the
  layer owes by description.
- **A log of another history behind commits the log never took.** Under
  `SyncPolicy::Explicit` and `Unlogged` a slot covers batches dropped unwritten,
  and its place is the last record written before them, so a log that went on from
  that record in another history [opens behind
  it](docs/encryption.md#what-is-not-detected). Done when what is written after
  such a drop is bound to it, at no write more a flush, and a test that puts such a
  log back is refused.
- **The logs 0.1.0 wrote, left at the first open.** A store it made goes on in its
  log's last file, whose records are in no chain, and takes [a record of another
  history](docs/encryption.md#what-is-not-detected) until the log's first
  rotation. Done when the open that brings such a store up begins a file of this
  release's behind a slot that covers the old ones.
- **The paged log's walk at the plain walk's count.** An open spends some 32
  instructions a record on finding which frame lies whole in its page. Done
  when the walk is within five a record of an unpaged log's.
- **The ordered indexes' tops read again before a publish, priced under a
  cipher.** `Maint::tops_before_publish` reads them up to ten times a landing.
  Done when a count says what that costs, and they are kept, read once or taken
  out by it.
- **A read under a cipher that cannot answer without its check.** Each read path
  asks the cache, as it ends, whether a chunk failed its tag, and only the
  source's text is held to that (`tests/source.rs`). The owner wants the ask in
  the type a read answers through. Done when a path that does not ask does not
  compile, at no instruction more a read.
- **The plaintext a store under a cipher holds follows the room.** Two stores
  in one process share the room in equal parts, which no test holds, and a
  caller whose own memory grows is unpriced. Done when both are tested under a
  bound with nothing killed.
- **A chunk of plaintext on a page of its own.** The cache counts whole pages, and
  a chunk of 4,080 bytes laid end to end with the next takes two, so a cache
  smaller than what is read holds about half the chunks its size suggests: at 64
  MiB under a store of 562 MB, counting the pages took random point reads from
  167,000 to 149,000 a second (medians of five alternated runs of `cargo run
  --release --features cipher --example cipher_store -- 2500000 64` at
  `d426a23f7` and `be772d29e`, one sitting). Plaintext is lent as one range
  across chunks, so a page a chunk changes what a read is lent. Done when it is
  paired against the layout as it is, on scattered reads and on runs that cross
  chunks, and the better is kept.
- **A cache's fill where the kernel has no page to give.** A fill writes into a
  page of a memory file the kernel has yet to give, so under strict overcommit
  the process gets a `SIGBUS` and not an error. Asking first
  (`MADV_POPULATE_WRITE`) answers an error, at a price a fill that no row has.
  Done when the read answers an error there, and a miss's price is read with the
  ask in.
- **A long run read through a source that copies.** Such a reader keeps the block
  it last fetched, but not past a run of more than 1 MiB (`SCRATCH_KEEPS`), so a
  compressed block of several such runs is fetched and decoded whole for each.
  Done when a read or a walk fetches each block's bytes once, held by a test over
  a source that counts what it is asked for, and a thread keeps no such buffer
  once it is done.
- **The heads' copy under a cipher.** `Options::heads_owned` makes no copy under
  a cipher, so every seek reads the ordered index's heads through the cache.
  Done when the copy is made by the piece and priced under a bound.
- **The controller's model held to a measurement under a cipher.** At five
  million keys under 640 MiB it predicted no fault where the census read 0.6 a
  read. Done when the prediction and the census are printed side by side and
  agree, or the selector acts on the difference.
- **The controller under a cipher prices the kernel's cache alone.** It sees
  nothing of a store that fits memory but not its own cache of plaintext. Done
  when the form is priced for such a store, and the controller reads that cache
  where the form pays.
- **A store under a cipher on another platform.** Off Linux `Encryption::Cipher`
  is refused, which no test holds. Done when a test holds the refusal, and then
  when such a store opens and passes `tests/cipher.rs` on macOS.
- **A store under a cipher, in its cache, at the plain store's rate.** A reader
  asks for every range before it reads it, so scans trail the store in the
  clear, a walk by rank the most. Done when walks ask a window at a time and a
  point read asks once a piece, each counted on the plain read first.
- **A store under a key, priced on a kernel with hardware AES.** The pairings
  ran where the kernel has no AES instructions, and its synced writes read at
  half. Done when one has run under `xts-aes-aesni`.
- **An envelope written in one pass.** A published segment is written plain in
  memory and then encrypted, at some six tenths of the plain rate. Done when
  the segment writer writes the envelope itself.
- **The builds ahead's last cold partition under a cipher.** At five million
  keys under 640 MiB a load can end with partitions unbuilt, because a cold one
  is taken ahead of warm ones. Done when that order is priced on the bounded
  rungs and every rep's load ends with its partitions built.
- **The open after a crash, under a cipher.** It takes up to 2.6 times the plain
  store's. Done when its phases are stamped over both stores, and it is within
  its decryption's cost of the plain one.
- **The log a store under a cipher keeps on disk after an ordered load.** The
  log's files stand beside the segment that holds their records, most of a byte
  a byte stored. Done when a log file a manifest on the device covers holds no
  disk past the load's `sync`, with the recycled file priced against freeing
  it.
- **The encrypted roster past the quick scale, and the kernel's side.** Its row
  is of the quick scale, and no comparator has run on a directory the kernel
  encrypts. Done when a `full` row of it is committed, the bounded rungs are
  paired against encrypted RocksDB, and the three stores are paired on such a
  directory.
- **The threaded mixes in the encrypted roster.** The two LMDB arms refuse
  writes from threads there. Done when they take them, and the roster carries
  the cells.
- **The log's sealing under the door.** Under a cipher the log seals its own
  writes, so each change to its write path is made twice. Done when it writes
  to a file the vault hands it, and `Wal` has no branch on the cipher.
- **Every mechanism held to acting under a cipher.** A new whole borrow of a
  section passes every check and does nothing under a cipher. Done when a group
  runs every plain store's test under an identity cipher with eviction at every
  rest, the fuzz does so at a small cache, and the asks of a read, a scan entry
  and a merge step are a list that only goes down.
- **Six mechanisms of the plain store, held under a cipher.** Shared live tables,
  drains answered at a readable landing, copies claimed by key sequence, packed
  copies, frozen tables held to bytes and a run's file made ahead were written
  for a store in the clear. Done when each is read for the bytes it reads and
  held under a cipher by a test where it reads a file.
- **Timing rows against the store before the encryption merge.** A count held
  that a store in the clear pays nothing, and a count sees no stall. Done when
  rows at `09cadec` and `99d44af` on one host leave no plain cell on the worse
  side.
- **Defaults inherited unpriced under a cipher.** `bounds_by_heads` and
  `land_bounds_read` were chosen on plain stores. Done when each is paired
  under a cipher in memory and under a bound.
- **A damaged ordered index under a cipher, rebuilt.** It refuses the scans, and
  every read and write after them, though the store could make it again from its
  segment as it does in the clear. The open reads only the index's header, and
  reading the whole is eight bytes a key at every open, so the next open would
  have to be told that a chunk of it failed. Until then [a caller moves the file
  aside](docs/encryption.md#what-a-change-to-the-directory-does). Done when the
  open after such a failure makes the index again, held by a test.
- **An index written at its landing.** Under a cipher, and in a store kept in
  one file, the ordered index of a seal is written and synced as its segment
  lands, where a store of files in the clear writes it a moment behind
  (`Options::ords_behind`). Done when both write it behind too, with the crash
  states between the landing and the name built by the power tests, or the wait
  is priced and stated.
- **An index made again under a cipher gets its file at the next flush alone.**
  The open makes a missing ordered index in memory, and its file is written with
  the next manifest, so a store that is only read makes it again at every open,
  reading every key of that segment. Done when such a store's second open makes
  none (`Db::ord_rebuilt`), and `an_envelope_of_an_index_made_again_is_never_left_torn`
  still passes.
- **`crypt::encrypt` on every platform.** It is compiled on Unix alone. Done
  when it compiles and is tested off it.
- **A breath that runs out.** A builder waits for the cache twenty milliseconds
  at most and then reads on, so an evictor kept off its core lets it past the
  bound. Done when a breath that ran out is counted, and a test holds the bound
  with the evictor held.
- **A checkpoint under a kernel key, held to its refusal.** Done when the
  `fscrypt` group holds the refusal's words, the store unmoved and the
  destination absent, as `tests/cipher.rs` does the cipher's.
- **A store under a kernel key through a power cut.** Its crash test ends the
  process alone. Done when the cut states run on the encrypted filesystem and a
  mutant fails them.
- **The sealed log's write without its copy.** Under a cipher a write is laid
  around the page headers in a buffer, where the plain log hands the file
  slices. Done when it is slices too, priced on the write mixes.
- **A settle's rewarm under a cipher that left 0.88 of its records mapped.** One
  test failed so once, beside a whole gate's load, against a floor of 0.9
  (`a_settles_raw_rewarm_under_a_cipher_asks_for_the_envelopes_and_decrypts_nothing`).
  Done when the shortfall is made under memory pressure, and the engine asks
  again up to the kernel's count or the floor is shown to be the test's.
- **A read of one key larger than the cache.** A read holds what it is lent
  until it ends, so a key whose values outrun the store's cache holds it past
  its budget. Done when a walk of one key's runs rests between blocks, held by
  a test.
- **A miss at less than a fault.** Over half of a miss in the store's cache is
  the kernel's fault on a fresh page. Done when a run of chunks read in order
  is populated in one call, and reads out of core are priced with it.
- **A neighbour's shared memory beside a store under a cipher.** A store
  under a cipher that reads its limit from the platform does not take a
  neighbour's shared memory off its room (`Db::room_of`), since it cannot
  tell it from its own plaintext. It needs a count of its own memory files,
  those being written included. Done when a neighbour that takes shared
  memory lowers the room of such a store by as much.
- **A commit of an encrypted load waits for a whole merge.** Beside two long
  scans under a small stated memory the room for tables shrinks between two
  seals, and the level-0 pieces' allowance and the stop past it fall with it, so
  a writer that was under the stop is past it and waits for the merge in flight.
  At 13.9 million keys and 128 MiB stated, the longest commit of a load is 0.67
  to 0.83 s in three runs, where `57feb118e` has 0.24 to 0.45 in six; the
  longest scan is 0.63 to 0.66 s against 0.21 to 0.55, and the load itself 60 to
  64 s against 176 to 206 (`beside_scans load 13900000 1 128 DIR cipher` at
  `4b7543413`, in `bench/` by `cargo run --release --no-default-features
  --features cipher --example`, its source carried to the other commit, the two
  builds by turns). The longest wait for the pieces is most of the longest
  commit in each. One run in several has a stretch where the room seals tables
  of a third the size, and a commit there waits several times longer still. What
  cuts the room there is not known. Done when a trace of such a run, second by
  second, of the room (`Options::room_top`), what is held back from it and the
  tables names it, and no commit of that load waits longer than its own pieces
  owe.
- **The merges behind an encrypted load under a small stated memory.** Beside
  two handles of short scans at 128 MiB stated, the load is slower than at
  `ba0539adf`, before the store was held to its statement: 44 to 54 s against 34
  to 52 at 13.9 million keys, and 175 to 179 against 105 to 129 at 27.8 million,
  three runs a side by turns. The longest commit is 1.0 to 1.5 s against 0.2 to
  0.3 at the smaller size and 1.6 to 1.8 against 2.2 to 4.6 at the larger, with
  about as many commits over a second there. In return the peak is at most 370
  MiB against 555, and the handles, which have no set rate, scan more: 180 to
  260 a second against 103 to 200 over both sizes (`beside_scans load KEYS 1 128
  DIR cipher short` at `4b7543413`, built and carried as in the item above). In
  one run a side the load in the clear and the load with no handle are level, so
  what is left is of the cipher beside scans. Two merges beside each other are
  each charged their whole time, and charging it once made the load shorter in
  both of two rounds. Leaving a piece that lies across a split to its turn
  gained nothing. Done when the load is within a fifth of `ba0539adf`'s at both
  sizes beside scans at a set rate, with no longer a commit than it has at the
  smaller.

### Performance in memory

- **A range whose callback drops its handle's last cursor.** It takes each block
  after that by a look of its own, as beside a cursor, where a range by itself
  walks the published copies as they lie: the end the cursor left it says nothing
  of them (`IN_PLACE`). Done when such a range walks them so from its next page.
- **An absent key in the smallest store.** At 10,000 keys a read of one takes 55
  ns against the 40 of the [first version](bench/ARMS.md#the-first-version)
  (`supdb-v0`), which is behind or level from 30,000 and takes ten times as long
  over a key that is there (`bench run --scale full --arms supdb --top 10000
  --bottom 10000 --reps 3 --passes load,read,read-absent`, and with `supdb-v0`,
  at `2e3f4535d`). About half of the difference is the read's pin
  (`Reader::enter` and `leave`, 15 in a hundred of the samples of `perf record
  -e cpu-clock`, against 3 for the first version's look for a newer state). Done
  when it reads level, with every other read no slower.
- **A scan over a block whose every key was rewritten.** It is level with
  `79a6f4b4d` at 10,000 and 30,000 keys, where another walk of the block's
  deltas (`722b787cd`) was 3 to 11 in a hundred faster on twelve hosted machines
  (the workflow `pair.yml` at that commit, with `base` `79a6f4b4d`, `duets` of
  `supdb-cache256:lag:10000 supdb-cache256:lag:30000` and twelve `machines`).
  That walk has no loop over a key's values, and calls out of line for each key
  that holds several: 13 in a hundred more instructions at two values a key, 4
  at eight (`019743dea`). To try: the same walk, handing what is left of a
  block, once, to a walk with the loop at the first key of several values. The
  clock decides, since instructions told little of what it read. Done when it is
  faster than today's walk at one value a key and no slower at two and at eight,
  which `lag` does not write and which need a pass of their own.
- **A scan that starts among deleted keys.** It steps over every key deleted
  since the last seal, again at each scan: in `Reader::scan_partitions` where
  nothing is sealed, and over a wide block after each commit where something is.
  A job queue, whose first keys are always the deleted ones, pays it at every
  take. To try: a seal the scans have paid for. A scan counts the keys it stepped
  over that had no value, on the handle's own line; the writer adds the counts up
  at a commit; and a seal is due once stepping over them has cost what the seal
  and its part of a partition's rewrite would. A scan that meets no deleted key
  must run no instruction more. Done when a queue of 100 jobs beside a million
  other keys, scanned for its first after every 100 takes, answers in under 1 ms
  throughout 100,000 takes, with no load and no mix slower. The queue needs a
  probe of its own under `bench/examples`.
- **The first scan after a burst.** It waits for the upkeep pass in flight and
  settles what the thread trailed by. Done when it costs what the scans behind
  it do, in memory and under both bounds, with no burst slower. Design:
  [Threads and publishing](docs/measurements.md#threads-and-publishing).
- **The settle's cost a key.** Filing a write into its block's form is what E's
  commit and a burst's first scan pay, and E's commit costs twice LMDB's. Done
  when both lead under both policies. Design: [What filing a write
  costs](docs/measurements.md#what-filing-a-write-costs).
- **A light form's conversion with a trigger of its own.** A form under the
  dense count is converted only on a walk something else started. Done when
  scans that read it start the conversion, priced on mix E.
- **The index layouts the study found.** A study of the ordered index left
  layouts that were never built in the engine
  (`docs/index-theory.md` at `3887311f4^`). Done when one is priced behind
  an option in the suite's shape, or refuted there.
- **Keys that are no run of numbers.** Over random ids no dense stride form can
  be built, and the block form serves. Done when each lead a comparator holds in
  the rows of ids has a pairing. Design: [Beside LMDB over random
  ids](docs/measurements.md#beside-lmdb-over-random-ids).
- **A write's first touch of the memtable's index.** An eighth of the writer's
  time in the full rewrite at ten million keys under 1.25 GiB is page-table
  flushes, because the index's pages are read before they are written. Done
  when writing them first is priced.
- **A plain merge that asks nothing where its inputs are resident.** Done when a
  test counts no ask over resident inputs.
- **An ordered live table, priced.** The live table is a hash table, so a scan
  sorts a view of it and the writer keeps merged blocks current. Done when a
  table kept in key order is an arm the suite has paired, and the default is
  the one that reads better.
- **A seal threshold that grows with the store.** The live table, its log and an
  open's replay grow with the store, up to a full table at about 9 GiB, which is
  the price of two levels. Past it the bytes written a new byte grow instead: by
  [the model](docs/design.md#amplification) 6 at 10 GiB, 35 at 100 GiB and 330 at
  1 TiB, against 5.9 below it. A third level is the alternative. Done when a
  shuffled load of 100 GiB is banked beside RocksDB's, with the sizes of the
  table and the log and the bytes written, and the growth is bounded or stated
  as a price.
- **A piece cut at fences that have moved waits for the next seal.** A landing
  does not plan its merge, which wrote more through a shuffled load. Done when a
  store at rest merges it and a load writes the bytes it writes now.
- **A large run's three copies.** A run larger than a block stands three times
  while it is encoded: as the values were given, as the run, and in its block. A
  run made straight into its block would hold one fewer, and touches every key
  whose values have one width. Done when that is counted (`sh scripts/cost.sh`)
  and either written or found dearer.
- **The forms' memory from a pool of the store's own.** The forms' buffers come
  from the C library's allocator, whose free memory goes back only by a walk of
  every arena under its lock, and a load beside handles that scan waits on such
  walks. The branch `claude/review4-reader8` holds a pool of blocks with smaller
  buffers cut from them, which gives a block back without the walk. It shortens
  the waits and loses scans beside a writer at full speed, in the bursts in
  which a scanner has caught up with the forms. Why is open, and is what to find
  first. Tried there and dropped: giving back all idle blocks at a short
  reading, always keeping some idle, the longest blocks first whatever their
  age, and small buffers left to the allocator, whose walks came back. One
  `process_madvise` for many ranges brought no more scans; it needs Linux 6.15,
  tells the processors once a call only from 6.16, and a container's default
  filter refuses it. An earlier heap for the forms (`src/db/formheap.rs` at the
  commit `git fetch origin f0fdefdef3f239d2a6405aa28e818170d00f3427` gets) cost
  the conversions' builds up to a fifth. Done when what the scanner loses in
  those bursts is named by a count, and the pool costs no scan beside a writer
  at full speed, or is refuted.
- **A cursor that lends in place from the mapped walk.** `Reader::cursor` copies
  each value where a callback is lent it, and after an ordered load it trails
  LMDB in cells the callback wins. Done when it reads at or above LMDB in every
  scan cell of both loads.
- **A scan with the registers it had before the error type.** `Reader::scan`
  spills three values since every call answers `supdb::Result`, one instruction
  an operation. Done when `lag0_probe`'s `scan` reads 414,979 or less.
- **A keyed read's cost a source.** Under a seeded hash each piece beyond the
  first costs a point read some 47 instructions more. Four levers are unpriced:
  the finished word carried from ask to test, the order of the asks, a frozen
  table's seed, and `Reader::sweep_retired_states`. Done when a read over three
  pieces counts what it did at `80ca119`, or each lever is priced and turned
  down.
- **`supdb-ingest`'s read p99 at three hundred thousand keys.** It read some 6%
  worse than at `80ca119` in two sittings of three, with the rate level. Done
  when two sittings of the arm alone read it level, or the read the p99 lands
  on is named by a count.
- **A published snapshot that is not copied whole at a merge.** Done when runs
  stand side by side and are folded rarely, and the scans read no slower.
- **Ordered ingest priced in the clear.** No arm of a plain store turns
  `Options::direct_ingest` off alone. Done when one is in the roster and its row
  is read.
- **Seals below 32 MB.** Done when a smaller seal is paired at the row's rungs
  and the threshold is chosen by it.
- **The hash table at an exact load.** It is sized to a power of two. An exact
  size costs fewer bytes a key and longer misses, and changes the format. Done
  when both are priced.
- **Idle handles and one cache budget.** The handles that keep block
  tables divide `Options::scan_cache_bytes` evenly, one that scanned and
  stopped as one that scans on, so that beside six idle ones two that scan
  have a small part of it and merge most blocks. Done when a handle's part
  follows who scans, and a suite cell with idle handles beside scanning ones
  reads no worse than each handle with a budget of its own.
- **The names of an ordered run's segment.** A read that asks for a copy of a
  segment behind an ordered run's early flush waits for the device: the run's
  names are synced by the segment work, where a table's are synced on a thread
  of their own (`Maint::names_begin`). The thread was taken back for a run
  because its start showed in the ordered load at ten thousand keys. Done when
  they are synced apart where the segment is large enough to pay for the start,
  or on a thread that already stands, with `supdb:load:10000` level.
- **The wakes of a segment's helper.** The thread behind a segment's writer is
  woken at every landing (`AlignedWriter::landed`), and in the suite's `multi`
  pass at 300,000 values 17 to 29 of about 600 wakes find work. With a wake
  only where `HelperShared::owes` says yes, as behind a run that gives its
  blocks up, the ordered load of 300,000 keys was 2.6 to 10.4% faster on eight
  machines, and `multi`'s appends, eight values a key, were 1.4 to 4.1% slower
  in nine readings of twelve. The syncs, writeback asks and landings of that
  pass are the same either way, so the cause is not known, and a duet's two
  sides share one CPU, whose turns the wakes move as well. That one test in
  `landed` is the whole change, read by the workflow `pair.yml` with `duets` of
  `supdb:load:300000 supdb:multi:300000` and the commit before the change as
  `base`. Next is the same pair one process at a time on GitHub's machines,
  which tells a loss of the engine's from one of the duet's. Done when the
  empty wakes are gone with the appends level, or what they buy is named.
- **A slow scan beside a writer, with nothing said to hold it.** With no memory
  limit and ten million keys written beside two threads that scan, a few scans
  take many times what the others do. The allocator's trims are not the cause.
  Done when what such a scan waits for is named by a count.
- **Where a partition's first value lies.** Where its blocks outweigh its
  records a merge starts them on a page, so that a value of 1,024, 2,048 or
  4,096 bytes stays within its pages. A scan whose caller copies such values
  into a buffer a few bytes into a page can then be several times slower: at
  4,096 bytes, four bytes in, 1,488 ns an entry against 232 with the order
  before on one machine and 1,246 against 148 on another, but 249 against 195,
  170 against 163 and 106 against 141 on three more
  (`bench/examples/place_sweep.rs`, with `4096 25000 12 30`, at `57164504807a`).
  Why is not known. Started one line past the page they read level or better for
  a caller that copies, slightly slower at 1,024 bytes for one that reads them
  in place, and every 4,096-byte value takes two pages, which a point read of a
  cold store pays for. Done when the cause is named, the cold read and a buffer
  the allocator maps on its own are timed, and the place is chosen by them.
- **The closing sync of a never-synced ordered load.** A flush that closes a run
  of ordered ingest syncs the run's file on the writer's thread while the seal's
  thread writes the run's trailer into it. On one hosted processor that sync
  takes one of two times, the longer in about a third of the loads, in a build
  against itself too. A trailer that waits a bounded time for the sync cut the
  long loads there and hardly moved the usual one, and cost the usual one a
  little on processors where the long sync is rare. A wait with no bound lost on
  a slow disk. Untried is a wait chosen by what the store's own last sync took.
  Done when the gain is kept and no other processor's usual load is slower.
- **The order a scan keeps the pieces in.** A scan that merges level-0 pieces
  compares the next key of every piece at each key it returns (`scan_merged`).
  Under a cipher, from sixteen pieces on, it keeps them in the order of those
  keys. The order is the faster walk where no two pieces share a key and there
  are more than a few, and the slower where every piece holds every key. Done
  when one rule serves a store in the clear and one under a cipher, and is no
  slower at a scan of one key, of 100 and of 200,000, over pieces that share no
  key and pieces that share all, with `cost` where it was for few pieces.
- **A landing puts its segments in order twice.** `Maint::rank_before_publish` sorts
  them before it makes its pieces' bounds, and `Maint::publish_segs_with` sorts them
  again and asks each piece once more which partition it stands over: 1.1% of the
  instructions of a landing over many partitions, by `cost`. Done when the order is
  made once and handed on.
- **The pieces over a partition, searched for twice.** A publish works out which
  level-0 pieces lie over each partition (`State::piece_runs`), and a scan and
  the general read search for them again. Taken from there a long scan runs a
  few instructions fewer and a point read a few more. Done when a store with no
  piece leaves before the look, and `cost` reads the scan lower and the point
  read no higher.
- **The form slots of a replaced state.** Each state the store publishes has a
  pointer for the form of every block, empty or not (`State::forms`), and a scan
  of few keys whose callback is slow, or a `read_all`, keeps every state
  replaced while it runs. Done when a replaced state with no forms holds no
  slots for them.
- **A settle with nothing to settle.** Each `settle` asks the kernel which pages
  of every segment's files it holds (`Maint::z_raw_settle`), whether or not
  anything changed since the last. On a store of 100-byte values already
  settled, a call takes 0.07 ms at ten thousand keys, 0.9 ms at a million and
  2.6 ms at three million, where it makes 26 `mincore` calls over 455 MB (at
  `a7e3696de`, two hundred calls in a row). Done when a second settle's price
  does not follow the bytes stored.
- **A commit to a key of many small values, beside a scan.** The upkeep thread
  brings the scanned block up to date after each commit, and goes over every
  value of the key where one was added (`Reader::patch_block`,
  `BuildCtx::deltas_for`). With 20,000 values of eight bytes on one key, a
  commit a millisecond that adds one more and a thread that scans the hundred
  keys around it, the upkeep spends 260 to 440 us a commit, against 80 to 100
  where the value goes to the key beside it. At 2,000 values it is 110 to 125,
  and from 40,000 on no more than the neighbour's (at `a7e3696de`, two to four
  seconds each). Done when the upkeep's work follows what the commit added.
- **Records laid for scans.** Keys cut into chunks of a few dozen, each entry its
  two-byte offsets, its key and its values in one span, were built before 0.1.0
  to take the records' place: a scan parses nothing there, and a point read
  still takes one span. They read scans and mixes faster than the records, in
  memory and under a limit, and point reads level, in a smaller file, with no
  damage detection on either side (the figures are in `src/ordindex.rs` at
  `v0.1.0`). Unpriced are their checksums and their build at a seal and a merge.
  Done when the two are paired with all of that in, and the better is kept.

### Performance past memory

- **The bounds a landing makes for nobody.** A landing reads the key each block of
  its pieces begins at wherever a handle stands open, one that only reads points
  among them, and where the scans' copies are given up it goes on to the end of
  the partition it is at (`Maint::bounds_unread`). Done when it asks whether
  anything scans, and stops within one rest's records.
- **The mappings of a flush over every partition.** Every merge's outputs are
  opened before any of its inputs is let go, so such a flush holds about eight
  mappings a partition at its peak, twelve under a cipher, against two and four
  at rest. Done when merges land in groups, and a flush holds what rests and a
  constant, with a test that counts them.
- **A store under 4,096 partitions keeps the small ones.** A landing joins small
  neighbours (`Maint::join_ranges`), and those left between 128 KiB and an eighth
  of a partition, or of a table where that is less, stay until the store holds
  4,096 past its full ones: what deletes thinned evenly, and what an ascending
  load flushed in batches. Each is a file and a mapping. Done when their number
  follows the bytes held from the first, with the writes the joins cost counted.
- **A writer that never pauses holds the joins back.** No join and no fold of
  emptied partitions is begun while a seal is in flight (`Maint::joins_now`), and
  a writer that outruns its seals keeps one in flight, so a queue written so keeps
  a file for each range it emptied until a gap comes. Done when their number has a
  bound under such a writer, with the load's rate as it was.
- **The commit that syncs under `SyncPolicy::EveryN` syncs every log file since
  the last sync, one after another.** `Db::sync_wal` pays for the directory, each
  file a rotation closed unsynced (`Db::loose_wals`) and the live one inside one
  commit, some of them files a landed seal has already retired. Two levers: a
  closed file's writeback started as the file closes, and a retired file
  (`Shared::covered_retired`) passed over at its turn. Done when a load under
  `EveryN` on a device slow for each request reads its longest commit with each
  lever and without, and what helps is in, with a power cut at each step of the
  changed sync.
- **One mapping a segment.** A segment's ordered index is a file and a mapping
  of its own, so a store meets the kernel's limit on mappings at half the
  segments it could hold. Done when a segment and its index take one mapping, or
  a store of 65,000 segments takes writes.
- **The controller's step goes over every partition.** Ten times a second, under
  `ZPages::Auto`, `Maint::z_tick` walks the partitions several times
  (`z_generation`, `z_report_take`, `z_footprint`), though at rest the answers
  move only with the store's generation and a form's attach. Done when they are
  kept by those two, and a step at rest costs the same at any number of
  partitions, held by a count.
- **The writer's reads in the census.** No arm differs from the default in
  `zpages_writer_census` alone. Done when one does and the A and F mixes are
  priced with it.
- **A fault's own CPU in its price.** The kernel's work for a fault is counted
  into the cost of a read that hit, 17 µs where the read costs 2. Done when
  that cost is taken from operations with no fault, on a store under a bound.
  The price a build and a conversion weigh the stride form's room by has it
  added (`zselect::FAULT_CPU`, 19 µs), so once a store's faults are timed a
  conversion counts each that much dearer than the selector does; no row of the
  suite has been read for it.
- **The stamps' readings of the faults, priced.** A stamped operation makes four
  calls into the kernel. Done when the cells out of core are paired against the
  engine before them.
- **A long window's scans and the ask ahead.** A window of few scans among many
  reads stamps one or two of them, or none. Done when the ask is decided over
  enough scans to tell a fault in twenty from none.
- **An operation that reads more than once under the census.** It starts a stamp
  at each read and ends one. Done when it is one operation of the census's,
  held by a test.
- **The scans' ask ahead where the ask takes the faults away.** Asking hides the
  faults that decide the ask, so a handle asks in every other window. Done when
  a count the ask does not move decides it, or the alternation is priced and
  kept.
- **A cursor under the census.** Its operation runs from its making to its end,
  so it holds the caller's own work. Done when its steps are the operations,
  held by a test with reads between them.
- **A store past its budget that is only scanned.** The controller buys on point
  reads' faults, and a sweep of bursts and scans has none. Done when its trace
  says what decides, and every rep starts on the form the budget calls for.
- **The builds ahead at the half-budget line.** They start by a budget that
  moves with the process, so a store on the line is bet on by chance. Done when
  the line ignores the engine's transient memory, or the bet is called off
  under it.
- **The full rewrite's burst at three million keys under 1 GiB.** The upkeep
  thread builds copies from raw records the cache let go. Done when the burst
  takes the faults of its fast reps in every rep.
- **A budget read where the load ends.** The purchase reads the budget with the
  process at its smallest. Done when it counts what the engine's structures are
  set to hold.
- **An ordered index in memory counted against the budget.** An open with no room
  to write an index keeps it in memory, about 8 bytes a key, as long as the
  segment lives, and no line of the store's memory counts it. Done when the
  budget and the census have it by owner.
- **The arrays of a first partitioning.** The merge that first partitions a
  store holds a cut of every key written so far (`Slicer`), some tens of bytes a
  key, which no owner of a stated memory counts. Done when cuts drawn from a
  thinned list bound it.
- **The trim under a bound.** Done when `forms_to_fit`'s trim is priced under a
  bound and made the default there, or refuted.
- **The block cache given back under pressure.** Two targets, as bytes or a
  share of what is available, in place of `scan_cache_bytes`. Done when a
  bounded row reads the cache shrink under another tenant and no scan cell
  moves.
- **The compact form's other layouts.** Raw records through a page fence, the
  ordered index's read as a third choice, a warm sized to the cache's headroom,
  and another page size (`docs/zpages-design.md` at `6889cc8`). Done when each
  is priced under a bound, or set aside with its price.
- **The fault model and the cache's other tenants.** The controller's model
  ignores them and the reads' skew. Done when its prediction is printed beside
  the faults of a skewed mix under a bound with a second tenant.
- **Opening at first read costs the point reads after it.** Under
  `KeyCheck::AtFirstRead`, at ten million keys under 1 GiB, point reads are
  slower than the default's in every pair of two sittings, while the open is
  several times faster in both load orders. Done when the open keeps its
  gain and no read cell is slower past the pairing's lean, with a shuffled
  read cell in the suite.
- **The rewarm's ask leaves the budget's margin.** The rewarm after a
  lull in the scans asks for cold form files into the budget and leaves its
  margin (`Maint::z_rewarm_look`), where the crossing's first ask takes it
  (`zselect::Budget::cold_room`). Done when a scan pass after a lull, with
  the form files between the limit less the margin and the limit, is timed
  with both, and the better one stands.
- **Pages given up, or not counted, that stand in the cache.** Three places
  leave clean pages over the page budget until the kernel takes them. The
  rewarm's look (`Maint::z_rewarm_look`) counts what an ask is still reading
  in as absent, and finds that much more room than there is. The drop of a
  partition's records for its form file (`zfile::swap_ahead`), and of a form
  file for its records (`ZFile::drop_cache`), passes by those still being
  read. A drop of a range passes by a run of pages the cache holds
  as one across the range's edge, at most 2 MiB at each: for a small partition
  all of it (`a_file_held_in_one_run_with_its_neighbours_is_put_out` in
  `tests/zpages.rs`). No drop is repeated without end (`DROP_ASKS`,
  `REDROP_ASKS`). Done when the look counts what is on its way, and a count
  under a bound says whether what the drops leave is worth taking.
- **The free lists count against a stated memory.** Beside handles that scan, a
  store of a stated memory holds up to its half again and more in the
  allocator's free lists between two trims: 250 MiB resident for 128 stated, 78
  of it tables and 57 other bytes in use. In a group of 276 MiB runs are [killed
  as often](docs/measurements.md#a-store-loaded-beside-scans-in-a-container)
  with 128 stated as with nothing, 5 and 4 of 24, and whether by these lists is
  not known. Done when it is, and the free lists are drawn from the stated
  memory or stay under a tenth of it.
- **A sample's costs follow the values.** The compact form's costs are of
  the last sample, and a store is sampled again only when it suspects: values
  that turn cheaper to decode keep the dearer line until then.
- **An ask ahead for bytes the scan does not read.** Under
  `ReadAdvice::Prefetch`, which is not the default, a scan plans over the
  records and asks the kernel for their value bytes (`Reader::prefetch_walk`),
  also where a compact form or a plain array answers it. Past memory those are
  read from the device for nothing. Done when the ask is for what the walk
  reads, held by a count of the pages.
- **The bounds of a level-0 piece, counted.** They take four bytes for each
  block of every partition the piece meets, however few keys the piece has
  there, and no owner counts them: the pieces' allowance charges each piece one
  fixed sum. A charge nearer to what they take keeps an encrypted load beside
  scans to less memory and makes it longer. Done when the bounds cost what the
  piece holds and not what the partition does, and are counted.
- **The choice of a layout on another platform.** Off Linux a store keeps one
  layout: `ZPages::Auto` acts as `Off`. Done when it chooses on macOS, held by a
  test, or the owner turns it down.

### Evidence

- **The cold reads' premise beside a busy machine.** The cell refuses itself
  where its control rounds read no faster than its cold ones, which happens in
  a tenth of cells on a busy machine and has happened on a quiet one. Done when
  four busy loops raise the refusals by nothing, and what makes a control dear
  on a quiet machine is named by a count.

### API and bindings

- **A store opened from C.** `experiments/ffi/capi` is an ABI written for a
  measurement and built by no check. Done when a header and a library open a
  store under the caller's options and write, commit, read, scan and close it,
  tested by a group, with a guide, and a binding that lends a value holds a
  reader's pin for as long as it lends.
- **A store opened from Python.** `experiments/ffi/supdbpy.c` reads a key and
  writes nothing. Done when a package opens, writes, commits, reads and scans a
  store, tested by a group, with a guide, and holds a reader's pin for as long as
  it lends a value.
- **A store opened from JavaScript.** `web/` reads a finished segment and opens
  no store. Done when a package for a runtime outside the browser does, tested
  by a group, with a guide.
- **`sup`, a command that opens a store.** Nothing on a command line reads,
  checks or describes a store, and Ubuntu has another package of that name.
  Done when a binary built here gets, puts, deletes and scans, takes a
  checkpoint, says what a store holds, verifies every block and encrypts a
  finished file, tested by a group.
- **The browser's reader says whether it verified a file's blocks.**
  `Blob::block_checksums` has no export in the module. Done when it has, and
  `web/` tests a file written without checksums.
- **Features not built.** Transactions from several threads that commit or are
  refused on a conflict; reverse scans; range deletes without a tombstone a
  key; batched point reads (`MultiGet`), with a workload in which each
  comparator uses its own form; column families that share a log and commit
  together; wide columns; user-defined timestamps, readable as of one; TTL and
  compaction filters; and tracing a store's operations and replaying them
  against another. Done for each when the owner has turned it down here, or it
  is built with a test, a section of the guide and a cell in the suite.
- **One copy of a scan for every closure.** `Reader::scan` and the calls like it
  take the callback by value, so a program compiles the scan again at each call
  site. In a program of five scans on this repository's build host, each site
  past the first took about 5 s of compile time and 0.4 MB, and nearly nothing
  where each was passed as a `&mut dyn FnMut`. Done when the public calls share
  one body, or a count of the scan's instructions says what the shared body
  costs a key and the choice is the caller's by name.
- **A checkpoint of an encrypted store.** `Db::checkpoint` is refused under
  either encryption, so a backup is a copy of the closed store's directory. Done
  when an open store under a caller's cipher makes one, held by a test that
  cuts the power at each step.
- **A quiet store keeps its free pages where its program holds memory it has not
  touched.** A store gone quiet looks once at what the process holds resident
  beyond the allocator's use, and gives the free pages back by that
  (`Maint::trim_ask`). Memory the program has allocated and not touched counts
  as in use and not as resident, so with enough of it the look finds nothing
  free, and the store keeps its pages until it is next busy. Done when a store
  quiet beside such a program gives them back, held by a test.
- **`Db::crash` gives back the store's memory.** It keeps some mappings of every
  store it ends. Done when they are freed once the threads have ended, or its
  doc says what it keeps.
- **ThreadSanitizer's report of threads left at an exit.** `scripts/tsan.sh`
  turns it off (`report_thread_leaks=0`) for threads that a test shows end with
  their store. Done when `report_thread_leaks=0` is gone.
- **What a publish ships.** `publish = false` stands until the owner says
  otherwise. `cargo audit` runs in no workflow. Done when `cargo package` leaves
  out the documents and `cargo audit` runs in a workflow.
- **What a git dependency fetches.** `README.md` gives a git dependency as the
  way in, and cargo fetches the whole repository and checks the tree out, most
  of it rows of the suite (`git ls-tree -r -l HEAD`). Done when a
  library's user fetches neither, by a crate on crates.io or by the rows kept
  outside this tree.
- **A library's manners in a host process.** The store trims the host's heap, and
  a file cut short under a running store ends the process
  ([what a store takes](docs/rust.md#what-a-store-takes-from-the-program)). Done
  when the trim is the caller's choice or the store's own memory, and the cut
  file is an error or stays the contract with the reason.

## Chores

Work on what holds the engine, not on the engine itself.

### Tests, checks and tools

- **One rule for what holds a change, read from one place.** Three gates judge
  a change's speed (the duet, the pairing gate, the series'), each with its
  own verdict, and `supdev` runs one of them. The pairing gate has four faults
  besides. It has no floor on a resolved loss, and two builds that differ in
  nothing on a scan's path read cells worse by half a percent to six. Every
  round takes the arms in the plan's order, so what one arm leaves behind
  reads as the next arm's loss. A phase that did nothing in a minority of reps
  is not refused, nor is a base that is the head until the red input has run.
  And three of a read's paths take the table's word whether or not a table
  will ask for it. Done when `supdev` holds a change by one rule at a changed
  default, a request and a merge, and the documents name the command and
  restate none of it; a count taken in both binaries names what moves between
  identical code, and the rule allows what that reads at; a sitting gives each
  arm every predecessor (`run::rep_order`); and each of the rest has a test
  that fails without it, a planted loss's among them.
- **The bench suite's tests answer ok over a store's thread that panicked.**
  The engine's test binaries end with 101 where a thread named `supdb-` panics
  and no test asked for it (`src/db/tests/panics.rs`); the suite's own tests
  have no such watch. Done when they have it, with a red input.
- **`pages_asked_for_ahead_stay_inside_the_bound` counts pages where the kernel
  hands out larger blocks.** The test (`src/crypt.rs`) reads one page over its
  bound in some runs where anonymous memory comes in blocks of 16 KiB
  (`hugepages-16kB/enabled` at `always`). Done when the bound is held in what
  the reader asked for, and the test reads the same with that setting on and
  off.
- **A release of the measured commit.** No tag names the commits the README's
  rows were taken at, and a clone lacks them until it fetches the pull
  requests' refs. Done when the owner has tagged and archived a release whose
  commit the README's rows are of, and `CITATION.cff` cites it.
- **A check that has run answers from its record.** Whether a tree was checked
  under another commit's name is read by hand. Done when each group is keyed by
  a hash of what it reads and exits with the recorded code where that key has
  run, held by tests that move a file inside and outside the key. A timing is
  recorded and never answered from the record.
- **Layouts no second reader has read.** No checked-in store has the parts that
  the head of [the layout](docs/layout.md) names, so `scripts/layout.py` passes
  over what the document says of them. Done when a fixture or a self test's bytes
  hold each, and the script prints what it read.
- **The tools in Rust.** Most of `scripts/` and `bench/scripts/` is shell and
  Python, the gates' verdicts included. Done when only what installs the
  toolchain is, with `scripts/layout.py` still linking nothing of the crate.
- **A second value size in the duet.** Its passes store values of 100 bytes
  alone. A key with more than `Options::inline_bytes` of them lies in a block,
  and only `multi`, keys of eight values, reads any: by point reads. A scan over
  blocks and a value too long for a record are timed by no check before a merge.
  Done when both are judged beside the others, and one build reads level with
  itself on each.
- **A mix timed over what the mixes before it left.** In `mixes-scrambled` the
  short scans of a store without its block cache depend on how many level-0
  pieces stand when their clock starts, several times over between none and
  three, and that is how far the merges have come. So one build reads as several
  shapes. Done when the merges end before each mix is timed, or runs are
  compared within one count of pieces, and one build reads level with itself
  there.
- **A machine that times one build's sync apart from the other's.** One hosted
  machine took longer for the writer's sync of an ordered run in one build than
  in the other, in every run of three tests, the calls on the file being the
  same in both. Another read the shuffled load of `supdb-ingest:load:30000` 15.0%
  slower over 40 runs and 10.5% over 12 more, its CPU level, for `f703cb943`
  against `84e2f1306`. Both make the same calls to the device there (`strace -f
  -c`), and twelve machines after it, three of that processor, read from 4.5%
  slower to 8.3% faster (`pair.yml` at `405408c15`, its `base` `84e2f1306`). No
  build has been read against itself on such a machine. Done when a duet that
  meets one says whether the machine or the build does it, and `main` is not red
  for a machine.
- **What a duet cannot time.** `perf` runs both builds on one CPU ([The
  duet](bench/DESIGN.md#the-duet)), so nothing fails a merge that slows
  threads that contend, readers beside a writer, a cold read, a cold open or a
  first read, a read's tail, a write made one call at a time, or a wait on the
  device. An open's time and a load's commit tail are judged; a commit tail that
  doubles is not resolved. Done when each has a check that has caught a planted slowdown and
  passes on code that did not move.
- **The CPU of every pass but a load judges nothing.** The duet judges a load's
  (`LOADS_CPU`), prints any other's and fails no change by it. Done when one
  build has been read against itself over every other test
  (`bench/scripts/duet.py run --judge-cpu`), and the passes where that reads
  level are judged.
- **The scales are named for their size.** `bench run --scale quick` takes more
  than an hour, and `full` is also a length of `perf`. Done when they are
  `small` and `large`, and rows saved under the old names still read.
- **band_depth.py at the gate's depth.** It replays the series' gate at depths
  the gate now refuses to judge, so it reads nothing below ten rows. Done when
  it replays the depth it is asked for, its self-test sees the gate's present
  answers, and [its counts](bench/EVIDENCE.md) are of the tree that prints them.
- **The ARM Linux runners' class names no CPU.** Their rows read `unknown`, so
  two kinds of machine share one class. Done when a row names the implementer
  and part `/proc/cpuinfo` prints, and the rows already committed keep their
  class.
- **The hosted gates green on main.** Tests that failed once there have a cause
  forced and fixed and the hosted one not named: a build ahead trusted where
  its read back read the device (ARM, `onefile`), builds ahead under a cipher
  that kept no file cold, and, on macOS, the room order's bare litmus, which
  fails when the processors never show the outcome. Done when each is named,
  and the litmus runs the rounds that make its silence rare.
- **A snapshot set by its isolation whose held states did not grow.** A test
  counts retired states before and after, and a sweep between the two can free
  older ones. Failed once on macOS. Done when it reads a quantity no other
  thread moves, or the engine is shown to free what a pin holds.
- **The piece wait's test never stands in a store of two partitions.** There the
  writer waits through the plan its landing is owed into the merge it starts,
  the shape the test once deadlocked in. Done when it runs a second store whose
  partitions split.
- **The syncs an open issues, failed in turn.** `tests/everysync.rs` fails each
  sync of a store it creates, and none of an open's own. Done when it counts
  and fails those too.
- **The crash seam's threads with no hold.** A piece merge cannot be held in
  flight at a crash. The builder ahead, the sampler and a form file's warm have
  holds (`Db::hold_ahead`, `Reader::hold_zpage_thread`, `hold_zpage_warm`), and
  no crash test takes the builder's. Done when each is held at a crash, and its
  mutant fails.
- **Two states of the settle no test builds.** A frozen batch cut by a budget,
  and the cache's bind at the fill's check. Done when a test builds each, or the
  path is shown unreachable and removed.
- **Seams and steps that nothing holds.** A merge's test hold waits outside
  `Life::held_while`, so a crash does not see it. No test is held to failing a
  promotion's directory sync, and none fails a full shared table's seal behind a
  stopped queue or a second failure of the publish at a merge's start. Done when
  each is fixed or failed.
- **A trim thread that cannot be started has no test.** The sweep frees what it
  found itself and the next asks for the thread again. Done when a seam refuses
  the start.
- **Formal checks beyond the loom models.** Done when Kani harnesses hold that no
  decode panics or reads out of range and no flipped byte is an answer, and a
  model of the commit, the seal and the manifest runs over the kernel's crash
  states. Each fails on a planted defect. They stand in the order of their cost.
- **A cover job every change runs.** The `cover` group runs by hand, since three
  whole runs on one tree do not agree, and `tests/data/unreached.txt` is behind
  the tree. Done when the list is made again from a run of `main`, with every
  new row a test or a kind with its reason; three runs agree on every row, the
  rows that differ resolved from the artifact `cover.yml` keeps; and the group is
  back in CI.
- **The count's verdict by function.** `scripts/cost.sh` reads red where the
  other build inlined a function, on loop-head padding, and on a renamed type.
  Done when declared groups are held to their net and padding is left out, each
  with a red input, and a tree that pays nothing reads green.
- **A change to the suite's own code on a counted path has no way through.**
  `scripts/cost.sh` counts nothing where the suite's per-operation code (its
  list `ITEMS`) differs between the base and the head, since the count would be
  the suite's and the engine's together. On `main` the base is the last commit
  that passed and does not move while the count is red, so a real change of that
  code stays red for good. Done when such a change has a way through that still
  counts the engine, with a red input for an engine that got dearer beside it.
- **A count that moves with its source unchanged.** `Reader::patch_block`
  counts one instruction a call more in `land` with its source and its
  callees' the same. Done when a bisect of the branch against `283d193e` names
  the hunk.
- **An install ends where a refresh fails on a source it does not use.**
  `scripts/apt.sh` stops when any source refuses `apt-get update`, one its
  packages do not come from included. Done when it goes on where its own
  sources were fetched and names the one that refused, with a red input.
- **`main-green` on a fork's request.** A `pull_request` run of a fork has a
  token that only reads, so `scripts/main-green.sh post` cannot set the status
  and the request waits for the next run on `main` to end. `pull_request_target`
  has the token, and GitHub takes its workflow from the default branch alone:
  the change cannot be tried on a request, and from its merge the workflow must
  check out no commit of the request's. Done when a request from a fork has its
  status within its own run.
- **The workflows' leftovers.** There is no `dependabot.yml`, and `.localmostrc`
  lets a job on the owner's runner write all of `~/.cargo`. Done when each is
  changed, or accepted in the file it concerns.
- **A budget for the wasm module's size.** Done when `web/build.sh` fails past a
  declared size.
- **FASTER's fetched sources are named by their pin alone.** git ignores them, so
  an edit of them by hand is in a binary whose stamp does not say it. Done when
  `bench/scripts/faster.sh` records a hash of what it fetched and
  `bench/build.rs` and `bench/scripts/pair.sh` hold the sources to it.

### The source

- **The stride readers' borrow held by its type.** Under a cipher they index a
  borrow of the whole cache, sound because each page is asked for first and not
  by its type. Done when they are generic over a source that hands out each
  range, at the plain store's count.
- **Small things left where they were found.** `key_eq` compares two empty slices
  by a call; five tests in `tests/blob.rs` hand closures straight to
  `Blob::scan_at`; the ordered index skips its checksum without asking
  `Bytes::authenticated`; the store's cache counts no advice; three red inputs
  outside the tree run nowhere; a run's ask for room spells the last partition's
  fence before a merge may lengthen it, which its slack covers; `leave_direct`
  keeps a refusal under a kept failure, where nobody reads one; a commit that
  answers a refusal while a handle waits for a table asks a full device twice;
  `Db::close` gives the allocator's memory back while it still holds the state it
  reads its answer from; an open takes a sealed log file of one page as synced
  where its slot covers all of it. Done when each is fixed or run.
- **Unsafe code's contracts in types and checks.** `prefetch_lines` forms
  addresses outside its allocation; five types that own raw pointers are built
  in safe code; nine invariants are held by `debug_assert!` alone. Done when
  the first wraps, the second take an `unsafe fn` or a `Box`, and the third
  are asserts off the hot path or say what holds them.
- **Structures nothing fills.** Nothing fills `Seg.ranks` and `BlockTable.dense`,
  and their readers stand. Done when each is out.
- **`SegmentOptions::compact_records`, in or out.** Done when the option is out,
  or a test reads a segment that holds both kinds of record.
