# Supdb roadmap

Open work, one item each, by priority and then by area: what it is, when it
is done, and the design note where there is one. Figures name the row they
are read from. High priority is a wrong answer, an API or format that is
harder to change later, a number not yet fair to publish, an arm the bound
kills, or a cell more than a tenth behind its comparator or behind a shape
the engine already reaches.

A note cited under `release/findings/` or `scratch/` at a commit is in that
commit's tree and in no tree of `main`: the commit is in its pull request's
history, which `git fetch origin '+refs/pull/*/head:refs/remotes/pull/*'`
brings to a clone. `scripts/cited.py`, in the `lists` group, holds every
such citation to its commit.

## High priority

### Correctness and durability

- [ ] **A partition's form history is lost when its segment returns to the
  plain mapping.** Under `KeyCheck::AtFirstRead`, once every piece is
  verified `Maint::key_check_return` publishes a new segment and attaches its
  form file again: the file's attach and any damage met in it are counted
  twice, and the partition's rebuild count and its decline start over, so
  the cap of `ZREBUILDS` rebuilds is not held across the return. Done when
  that state is carried or the return waits for it, and the form tests of
  `tests/zpages.rs` pass with the check at first read as the default.
- [ ] **A read-modify-write inside a read-modify-write's closure, through
  another handle, leaves the thread waiting on its own hold.**
  (`Options::shared_writers`, experimental.) A thread says which stripe it
  holds across a closure in one word (`STRIPE_MARK`), by which a write of
  its own under the hold is refused and a read of its own served. A
  `Reader::rmw` made from inside the closure through a second handle, of a
  key on another stripe, writes its stripe into the word and clears the
  word at its end, and the outer hold is then nobody's: the closure's next
  write of the key it holds, through the second handle, waits for the
  stripe the thread itself holds, for good, where it is refused before the
  inner call (seen at `b8468908`: `a.rmw(k20, .., |_| { b.rmw(k21, .., |_| {}); b.put(k20, ..) })`
  gives no answer in ten seconds). Through the handle the outer call was
  made on, the inner one is refused (`Reader::held_local`), which
  `tests/handle.rs` holds. Done when a second hold begun under a hold is
  refused or kept beside the first, with the litmus that waits without it,
  and the shared writes' probes counted (`scripts/check.sh cost`).
- [ ] **A store's thread that gives up its count before the store.** The
  finish build's thread (`ZFinish::build`) makes its count (`Life`), the one
  a crash and a drop wait for, as a local of its closure and holds the
  store's `Shared` as a capture, so the count is given up first. Where the
  store's own drop comes between the two the thread holds the last `Shared`
  and tears the store down uncounted, at files past the return of whoever
  waited for it: under a cipher the teardown opens an envelope (a run's
  memory file unmapped, `vault::Mapped`) and the door's question panics the
  thread, three times in the 200 seeds of `concurrent_range` under
  `ZFUZZ_CIPHER=1 ZFUZZ_ROLLBACK=1 ZFUZZ_CACHE=all ZFUZZ_OPTVARY=1
  ZFUZZ_SYNCVARY=1` at `9bb9bcb0`; in the clear the same teardown asks
  nothing. Done when the store's state goes while the thread is counted, at
  every spawned closure that holds a `Shared` beside a `Life`, held by a
  seam that parks a thread between the two drops.
- [ ] **An open tells a synced run's damaged note from an unsynced
  run's.** A run of ordered ingest whose note's two sectors both read as
  zeros held nothing a sync covered under a power cut, since its first sync
  covered the note and its close writes the same note again, and the open
  takes nothing of it (`SegmentWriter::walk_run`). Where its markers name
  a sync, the note was on the device and is damaged since, and the open
  refuses (`a_closed_run_whose_synced_note_is_damaged_is_refused`); a run
  of one commit synced has no marker before it that names one, and with
  its note damaged it is dropped as an unsynced run is: damage read as
  absence. Done when the open has a witness that a sync covered such a run
  -- one in the run's own first page or a mark of the log's -- and refuses
  it, with a test that damages the note of a run of one synced commit.

### Encryption

- [ ] **A hole in a sealed log that swallowed more than one record, under
  the nonces the kernel's generator draws.** The look past a record that
  failed its check (`LogCipher::by_nonce`) finds the record behind it by
  its nonce: under the failed record's prefix and a greater count, or the
  last opened record's, or by a count alone, the next of the failed
  record's or the one past the last opened record's. Where each nonce's
  eight bytes come from the kernel's generator (`Nonces`, the vDSO), the
  prefix names no open, and only the count can find a record. Where the
  hole spans two records or more, the record behind it has neither of
  those counts. Then the look finds nothing, or a later life's record,
  which it refuses as above the floor. The walk ends at the hole and the
  open cuts the file there, with whatever stands behind it. Done when a
  test builds such a hole, with synced commits behind it under a held
  log, and the open either holds them or refuses in words that say a
  durable commit is missing, leaving the directory as it found it.
- [ ] **An open under a cipher refuses a whole history where a log file's
  last record fails its tag.** The next file's header links it to the
  tag of the last record its writer sealed in the file before
  (`replay_view`); where a power cut tore that record, the walk keeps the
  record before it, the two links differ, and an open whose next file
  applies anything refuses it as a file of another history, although
  what the torn record held is below the floor and the next file goes on
  from it without a gap. Seed 1056769 of `cipher` (wal-00000001's last
  record, holding 133..158 under a floor of 159, failed; wal-00000002
  linked to it and holding 159..240) is refused so, red alone 1 of 12 at
  cac15cef and 4 of 12 at bbe924ff. Done when such an open holds the
  store, a file of another history is still refused, and the seed holds
  at the phase that decides it.
- [ ] **A dead record behind a hole in a log file whose next file's header
  a power cut tore, with a later file standing.** The look past a record
  that failed its check in a log file before the live one takes nothing
  where the next file's link names the record right before the hole
  (`Wal::link_after`): that file's writer went on from there, and what
  stands past the hole is a dead history's. A file's header is written
  unsynced at a rotation (`Wal::create`), and the first sync by policy
  makes it durable, so a power cut under a policy that has not synced can
  take the next file's header and keep the one after it. That next file
  is not the live one, so no open writes its header again; every open
  reads it as torn, finds no link, and the look goes on as before the
  rule, taking the dead record once a seal brings the floor up to it.
  Done when a test builds it and the open holds the later life's commits.
- [ ] **An open under a cipher refuses a store whose slot names a log file
  past one it still replays, behind a log file removed before.** A slot
  names the oldest log file it needs and that file's link
  (`Vault::seal_manifest`), and the open holds every other file to the tail
  of the file listed before it (`replay_view`, and the dry walk before
  anything is removed). `Maint::slot_needs_log` raises the slot's file past
  every file waiting to retire, the open's leftovers included, at a slot
  that does not cover them yet. Where a log file whose records were all
  below the floor is gone from between, the first file after the gap is
  held to the tail of the file before the gap, while its own link names the
  missing file's last record. The open refuses it as a file of another
  history, though its sequences run on without a hole. Seed 16003249 of
  `cipher`: slot 7 covers 422 and names wal-00000008; wal-00000002 and
  wal-00000003 stand, wal-00000004 is gone, and wal-00000005 holds
  422..441. It is red unforced in 6 of 80 runs at `517a8a8c` and 4 of 60 at
  `bbe924ff`, and the state its cut laid, banked, is refused in 12 of 12 at
  each. Done when the slot's link names the file that holds its first
  record it does not cover, a file of another history is still refused,
  and that state opens.
- [ ] **A form builder under a cipher out of the foreground's cores.** The
  first work after the first tag (the owner, 2026-11-29), which ships the
  builder as it is here. Under a cipher the form builder runs in the normal
  scheduling class: it holds the cache from its first read to its last, and a
  thread of the idle class, which runs only when nothing else wants its core,
  held the evictor while the cache filled to several times its budget. A hold
  scoped to the builder's files did not cure it: whatever state the starved
  builder shares with the evictor waits on it in turn, a chunk it left
  mid-fill first. Beside the builds, `supdb-cipher`'s scan after the
  ten-percent burst, the mixes D and E lean slower for it
  (`release/findings/cipher-bound.md` at `07dec03b`). Wanted (the owner,
  2026-11-29):
  nothing the evictor or a read waits on is held by a thread of the idle
  class. First, a builder that shares nothing: it reads its segment beside the
  cache, into a buffer of its own, as a merge reads its inputs, and stays in
  the idle class with no hold, no fill and no lock of the pager's; what it
  decrypts that the cache also holds is the idle class's time. Its output's
  path, which the cache counts, is to be read for a wait as well. Failing
  that, whoever waits does the work itself, or raises the builder's class for
  as long as it waits. Done when those three cells pair at or above
  `1701c3f`'s under a cipher in two sittings, with the compact form's cache
  test in `tests/cipher.rs` green beside four busy loops and the idle-class
  check on a hold in place. Where it shares the cache today (the cipher-looks
  session, 2026-11-29): the builder reads its segment through the cache under
  a `pager::Hold` from `vault::hold` to the end of its pages' writes
  (`zfile::build_file`, `SegSrc::Kept`), resting the hold at each page; a
  merge's stream read (`vault::stream`) still takes a hold for its rests, so
  the builder needs a reader that decrypts into a buffer of its own under no
  hold, or a hold the evictor never waits on. Its output touches the cache as
  well: the temp file is a memory file the cache counts, and the read-back of
  the stride file maps it through the cache under the build's hold, so the
  read-back needs the same buffer; the envelope's write after it is a wait on
  the device, not on the cache.
- [ ] **A store under a cipher under a bound.** Its close and a read's
  settle, which killed it at five million keys under 640 MiB, hold nothing
  of the cache: twelve lag sweeps of twelve passed at `471ec44`, at worst
  25-58 MiB from the limit. A seal's output and a run's file reach the
  cache's room unannounced, and `Vault::page_of` adopts a whole file with no
  look at the room, the segment work's opens among them; `supdb-cipherauto`
  was lost once at ten million
  keys under 1.25 GiB (`26315ea`). Done when ten sittings of the lag sweep
  and the mixes, over numbered keys and ids, kill nothing at three and ten
  million keys under 1 GiB and 1.25 GiB.
- [ ] **A rotation of a cipher store's own key.** `cipher_rewrap` moves a
  store to another of the caller's keys and leaves the store's key as it
  was, so whoever holds the old caller key and an earlier copy of the
  marker reads the store from then on. Wanted: a new store key drawn, every
  file's key wrapped again under it in a new slot, the log rotated onto it,
  and the old marker's key gone; files written before stay readable to the
  old store key until they are written again, which a full rewrite does.
  Done when a store rotated opens under the new keys alone, the old marker
  with the old caller key unwraps nothing a slot names, and each step's
  crash window is tested.
- [ ] **An envelope that commits to its key.** AES-GCM's tag does not say
  which key sealed a chunk, and a reader picks its key by the id in the
  envelope's header (the browser's `key(h)`), so whoever holds two keys can
  make one file that opens under each, to different bytes. Wanted (the owner,
  2026-11-29): one key opens the file, by a check that cannot pass under two,
  a keyed hash of the header under the caller's key, and the key the chunks
  are sealed under is what the header then gives, so the chunks open as fast
  as they do now. The keyed hash is a vetted crate's (`aws-lc-rs`, for its
  speed; a browser has its own), which takes the place of the crate's own
  SHA-256 from the day a hash here touches a key. A new envelope version
  beside the one a release reads. Open, for review: which keyed hash and what
  it covers, and whether the store's own wraps (its key under the caller's, a
  file's under the store's) want the same. Done when a file built to open
  under two keys is refused under each, by a test that builds one; the layout
  is on record for both readers (`tests/data`); and `crypt_cost` prices the
  open.
- [ ] **A cipher the crate supplies.** A store under a cipher, and an
  envelope, take the caller's cipher behind `supdb::crypt::Aead`, and the
  crate ships none: every caller writes the adapter, whose requirements the
  trait does not all write down. Wanted (the owner, 2026-11-29): a feature of
  the crate, off by default so that a store in the clear compiles no
  cryptography, that gives a store its cipher from a key alone, by a vetted
  crate, `aws-lc-rs` for its speed (it builds C, and not for a browser, which
  has its own). An envelope's stays AES-GCM, which is what a browser has. A
  store's is the fastest the suite's cells under a cipher read against the
  comparators', chosen as any default is (the owner: a caller after another
  property gives its own, as now). Open, for review: what that cipher leaves
  a caller to know; and whether `supdb::crypt` asks its caller for the hash
  as it asks for the cipher, the feature giving both. Done when a store is
  made and opened under the feature with a key and nothing else, the suite
  has an arm of it, the adapter's contract is written on the trait (a record
  that fails its tag leaves what it was handed untouched; the tag is 128
  bits, whole, and compared in constant time; the associated data is
  authenticated; the nonce is used as given; a key is thirty-two bytes, all
  used, and serves no other scheme) with known answers an adapter can be run
  against, and a store holds the cipher
  it is given to the first of those where it takes it.
- [ ] **An export and an import in a standard format.** A store under a
  cipher keeps no reader of an earlier layout (`docs/rust.md`), so the way
  across a release that moves the layout is the caller's own scan and load.
  Wanted: one call that writes every key with its values, in key order, as
  JSON Lines, a key a line, streamed; and one that loads such a file into
  an empty store. By default the export finds the likely type of each
  column, the keys and the values, from what the store holds: text where
  every one is valid UTF-8, a number where every one is an integer's width
  and not text (the keys' byte order the one their order in the store
  agrees with), and base64 otherwise; the caller can name a column's type
  over the guess. The file's first line says what was chosen, so an import
  reads it and writes back the bytes it was given, never guessing again. A
  JSON number past 2^53 is not exact in every reader, so a wide integer is
  written as a string of digits. An export of a store under a cipher is
  sealed in an envelope where the caller asks. Open: CSV beside it, and
  whether a value past some size is written in parts. Done when a file one
  release exported is kept in `tests/data` and every later release imports
  it to the same store, and a store exported and imported reads back equal
  under the differential fuzz.
- [ ] **The page layer.** The cipher runs through the engine as an envelope
  a file, a memory file while it is written and a sealed record in the log,
  so a run's double write, an envelope written after its segment, a form
  page across two chunks and an unclassed file lost at the close are each a
  special case. Wanted: one module behind the `vault::` door that knows
  pages, lengths, sync points, sealed names and durability classes and no
  format, storing a page of plaintext as one page, its tag apart. Done when
  `supdb-cipher` is that shape. Design: `scratch/onefile/design.md` at
  `5b81772`.
- [ ] **An envelope written beside its segment.** A segment under a cipher
  is encrypted and written once finished, since the envelope's check binds
  the file's length; a plain one reaches the device as it is built. Wanted:
  a second layout for a store's own files, the published `crypt` envelope
  staying as it is, whose chunks do not bind the length and whose last
  chunk says it is last. Done when files the cache has no room for are
  written with no memory file, priced on the pass after the full rewrite
  against `rocksdb-tuned-enc`, 0.55-0.82x at five million keys under 640 MiB
  (`bfd3818`).
- [ ] **An envelope whose chunks are whole pages.** A chunk is a stored page
  less its tag, so a form page is two pages of ciphertext to a cold read;
  under a bound the bought block form read 0.73x of the raw form. With tags
  kept apart a chunk is a page and the cache gives back by the page: the
  same layout as an envelope written beside its segment. Done when the block
  form under a cipher (`ZPages::Always`, stride form off) reads ahead of the
  raw form there at five million keys under 640 MiB in both sittings.
- [ ] **An ordered run under a cipher as its own log.** Its records are
  written twice, as log frames and into the segment's envelope at the close;
  the ordered load reads 0.89-0.97x of `rocksdb-tuned-enc` at five million
  keys under 640 MiB (`bfd3818`). Seal a commit's whole chunks as it is made
  and its partial chunk as a record behind the run's frontier, and let the
  open read the envelope to its last whole commit. Done when such a run
  writes no log frame and `tests/cipher.rs` builds its torn states as
  `tests/runlog.rs` does a plain run's.
- [ ] **The ordered load under a cipher.** In the encrypted quick row at
  `cc1af6a` (`bench run --scale quick --arms enc`) the durable load trails
  both encrypted comparators at ten thousand keys (0.66x) and reads
  0.83-0.94x, unresolved, above; the buffered one trails encrypted LMDB at
  every rung (0.65-0.75x) and encrypted RocksDB at ten thousand (0.75x).
  Done when it leads both from thirty thousand keys in both groups, and at
  ten thousand stands to them as the plain store to the plain ones. Levers:
  a run as its own log, an envelope beside its segment, a log file retired
  off the drain.
- [ ] **A log file retired off the drain.** A drain whose promotion or merge
  publishes a manifest retires the closed log files behind it before it
  answers, and each is an inode freed, a device round trip the size of the
  file. An ordered run under a cipher fills the log, so its drain pays it; a
  plain store's pays wherever a closed log file waits at such a publish.
  Done when the encrypted ordered load is priced with no retire ahead of the
  drain's answer, by the sum of the phases that inherit the free.
- [ ] **The loads with the controller on under a cipher.** Shipped on, its
  builds during a load bring the loads to 0.79-0.92x of the store with it
  off at every bound in both orders, the shuffled load the lower
  (`bench/scripts/pair.sh supdb-cipherauto supdb-cipher SIZE --bound B` at
  `9b5c4f5`). The ordered load's writer blocks as often, each block some 26
  µs longer, on a wait not yet read: the log's sync beside the builds'
  envelopes, or a hand-off. Done when the loads read level with the store
  with it off at every bound in both orders.
- [ ] **The lag sweep with the controller on under a cipher.** Against the
  same store with it off at `9b5c4f5`, in both orders: the full rewrite's
  burst reads 0.49-0.62x, the pass after the one-percent burst 0.40-0.47x,
  and under 640 MiB and 1.25 GiB the clean store's pass 0.82-0.85x and the
  ten-percent pass 0.20-0.72x. With the controller on the store reads as out
  of core, the writer gives up its block forms, and the sweep's scans take
  the merge path through block-coded form files. Done when each reads level
  with the store with it off, at every bound in both orders.
- [ ] **The pass after a full rewrite under a cipher, under a bound.** At
  ten million keys under 1.25 GiB it reads 0.87-0.96x of `rocksdb-tuned-enc`
  at `2027778`, its scans behind the burst's merges. With the merges' asks
  laid to their inputs' regions it read about twice RocksDB's rate in four
  reps of six, unpaired; the other two left the burst's debt to the pass. A
  merge under a cipher costs 342 ms of CPU to the plain store's 196. Done
  when it is ahead in every rep in both orders, there and at five million
  keys under 640 MiB.

### Performance in memory

- [ ] **The instructions the fixes for calls inside a callback added,
  taken back.** A handle called from inside its own callback answers
  right (`tests/handle.rs`), and four functions that hold it so still
  read above main's count by `scripts/check.sh cost`, still to be taken
  back: `Reader::refresh_snapshot_to` (on land and work),
  `Blob::open_with`, `Db::seal_table` (on land) and `Reader::scan` (on
  scan and scan_long). Each is a `~` line of `scripts/cost-hot.txt`,
  under "Calls from inside a callback", with its counts and the commit
  that leaves it. Done when those lines are gone and `cost` is green
  without them.
- [ ] **A plan's look for ranges to promote reads every due range's
  pieces.** `Maint::promote_ranges` is asked of every due range at every
  plan, and with every range due it sorts the pieces of each by keys
  read from their files: 402 ms a plan at the median in the run the item
  above cites, beside 5.8 ms for the due list (`Reader::merge_due`) and
  0.3 ms for the capped run (`Maint::cap_due`). A range whose pieces
  overlap, which a shuffled writer's always do, can be refused from what
  the pieces' names and facts already say. Done when a plan over a store
  whose every range is due takes no longer than its due list.
- [ ] **The room's top asked by the test a commit already makes.** A
  commit asks whether the live table reached the top its room gave it
  (`Db::commit`, `Db::room_floor`): a load and a test of the charge's flag at every
  commit, and the floor out of line. The commit's own compare cannot
  carry it: that is the writer's count of record bytes against a figure
  made at each commit (`Reader::threshold_for`), where the top is held
  against the table's charged blocks, which any thread that takes one
  moves. What the commit does test already is the table's flag
  (`MemTable::full`), so: the table marked full where its log takes a
  block (`MemTable::note_records`, `note_entries`) if its charge is at
  the top and its records at `SEAL_CAP_FLOOR`; the same asked where a
  reading sets the top (`room_reread`); and the commit's test gone, so a store
  with no room in reach reads what it read before the room. What stops it
  today: a table at its top by a block of its keys or its index is then
  marked at the next block of its log or the next reading, not at the
  next commit; the floor becomes the table's count of its records, not
  the writer's; and a shared table has no such hook, its handles taking
  blocks inside `ByteArena::reserve_shared`, so a shared table at its top
  with no landing coming is marked by nothing
  (`a_small_room_seals_a_table_the_handles_write`). For the shared table:
  `reserve_shared` tells its caller of a new block, priced on the shared
  probes; or the commit keeps its question for shared tables alone; or
  the shared case stays as it is. Done when a commit's instructions are
  `80ca119`'s by `sh scripts/cost.sh 80ca119 commit_durable
  commit_buffered`, with the room's tests and the thirty-million-key run
  under 332 MiB as they are.
- [ ] **A seal's plan starts one merge.** A seal's landing plans through
  `Maint::maybe_compact`, once, where a merge's landing plans through
  `Maint::plan_merges` until as many run as may (`Options::merge_parallel`):
  after a seal lands with every range due, the second merge waits for the
  first one's landing. Done when a seal's plan fills the merges' room as a
  merge's does, with `tests/fences.rs`' counts of merges landed held.
- [ ] **The buffered arm's first burst at a hundred thousand keys, 0.95x
  of the base on the hosted runners.** `supdb-ingest`'s `scan-lag
  updates_per_s_lag1pct` at 100000 read 0.949x [0.920, 0.988] and 0.961x
  [0.920, 0.993] of the request's base in the `quick` jobs of `ci` runs
  48640187922 (at `8684b536`, base `283d193e`) and 48696080353 (at
  `26ffb003`, base `7e84bb15`), forty rounds each; the same cell at thirty
  and three hundred thousand keys and the ten and hundred percent bursts
  at this rung read level in both. The cell is one burst of a thousand
  updates a round, about a millisecond. Excluded, each at `26ffb003`
  against `7e84bb15`: the store's sizing, by reading (`engines::Sizing`
  reaches no option of this arm in either suite); the commit path's
  instructions (`sh scripts/cost.sh 7e84bb15 commit_buffered work
  load_buffered`: `commit_buffered` -0.08 an op); the burst's first
  touches and the engine's events (`SUPDB_LAG_COUNTERS=1 bench ab --arms
  supdb-ingest,supdb-ingest --size 100000 --passes load,lag --reps 6`,
  each build alone: 111-141 faults on the writer's thread in the burst,
  no seal, merge, hold or build in it, the counters identical in both
  builds, and two shapes of burst in both, 0.8-0.9 ms and 1.1-1.7 ms,
  that no counter separates). Paired here the cell read 0.932x [0.830,
  1.165] at one burst a round (`alternate.py run BASE HEAD OUT --rounds 20
  -- run --scale quick --reps 1 --top 100000 --bottom 100000 --arms
  supdb-ingest`, both orders) and 0.998x [0.917, 1.060] at ten (`... --rounds
  8 -- ab --arms supdb-ingest,supdb-heldnoframes --size 100000 --passes
  load,lag --reps 10`), neither of which excludes the hosted figure. Against
  `80ca119` at `b8468908b` the cell read 0.960x [0.917, 1.009] and 0.957x
  [0.919, 0.999] in two sittings of the quick gate (`ci` runs 49818891242
  and 49818968650), and the same point read 0.89x to 1.03x across the
  nine arms, worse in one arm a sitting (`supdb-noadvice` in the first,
  this one in the second) and in no arm twice. Not known: whether the
  head's rounds on the hosted runners are the base's with more of them in
  the slow shape, which is memory placement, or every round shifted,
  which is a cost an update; the slice's rows by round say which. Beside
  it, the definition: a burst of a thousand updates timed once is a cell
  of a millisecond, and three hundred updates at thirty thousand keys, so
  whether the one percent point is a cell at these rungs is open. Done
  when the cell is named by a count taken on a machine that shows it, or
  the point is a cell long enough to carry its statistic, and the pairing
  reads it level.
- [ ] **The first read after an ordered recovery, 0.85x of 80ca119.**
  One suite over two engines, 80ca119's and 5c38c6b9's (80ca119's `bench`
  built over each engine's `src/`, `Cargo.toml` and `Cargo.lock`), two
  sittings of sixty rounds in opposite orders (`python3
  bench/scripts/alternate.py run BASE HEAD OUT --first base|head --rounds
  60 --set SUPDB_HASH_SEED=3,4 -- ab --arms supdb,lmdb --size 10000
  --passes recover --reps 5`, then `alternate.py read`): `recover
  first_read_us` reads 0.850x [0.812, 0.887], some 0.6 us of 4, with
  `recover-shuffled first_read_us` at 1.012x and LMDB's two at 1.000 and
  1.006. The suite's own window moved the other way between the two
  commits, for every arm (one engine under the two suites: 1.14x ordered,
  LMDB 1.11x). What the loss is not, each by a count of that one get: a
  first-touch page (no fault on either engine, `getrusage` around it); a
  system call (none by the reading thread, `strace -f -tt -T -y`, and the
  opens end in the same calls); the read's instructions or the lines it
  misses (842 against 852 instructions, 93 and 93 instruction lines, 49
  and 48 data lines under `callgrind --cache-sim`, eleven code pages each,
  once the table's word is taken only where a table asks; paired again it
  read 0.867x [0.830, 0.909]); another thread (pinned to one CPU 0.93x,
  and under `supdb-inlinemaint`, which spawns none at the open's end,
  0.86x, medians of 180 alternated reads). What it is: a cost of the first
  read alone, in the microseconds after the open returns. The next read,
  of another key, is level (3.73 against 3.71 us, medians of 240), and so
  is the first read taken 2 ms after the open (0.98x). One hash a segment
  a read (`b8468908b`) added to it: against `5ea3dc87c` the first read
  reads 0.907x [0.883, 0.941] and the first after a cold open 0.930x
  [0.868, 0.960] at thirty thousand keys on `supdb-heldnoframes`, the
  shuffled recovery's and LMDB's within (`python3
  bench/scripts/alternate.py run BASE HEAD OUT --first base|head --rounds
  60 --set SUPDB_HASH_SEED=3,4 -- ab --arms supdb-heldnoframes,lmdb --size
  30000 --passes recover --reps 5`, two sittings, then `alternate.py
  read`), and the quick gate of `ci` run 49818814532 reads the three
  first reads after an ordered recovery below the base's in 102 of 108
  engine cells, 0.93x at the median and 19 worse, the shuffled
  recoveries and the comparators level. By count that get is 874
  instructions in both builds and misses 91 lines of code against 82
  and 26 of data against 25
  (`SUPDB_HASH_SEED=3,4 valgrind --tool=callgrind --cache-sim=yes --collect-atstart=no --toggle-collect='<supdb_bench::engines::Supdb as supdb_bench::engines::Engine>::get' --dump-after='supdb_bench::run::phase_mark' bench ab --arms supdb-heldnoframes,supdb-heldnoframes --size 30000 --one-process --reps 1 --passes recover`,
  the dump after the pass's end mark): `Reader::read_sources` is laid
  over nine more lines of code, which the process has not run before its
  first read. Done when the line, the page-table walk or the wait the
  first read meets on this engine and not on 80ca119's is named by a
  stamp inside the read, fixed, and the pairing above reads within a
  tenth.
- [ ] **The forms stood down through point operations.** Under the held log
  the point mixes on one thread trail FASTER (A, B, F and the scrambled
  mixes, in the quick row at `33bc663`), because the scans' forms are kept
  current beside every commit. Stand them down while the workload is point
  operations and bring them back when scans come. Done when A, B and F read
  level with `supdb-heldinplace` in both orders at a hundred and three
  hundred thousand keys, with E and the scan passes no slower. Design:
  `docs/measurements.md`, "Beside FASTER in memory".
- [ ] **The first second of a pass beside a writer, past memory.** Once
  the store reads as one nobody scans, the forms are given up at the pass's
  start, and the default still trails the arm that keeps none by more than a
  tenth in reads and in updates
  (`bench ab --arms supdb,supdb-nocache --size 3000000 --bound 1073741824 --passes load,lag,beside --reps 3`
  at `6ecd69dac`, two sittings). All of it is in the pass's first second:
  after it both arms run at one rate, and the writer waits for the upkeep at
  no commit of the pass. The forms' memory is freed through the allocator,
  swept and then trimmed, and the group's anonymous memory stands meanwhile,
  so the reader faults on the device; then the refill reads the records back
  and the reader waits for its pages. Done when the forms' buffers go back
  to the kernel as they are freed, with no trim, and the pairing above reads
  within a tenth in two sittings.
- [ ] **A scan every few hundred commits.** A store that scans once in three
  hundred commits of a hundred writes updates at about half to four fifths
  the rate of one with no cache where a handle or the writer scans under
  `SyncPolicy::EveryN`, and at under a half through a handle under
  `SyncPolicy::Explicit`, read by a probe in one sitting. The first commit after nearly every such scan
  waits for the upkeep thread's pass to end so as to take the upkeep back
  (`Upkeep::wait_ns`), and no balance is charged with that wait: `Unscanned`
  counts the commits' holds and the reads' faults. Charged with it, the
  store under `Explicit` regained a part of it and the one under
  `EveryN` that scans itself lost more, since the forms stood down were
  built again for the next scan. Done when the suite has the shape as a
  pass, the wait is charged or taken away, and the default reads within a
  tenth of the arm with no cache there while its scans keep their rate.
- [ ] **The upkeep thread's alertness beside point writes.** Backed off,
  the thread costs A a sixth less and E an unresolved amount. Done when E's
  price is counted at ten, a hundred and three hundred thousand keys and
  the alert is keyed on what E needs. Design: as above.
- [ ] **The one writer's get beside FASTER's.** C reads ahead in both
  orders at a hundred thousand keys on the store read through before each
  mix family (`cdf0f3c`); the cold point reads (`read-cold`, the row's cell
  beside it) read level or ours past ten thousand keys, and at ten thousand
  are a loss `bench/DESIGN.md` states. F's gets trail 1.44x by kind: about seven tenths is the
  forms kept beside the commits and the appends that seal the table under
  the mix, the rest the one writer's three dependent loads to a value
  against the shared table's two, and the shared table reads them level.
  Done when F's gets read level or ahead in both orders of a pairing at a
  hundred thousand keys, which "The forms stood down through point
  operations" closes with it if it stands
  the forms down onto the shared table. Design: `docs/measurements.md`, "The
  shared table's operations".
- [ ] **The held log's small bursts.** The one-percent burst at ten
  thousand keys reads 0.85x of FASTER and the full rewrite at a hundred
  thousand 0.96x in the quick row at `33bc663`. Done when both read level
  or ahead in both orders.
- [ ] **The buffered arm against LMDB without sync.** The quick row at
  `33bc663` reads its scan pass at 0.93x to 0.96x, its scrambled E at
  0.89x and the pass after a full rewrite at 0.88x at three hundred
  thousand keys. Done when each is paired in the row's order and won or
  decomposed.
- [ ] **Buffered bursts at a million keys and up.** The full row at
  `a728c4c` reads the buffered arm's lag bursts at 0.62x to 0.84x of
  RocksDB's at one and three million keys, and its one-percent burst below
  the durable arm's. The full row of numbered keys at `5488cd3c`, one row
  on a host of another class, reads them ahead at a million keys, 1.13x to
  1.68x, and at three million the full rewrite ahead, 1.27x, the
  ten-percent burst 0.86x with reps overlapping, and the one-percent burst
  0.70x with every rep apart, still under half the durable arm's. Done
  when they read ahead at both.
- [ ] **Scans on a store with unsealed keys spread through it.** A few
  unsealed keys in a partition take every scan of it off the bulk walk, a
  fifth to a quarter slower than the same store folded; over random ids
  the threaded scans after the mixes trail LMDB. Done when those scans
  read level with the scan pass before them, over ids and numbered keys.
- [ ] **The ordered load beside the builds ahead.** It reads 0.85x to
  0.88x of `supdb-nozpages` at ten million keys under both bounds. Done when
  it reads level, or the trade is priced against `supdb-noland` in the
  roster. Design: `docs/measurements.md`, "Builds ahead at the landings".
- [ ] **A build's flush left to the next commit.** A form build that keeps
  its file in the page cache writes it back and asks the device for no
  flush (`BuildPlan::sync`), so the next sync pays it: at ten million keys
  under 1.25 GiB the last builds leave 98 to 146 MB owed seven seconds
  before B's first commit, which is then 60 to 100 ms in some reps and 1 ms
  in the rest, the host deciding (`bench/EVIDENCE.md`). With every
  build syncing its own file (`plan.sync = true` at both sites that set it
  from `drop_output`, over `f3380150`) the device owes 0.05 to 0.14 MB at
  that commit in four passes of four and no read, scan or mix cell read
  slower in a sitting of two turns each, but the shuffled load's four
  medians read 0.27 to 0.29 million a second against the head's 0.30 to
  0.32 (`bench ab --arms supdb,supdb --size 10000000 --bound 1342177280
  --passes load --reps 2 --ops-div 10`, the two binaries by turns). So the
  candidate is one flush where the builders' queue empties with no commit
  behind it. Done when B's first commit reads with its others in every rep
  of a bounded pairing at ten million keys, with the loads level in both
  orders.
- [ ] **A scan pass that reads at a third with every count the same.** In
  the bounded comparison with the freeze at three million keys, three reps
  of sixty over twenty sittings read the lag sweep's first scans, on the
  store just settled, at 0.9e7 to 1.06e7 entries a second where the others
  read 2.5e7 to 3.9e7: two in one sitting of the head's and one in a
  sitting of the freeze's, so the shape is not this release's, with no
  fault, no refault and no byte read in either shape (`bench ab --arms
  supdb,lmdb-nordahead --size 3000000 --bound 1342177280 --ops-div 10
  --reps 3 --keys numbered --passes
  load,read,read-threaded,scan,scan-threaded,mixes,scan-mixed,mixes-scrambled,lag`,
  the suite at `4485d54e`). Thirty passes read rep by rep here did not
  show it, ten of the freeze's among them (`--arms supdb,supdb --passes
  lag --reps 5 --pairs ' '`, and ten of the head's with
  `SUPDB_LAG_COUNTERS=1 SUPDB_SCAN_OPS=1 SUPDB_LAG_REPEAT=1`), and at
  that divisor the pass is three thousand scans in ten milliseconds, which
  one stall of the thread moves by half. `bench/CLAUDE.md` has the same
  shape from another evening, unnamed ("a sitting that was the machine's").
  The sweep's scans after the full rewrite are as short: one set of four
  sittings read them 0.81x of the freeze's with the control level, and two
  arms of one binary read them 1.08x and 1.23x apart here in the runs
  above.
  Done when a rep that shows it is taken with the counters and the repeat
  on and the count or the stall that separates it is named, or a hundred
  passes at the row's own length show none.
- [ ] **The crossing off the landings' thread.** The crossing's asks run
  on the thread every landing goes through, beside the first reads. Done
  when they run off it and the read pass after the load reads one shape.
- [ ] **The memos of decoded groups in slabs.** `zpages_memo_slab`
  returns the memos' memory and is off, since the hot-raw policy's room is
  drawn from memory the slab moves. Done when the room is drawn from
  something else and the slab is priced again at both ten-million bounds.
- [ ] **The shared table's in-place update at the suite's shape.** A
  handle's put over a value of its length reads 4-5% slower than at
  `1701c3f` in two sittings (`bench/examples/shared_copy.rs 100000 fixed
  random wide 3`, the binaries alternated), and `sh scripts/cost.sh 1701c3f
  shared_update` counts +4.00 instructions an update. The copy itself is
  level; the rest is on `write_shared`'s lines for the reader's leave, an
  atomic access and the chain's match (`release/findings/unsafe.md` at
  `07dec03b`, the third round); beside them `key_cells` looks its block up
  three times for one header. A point read of the table counts 24
  instructions over main's at the suite's values and 34 at mixed lengths,
  the copy out under the record's lock made of atomic accesses (`sh
  scripts/cost.sh b3a043dc shared_read shared_read_mixed` at `4485d54e`).
  Done when the commit that added them is named, the update pairs at or
  above `1701c3f`'s in two sittings, and the read counts no more than
  main's with ThreadSanitizer's group green.

### Performance past memory

- [ ] **An open reads every segment whole.** Under the default
  (`KeyCheck::AtOpen`) the open's time follows the store's size, behind LMDB
  and RocksDB. The check at first read opens three to eleven times faster at
  ten million keys under a 256 MiB bound, and then reads at 0.88 to 0.91 of
  the default's rate, and at 0.70 to 0.73 on the scrambled mixes A, B and C
  (`sh bench/scripts/ooc.sh 268435456 --top 10000000 --bottom 10000000
  --reps 3 --arms supdb,supdb-keyatopen --passes
  read,read-threaded,scan,scan-threaded,mixes,mixes-scrambled,recover` at
  `a863b79`, where the check at first read was the default). Candidates: reads
  verified from what the background verify read ahead; an open that checks
  the key section's headers and leaves the rest to a verify paced behind the
  reads. Done when the open is level with the comparators with the passes
  after it no slower.
- [ ] **A kill beside a rewrite, with no owner.** Under a 256 MiB bound one
  run in twenty-eight of three million keys is killed in `beside-rewrite`,
  the group's anonymous memory going from 83 to 252 MB in 0.58 s (`sh
  bench/scripts/ooc.sh 268435456 --arms supdb --top 3000000 --bottom
  3000000 --reps 1` at `bfec7abd5`). No segment writer held a byte of
  records or blocks there, over the 328 outputs of one run that finished.
  The pass alone is not killed, in twenty-five runs. The kill at thirty
  million keys under 332 MiB (*The bounded figure across what it turns
  on*) is in the same pass. Candidates: the tables standing frozen; the
  cached blocks an upkeep pass copies under a reader's pin, counted once it
  publishes. Done when the owner is named by count and fifty runs in a row
  end.
- [ ] **The first read pass past memory beside the load's builds.** At 4.3
  times the bound the first pass of reads runs while the store finishes the
  form builds its load left, reading 260 to 900 MB in the background: its
  p99 is behind RocksDB's at either value and LMDB's at the suite's, and its
  one-thread rate 0.94 of LMDB's there (`docs/measurements.md`, *Beside LMDB
  and RocksDB at four times the bound*). Candidates: builds paced by what the
  foreground's faults leave of the device, and builds finished as the load
  writes. Done when the pass's rate and p99 are level with every comparator
  or ahead, with the load and the passes after it no slower.
- [ ] **The full rewrite of a store ten times its bound at the writer's
  pace.** Under a bound the writer waits on the merges once the pieces
  standing cost more than a table's share (`Db::pieces_over`;
  `bench/DESIGN.md`, the bounded rewrite, an acceptable loss), and at
  thirty million keys under 332 MiB the full rewrite's burst is 238 s for
  21 s of the writer's CPU (`SUPDB_MERGE_TRACE=1 SUPDB_LAG_MARK=1 SUPDB_LAG_COUNTERS=1 sh bench/scripts/ooc.sh 348127232 --arms supdb --top 30000000 --bottom 30000000 --reps 1 --ops-div 100 --passes load,lag`,
  at `72f68429`). What the merges wait on there, by the plan's trace of
  the same run: a plan starts one merge of one range (`merge_bytes_cap`),
  387 of them in the burst, and each plan's look for ranges to promote
  (`Maint::promote_ranges`) takes 402 ms at the median and 946 at most
  with some four thousand pieces standing, 150 s of the burst, and
  promotes nothing; one merge is in flight at 358 of the 387 plans where
  two or three may run. Done when the same run's burst is within twice
  the writer's CPU, with the pieces standing held as they are.
- [ ] **The bounded rewrite's pace moves two and a half times between
  runs, with the top two maxima leave it.** At thirty million keys under
  332 MiB
  (`SUPDB_MERGE_TRACE=1 SUPDB_LAG_MARK=1 SUPDB_LAG_COUNTERS=1 sh bench/scripts/ooc.sh 348127232 --arms supdb --top 30000000 --bottom 30000000 --reps 1 --ops-div 100 --passes load,lag`)
  the full rewrite's burst, between `lagmark supdb 10 end` and
  `lagmark supdb 100 start`, is 198 and 238 s with 276 and 353 merges in
  two runs at `72f68429`, 430 s with 777 at `3164b391`, and 553 s with
  1,270 at `26ebc709`, each merge of the same size and the store
  finishing in each. The count the pace follows is the live table's top
  at the pass's end (`room_top` in the census, the pieces' allowance
  `room_piece_allow_n` being that over a piece's bytes): 26.2 and 21.8 MB
  in the two fast runs, 15.7 and 12.6 in the two slow, where the writer
  waits on the merges 254 and 411 times for 265 and 389 s against 4 and
  49 times for 5 and 39 s, and a range is merged at 45 to 50 pieces
  where the fast runs merge it at 77. Two figures the room takes out of
  every reading are maxima that only rise, and each held one slow run's
  top down. The step, the most the others grew between two readings
  (`room_step`): 68.3 MB from the load on in the run at `3164b391`
  against 48.0 and 55.0 in the fast two. And the copy the next seal
  will make, taken as the largest any seal has made (`Room::copy_most`,
  `room_copies_peak`): 88.9 MB in the run at `26ebc709` against 44.6
  and 43.2, made of a table that carried a top of 76.8 MB across the
  load's settle, the last reading having been made during the flush
  with 68.4 MB held by the others and nothing having read again after
  the settle's merges had grown the heap by thirty. The ways. The last
  copy made in place of the largest ever, and the step let fall as
  readings come in under it: each comes back down by itself, and what
  each gives up is a guard against a kill and not a pace (a top given
  just before a larger copy is made, or before the others grow by as
  much again), so either is held to the run several times over and its
  test fed both ways. Or a reading where the settle ends, which closes
  the way the large copy came in and leaves both maxima as they are.
  Done when the run's burst reads the fast runs' merges in ten runs of
  ten, the store finishing in each.
- [ ] **A commit's sync that waits most of a second in the ten-percent
  burst under a bound.** At ten million keys under 1.25 GiB
  (`SUPDB_LAG_MARK=1 SUPDB_LAG_COUNTERS=1 sh bench/scripts/ooc.sh
  1342177280 --arms supdb --top 10000000 --bottom 10000000 --reps 1
  --ops-div 10 --passes load,lag`), the lag sweep's ten-percent burst
  takes over 1.2 s in some passes where it takes 0.6 to 0.8 in the rest,
  for the same CPU of the writer's: 3 passes of 14 at `d4d51e48`, 1 of 4
  at `283d193e`, none of 12 at `80ca119`, which is a split one rate
  gives about one time in nine. In a slow pass, with every thread's
  state, CPU and kernel stack read from `/proc` every 10 ms and cut to
  the burst (between `lagmark supdb 1 end` and `lagmark supdb 10 start`),
  the writer is in its own `fdatasync` for 0.87 s of a burst of 1.56,
  0.66 s of it one call (`folio_wait_writeback`,
  `__filemap_fdatawait_range`, `file_write_and_wait_range`,
  `generic_buffers_fsync_noflush`, `ext4_sync_file`), while a seal's
  thread writes its piece out and the segment work, the upkeep and the
  trim are parked; one sample has the segment work in
  `blkdev_issue_discard` under `ext4_truncate`. The room is out of the
  tables' reach in these passes and asks nothing. Next: enough passes at
  each of the three commits to resolve the rate, then a bisect of the
  base's history by the count of fdatasyncs over a tenth of a second a
  burst. Done when the burst's passes over 1.2 s are as many as
  `80ca119`'s, or the wait is shown to be the host's at all three.
- [ ] **The held arm under a bound beside FASTER.** In the bounded rows
  at `5488cd3c` FASTER leads the held arm of that roster
  (`supdb-heldpart`) with every rep apart: the shuffled load 2.0x to 2.4x
  at three million keys and 2.4x to 2.7x at ten million over numbered
  keys, 1.4x to 1.7x over ids; the lag sweep's bursts at ten million 1.4x
  to 1.7x and its full rewrite at three million 1.1x to 1.6x; A, B and F at three million 1.1x to 1.6x and the scrambled
  mixes 1.05x to 1.5x; and the read's p99 at both rungs. Done when each
  reads level or ahead in both orders of a pairing under both bounds, or
  the difference is stated in `bench/DESIGN.md` as what the held arm's
  ordered scans and reopen cost it.
  The shuffled load and the p99 are decomposed, under 1.25 GiB; the bursts
  and the mixes are not. The shuffled load's difference is the flush's
  partitioning, which `bench/DESIGN.md` states as a price with what it
  buys: the suite's `sync` of a supdb arm is a `flush`, which seals and
  partitions (`engines.rs`, `Supdb::sync`), FASTER's is a checkpoint of
  its log, and `supdb-held`, the same arm with the partitioning left to
  the background, reads the load level with FASTER or ahead at both sizes
  in both orders, on a host where FASTER's own cell reads 0.9 to 1.1
  million a second; in the rows it reads 1.2 to 1.8 on the 2.10GHz hosts
  and 0.8 to 1.2 on the 2.30GHz ones. The commits take 1.3 to 1.6 s
  against FASTER's 1.05 to 1.35 at three million keys and 5.0 to 5.3
  against 7.0 to 7.1 at ten; the sync is 3.1 to 3.8 s of the held arm's
  5.0 to 6.0 at three million and 12 of 19 at ten, against FASTER's 1.9 to
  2.5 and 1.7 to 2.0 (`SUPDB_LOAD_PHASES=1 bench ab --arms
  supdb-heldpart,faster --size 3000000 --bound 1342177280 --passes load
  --reps 3`, three times, and `--size 10000000 --reps 1`, twice, at
  `f3380150`). Through that sync its caller is idle while the merges write
  510 to 640 MB at three million keys, where the ordered load of the same
  keys puts 456 to 458 on the device (that command with both arms the held
  one and one rep, under `strace -f -tt -T -y`). What is open there is
  a partitioning that writes the store once. The read's p99 at three
  million keys is the divided pass's first touches of the store's mapping,
  about 5,730 of them whatever the count of reads, and reads 0.83 to 0.96
  µs beside FASTER's 0.83 to 0.92 in a whole pass (`bench/EVIDENCE.md`);
  which pages they are, and whether an ask at the open takes them off the
  reads, is not read yet. At ten million keys the p99 is a major fault,
  which the reading thread takes on 1.3% to 10% of its reads, and it lands
  deeper among them as their share grows: 17 µs at 1.3% of the reads, 53 to 75 at
  2.3% to 3.3%, 74 to 89 at 3.5% to 4.0% and 86 to 106 at 6.7% to 10%, in
  the four rows and in `SUPDB_READ_TAIL=1 bench ab --arms
  supdb-heldpart,faster --size 10000000 --bound 1342177280 --passes read
  --reps 3 --ops-div 10` at `ee598891`, against FASTER's 40 to 73, whose
  every read past its memory is a read of the device: its median is 26 µs
  where the held arm's is 0.5.
- [ ] **The pass after a full rewrite under a bound.** Over random ids at
  ten million keys under 1 GiB it reads 0.6x to 0.9x of LMDB: the merge
  debt written beside it, and a working set larger than the bound. At
  three million keys under 1.25 GiB, where the store fits, the same pass
  over ids reads a sixth to two fifths of LMDB's, at the freeze as at the
  head: 2.1e6 and 4.2e6 entries a second with the suite at `b3a043dc` and
  3.1e6 and 5.4e6 at `4485d54e`, against LMDB's 1.3e7 to 1.4e7, in four
  alternated sittings (`bench ab --arms supdb,lmdb-nordahead --size
  3000000 --bound 1342177280 --ops-div 10 --reps 3 --keys ids --passes
  load,read,read-threaded,scan,scan-threaded,mixes,scan-mixed,mixes-scrambled,lag`),
  and 3.7e6 to 6.8e6 against 1.1e7 to 1.3e7 in the bounded row of ids at
  `5488cd3c`; over numbered keys it is ahead. In the head's row the arm without the
  engine's advice (`supdb-noadvice`) reads that pass at 1.5e7 to 2.3e7,
  ahead of LMDB and three and a half times the default arm, so the advice
  is the first thing to price there. Under 1 GiB the head's row reads the
  same: the default arm 2.0e6 to 7.2e6 against LMDB's 1.4e7 to 1.6e7, the
  arm without advice 6.2e6 to 2.0e7, and that arm's full rewrite itself
  at 3.7e5 to 4.9e5 updates a second where the default's is 2.3e5 and
  RocksDB's 2.4e5. Done when it is ahead in both orders at both, with the
  burst no slower. Design:
  `docs/measurements.md`, "Beside LMDB over random ids".

### Evidence

- [ ] **The bounded figure across what it turns on.** Under the bound the
  default arm reads the compact form, a compressed second copy of each
  partition which the bound nearly holds at the suite's values, half of
  each a repeated phrase (`Plan::compress`), where the bound holds neither
  the raw form nor LMDB's file; the raw form alone reads below LMDB there,
  and the copy is paid for on disk (`bench/runs/ooc/`: the point reads,
  their major faults per read and the load's bytes on disk per byte stored,
  under `supdb`, `supdb-nozpages` and `lmdb-nordahead`). The banked rows
  are of one ratio of store to bound and one compressibility, so the lead
  they show is of a copy that fits beside a file that does not. The suite
  now divides a bounded rung's read passes by ten times its ratio to the
  bound (`Plan::at_rung`) and draws a point read against that ratio
  across rows (`figures::render_ratios`), the bounded figure. At ten
  times its bound supdb is killed in the pass that updates beside a
  reader, its group at 162 MB of anonymous memory and 127 MB of cache of
  a 332 MiB bound at the last reading (`sh bench/scripts/ooc.sh
  348127232 --arms supdb --top 30000000 --bottom 30000000 --reps 1`, at
  `f4ea9119`), the engine's to fix before that row is banked. Done when
  the bounded roster (`supdb`, `supdb-nozpages`, `lmdb-nordahead`,
  `rocksdb-tuned`, `rocksdb-tuned-lz4`, and `supdb-heldpart` beside
  `faster` where FASTER is built) is banked at the final tree at twice the
  bound at ten million keys and at five and ten times it at thirty
  million, each at the suite's values and at values that do not compress
  (`--compress 0`), three reps, and the bounded figure is drawn from
  that set.
- [ ] **RocksDB read as a tree of levels.** The tuned RocksDB arms size
  their write buffers to the store and their `sync` waits for the
  compactions their flushes queued, so a loaded store from thirty thousand
  keys up is a tree of levels (`engines::rocks_write_buffer`); every LMDB
  arm's ordered load takes `MDB_APPEND`; and under a bound RocksDB's block
  cache and its write buffers each take a third of the bound. The row's
  audit counts each (`appended_per_record`, `sst_levels`,
  `sst_files_below_l0`, `block_cache_bytes`), and no banked row has them
  yet. Done when a full row at the final tree, numbered keys and ids, is
  banked with those counts, and the figures are drawn from it.
- [ ] **Rows the defaults were not chosen on.** A default lands where the
  suite reads it better (`CLAUDE.md`), and every banked row's keys hold one
  100-byte value each, inline. The suite now carries keys of eight values
  (`multi`), rows of any value length (`--value-size`, its own class), the
  figures of ids beside the figures of numbered keys (`latest-ids/`), and
  a held-out workload of ids, one to sixteen values a key and values of 8
  bytes to 4 KiB, which no pairing and no row but a release's runs
  (`bench run --release`). Done when a full row of numbered keys and one
  of ids, a quick row of 1 KB values (`--value-size 1024`) and a release's
  row (`--release`) are banked at the final tree, and every figure of
  numbered keys has its figure of ids beside it.
- [ ] **A burst and a cold round that ride out one stall.** Every timed
  pass lasts at least the minimum (`bench/DESIGN.md`, "The minimum pass")
  but two whose length is their definition (`run::min_pass_governs`): a
  lag point's burst, the point's share of the store once, which a longer
  burst would make another point, and a cold read's round of a few hundred
  gets after a churn, which a longer round reads warm. At the small rungs a
  burst of one percent is one commit, and a cold cell's 32 rounds together
  are a millisecond or two, so one stall of the host is most of either
  cell. Done when each of the two is a cell one stall cannot be most of,
  by its length or its statistic, held by `bench gate` as the minimum
  holds the other passes.
- [ ] **Latency past one quantity.** Each load records the p99 of its
  commits, and `beside` the p50, p99 and p99.9 of a read and the p99 and
  p99.9 of a commit while the arm's own handle rewrites the store, every
  arm's, the comparators' included; no banked row has them yet. Done when
  a full row at the final tree carries them, drawn as figures with the
  comparators' beside them.

### API and bindings

- [ ] **The store in one file.** After the first tag, which ships the
  directory of files, and behind the item above (the owner, 2026-11-29).
  Segments, ordered indexes and form files can be extents of one data file
  (`Options::one_file`, off), in the clear and under a cipher. Left: the log,
  the manifest's slots and an ordered run in the file; a full-copy checkpoint;
  mechanical mutants over `src/db/onefile.rs`; and what leans explained, among
  it the three-thread read pass under 1 GiB at 0.94x and the pass after the
  full rewrite under a cipher at 0.32-0.43x. With nothing of the store left
  beside it, the directory goes: a store is made at the path of a file the
  caller names, where today the data file is `store.one` in a directory. The
  file's table then names an extent by its kind and its number, where today it
  carries the name the extent had as a file, prefix and extension, which is
  how the engine tells a segment from an index; and a refusal names the file
  and a place in it, with no name to show, which takes the label a store under
  a cipher shows today (`vault::shown`) out with it. The log's files become
  runs of the file, with no header of a file's own to say whether a gap before
  one is a tail lost or damage (the chained and loose kinds): the headers of
  the log's pages say it, and under a cipher the kind's rewrap goes with the
  kinds. The headers say all a kind does but from the first sync after a
  loose rotation until a header is next written, so the kinds go once
  `chain` rewrites the live page's header to name what the loose files' and
  runs' syncs covered, and the log's durable mark counts a closed run's
  commits once a sync covers them (`release/findings/wal-pages.md` at
  `1c46db23`, case c). A
  log file of the kind before the pages, which no release wrote, is read
  and appended in its own layout until the next rotation begins a paged
  file, and damage in it reads as a torn tail until then; its reading goes
  with the kinds.
  Open: the file's extension, `.sup` or one of its own, and with it what a
  segment published on its own is called. Done when the default is set where
  the suite reads it better and the gate passes, or the layout is refuted.
  Design: `scratch/onefile/design.md` at `5b81772`.
- [ ] **`flatindex`'s in-place variants out of the public API.** `plan`,
  `plan_inline`, `encode` and `encode_inline` are public and take
  `insert_slack` and `record_slack`, the knobs of a store updated in place,
  which no engine path writes and the readers still parse
  (`release/findings/format.md` at `07dec03b`, F6). Done when the knobs are
  the crate's own and a reader may refuse a section that carries them.

### Tests, checks and tools

- [ ] **The fuzz stages the writer's writes over a shared table, which the
  engine lands at once.** `Options::shared_writers` stages nothing, the
  writer's own writes included. `tests/fuzz.rs` stages the writer's `write`
  and its `put_if`/`delete_if` until the next commit, as it does over the
  one writer's table. A write that landed in a shared table is sealed with
  it when the table is frozen. When the writer's next write freezes the
  table mid-batch, the batch's later writes are staged in the writer's own
  table. A power cut between the two seals keeps the first part of what
  the model holds as one batch (seed 16015932 of set `share`, 8 of 12 runs
  at `bbe924ff`). Done when a writer's write made while either store's
  live table is shared is taken as a handle's is ("A handle's write is no
  part of a batch"): what is staged commits first on both stores, and the
  write is committed alone and in the model as it lands (`power_mark`), so
  that the two stores' batch boundaries agree whichever of them shares;
  and when it is settled whether a transaction's commit over a shared table
  lands whole before the model takes it as one batch.
- [ ] **The fuzz's held-drop reach fails a range that draws few held logs
  with frames.** Under `ZFUZZ_OPTVARY`, `run_range` (`held_drops`) asks
  every range of 100 seeds for a drop over commits held unwritten. Only a
  seed that draws `SyncPolicy::Explicit` with `held_frames` can give one,
  and about one range in 300 draws too few. `rollback` 16023100..16023200
  draws 4 such seeds where most ranges draw about 15, none of the 4 draws
  a drop, and the range fails at every commit: 12 of 12 runs at
  `bbe924ff` and at `517a8a8cb` (`ZFUZZ_ROLLBACK=1 ZFUZZ_CACHE=all
  ZFUZZ_OPTVARY=1 ZFUZZ_SYNCVARY=1 ZFUZZ_FROM=16023100 ZFUZZ_TO=16023200`,
  `fuzz_range`). The same holds for the range reaches that carry no
  `ran >= 24` guard (the rollback and paged-walk reaches), which a range
  of one seed fails. Done when the count of such seeds is taken from the
  draws alone, as `frameless` is (`seed_draws`); the drop's draw is
  certain at the first reopen with commits held in such a seed; and the
  drop is asked for only where that count is above zero.
- [ ] **A race test that finds the builder ahead already installed.**
  `db::race_held::an_install_that_finds_the_builder_ended_joins_it`
  waits for the builder's thread to end unjoined and, under
  `SUPDB_TEST_ONEFILE=1`, sometimes finds it joined already: "waited a
  minute for: the builder's thread ended, unjoined: done true, handle
  joined". The test never asserts that the builder is still running when
  the scan that starts it returns. Placed six at once, 20 rounds
  (`SUPDB_TEST_ONEFILE=1 <lib test binary>
  db::race_held::an_install_that_finds_the_builder_ended_joins_it
  --exact`, each copy with a TMPDIR of its own): red 2 of 120 at
  bbe924ff and 0 of 120 at 8ddb87a5, with the same words. Under
  `SUPDB_TEST_STRIDE=1` too: the `stride` group of `sh scripts/check.sh`
  at 0218c18f read it red once, "waited a minute for: the builder's
  thread ended, unjoined: done true, handle joined", and the group read
  whole again at 0218c18f and at 6c069e71 green. Done when the
  test's premise is asserted at the fixture through a seam, and its
  placing run reads 0 at a count where base read red.
- [ ] **A fuzz run that answers ok over a store's thread that panicked.**
  The run above printed the three panics and passed: a panic on a thread
  the store made ends that thread and fails nothing. Done when a panic on
  any thread of a store fails the run that saw it, in the fuzz and in the
  tests' binaries, with a red input.

## Low priority

### Correctness and durability

- [ ] **A run's batch that cannot be taken back, kept in its own words.** A
  commit on an open run whose write the device or the writer refuses takes
  its batch back out of the run (`Db::unwrite_run_batch`); where that fails
  the commit's error is kept under the log's words, "the log may not hold
  what the store acknowledged after a device error" (`KEPT_LOG`, through
  `Db::keep_lost`), whatever the commit's error was and though no sync of a
  log failed. Done when it is kept in words that say a write could not be
  put back, as `docs/rust.md` names the case, and a test reads them.
- [ ] **A refused creation's put back cut short.** `put_back` removes the
  names a creation made one at a time, then gives the lock back, then looks
  whether the directory is empty and removes it. A death or a failed remove
  after `manifest.tmp` and the marker are gone and with `wal-00000000` still
  standing leaves a directory `dir_verdict` reads as a store, which an open
  takes as an empty one and a creation refuses. And the lock is given back
  before `names(dir).is_empty()` and `remove_dir`, so a creator that ran
  `create_dir_all` and has not yet opened `LOCK` finds its directory gone and
  answers `NotFound`. Done when the names go in an order whose every prefix
  `dir_verdict` reads as a creation that never finished, the directory's
  removal is decided under the lock, and a test cuts the put back at each
  remove and runs a second creator across its end.
- [ ] **One walk of the log at an open over a run.** Where a run of
  ordered ingest stands beside a log whose page headers name past the
  slot, the open walks the log three times: touching nothing, to hold the
  headers to where the history ends before it takes the run
  (`Db::log_named_past_runs`); to find where the runs lie in the history;
  and to replay. Each maps the files again. No row of the suite makes the
  shape, a store killed with a run open and megabytes of log behind it.
  Done when such an open walks its log once before the replay, counted
  (`SealWaits::log_dry_walks` beside a count of the runs' walk), and a
  pairing of the shape reads the open no slower than the same log with no
  run.
- [ ] **A failed sync of a store in one file's table is looked at again.**
  After the segment work's sync of the data file through the table's
  description fails, its look does not ask again until something new
  rides or syncs, so a file that rode stays unlisted until then: rebuilt
  at the next open, not lost. Done when a failed table sync is followed
  by another within `ONE_RIDE_WAIT`, held to by
  `tests/onefile.rs::a_failed_sync_of_the_tables_description_lists_nothing_it_was_for`
  reading the listing after it.
- [ ] **What a guard does not cover.** A failed directory barrier on the
  writer's path is made good by guards (`vault::guard`) and the writes go
  on, or the store leaves `dir-lost` for the next open to guard and sync.
  The segment work's own directory fsyncs, a seal's landing and the rename
  shape's publish, stop the seal queue where they fail instead: every write
  stays durable and the store takes none until it is reopened. Done when
  those are guarded and the store goes on writing, with a test at each crash
  window the guard adds.
- [ ] **A one-file build's reads bounded to its own extent.** In the one
  data file a build's reads through a mapping are read around and ahead by
  the kernel past its own file into the next, so a second build ahead reads
  the first's dropped file back as fast as it drops it, and that form file
  is attached checked page by page instead of trusted. The tests that hold
  every word take one build at a time there (`one_build_ahead_in_one_file`).
  Done when every read a build makes in the data file is bounded to its
  extent, the mapping advised random and asked ahead in pieces, and the
  one-file arm's builds are priced with it.
- [ ] **A threat model, written down.** A `SECURITY.md`: how to report; who
  is trusted (the embedding process, the live store's directory) and who is
  not (keys and values through the API, any file handed to the read-only
  readers or the wasm module); what each `Encryption` mode protects; what
  counts as a vulnerability; what an embedder must do; and what is said and
  not fixed: a blob replaced only by rename, the
  browser's short-lived read-only credentials and its running `supdb.wasm`
  unhashed; under a kernel key, that a device read at several moments shows
  which blocks changed and can be put back block by block, and that `lock`
  gives the kernel the key again to learn its identifier; under a cipher,
  what stays in the clear beside names and sizes (each envelope's plaintext
  length, the manifest's sequence, the logs' ids, the suffix that tells an
  index from a form file). Done when it is written,
  after the reporting channel and whether `Db::open` of a copied store is in
  scope are decided.
- [ ] **The checked LZ4 decoder on the path an untrusted blob reaches.**
  `lz4_flex` is built without `safe-decode`, so `src/block.rs` decodes
  blocks of a file the reader did not write with the crate's unsafe decoder,
  which bounds-checks its input but is unsafe code fed an author's bytes.
  Done when the checked decoder is priced in the suite's shape and taken on
  that path, or the forged blocks above hold the unchecked one.
- [ ] **No key or value can panic or stall the store, as a contract.** The
  differential fuzz found the empty key and the long common prefix; the
  guarantee is stated nowhere. Done when the crate docs state it and the
  fuzz draws from the whole of the key and value space under it.
- [ ] **An open past one damaged segment.** One segment whose key section
  fails its checksum refuses the whole store, and nothing says how the rest
  is reached. Done when an open sets a segment aside on the caller's word,
  naming what it leaves out, held by a test.
- [ ] **Two log header shapes that still read as an empty log.** A log file
  of one page whose first sector is zeroed reads as empty over the commits
  it acknowledged, and is set aside: the first page's header lies in that
  sector, and the headers that would refuse it are the later pages'
  (`Wal::durable_named`). Under a cipher, a sealed header whose key does
  not unwrap under its id reads as holding nothing; the pages' headers,
  checked against the id and not the key, refuse it where one names past
  the history's end, which leaves the file whose last synced commit is the
  only one it holds, and no test holds that shape. Done when a test holds
  each to a refusal, or to the words of what is lost, and a one-page file
  is refused where the manifest or the chain says it holds records.
- [ ] **A partition that holds a record with no value, under a slot that
  says none does.** A partition's walks count ranks, on the slot's word
  that no partition holds such a record (`MANIFEST_CLEAN`). The open's
  walk of a piece asks only a record that carries the tombstone flag
  whether it holds no value, and the writer's rule that such a record
  carries the flag is a `debug_assert`; a forged file can hold one too.
  Such a record in a partition is counted and not handed: a scan answers a
  count above the keys it handed, and `Reader::scan_page` at a limit of one
  names its first key again without end. Done when a walk that counts a
  key it hands nothing for is an error, or every record is asked, with a
  forged partition and a slot rewritten to say clean as the red inputs.
- [ ] **A failed barrier the rules call kept.** `CLAUDE.md`'s invariant "A
  failure is kept, never retried" names a failed barrier among what is
  kept. The source answers a failed directory barrier for a new log or run
  name with a `.guard` link to each name and the directory synced again,
  and keeps the failure only where that fails too (`Db::guard_names`);
  `docs/design.md`, "Crashes", says so. Done when the owner's rule
  and the source say the same.
- [ ] **A seal refused for want of a resource ends the store's writes.** A
  seal whose step is refused a mapping or a descriptor before anything of it
  is published is kept as a failed sync is, though nothing on the device is
  in doubt. It could stay at the front of the queue, its table and log
  standing, and be tried again at the next commit. The steps past the first
  publish must go on being kept.

### Encryption

- [ ] **The layer's rule for a sync in flight, held beside a kernel's.** The
  tests' file layer lays a failure, of a sync or of a writeback, as losing
  what no sync that answers `Ok` had read: the newest of the last sync that
  returned and of those in flight when it was made (`tests/cutfs`,
  `covered`), which two tests hold of the layer
  (`a_failed_sync_loses_nothing_a_returned_sync_had_read_whatever_is_in_flight`,
  `a_sync_in_flight_across_another_descriptions_failed_writeback_covers_what_it_read`).
  `tests/kernel.rs` holds the layer's answers to a kernel's for a failed
  sync and a failed writeback between two descriptions, and has no case of
  a sync in flight across either: the layer's seam holds a sync before its
  call is made (`Session::in_flight`), and a test has no hold on a sync
  inside the kernel, so the case there needs a device that stalls a write
  and fails another. The layer also owes a failure by descriptor number, so
  a number closed since the failure and given to a later open is told it
  once, which a kernel does not do. Done when `tests/kernel.rs` has the
  case and the layer owes by description.
- [ ] **A key that could not be held is not a key that does not unwrap.**
  `unseal_key` (`src/db/vault.rs`) answers a failed `Key::zeroed()` -- the
  locked memory a key is kept in refused by the platform, an `mmap` or an
  `mlock` -- as a wrap that does not open, which its callers word as a wrong
  key or a changed file, in that kind. Done when the platform's failure
  reaches the caller in its own kind and words at every unwrap (the marker's,
  a file's, a log's, a slot's), held by a test that refuses the memory.
- [ ] **The paged log's walk at the plain walk's count.** An open walks a
  paged log where it lies (`Wal::replay_frames`, `Laid`), with no copy of
  it; what the pages still cost a replayed record is the walk's own
  bookkeeping, which frame lies whole in its page and which is gathered:
  64.4M instructions in the walk against 54.7M before the pages over
  three hundred thousand records, 32 a record, in an open of 222.9M
  against 214.7M (`release/findings/recover-open.md` at `3001060f`, the
  callgrind command there). An open under a cipher walks the frames its
  records open to, which hold no pages, through the same loop and pays the
  same 31 a record, 69.0M against 59.8M (the same file at `4485d54e`, the
  section on the cipher). Done when the walk of a paged log reads within five
  instructions a record of the walk of the same stream unpaged, with
  `a_paged_log_walked_where_it_lies_is_its_stream_walked` and the cut and
  damage matrices green.
- [ ] **A form file built before its segment has an envelope.** Under a cipher
  a form file's envelope is written beside its segment's
  (`Vault::persist_form`), and a build whose segment has none yet is answered
  `false`, which the build does not read (`zfile::name_built`): the form file
  stays a memory file, counted by the cache and nothing it can give back,
  until the store closes. A segment renamed under its build is found since
  `Vault::standing_disk`; a seal's partition read before its persist would
  still meet this. Never observed, and not tested. Done when a test holds a
  segment's persist past its form file's build and the form file has its
  envelope once the segment has, or the build acts on the refusal.
- [ ] **The ordered indexes' tops read again before a publish, priced under a
  cipher.** `Maint::tops_before_publish` reads each ordered index's top five
  to ten times between two passes of the cache's evictor, heating units the
  evictor then cools on its first visit and marks on its second. It was the
  cause of none of the cipher's flakes, and its price has not been measured.
  Done when a count under `supdb-cipher` says what the re-reads cost a
  landing, and they are kept, made once, or taken out by that count.
- [ ] **A read under a cipher that cannot answer without its check.** A
  chunk that fails its tag is remembered by the store's cache, and a read
  asks the cache as it ends (`Pager::check`) and answers the failure in
  place of what it read. Each read path asks because it was written to,
  which the source's text is held to meanwhile (`tests/source.rs`,
  `read_ends_check`). Wanted (the owner, 2026-11-29): the asking made by the type a read
  answers through, so that a path which does not ask does not compile.
  Done when no read path names the check itself, and `cost` reads no
  instruction more a read.
- [ ] **The plaintext a store under a cipher holds follows the room.** Where
  the cipher names no size, the store's cache follows the room: what the
  store holds plus what the process may still hold that the kernel cannot
  take back, read every twenty milliseconds (`pager::Room`). Two stores in
  one process share the room in equal parts, which no test holds, and a
  caller whose own memory grows beside the store is unpriced. Done when a
  test holds two stores to their shares and a caller that grows beside a
  store under a bound kills nothing.
- [ ] **The heads' copy under a cipher.** The copy of a partition's
  ordered-index heads in the process's own memory (`Options::heads_owned`)
  is made from the index's mapping, which a store under a cipher does not
  lend, so none is made there: every seek reads its heads through the
  store's cache, and the look still asks the kernel for the heads'
  ciphertext before finding nothing to copy. Done when the copy is made by
  asking the index for its heads by the piece, and priced under a bound
  against the store without it.
- [ ] **The controller's model held to a measurement under a cipher.** Under
  a cipher its budget is two caches in series, the store's own and the
  kernel's of the envelopes; at five million keys under 640 MiB it predicted
  no fault through the form where the census read 0.6 a read, and did not
  leave the form in five million reads. Done when the model's prediction for
  each form is printed beside the census there and the two agree, or the
  selector's exits act on the difference.
- [ ] **The controller under a cipher prices the kernel's cache alone.** It
  reads the group's budget, refaults and the thread's major faults, which
  under a cipher are the kernel's cache of the envelopes. A store that fits
  memory but not its own cache of plaintext (`StoreCipher::cache_bytes`)
  takes two chunks decrypted for a raw point read and one and a decode
  through the form, and the controller sees none of it. Done when the form
  is priced against the raw form for such a store, and the controller reads
  the store's cache where the form pays.
- [ ] **A store under a cipher on another platform.** The memory files a
  file is written in and the cache gives pages back from are Linux's
  (`memfd_create`, `MADV_REMOVE`), so elsewhere `Encryption::Cipher` is
  refused before it writes anything, which no test off Linux holds. Done
  when a store under a cipher opens and passes `tests/cipher.rs` on macOS,
  and until then when a test there holds the refusal.
- [ ] **A store under a cipher, in its cache, at the plain store's rate.**
  With the whole store in its cache a reader under a cipher still asks for
  every range before it reads it: point reads trail the store in the clear a
  little, scans further, furthest where a walk reads by rank. Done when
  walks by rank and through the stride form ask a window at a time, a point
  read asks once a piece, and a read's start and end are a look, each shape
  counted on the plain read first (`bench/scripts/pair.sh supdb-cipher supdb
  300000`).
- [ ] **A store under a key, priced on a kernel with hardware AES.** The
  pairings of `supdb-dirkey` against `supdb` ran where the kernel has no AES
  instructions (`/proc/crypto` names `aes-fixed-time`): reads, scans and
  read mixes level, and every synced write at about half, as a bare write
  and `fdatasync` were in the same two directories. Done when the pairing
  has run on a kernel that names `xts-aes-aesni`.
- [ ] **An envelope written in one pass.** Publishing a segment encrypted
  writes it plain in memory and encrypts that into the file, so
  `supdb-segment-enc` loads at about six tenths of `supdb-segment`. Done
  when the segment writer writes the envelope itself.
- [ ] **The builds ahead's last cold partition under a cipher.** At five
  million keys under 640 MiB one or two partitions are cold at the load's
  end in most reps, and in one in eight several are unbuilt and the reads
  run beside their builds: past the selector's line a build ahead takes the
  oldest partition due, a cold one among them, and the warm ones wait behind
  it. Taking warm ones first moves the plain store's order too. Done when
  that order is priced on the bounded roster's rungs and every rep's load
  ends with its partitions built.
- [ ] **The open after a crash, under a cipher.** In the encrypted quick row
  at `cc1af6a` the `recover` open under a cipher takes 1.2x the plain
  store's at ten thousand keys and 2.6x at three hundred thousand after an
  ordered load, 1.4-1.7x after a shuffled one, and leads encrypted RocksDB
  at every rung. A run under a cipher is replayed from the log, having no
  file to finish, and what else the open decrypts is unstamped. Done when
  the open's phases are stamped over both stores and it opens within its
  decryption's cost of the plain one.
- [ ] **The log a store under a cipher keeps on disk after an ordered
  load.** Under a cipher the ordered load goes through the log, and when
  its `sync` answers the log's files stand beside the segment that holds
  every record of them: 2.47 bytes on disk a byte stored where the plain
  store holds 1.44, 1.16 of them the log (at ten thousand keys one file of
  1.35 MB beside a segment of 1.44; at three hundred thousand a file kept
  for the next rotation, 33.6 MB, and the live one, 6.7, beside 41.7), and
  the encrypted comparators hold less at every rung of the encrypted quick
  row. Since the pages, 0.39% of the log's bytes are their headers, which
  is the 0.14% and 0.19% the cipher arms' bytes on disk rose by against
  main (`bench/examples/store_size.rs SIZE supdb-ingestcipher,supdb-cipher`
  at `b3a043dc` and at `4485d54e`, by file). Done when a log file a
  manifest on the device covers holds no disk past the load's `sync`, with
  the rotation's recycled file priced against freeing it, and the cipher
  arms' bytes on disk read against the encrypted comparators' in a row.
- [ ] **The encrypted roster past the quick scale, and the kernel's side.**
  The encrypted row is the quick scale's, its bounded cells two pairs an
  order at one bound, and encrypted LMDB stops at three hundred thousand
  keys. No comparator has run on a directory the kernel encrypts, beside
  `supdb-dirkey`, and this guest's kernel has no AES instructions. Done when
  a `full` row of the roster is taken with encrypted RocksDB, the bounded
  scale's bounds are paired against it, and the three stores are paired on
  an encrypted directory under a kernel that names `xts-aes-aesni`.
- [ ] **The threaded mixes in the encrypted roster.** `threads-A`,
  `threads-RMW` and their uniform twins (`bench run --passes
  mixes-threaded`) are in no encrypted row. `supdb-cipher` and encrypted
  RocksDB run them; `lmdb3` and `lmdb3-enc` refuse writes from threads
  (`Engine::thread_writers`), the arm being LMDB's C API with a decrypting
  context a thread. Done when the two LMDB arms take them, a test of three
  threads reads back every value they wrote, and the encrypted roster
  carries the cells in both groups.
- [ ] **The log's sealing under the door.** Under a cipher the log seals its
  own writes (`Wal::enc`, `Wal::write_sealed`, a header of its own length),
  so each mechanism added to the log's write path must be taught the sealing
  by hand. Done when the log writes to an append file the vault hands it,
  which seals what it is given and cuts back what a failed write left, and a
  store under a cipher passes the log's tests and the crash oracle with no
  branch on the cipher in `Wal`. The cache's give-back (holds, rests,
  `unlent`) is narrowed after.
- [ ] **Every mechanism held to acting under a cipher.** A new whole borrow
  of a section, or a new caller of a form's whole-file read, passes every
  gate and does nothing under a cipher, as the stride form, the heads' copy
  and `Options::merge_parallel_quiet` did. Done when a `scripts/check.sh`
  group runs every plain store's test under an identity cipher, eviction at
  every rest and `SUPDB_PAGER_GUARD` on; the differential fuzz does so at a
  small cache, drawing or exempting every `Options` field; and the asks of a
  read, a scan entry and a merge step are a list that only goes down.
- [ ] **Main's #30 to #33 held under a cipher.** Handles that write a shared
  live table (`Options::shared_writers`), drains answered at the seal's
  readable landing (`drain_answers_readable`), copies claimed by key
  sequence (`identity_by_keys`), packed copies, frozen tables held to bytes
  and a run's file made ahead came from main unread under a cipher. Done
  when each is read for which bytes it reads and through what, and held
  under a cipher by a test where it reads a file, first a shared table's
  seal and a drain answered early beside a crash in `tests/cipher.rs`, and
  the differential fuzz runs `ZFUZZ_SHARE` under a cipher.
- [ ] **Timing rows against the store before the encryption merge.** "No
  impact for a store with no encryption" was held by instruction count,
  change by change, and a count sees no stall. Done when the quick, full and
  bounded rows at `09cadec` stand beside the same rows at `99d44af` on one
  host, and no cell of the plain arms is on the worse side.
- [ ] **Defaults inherited unpriced under a cipher.** `bounds_by_heads` and
  `land_bounds_read` were made defaults on pairings of plain stores, and the
  cipher arms run them with no arm that has them off. Done when each is
  paired under a cipher against the same arm without it, at three hundred
  thousand keys and under a bound at ten million.
- [ ] **A damaged ordered index under a cipher, rebuilt.** A changed byte in
  an ordered index's envelope fails its tag, and every read and write after
  it answers the error, where a store in the clear rebuilds the index
  (`Db::ord_rebuilt`): the cache takes only a form file as one it can do
  without (`pager.rs`, `regenerable`). Done when a failed tag on an ordered
  index is answered by a rebuild, held by a test with a changed byte.
- [ ] **`crypt::encrypt` on every platform.** It is compiled under
  `cfg(unix)` alone; elsewhere `encrypt_with_id` is the one writer of an
  envelope. Done when `encrypt` compiles and is tested off Unix.
- [ ] **A breath that runs out.** Under a cipher a builder waits for the
  cache at each block, twenty milliseconds at most (`Pager::breathe_unless`),
  and reads on whether or not the cache came back: an evictor kept off its
  core through several breaths lets the builder past the line a block a
  breath (`release/findings/cipher-bound.md` at `07dec03b`). Done when a
  breath that ran out is counted and a test holds the cache's bound with the
  evictor held.
- [ ] **A checkpoint under a kernel key, held to its refusal.** A checkpoint
  is refused under either encryption. `tests/cipher.rs` holds the cipher's
  refusal and nothing holds the kernel key's. Done when the `fscrypt` group
  has the twin: the refusal's kind and words, the store unflushed, its files
  unmoved and the destination absent, red with the refusal out.
- [ ] **A store under a kernel key through a power cut.** Its crash test
  (`tests/dirkey.rs`) crashes by `Db::crash` alone: no power-cut state is
  built on the encrypted filesystem, and no mutant was run against it. Done
  when the cut states run there and a mutant fails them.
- [ ] **The sealed log's write without its copy.** Under a cipher a write of
  the log still lays its records around the page headers in a buffer
  (`wal_lay`), where the plain log hands the file slices. Done when the
  sealed write is slices too, priced on `supdb-cipher`'s write mixes, with
  the cut and damage matrices green.
- [ ] **A settle's rewarm under a cipher that left 0.88 of its records
  mapped.** `a_settles_raw_rewarm_under_a_cipher_asks_for_the_envelopes_and_decrypts_nothing`
  (`tests/zpages.rs`) failed once in the `stride` group, beside a whole
  gate's load, in its "late true" case at room 1 GiB: "what came back is
  mapped: records 0.88, indexes 1.00", against a floor of 0.9. It did not
  fail alone (0 of 30), as the whole binary (0 of 3), or eight at once (0
  of 64). A settle's `WILLNEED` that falls short under memory pressure and
  is never asked again would read exactly so, and an ask of the kernel is
  held to the kernel's count after it. So the question is whether the
  engine asks again, not where the test's floor sits. Done when the
  shortfall is made by its phase (memory pressure held across the settle,
  with `memory.stat` and `smaps` read beside it), and the engine either
  asks again up to the count or the floor is shown to be the test's.

### Performance in memory

- [ ] **A form builder that is given no core.** Over a store in the clear
  the form builder's thread takes the idle scheduling class, which runs
  only where nothing else wants the core, and on a machine whose every core
  is taken by other work at the normal class it builds next to nothing:
  beside four busy loops on four cores the differential fuzz's moves of a
  partition between the forms, each a build, came to none, one or two in
  twenty-four seeds where thirty-two land alone (`release/findings/
  flakes.md` at `4485d54e`, its last row). The forms a merge writes at its finish are
  still written; what waits is every build the segment work hands the
  builder, a conversion among them, for as long as the machine is full.
  Done when a store beside four busy threads has its form files within a
  bound stated here of when it would alone, or the wait is stated in
  `bench/DESIGN.md` as the price of the class with what the class buys the
  readers beside it, measured.
- [ ] **The first scan after a burst.** It waits for the upkeep thread's
  pass in flight and settles what the thread trailed by, and a merge the
  idle plan starts can run beside it. Done when that scan costs what the
  scans behind it do, at three million keys in memory and under both
  bounds, with no burst slower. Design: `docs/measurements.md`, "Threads and
  publishing".
- [ ] **The settle's cost a key.** Filing a write into its block's form
  is what E's commit and a burst's first scan pay. The buffered scrambled E
  at ten thousand keys reads level with LMDB and E's commit costs twice
  LMDB's. Done when both are ahead under both policies. Design:
  `docs/measurements.md`, "What filing a write costs".
- [ ] **A light form's conversion with a trigger of its own.** A form under
  the dense count is converted only on a walk something else started, so a
  store of light forms converts none. Done when the conversion is started
  by scans reading the form, priced on the scrambled E at every rung.
  Design: `docs/measurements.md`, "A settle's conversion leaves the fill
  its walk".
- [ ] **The index layouts the study found.** Done when one is built behind
  an option and priced in the suite's shape, or refuted there. Design:
  `docs/design.md`, "The segment".
- [ ] **Keys that are no run of numbers.** The sparse stride form is not the
  default anywhere, the block form's threaded scans trail LMDB over ids, and
  `supdb-nocache` was killed once. Rows of ids are banked at `5488cd3c`,
  the full row and the bounded rows under both bounds, with no kill; the
  rows before them are at `a728c4c`, before #28 to #35. Over ids LMDB without sync leads the buffered arm's scrambled E
  at ten thousand keys by 1.20x and 1.28x in a pairing's two orders, and at
  thirty thousand by 1.07x and 1.11x, as it did at the freeze (1.29x and
  1.34x, 1.07x and 1.15x), where over numbered keys the cell reads level
  ("The settle's cost a key", above); whether the lead is that cost has
  not been counted (`bench/scripts/pair.sh supdb-ingest lmdb-nosync 10000
  --keys ids --passes
  load,read,read-threaded,scan,scan-threaded,mixes,scan-mixed,mixes-scrambled
  --reps 10`, and at 30000, at `4485d54e` and with the suite at
  `b3a043dc`). Done when each lead a comparator holds in those rows has its
  pairing, and the scrambled E leads over ids under both policies.
  Design: `docs/measurements.md`, "Beside LMDB over random ids".
- [ ] **An open after a crash, priced by its parts.** An open that finds a
  merge held at its landing by the crash costs over half again an open of
  the same store with no slot synced and nothing checked; folding the check
  to segments whose fences take each key did not move it. The check opens
  each unnamed segment whole (`Blob::open`, its checksum row) for one key,
  and each holder whole. No test bounds an open's time or its reads, and
  the bounded rows run `recover` only where asked (`--passes recover`), so a
  recovery out of core is unmeasured. Done when the open's phases are
  stamped, a recovery is in a bounded row and, if the
  whole opens are the cost, a last-key read checked only where it reads is
  priced against them.
- [ ] **A write's first touch of the memtable's index.** Through the lag
  sweep's full rewrite at ten million keys under 1.25 GiB (`perf record -a
  -g` cut by `SUPDB_LAG_MARK`, at `26315ea`), 12.5% of the plain writer, 15%
  under a cipher, is in cross-CPU page-table flushes under
  `MemTable::index_insert`: the probe reads a never-written page of the hash
  index, which maps the shared zero page, and the insert's write copies it
  and flushes the entry from every CPU. Done when a shape that writes the
  index's pages before it reads them is priced against it in the suite's
  shape.
- [ ] **A plain merge that asks nothing where its inputs are resident.** No
  test holds it since the test of a plain store's ask went with
  `Options::merge_read_ahead`. Done when a test counts no ask over resident
  inputs, red with the look at residency out.
- [ ] **One form of a partition.** Where the compact form is on a partition
  is kept twice: the raw form, and a compressed copy with an index, a filter
  and crash states of its own, under a controller that reads the group's
  faults and chooses which copy serves a read. Unpriced: compressed blocks
  behind the block cache as the one form of a partition, against the two
  forms, in core and on the bounded roster. Done when that pairing is
  banked in two sittings and either the second copy and its controller go,
  or `bench/DESIGN.md` names what the second copy buys and the disk it is
  willing to lose for it.
- [ ] **An ordered live table, priced.** The live table is a hash table, so
  a scan sorts a view of it for each reader and the writer keeps merged
  blocks current at each commit. Unpriced: a live table kept in key order
  and read by a merging iterator, which needs neither. Done when it is an
  arm the suite pairs over the loads, the point reads and the scans beside
  writes, and the default is the one the pairing reads better.
- [ ] **A seal threshold that grows with the store.** The live table seals
  at a size that follows the store's data (`Db::seal_threshold`,
  `DATA_PER_FILE`), which bounds write amplification with two levels until a
  table is full (1 GiB of records, `recs_bound`, or the process's room), and
  with it the table, the log behind it and an open's replay follow the
  store's size too. Done when a store of a hundred times
  `Options::seal_bytes` is banked with its live table's bytes, its log's
  and its open after a kill beside its rates, and either the growth is
  bounded or `bench/DESIGN.md` names it as the price of two levels; and the
  bytes written a byte stored are read past the store that fills a table,
  where a third level or a partition's own trigger is priced against two.
- [ ] **An open that reads what it needs.** `Options::key_check` is
  `KeyCheck::AtOpen` by default, so an open reads every segment whole. Done when an open's
  time and the bytes it reads are quantities of a row at every rung, with
  the check on and off, and the default is chosen by them: verified at the
  open, or at a block's first read with the open's cost flat in the store's
  size.
- [ ] **The forms in the store's own memory.** Branch
  `claude/review-threads-a54478a-forms`, head `f0fdefde`. The forms'
  buffers (`FormVec`) live in a heap of the store's own
  (`db::formheap`), not the global allocator: chunks of a mebibyte, runs of
  256-byte granules that grow and shrink where they stand, slabs up to 224
  bytes, dirty and clean free runs apart, and a purge that gives back the
  whole pages inside free runs, so the store has no need to trim the
  host's heap. At `f4346b2a` it met the page faults and the resident peak
  of the lag sweep's full rewrite and missed `convert_build_us`: fitted
  927 to 1,094 ms (+18%), `supdb-nozpages` 361 to 416 ms (+15%), the cost
  the allocator's CPU, an ordered set searched and rebalanced at every take
  and free of a run. `f0fdefde` keeps free runs of up to 64 granules in
  exact-length bins instead, intrusive lists through each chunk's
  bookkeeping, dirty and clean apart, a word's bits finding the shortest
  non-empty bin, with a model test of the reuse order whose four mutants
  fail it; it is not yet priced. Done when the bins' counts of the
  allocator's operations, then `convert_build_us` against `f4346b2a` and
  its base (alternated, two sittings), lag0 and the cost group, read the
  bar met, and the branch is merged onto the base with the whole gate;
  if the bins miss, the owner decides between the global allocator with
  the trim and this heap with the counts of each.
- [ ] **A cursor that lends in place from the mapped walk.** A scan held as
  a cursor (`Reader::cursor`) copies each value it hands over, where the
  callback is lent each value in place, and on the ordered load's store it
  reads behind LMDB in cells the callback wins in both sittings: the scan
  on one thread 0.90x in one sitting, the scan on two threads 0.98x and
  the mixed scan on two threads 0.92x in the other, where the callback
  reads 1.27-1.96x
  (`sh bench/scripts/pair.sh supdb-cursor lmdb 300000 --passes load,scan,scan-threaded,mixes,scan-mixed,lag --reps 4`
  beside the same for `supdb lmdb`, at `9ba8e0d8`). On the shuffled
  load's store the cursor reads 1.7-1.95x of LMDB at every point. A value
  is lent only for its callback's length, so the cursor walks a page at
  a time and copies it; lending in place needs each source's walk to stop
  and resume between two values in the state the cursor holds --
  `Blob::scan_at_in`, the block path (`Reader::scan_blocks`) and the
  merges over pieces and the live table -- with what they lend kept
  standing until the next value is asked for. `supdb-cursor` is the arm
  that measures it. Done when the cursor reads at or above LMDB in every
  scan cell of both loads, in both sittings.
- [ ] **A scan with the registers it had before the error type.** With
  every public call answering `supdb::Result` (`69f814ac`),
  `Reader::scan` on the compact and stride scans moves three values through
  the stack that it kept in registers: 422,979 instructions of its own
  over `lag0_probe supdb-nocachezpages 100000 1` toggled on
  `supdb_bench::engines::supdb_range`, where `c92220ab` reads 414,979, and
  `Reader::scan` +1.001 an op in `sh scripts/cost.sh 80ca119 scan_z` at
  `eb36ca7c`, held by a bound in `scripts/cost-hot.txt`. The scan's own
  conversion of its answer is not it: `scan` answering `io::Result` reads
  the same. The spill is in a function the change reaches that is inlined
  into `scan`. Done when that function is named, the spill is taken out,
  `lag0_probe`'s `scan` reads 414,979 or less, and the bound is gone.
- [ ] **Readers beside writers that no writer waits for.** Five tests in
  `tests/db.rs` start readers that loop until a stop the writer sets when
  its rounds are done, wait for none of them, and hold the sum of their
  reads to a threshold:
  `readers_on_threads_keep_answering_through_the_ordered_index`,
  `readers_through_seals_and_merges`, `reader_threads_over_blocks_tuned`
  (its lending arms wait once, mid-run, for a scan of each reader's),
  `reader_handles_across_seals_see_every_value_once_and_in_order` and
  `readers_on_threads_keep_answering_beside_three_frozen_tables`. A reader
  given no core passes them where the others read enough, and all of them
  starved fails them with nothing wrong. Five more cannot fail so and hold
  nothing beside the writes: `a_retire_list_frees_each_item_once_and_never_early`
  (`src/db.rs`), whose "never early" is checked in its sweepers' loop
  alone; the fuzz's `run_concurrent`, whose every value check is its
  readers'; and
  `handles_share_the_table_and_the_writer_takes_it_back_round_after_round`
  (`tests/share.rs`),
  `handles_on_threads_write_one_live_table_and_every_write_lands` and
  `handles_overwrite_in_place_beside_reads_and_scans_and_every_value_is_whole`
  (`tests/shared.rs`), which wait for the watcher's first read after the
  writers are joined. Each is read off its source; none has been run with
  its readers starved. Done when each holds its readers' reads beside its
  writes by a count the writer waits on, as `shared_table::Beside` does,
  and fails with the wait taken out.
- [ ] **A keyed read's cost a source.** Every hash of a key is under a
  seed, a table's its own and a file's drawn when the file is written
  (`docs/design.md`, "The segment"). A point read with
  one segment is cheaper for it than under FNV-1a, 439 instructions
  against 482 at a hundred thousand keys, and each piece beyond it dearer
  by about 47: 19 for the piece's word (`Seg::word`) and the rest its
  filter's arithmetic, which one word for every piece let the compiler
  take once a read. Over three pieces the cold rounds of `read-cold` read
  965 a get against 865 at `80ca119`
  (`valgrind --tool=callgrind --collect-atstart=no --toggle-collect='<supdb_bench::engines::Supdb as supdb_bench::engines::Engine>::get' --dump-after='supdb_bench::run::phase_mark' bench ab --arms supdb-heldnoframes,supdb-heldnoframes --size 100000 --one-process --reps 1 --passes load,read,read-threaded,scan,scan-threaded,mixes,scan-mixed,mixes-scrambled,read-cold`,
  the dump of 16,384 gets, the census's and the clock's functions counted
  out, at `b8468908b` and at `80ca119`); at three hundred thousand keys,
  where the pieces have fences and the filter is asked before them, the
  two are level. In the quick gate against `80ca119` at `b8468908b`, two
  sittings (`ci` runs 49818891242 and 49818968650), `read-cold` reads
  within a tenth in every arm at every size and `mix100s-D` at three
  hundred thousand keys in every arm; `mix100s-D` at a hundred thousand
  reads 0.96x to 1.00x across the nine arms, one cell of the eighteen
  worse (`supdb-nocache`, 0.963x [0.937, 0.993]) and that cell within in
  the other sitting. Open, each to be priced by a pairing: the filter's
  finished word and block carried from a piece's ask to its test
  (`PieceWords`); the order of the asks, which `Reader::read_placed`
  takes ahead of the live table by a measurement made when an ask cost no
  hash; a frozen table's seed compared and its word taken again at every
  probe (`Reader::frozen_hash`); and `Reader::sweep_retired_states`, 99
  instructions a read against 82 in a state that runs it at each read.
  Done when the cold rounds' get over three pieces counts no more than
  `80ca119`'s, with a seed a file kept, or each of the four is priced and
  turned down in `bench/DESIGN.md`.
- [ ] **`supdb-ingest`'s read p99 at three hundred thousand keys, 0.94x
  of `80ca119` in two sittings of three.** The quick gate against
  `80ca119` read `supdb-ingest`'s `read p99_us` at 300000 worse at
  `b65bc146f` (0.936x [0.868, 0.987], `ci` run 49699735448) and in one of
  the two sittings at `b8468908b` (0.939x [0.894, 0.995], run
  49818968650; 0.990x [0.912, 1.084] in run 49818891242). The arm's read
  rate at that size reads within in both sittings at `b8468908b`, one
  thread and three, and the p99 of every other arm at that size within
  in all three. Nothing is known of it but the cell: not whether the
  quantity moves by a bucket of the histogram at this latency, nor which
  change it came with. Done when two sittings of a pairing of the arm
  alone (`python3 bench/scripts/alternate.py run BASE HEAD OUT --first
  base|head --rounds 20 -- run --scale quick --reps 1 --top 300000
  --bottom 300000 --arms supdb-ingest`, then `alternate.py read`) read
  the cell within, or the read the p99 lands on is named by a count and
  fixed.
- [ ] **A published snapshot that is not copied whole at a merge.** A
  merge into the published run copies its key bytes, so it is linear in
  the run. Done when runs stand side by side and are folded rarely, and
  the scan passes read no slower.
- [ ] **Ordered ingest priced in the clear.** No arm runs
  `direct_ingest: false` in the clear beside the default; only the cipher
  and shared-writer arms run it off. Done when the arm is in the roster
  and its row is read.
- [ ] **Writers that share a barrier.** Whether concurrent writers share
  one sync (group commit), or each has a log and a live table of its own.
  Done when the design is chosen against a pairing of each with
  RocksDB's group commit.
- [ ] **Seals below 32 MB.** Below that a seal's merges rewrite more of
  the live set than a seal saves. Done when a smaller seal is paired at
  the row's rungs and the threshold is chosen by it.
- [ ] **A form for keys with gaps and runs of several values.** The stride
  form holds one value of one width a key; a partition of variable-width
  values, several values a key, or numbers the codec cannot render reads
  raw or compact. A runs form (value offsets as monotone columns,
  presence as bitmaps, listed segments) is designed in
  `docs/runs-form-design.md` at `6889cc8`. Done when it is built and
  paired against the sparse stride form and LMDB over random ids.
- [ ] **The hash table at an exact load.** The table is sized to the next
  power of two at or under three-quarters load, which costs bytes a key at
  the sawtooth's top. An exact load lengthens misses unless a probe ends
  them early (Robin Hood), a format change. Done when it is priced in
  bytes and in a miss's time.

### Performance past memory

- [ ] **The writer's reads in the census.** No arm differs from the
  default in `zpages_writer_census` alone. Done when one does and the A and
  F mixes are priced with it.
- [ ] **A scan's length in the census.** A window's close puts the keys
  its scans handed over onto the slot (`ZWindow::skeys`) and nothing adds
  to them, so the mean scan length the sampler prices a scan through the
  form by (`Maint::z_scan_len`) is 0, and a scan is priced as one group's
  decode and one page's fault whatever its length. Done when a scan adds
  the keys it handed over, a test holds the mean, and the suite's scan
  cells are read with it.
- [ ] **A fault's own CPU in its price.** The price of a fault is the busy
  wall less the CPU, over the faults, and the kernel's work for a major
  fault is on the thread's CPU clock: it is left out of the price and
  taken into the cost of the operation. Where every window the raw form
  served faulted, the least CPU a raw read took carries it: MySup under a
  1 GiB limit read 17-19 us for a raw read that hit beside 1.9 us through
  the form (`bench/runs/m2-first` of that repository at `76d9bda`; the
  thresholds sat at their floor either way). Done when the cost of a read
  that hit is taken from operations that took no fault, or the fault's CPU
  is priced with the fault, and a store under a limit is held to it.
- [ ] **The stamps' readings of the faults, priced.** A stamped operation
  reads its thread's faults at its two ends, two calls into the kernel
  beside the two of its CPU clock: every operation of a window under 1024,
  and of a longer one its first sixty-four and one in sixteen of the rest
  (`ZBUSY_HEAD`, `ZBUSY_STRIDE`, `ZBUSY_SAMPLED_FROM`). The suite has not
  read a store under the census with them. Done when its out-of-core
  cells are read with the readings against the engine before them, in
  both orders.
- [ ] **A long window's scans and the ask ahead.** A handle's walks ask
  by the scans its last window counted (`ZSCAN_AHEAD_PER`): of a long
  window, those among its first sixty-four operations and one in sixteen
  of the scans after them, so a window with a few scans among many reads
  decides by one or two of them, or stamps none and says nothing. Done
  when the ask is decided over enough stamped scans to tell a fault in
  twenty from none, held by a test, or the windows inside a server are
  shown to be under the length the stride skips from.
- [ ] **An operation that reads more than once under the census.** A
  conditional write that reads again after another writer's write came
  between (`Reader::rmw_spread`), and an operation of the writer's with
  more than one read, start a stamp at each read and end one. Done when
  each is one operation of the census's, held by a test.
- [ ] **The scans' ask ahead where the ask takes the faults away.** A
  handle's walks ask while the scans of its last window faulted one in
  twenty, and a page asked for is no fault of the walk that reaches it:
  where asking takes the scans under the line, the handle asks in every
  other window
  (`a_scans_ask_fed_back_holds_at_the_line_and_alternates_under_it`) and
  half its walks fault as before. Done when a store whose walks fault only
  past their first page is measured both ways, and the ask is held there
  by a count it does not move, or the alternation is priced and kept.
- [ ] **A cursor under the census.** A cursor's operation runs from its
  making to its end: its stamps hold what the caller did between its
  steps, a read made while it stands is part of it
  (`Reader::zcensus_outermost`), and no window closes under it. Done when
  a cursor's steps are the census's operations and a test with reads
  between the steps holds their costs.
- [ ] **A store past its budget that is only scanned.** The controller
  buys on point reads' faults, and a sweep of bursts and scans has none.
  The banked rows show no sweep starting raw; the pairings did. Done when
  the controller's trace says what decides the purchase and every rep
  starts on the form the budget calls for.
- [ ] **The builds ahead at the half-budget line.** They start where the
  store passes half a budget that moves with the process, so a store on
  the line is bet on by chance. Done when the bet is called off under the
  selector's line, or the line ignores the engine's transient memory.
- [ ] **The full rewrite's burst at three million keys under 1 GiB.** The
  upkeep thread builds copies from raw records the cache let go, and the
  sampler samples for a purchase no read is near. Done when the burst takes
  the faults of its fast reps in every rep, with the pass after it no
  slower.
- [ ] **A budget read where the load ends.** The selector's buy reads the
  budget with the process at its smallest. Done when it counts what the
  engine's structures are set to hold, as the stride choices do.
- [ ] **The trim under a bound.** `forms_to_fit`'s trim returns freed
  memory while the store runs. Done when it is priced under a bound and
  made the default there or refuted.
- [ ] **A read of one key larger than the cache.** What a read is lent it
  holds until it ends or rests, and one key's values are read in one piece,
  so under a cipher a key whose values outrun the store's cache holds the
  cache past its budget for that read. Done when a walk of one key's runs
  rests between blocks, asking again for the extents it walks by, and a test
  reads such a key with the cache held to its budget.
- [ ] **A miss at less than a fault.** A chunk read into the store's cache
  under a cipher is a fresh page of a memory file: the kernel's fault on it
  is over half of a miss, the copy of the ciphertext a fifth and the cipher
  a tenth. Done when a run of chunks read in order is populated in one call
  and decrypted as one, which wants the cache to know a run when it sees
  one, and the reads out of core are priced with it.
- [ ] **The block cache given back under pressure.** Two targets, hard and
  soft, as a byte count or a share of what the platform says is
  available, in place of `scan_cache_bytes`: regions freed with
  `MADV_FREE` behind a validity word, or a watcher that sheds to a
  target. Done when a bounded row reads the cache shrinking under
  another tenant's growth and no scan cell moves.
- [ ] **The compact form's other layouts.** Raw records read through a
  page fence (L2), the ordered index's read as a third value of the gate
  (L1, today the manual arm `supdb-nocacheordread`), a warm sized to the
  cache's headroom, and a page size other than 4 KiB. The design that
  names them is `docs/zpages-design.md` at `6889cc8`. Done when each is
  priced against the compact form under a bound, or set aside here with
  its price.
- [ ] **The fault model and the cache's other tenants.** The controller's
  model of faults a read takes ignores the other tenants of the cache and
  the reads' skew. Done when the model's prediction is printed beside the
  measured faults over a skewed mix under a bound with a second tenant.

### Evidence

- [ ] **The full ladder past memory.** `bench/DESIGN.md` promises `full`
  to 1.5x the machine's memory; its rows stop at three million keys. Done
  when a `full` row reaches it.
- [ ] **A full row with the held log's changes.** No `full` row since
  `a728c4c`, and none carries the held arm or FASTER. Done when one is
  banked and FASTER's group is read against the quick rows.
- [ ] **FASTER's rates between two bounded rows.** FASTER's point mixes
  read a third to a half higher at `33bc663` than at `001781d` with its
  configuration unchanged. Done when the move is laid to the host, and the
  held arm's to the engine changes between the rows.
- [ ] **The cold reads' premise beside a busy machine.** The cell holds its
  churned rounds to reading slower than the control rounds beside them
  (`run::cold_reads`), and a control round follows the reader's own walk of
  its caches where a cold round follows its wait for the churn's threads,
  so on a machine with other work the scheduler takes the reader inside
  the control rounds and seldom the cold ones: beside four spinning loops
  on four cores a first attempt is refused in a tenth of cells, none in 80
  alone (`sh release/findings/flakes/cold-count.sh B DIR 1 25`, the script
  at `76055c7f`, `B` the suite's `bench` at `87b88c05`, beside `while :;
  do :; done` four times; the rounds by `cold-rounds-probe.diff` beside
  the script). The suite's own
  tests no longer put a run beside the cell; a second gate or a build on
  the machine still can, and a test with the real cell then fails by the
  cell's words. It may be what the forms arm's control read as dear for
  once in fifty passes, its thread's CPU doubled (the comment in
  `cold_reads`). Dropping the pairs whose reader was switched out leaves a
  control not the faster in 6 pairs of 100 where alone it is 2, so the
  switch is not the whole of it. And alone on a machine, once: in the
  full row of ids at `5488cd3c`, on a host with nothing beside the run,
  LMDB's cell at a million keys was refused on both attempts and the run
  ended there, half an hour in, to be taken up from its ledger. Its
  control rounds read 1,780 and 1,812 ns a get where LMDB's under the
  other policy, the same tree, had read 1,260 a pass before, the reader
  never switched out and its CPU its wall: the control was dear, the cold
  rounds were not cheap. Of that row's 297 cold passes four were refused
  so, each ending the run, and eight more took their second attempt, on
  LMDB under both policies, supdb and RocksDB alike, from thirty thousand
  keys to three million, where the
  row of numbered keys on a host of another class the day before took
  none. In each refused attempt the control read as dear as the cold
  rounds (2,159 ns against 2,051; 822 against 759) where the attempts
  that passed read their controls far lower (1,431; 552). The churn is
  not what fails: on that host a get after it costs 700 to 1,260 ns where
  the same key read again costs 55 (`bench/examples/cold_curve.rs
  supdb,lmdb 3000000 256 32`, at `5488cd3c`, the machine otherwise idle).
  The host reads one last-level cache of 504 MiB for the machine, which
  the store's lines have to stay in between the read-through and the
  control's rounds and at times do not; whether other guests of the host
  take them is not shown. And a refusal ends the run, a rep's work each
  time, though by the suite's own rule a row does not answer for its
  machine. Done when a first attempt is refused beside four spinning
  loops no more often than alone, the liar still refused; what makes a
  control read as dear as its cold rounds on a quiet machine is named by
  a count taken in the pass that shows it; and a cell the machine refuses
  is a recorded absence in its row, with the run going on.
- [ ] **A snapshot's hold against the comparators.** The `snapshot-hold`
  cell reads what a snapshot held across a rewrite of the store keeps, and
  the comparators keep less: at a hundred thousand keys supdb kept 5.4
  bytes on disk and 5.0 anonymous bytes a byte stored, LMDB 1.2 and none,
  RocksDB 1.0 and none (`bench run --scale quick --top 100000 --bottom
  100000 --reps 1 --passes load,lag --arms supdb,lmdb,rocksdb-tuned --out
  DIR`, at `29bb04a0`). A reader's pin holds every state retired after
  it, whatever the reader goes on to read. Done when the cell is no worse
  than the comparators' at every rung, or `bench/DESIGN.md` states what is
  kept as the price of something.
- [ ] **A mix that made its count named cut.** At `49354915`, in
  `sh scripts/check.sh`'s `bench` group, `bench/tests/cut.rs`'s
  `a_mix_past_the_limit_is_cut_and_named_in_the_row` failed on
  `Cut { arm: "lmdb", size: 10000, rep: 1, phase: "threads-A-uniform_1t",
  ops: 10000, count: 10000, secs: 0.054111837 }`: under the test's limit
  of 50 ms an LMDB mix made all 10,000 of its operations in 54 ms, and the
  row named it cut. Alone (`cargo test --profile checked --test cut
  a_mix_past_the_limit` in `bench/`) it passed three runs of three. Done
  when a mix that made its count is never named cut, held by a test that
  hands the cut a mix finishing just past the limit.

### API and bindings

- [ ] **A store opened from C.** The library exports no C interface to a
  store: `src/wasmapi.rs` is the browser reader's, over a finished
  segment. `experiments/ffi/capi/` is a C ABI over a store, written for a
  measurement and built by no check: it opens under one arm's options,
  restated there, and it appends, commits, flushes and reads a key. Done
  when a header and a library built from this repository open a store
  under the caller's options and write, commit, read, scan and close it,
  with a handle for a second thread's reads, a group of
  `scripts/check.sh` builds and tests them, and a usage guide for C
  stands.
- [ ] **A store opened from Python.** `experiments/ffi/supdbpy.c` is a
  CPython type over the experiment's C ABI that reads a key, as bytes or
  as a view of the store's own, and writes nothing; no check builds it.
  Done when a Python package opens, writes, commits, reads and scans a
  store, a group of `scripts/check.sh` builds and tests it, and a usage
  guide for Python stands.
- [ ] **A store opened from JavaScript.** `web/` reads a finished segment
  through the wasm module, in a browser and, in its tests, under Node,
  and opens no store: nothing in JavaScript writes or commits. Done when
  a package for a JavaScript runtime outside the browser opens, writes,
  commits, reads and scans a store, a group of `scripts/check.sh` builds
  and tests it, and a usage guide for JavaScript stands.
- [ ] **`sup`, a command that opens a store.** The crate builds a library
  and no binary. `examples/crypt.rs` encrypts, decrypts and reads the
  header of a finished file from a command line, and `scripts/layout.py`
  reads every file of a store from `docs/layout.md`. No call checks every
  block of a store: a block is checked by the read that reaches it. And
  `Db::stats` counts the store's work, not its keys and bytes. Ubuntu's
  `sup` package (the Software Upgrade Protocol) installs a command of
  that name. Done when `sup`, a binary built from this repository, gets,
  puts, deletes and scans a store's keys, checkpoints it, says what it
  holds (its format, its keys, its bytes), verifies every block of it,
  and encrypts and decrypts a finished file, a group of
  `scripts/check.sh` tests it, and `README.md` shows it.
- [ ] **The browser's reader says whether it verified a file's blocks.**
  `Blob::block_checksums` has no export in the wasm module (`web/README.md`).
  Done when the module answers it and `web/` tests a file written without
  checksums.
- [ ] **Concurrent writers with conflict detection.** Transactions from
  several threads that commit or are refused on a conflict, as RocksDB's
  `TransactionDB` does, where today one writer applies every batch.
  Builds on the conditional write.
- [ ] **Reverse scans.** Every scan runs forward: from a key with a
  count (`scan`), to an end key (`scan_range`) or over a prefix
  (`scan_prefix`). Add the reverse order.
- [ ] **Range delete.** Deleting a key range without a tombstone per key.
- [ ] **Batched point reads (`MultiGet`).** Several keys in one call, and a
  workload for it, each comparator reading by its own form of the same:
  RocksDB's `MultiGet`, FASTER with many reads pending at once.
- [ ] **Column families.** Independent key spaces in one store, sharing
  its log and committed together.
- [ ] **Wide columns.** Named columns within a key's value, read and
  written apart.
- [ ] **User-defined timestamps.** A version a caller supplies, readable as
  of a timestamp.
- [ ] **TTL and compaction filters.** Values that expire, and a hook that
  drops or rewrites records as merges pass over them.
- [ ] **Tracing and replay.** Record a store's operations and replay them
  against another store or engine.
- [ ] **`Db::crash` gives back the store's memory.** The tests' crash keeps
  mappings of each store it ends, for good, and a process that crashes
  stores by the thousand runs out of them
  (`release/findings/hostile-input/harness` at `07dec03b`: `hostile leak 0 501
  crash` beside `hostile leak 0 501 close`). Done when a crash frees the
  store's anonymous memory once its threads have ended, or its doc says what
  it keeps.
- [ ] **The store's threads joined at close.** ThreadSanitizer reports the
  `go_away` thread and the upkeep thread running after a test's store is
  dropped (`tests/share.rs`, `tests/jobs_mapped.rs`;
  `release/findings/unsafe.md` at `07dec03b`, US-9); `scripts/tsan.sh` reads
  data races, so nothing fails. Done when `close` and `Drop` join both, or
  each is said detached where it is spawned.
- [ ] **What a publish ships.** `publish = false` stands until the owner
  says otherwise. A publish with no `include` ships the suite, the documents
  and the web reader with the crate; `crate-type` names `cdylib`, so every
  dependent links a native library it does not use; and `cargo audit` has
  not been run. Done before a publish: an `include` of the sources, the
  examples, the manifest, the license and the README; the wasm build in a
  crate of its own, or the `cdylib` said; `cargo audit` in a workflow.
- [ ] **An S3 key outside the plain characters.** The browser's S3 reader
  signs the path encoded and fetches it raw (`web/s3.mjs`), so a key with
  `?`, `#` or `%` does not reach its object. Done when the path fetched is
  the path signed, encoded as S3 encodes it, held by a test with such keys.
- [ ] **A library's manners in a host process.** The upkeep thread wakes
  every 10 ms for the life of a store (`MAINT_POLL`); the store trims the
  host's heap from a thread of its own (`malloc_trim`); a segment is read
  through a mapping, so a file cut short under a running store ends the
  process with `SIGBUS`, which `docs/rust.md` says and nothing answers.
  Done when an idle store's thread sleeps until it is woken, the trim is the
  caller's to turn on or is held to the store's own memory, and a file cut
  short is an error at the read that reaches it, or stays `docs/rust.md`'s
  contract with the reason it costs a read to answer.
- [ ] **A stopped store that cannot sleep.** Two shapes, found by reading
  at `98277838` and not counted, keep the segment work's loop polling for
  the life of the open once the seal queue is stopped (`Shared::wedge`):
  under `Options::adaptive_shape`, `Maint::shape_if_read` returns early
  under the stop and leaves `unshaped_wake` set, so a read after the stop
  holds `Maint::idle_now` false; and a merge that finishes under the stop
  is held at its landing (`seal_between_phases` reads `seals_stopped`), so
  `compacting` stays non-empty until the close joins it. Neither gives a
  wrong answer: only the sleep is lost. Done when a count says whether each
  shape keeps the loop awake, and a stopped store in either sleeps, each
  held by a test red without its fix.

### Tests, checks and tools

- [ ] **`supdev`, one command for the work on the tree.** `supdev`
  (`supdev/`, `cargo supdev` at the root) sets up, checks, prices a
  pairing and lists the banked cells against each comparator, each verb a
  front over one command and exiting with its exit: `setup` over
  `scripts/deps.sh`, `check` over `scripts/check.sh` and its groups,
  `measure` over `bench/scripts/pair.sh`, `cells` over the suite's `bench
  cells`. It measures no row and
  holds no change: a change is held against its base by two of the
  groups, `pair` and `quick`, which `bench/scripts/alternate.py` reads;
  sixty scripts stand under `scripts/` and `bench/scripts/`, and what a
  change is held to on its way to `main` is told in `bench/DESIGN.md`
  (the pairing gate) and again in `CONTRIBUTING.md`, both `CLAUDE.md` and
  `ci.yml`. Done when `supdev` measures a row as
  it does a pairing, and holds a change at each of three events (a
  default changed, a request opened, a merge to `main`) to one rule read
  from one place: the cells
  the change names are better, no other cell is worse, and the disk's
  bytes and the recovery's time are shown and judged by nothing. The
  events run tiers of the cells by time (under ten minutes, under thirty,
  all of them), a tier's cells chosen by what is lost, what moved lately
  and what a cell costs to run; and `README.md`, `CONTRIBUTING.md`, both
  `CLAUDE.md` and the workflows name that command and restate none of
  it.
- [ ] **A check that has run answers from its record.** A whole check
  runs once a tree (`CLAUDE.md`), and a tree is named by hand: which
  checks a change reaches, and whether a tree was checked under another
  commit's name, is read by whoever runs them, and a check is run again
  where nobody read it. One tree today takes about four hours of wall
  time (the gate, `cost`, the fuzz past the gate's ranges and `ci`). Done
  when each group of `sh scripts/check.sh` is keyed by a hash of what it
  reads (its definition, the code and the configuration, the toolchain,
  and for the fuzz its seeds), records its exit code and its numbers
  under that key where every session and `ci` read them, and exits at
  once with the recorded code where the key has run. A group's inputs are
  held to their list by a test that moves a file outside them and finds
  the key unmoved, and one inside and finds it moved. A timing group's
  rates are samples of the machine and are recorded, never answered from
  the record. A cached pass stands only on tests that do not flake: a
  test that has failed once on a tree it passed on is a defect, fixed
  before its group's record is trusted again.
- [ ] **The tools in Rust.** Under `scripts/` and `bench/scripts/` stand
  38 shell scripts and 22 Python programs, sixteen thousand lines, the
  gates against a base among them (`bench/scripts/quick-gate.sh`,
  `bench/scripts/alternate.py`). Done when `supdev` and `sup` are Rust
  and nothing under either directory is shell or Python but what installs
  the toolchain a Rust build needs (`scripts/toolchain.sh`), with the
  second reader (`scripts/layout.py`), written from `docs/layout.md`
  alone, still linking nothing of the crate.
- [ ] **The cover group's list is behind main.**
  `tests/data/unreached.txt` was last made at `9d8b2249`, before the
  merges that brought `main` the error kinds (`745f3e83`) and the `cipher`
  feature off by default (`26b7d9a6`), and no cover run read the merged
  tree. `sh scripts/check.sh cover` at `72d9559b` (main's tree with the
  count's fix), on a four-core container, is red: 225 functions with
  unreached lines their rows do not hold, 4039 lines unreached of 49445,
  in 997 functions. `cover.yml` run 49973565431 at the same commit reads
  265 functions and 4159 lines, and every one of the 225 is among them; a
  hosted `cover` run on `main` is red by that much until this is done. Of
  the 225, by `git blame` at `72d9559b` of each unreached line, against
  `9d8b2249`: 73 functions whose unreached lines are all newer, 52 mixed,
  and 100 whose lines are all older and now unreached, among them paths
  only a store under a cipher takes, which the build without `--features
  cipher` compiles and cannot open (`src/db/vault.rs`, `StoreCipher`). 182
  rows can go down, and the four `race` rows are within their counts. The
  hosted run's other 40 are 32 seams behind `feature = "testing"` and 8
  functions only tests call, in binaries whose every test passed on the
  runner; reversing the order of the binaries llvm-cov reads gives none of
  them, leaving out the counts of `durable`'s parent process, `settle`,
  `zpages` and `runlog` gives 15 of them beside 249 rows the hosted run
  does not read, and the job kept no file that says more. Done when the
  list is made again from a run of `main` with every new row a test owed
  or a kind with its reason (a raise declared in `scripts/raises.txt`);
  when the hosted-only rows are resolved by a hosted run that keeps
  `target/cover`'s run.log, objects.txt, unreached.txt and llvm-cov's
  warning count as an artifact; and when whether `scripts/cover.sh` reads
  the `cipher` build beside the plain one, a line reached if either
  reaches it, is decided by a count of what that build reaches.
- [ ] **A quick slice past four fifths of its limit.** The `quick-slice`
  jobs' limit of 250 minutes is 1.3 times the longest slice as one run
  measured it (`ci.yml`), and the same slice of the same binaries spans
  half again from one hosted runner to the next: `top-lmdb` took 137
  minutes on an Intel Xeon 6975P-C in `ci` run 48180440871 and 213 on an
  AMD EPYC 9V45 in run 48211161331, every round 5.2-5.7 minutes against
  3.4-3.5, while `top-rocksdb` read 130 on the EPYC and 151 on the Xeon, so
  the class does not order them. With a sitting a job of its own, one
  slice's two sittings land on two runners: in `ci` run 48911760141 (at
  `01d893a0`) `low-buffered` took 2.91 minutes a round in one and 1.63 in
  the other, 1.8 times, while `top-lmdb` took 6.1-6.2, and a `top-lmdb`
  sitting of about twenty rounds at run 48835100437's 7.8 minutes a round
  on a runner that much slower is near 290 minutes, past the limit. Done
  when every slice's limit is drawn from its slowest round on the hosts
  the label has served, with a fifth to spare, or the slices are cut so
  that the slowest fits.
- [ ] **A pairing's arms have one predecessor each.** A round of the quick
  gate is `bench run --reps 1`, and `run::rep_order` at rep one is the
  plan's order, so across every round of both builds an arm's ordered load
  follows the same arm's pass, and a change to what that arm leaves behind
  reads as the next arm's loss: `supdb-settle`'s load at three hundred
  thousand keys read 0.62x after a redefined `rocksdb-tuned` and 1.02x
  alone (`bench/DESIGN.md`, the pairing gate). The read withholds that one
  cell where a comparator moved; an engine arm that changes what it leaves
  the next one is not seen at all. Done when a sitting's rounds take the
  arms in orders that give each arm every predecessor (a rep offset a
  round handed to `rep_order`), priced as a definition step for every
  pairing after it.
- [ ] **A resolved loss of half a percent fails a request.** The pairing
  calls a cell worse where its interval lies wholly below one, with no
  floor: the tenth is the bar for "within" alone. `supdb-nocache`'s scans
  on two threads at three hundred thousand keys read 0.995x [0.985,
  0.999] and failed the `quick` job of `ci` run 48696080353 (at
  `26ffb003`), where all five engine arms of its slice read that cell
  0.993-1.000x in that run and the one before, each with a half-width near
  one percent: a difference of the size a rebuild's layout makes
  (`bench/CLAUDE.md`, one profile, two builds). Two builds of one source
  read so whole: the `quick` job of `ci` run 50566990350 (job
  156088037794) paired `99a8443a` against `689bf2c0`, which differ in
  rows and figures alone (`git diff --stat 689bf2c0 99a8443a -- .
  ':!docs/figures' ':!bench/runs'` is empty), and read 9 of 2,168 engine
  cells worse, 0.929x to 0.995x, the worst `supdb-heldnoframes`'s
  threads-A on one thread at thirty thousand keys, 0.929x [0.897, 0.996];
  4 control cells, of `lmdb-nosync` and `rocksdb-tuned-nosync`, read
  worse beside them, and were taken for comparators that moved between
  the builds. Done when the rule says
  what a resolved loss under the size identical code reads at is, from a
  count of what two builds of one source read, and not from a typed
  floor.
- [ ] **Four places the pairing's checks stop short.** An `ab` table's
  column is a median over its reps, so above `--reps 1` a phase that did
  no operation in a minority of reps is not seen by the pairing's refusal
  (`alternate.py`, `nothing_measured`; a pairing's process runs one rep by
  default, and the pair gate could refuse more). `pair-gate.sh
  --self-test` holds `clear_of` and `base_tree` to firing and not that
  `build_base` builds through them. `scripts/check.sh pair` refuses a base
  that is the head only after its red input has run. And `read_placed`,
  `read_layers` and `read_lone` take the table's word whether or not a
  table will ask for it, as `read_sources` did (a cost alone). Done when
  each is held by a test that fails without it.
- [ ] **The bounded hosted row's gate step answers with its pipe.**
  `ooc-hosted.yml` runs `bench gate ... | tee runs-ci/gate.txt` under
  `set -eu`, so the step's exit is `tee`'s: a row worse than its window, a
  killed pass and a row not judged (3) all leave the step green. Done when
  the gate's output goes to the file and the summary and the step's exit
  is the gate's, with 3 taken as the report it is and 1 and 2 failing.
- [ ] **The syncs an open issues, failed in turn.** `tests/everysync.rs`
  counts and fails every sync of a store it creates; the syncs an open of a
  store that stands issues are outside its count: the log it read back and
  the directory that names it (`Wal::sync_replayed`), a recovery's own, the
  sweep's, and the first spare run file's, which one test of its own fails
  (`a_reopened_stores_failed_sync_for_its_spare_run_is_kept`). Done when the
  enumeration opens a store its workload left, closed and cut, counts the
  open's syncs with nothing failed, and fails each in turn: the open
  answers it, or the store opened keeps it, and the directory reopens to
  what the first store's calls returned.
- [ ] **The owed slot after a kept failure, held by a test.** A slot a drain
  wrote and left unsynced is synced after a failure is kept, at the drain's
  answer, a settle's and the close, and the logs it covers are retired
  behind it (`Maint::sync_owed_slot`; `docs/design.md`, "Crashes"). No test
  builds that state. Done when one holds a slot owed (`Db::hold_owed_slot`),
  keeps a failure of another seal's, and reads the
  slot synced, its logs retired and the store reopened whole, with the
  slot's own failed sync beside it retiring nothing.
- [ ] **The wait for forced forms under a kept failure.** `Db::zpages_settle`
  answers `Ok` under any form option but `ZPages::Always`, a failure kept
  or not, where under `Always` it answers the kept failure as the settle
  inside it does. Done when it answers one whatever the option, or is said
  not to be among the calls that do.
- [ ] **A creation's steps that are not syncs failed by a test.** A
  creation refused at any step after its lock puts back what it made
  (`put_back`), and `tests/power.rs` fails each of its syncs in turn. Its
  other steps -- the names it makes and the rename of its first slot, and
  after the store is made the cache's check and the upkeep thread's start
  -- are put back by the same code, but nothing fails them: the power-cut
  layer (`tests/cutfs`) fails syncs alone. Done when the layer fails a name
  change by a rule as it fails a sync, and the test fails every step of a
  creation, those after the store is made included.
- [ ] **The ARM Linux runners' class names no CPU.** The suite reads the
  CPU model from `model name` in `/proc/cpuinfo`, which Linux on ARM does
  not print, so every ARM Linux row reads `unknown` and two machines share
  one class: the row `bank-row` run 47198850542 took read an L2 of 3 MiB,
  an L3 of 96 MiB and an NVMe device where the class's twelve rows read 1
  MiB, 128 MiB and a rotational disk, and every floor 1.15-3.3x theirs. It
  was left out. Done when an ARM Linux row's class names its CPU (the
  implementer and part `/proc/cpuinfo` does print), the rows already
  banked keep the class they have, and a test holds both.
- [ ] **What a duet cannot time.** `perf` runs both builds on one CPU
  (`bench/DESIGN.md`, *The duet*), so nothing stops a merge that slows
  threads that contend across cores, a cold read, readers beside a writer,
  or a wait on the device; the rows `main` takes report the first three and
  fail nothing. Done when each has a check that has caught a planted
  slowdown and passes on code that did not move. A count of instructions an
  update would hold a durable update's CPU, which its rate is too noisy to.
- [ ] **The scales are named for their size.** `bench run --scale quick`
  takes most of an hour, and `full` is also a length of `perf`. Done when
  the two are `small` and `large`, and the tools read the rows and figures
  saved under the old names.
- [ ] **The crash seam's threads with no hold.** A piece merge, the
  builder ahead, the sampler and a form file's warm have no hold to put
  them in flight at a crash, and the wake of the threads that park between
  turns survives its mutant. Done when each mutant fails.
- [ ] **Two states of the settle no test builds.** A frozen batch cut by a
  budget, and the cache's bind at the fill's check. Beside them, no test
  fails a `State::keeps_short` that reads the position before the kept list:
  in the seam that holds a freeze beside a look (`Db::look_inside_a_freeze`)
  the look trims before the publish, where the order makes no difference.
  Done when a test builds each and its mutant fails, or the path is shown
  unreachable and removed.
- [ ] **The hosted gates green on main.** Two hosted failures have a
  mechanism forced and fixed here and a hosted cause not named:
  `a_build_ahead_bought_while_in_flight_is_trusted_at_once_where_its_read_back_read_the_device`
  (ARM, the `onefile` group: a build left without its word, both known ways
  for `zfile::reads_device` to be wrong fixed since) and
  `builds_ahead_under_a_cipher_seal_their_form_files_and_keep_them_cold` (a
  drop that took nothing). The first prints the counts that tell its causes
  apart (`drops_again`, `drops_short`). At #35's head the ARM leg had failed
  a `tests/durable.rs` case not reached. The door's libc test fails a
  vendored or offline registry. On macOS the bare room-order litmus
  (`db::room_order::a_reading_and_an_ask_without_the_fences_can_miss_each_other`),
  which fails when the processors never show the pair's outcome, failed
  once in the `onefile` group at `46f480b7` (20,000,000 rounds, 0 missed),
  where the same job's `test` group read 12 missed in 3,000,000 and
  `stride` 20 in 1,000,000; the job passed when run again. Done when every
  job of `ci.yml` passes at main's head, the litmus with a number of rounds
  under which its outcome not showing is measured rare; a failure of any
  of these tests before then is read by its counts.
- [ ] **The count's verdict by function.** `sh scripts/cost.sh` exits red by
  function, so a function the other build inlines reads as a gain beside the
  caller that lost more; loop-head padding counts as instructions
  (`work_probe::main`, `compact_run` red with no hot instruction changed); a
  monomorph over a renamed type reads as two functions; and the block form's
  open path stands over upstream from an unchanged source. Done when
  `scripts/cost-diff.py` holds declared groups of functions to their net
  against one named base, sums leave padding out, each with a red input, and
  a tree that pays nothing reads green.
- [ ] **A count that moves with its source unchanged.** In `land`,
  `Reader::patch_block` reads one instruction a call over 283d193e's
  (+12,465 in 12,5xx calls) with its source and the source of every
  function it calls or inlines the base's byte for byte: the same 67 call
  targets with the same counts in both binaries, 3,625 instructions against
  3,631, `self` spilled at entry and the block that marks the table dirty
  placed ahead. While the read paths' error sites stood on `vault::context`
  the same run charged `Reader::raw_scan` two a call and `patch_block`
  nothing; with them at the base's text it is `patch_block`'s. Cleared: the
  field `Shared` lost (`maint_gone`) put back, and `merge_due` under one
  name or two. It stood at f445f15, before the fixes after it. Held to a
  bound in `scripts/cost-hot.txt`; the hunk is not named. Done when a
  bisect by hunk of the branch's diff against 283d193e, hand-built since
  its halves do not compile apart, names the hunk, before the final count
  against main is read.
- [ ] **A library function's count that moves with its placement.** Under
  `read_z`'s toggle `__memcmp_avx2_movbe` takes its longer path when either
  pointer's page offset, OR-ed with the other's, passes `0xfe0`, so the
  process's environment moves its count. At `51cbf0b17` the probe binary
  `sh scripts/cost.sh 80ca119 read_z` builds, run by hand under the
  script's toggle, read 7,307,907 with four environment variables and
  8,195,270 with a fifth of 2,088 bytes, 564,117 calls in each from the
  same callers. That is +4.44 an op against the 2.0 an op and 5% that
  `scripts/cost-diff.py` allows a library function (`LIB_SLACK`, `LIB_REL`).
  One whole `cost` of `51cbf0b17` against `80ca119` read red by this line
  alone; `read_z` of the same pair counted on another machine read
  green. The same source reads both shapes on either side: `read_z`'s
  toggle total, base to head, was 827,738,115 to 827,154,922 for
  0218c18f against its merge-base with main, 4e65e9f7 (`sh scripts/check.sh
  cost`); 827,151,407 to 827,154,439 for 0218c18f against 20e03ad1
  (`COST_BASE=20e03ad1 sh scripts/check.sh cost`); 827,152,337 to
  827,770,085, red by this line at +3.011 an op, for 8e864f77 against
  c7c85406, whose library sources are 0218c18f's and 20e03ad1's
  (`COST_BASE=c7c85406 sh scripts/check.sh cost`); and for that pair
  again 827,722,109 to 827,102,413 and 827,722,109 to 827,722,124 (`sh
  scripts/cost.sh c7c85406 read_z`, twice). Done when placement cannot move a
  library function's verdict under a toggle, either because it is read
  from its calls and the lengths it is handed or because the script counts
  both sides at a placement it fixes. The guard is a red input: one binary
  counted against itself under two environments reads green, and a compare
  the engine really added reads red.
- [ ] **What no second reader has read.** The last repair of several units
  of the encryption work was read only by whoever launched it: the wall, the
  door, the count, the lists' check, the count against the other line, the
  seal's rebuild, the `cross-arm` group's repair and five durability pricing
  units; `a39aaaa5` had one reader. Done when `git diff 99d44af 09cadec --
  src tests/source.rs scripts` has had a review by someone who did not write
  it.
- [ ] **The read-only parsers fuzzed behind a valid checksum.** `Blob`,
  `SparseBlob` and the wasm ABI parse objects fetched from elsewhere, and a
  CRC stops an accident, not an author. The key section is forged under
  recomputed rows (`tests/forged.rs`), every reader held to no panic and no
  endless read. Still to forge under their own checksums: the block table, a
  block's chunks and the superblock's two slots; and the wasm ABI is not
  driven at all. The harness that changes a store's and a segment's bytes
  (`release/findings/hostile-input/harness` at `07dec03b`) built no store that
  kept a form file, so none was changed, and its runs under AddressSanitizer
  were shorter than its plain ones. Done when each is, with a known-red run
  for each, a form file among the files changed, and the long ranges run
  under AddressSanitizer.
- [ ] **Miri in a gate.** Miri found the memtable's index freed under a live
  borrow, fixed since, and runs in no gate. Every `flatindex` test and
  `blob::tests::a_segment_reads_wherever_its_bytes_lie` read ok under it, one
  process a test with `-Zmiri-disable-isolation`, four of them over smaller
  cases under `cfg(miri)`. The tests of `db::zlz4`, `reserve`, `db::radix`,
  `db::lockfree`, `db::put_index` and `crypt` that ran out of their ten
  minutes were not run again, and two tests of the put index have no verdict
  (`release/findings/unsafe/miri.sh` and `release/findings/unsafe.md` at
  `07dec03b`). Done when a group of `scripts/check.sh` outside the default set
  runs the lib's tests under Miri and is green.
- [ ] **Formal checks beyond the loom models.** The loom group models the
  pin and epoch rule for freeing a replaced state, the writer and the
  segment work publishing one `State` by compare-and-swap, the retire
  lists' sweeps and a stripe's hold, each with a red input that breaks it
  (`scripts/loom.sh`). The upkeep word's hand-over has no model yet: it
  would get one, with a red input that removes the ordering it rests on.
  The readers' decoders and the checks behind each checksum could get Kani
  harnesses. They would prove, for every input up to a bound, that a decode
  never panics or reads out of range, and that a flipped byte is an error,
  never an answer. The order that commit, seal and manifest take could get a
  small model of the files and the kernel's crash states. Checked
  exhaustively, it would show that no open takes as durable anything a sync
  did not cover. The order of these items is the order of their cost.
- [ ] **The workflows' leftovers.** There is no `dependabot.yml`. A fork's
  pull request saves caches `pr-caches.yml` cannot delete. `.localmostrc`
  lets a job on the owner's runner write all of `~/.cargo`; narrowing it to
  `registry` and `git` refuses cargo's own cache files, and has to be tried
  on the runner (`release/findings/supply-chain.md` at `07dec03b`: SC4, SC8).
  Done when each is changed, or accepted in the file it
  concerns.
- [ ] **A budget for the wasm module's size.** `web/build.sh` prints the
  module's size and holds it to nothing. Done when the build fails past a
  declared size.
- [ ] **Seams and steps of #49's that nothing holds.** A merge's test hold
  (`merge_sync_hold`) waits by a sleep loop of its own, outside
  `Life::held_while`, so a crash while a merge waits there is not known to
  `Db::crash`. The open's slot write for the clean word is outside the
  tear seam (`Options::tear_open_slot_write`), though it can be the open's
  first. `Seg::for_each_key` answers `Ok` at the first rank that does not
  resolve, and the merge with `cursor_merge` off then writes without the
  keys after it. `RetireList`'s doc says nothing is left behind where a
  sweep that finds the list in a census's hands leaves an item to the next;
  `close_run`'s branch for a run watched late makes it an ordinary loose
  run against its comment. No test fails: a promotion's own directory
  fsync, a full shared table's seal behind a stopped queue
  (`write_shared_own_if`), a second failure of the publish at a merge's
  start, a merge's own fsync of its outputs' names. Done when each seam
  goes through the common one, each comment says what the code does, and
  each step has a test that fails it.
- [ ] **Wave 1's lines no test reaches.** The code and tests merged after
  `tests/data/unreached.txt` was measured left 163 functions with lines no
  test reaches beyond their rows (a whole cover run of ddf5f02d), listed as
  measured, most of kind `untested`: `Maint::plan_once`, `Db::create` and
  `Db::open`'s refusals, `Blob::check_as_read`'s lazy key checks among
  them. Done when each is reached by a test or given the kind its lines
  are, with its reason, and the list stands at what the tests reach.
- [ ] **A cover job every change runs.** The cover group runs by hand
  (`.github/workflows/cover.yml`), since three whole runs of it on one
  tree do not agree: eighteen functions differ between them within their
  rows -- `Reader::abandon_by_writer`, `ZFile::seek`,
  `ZCursor::walk_inner`, `Reader::part_seek_z`,
  `Reader::memory_census_with`, `Maint::idle_now`, `Maint::fall_asleep`,
  `Reader::cache_seek_exact`, `Reader::cache_cut`,
  `Reader::publish_snapshot`, `Seg::may_reach`, `SeqTo::load`,
  `SnapArena::reserve`, `OrdIndex::top_late`, `Encrypted::keep_with` and
  the race rows `Db::seal_live`, `Maint::second_look_due` and
  `Reader::settle_each` -- and `Snapshot::peek`'s row stands for an
  inlining the instrumented build decides. Done when three whole runs on
  an unchanged tree agree on every row and the group is back in
  `ci.yml`.
- [ ] **The cost probes' shape before `testing`.** `scripts/cost.sh` builds
  the head's probes (`bench/examples/*_probe.rs` and the others that read
  `supdb_testing`) with `--cfg supdb_testing` and the base's without it:
  the cfg chooses how a probe pins its options. A base that has the
  `testing` feature as well is refused ("both sides have the `testing`
  feature"). So once the cost base moves past the commit that made
  `testing` a feature, nothing can be counted until that branch is gone.
  Done when the probes' `cfg(not(supdb_testing))` branches,
  `bench/build.rs`'s cfg and cost.sh's shape choice are taken out in one
  commit, and `sh scripts/check.sh cost` counts green against a base that
  has the feature.
- [ ] **A cost bound written once a function.** `scripts/cost-hot.txt`
  holds 42 (probe, function) keys on more than one `~` line, each written
  when a later change raised the bound again. `scripts/cost-diff.py` holds a
  function to the largest of its bounds, so the smaller lines and the
  reasons above them say nothing a count is held to. Done when each key is
  on one line, its reasons joined above it, and `cost-diff.py` refuses a
  key named twice, with a red input of its own.
- [ ] **The install's retry stops at a source it does not need.**
  `scripts/apt.sh`'s retry runs one `apt-get update`. A 403 from a
  third-party source the install never reads (packages.microsoft.com on
  the hosted runners) fails that update, and the job with it, twice in
  one day of hosted runs. Done when the retry updates only the sources the
  install reads (or drops the others first), and a red input holds it: a
  source that answers 403.
- [ ] **A snapshot set by its isolation whose held states did not grow.**
  `setting_snapshot_isolation_holds_the_store_as_snapshot_does`
  (`tests/db.rs`) failed once in hosted CI, in job 156179386965 (the macOS
  `test` job) at `c7a787d9`, in the third of that job's three passes of
  the binary, at its assert that `db.retired_states() > before`: "the
  state the snapshot holds was freed: no pin held it". It did not fail
  alone here on Linux (0 of 200). `retired_states` is the length of one
  list, and the segment work's sweep can free the states retired before
  the snapshot's pin between the two reads while the pin holds the ones
  retired after it, so the count need not grow with the pin doing its
  work. Done when the phase is chosen (a sweep held between the count
  before and the count after), and either the test reads a quantity no
  other thread moves, or the engine is shown to free a state a pin
  holds.
- [ ] **Engine cells that move with a binary of one engine source.** With
  one suite at both commits and each engine cell held to the lean of the
  comparators in its pass (`alternate.py read --suites same`), the tables
  of nine hosted pairings of changes that put nothing on a scan's path
  still read 97 of their 191 worse engine cells beyond every comparator of
  their slice, at 0.938x to 0.996x: 27 of 31 at `4e3907cf` against
  `b32fbb3c` (run 50677604973), scans and the lag sweep, where its second
  sitting, `f5a0cb93` against `7ba330bb` (run 50698999131), read two
  cells worse and the lean held both; 20 at `9727c985` (run 50607758747),
  threaded scans at a hundred thousand keys among them at 0.938x to
  0.954x; 20 at `8e864f77` (run 50601595819), scans, E and the lag sweep;
  13 at `c7a787d9` (run 50614905598) and 13 at `9727c985`'s second sitting
  (run 50634741154); 3 at `49354915` (run 50663268810); one at `f23802e3`
  (run 50611546921). Such a request reads red on a cell its change does
  not reach. The quick gate's red input pairs two such builds, the head's
  and the liar told to report as measured, and at `91b90240` (run
  50830715296) read 2 of their 59 engine cells worse, `multi reads_per_s`
  at 0.976x and `scan-mixed entries_per_s_3t` at 0.982x at ten thousand
  keys; that part is a report until this entry is done, its worse cells
  printed and failing nothing, and a read of it that did not run failing
  as ever (`quick-gate.sh red`). Done when the cell's move is named by a count taken in both
  binaries (the scan's instructions by function, its first-touch pages,
  the layout of what it reads), and either the engine holds it still
  across an unrelated change, or the read holds the cell to a control
  that differs from the default arm in the one thing the move is, with a
  red input that still fails a scan made slower by hand, and the red
  input's moved-suite part fails again on a cell worse.
- [ ] **band_depth.py at the gate's depth.** `bench/scripts/band_depth.py`
  replays `bench gate` over the banked rows with each row held to only its
  last N rows of its class, N=3,5,10 by default. By depth, it counts the
  rows whose comparators read below their band, whose floors were out of
  band, and whose engine cells were worse. Under the gate as it stands, a
  class short of a full window of ten is "not judged" (exit 3,
  `MIN_HISTORY = WINDOW`), so every depth below ten reads nothing. The
  counts EVIDENCE.md cites (20, 9 and 7 rows of 46, comparators below their
  last 3, 5 and 10) hold only at `0a502e0`. Done when the script replays
  the depth it is asked for through a gate that reads a short band as a
  report (a flag on `bench gate`, or the script holding the window
  itself), its self-test feeds it the gate's present answers, and its
  counts at the default depths are printed beside EVIDENCE.md's at the
  commit that prints them.
- [ ] **An install ends where a refresh fails on a source it does not
  use.** `scripts/apt.sh` tries an install with the lists the host has
  and fetches them afresh where that fails; where `apt-get update` ends
  non-zero it stops, and the update ends non-zero when any source
  refuses, one the packages do not come from included. In `ci` run
  49818968650 a runner's lists named a `uuid-dev` the archive no longer
  served, the refresh fetched Ubuntu's lists and was refused by
  `packages.microsoft.com` (403), and `quick-row (ubuntu-24.04)` ended at
  its set-up. Done when the second install is tried after a refresh that
  fetched the lists of the sources its packages come from, and the
  script's line names the source that refused.
- [ ] **The piece wait's test never stands in a store of two partitions.**
  `the_writer_waits_on_the_merges_once_the_pieces_cost_more_than_a_tables_share`
  runs in one partition, where a merge is in flight four pieces before
  the top is nothing. In two or more a seal leaves a piece in each, the
  landing that makes a merge due is the one that takes the top to
  nothing, and the writer waits through the plan that landing is owed
  into the merge it starts: the shape the test once deadlocked in, with
  its own thread the one to let the merge go. The thread that lets it go
  now waits for a merge at its hold (`Reader::merge_waits_at_landing`)
  before it counts the writer's parks, and no test holds that condition:
  in one partition the merge is at the hold before the pieces pass the
  allowance, so the test cannot tell the condition from none. Held once
  by hand, the test's body in partitions of eight megabytes with every
  fsync slowed 30 ms. Done when the test runs a second store in
  partitions small enough to split inside its five cycles, with what it
  asserts of the pieces standing said per partition.

### Code and its documentation

- [ ] **The stride readers' borrow held by its type.** Under a cipher the
  stride form's readers index a borrow that spans the store cache's whole
  range, among pages other threads fill, so it is sound because each page is
  asked for before it is read (`MmapBytes::lend_asked_map`'s safety note),
  not because of the borrow's type. Done when the readers are generic over a
  source that hands each range, as `flatindex`'s are over `Sect`, with the
  plain store's eight readers counted beside it.
- [ ] **Small things left where they were found.** `key_eq`'s arm under
  sixteen bytes compares two empty slices by a call of no bytes.
  `compact_run` reads `record_offset(0)` of every input of every merge,
  through the cache under a cipher, and drops it. Three tests in
  `tests/blob.rs` hand closures straight to `Blob::scan_at`.
  `zfile::ask_file`'s allowance covers any barred call added to it. The
  ordered index skips its checksum over any source that lends by the piece
  without asking `Bytes::authenticated`. The store's cache counts no advice
  (`Paging::willneed`, `forget`). Three red inputs outside the tree run
  nowhere. Done when each is fixed or run.
- [ ] **Unsafe code's contracts in types and checks.** Four lows of the
  unsafe pass (`release/findings/unsafe.md` at `07dec03b`: US-4, US-5, US-7,
  US-8). `prefetch_lines` forms addresses outside its allocation with `add`.
  `MmapBytes::open` is safe and public, and a file truncated or rewritten
  under it is a fault, or bytes changing under a slice. `RetiredForm`,
  `RetiredSnap`, `RetiredZ`, `Op` and `WriterOp` own raw pointers and are
  built in safe code. Nine invariants are held by `debug_assert!` alone.
  Done when the first wraps, the second's contract is in its doc or its
  signature, the third are made by an `unsafe fn` or from a `Box`, and each
  of the fourth is an `assert!` off the hot path or says that the checked
  profile holds it.
- [ ] **Structures nothing fills, and a field nothing reads.** Phase 1 took
  out the paths that filled `Seg.ranks` and `BlockTable.dense`, and their
  readers stand: a settle still prefetches a line of `dense` for a block
  ahead and takes from it at each block. `SegmentWriter::last_value` is set
  at six sites and read at none. Done when each is out and the count reads
  level or under.
- [ ] **`SegmentOptions::compact_records`, in or out.** With it off a writer
  keeps full records in a segment of the same format, and only the tests of
  segments full throughout hold the reader of a full record that would have
  been compact. Done when the option is out, or a test reads a segment that
  holds both.