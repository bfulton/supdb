# Supdb roadmap

Open work, one item each: what it is, when it is done, and the design note
where there is one. Figures name the row they are read from. High priority
is a wrong answer, an API or format that is harder to change later, a
number not yet fair to publish, an arm the bound kills, or a cell more than
a tenth behind its comparator or behind a shape the engine already reaches.

## High priority

- [ ] **A form builder under a cipher out of the foreground's cores.** The
  first work after the first tag (the owner, 2026-11-29), which ships the
  builder as it is here. Under a cipher the form builder runs in the normal
  scheduling class: it holds the cache from its first read to its last, and a
  thread of the idle class, which runs only when nothing else wants its core,
  held the evictor while the cache filled to several times its budget. A hold
  scoped to the builder's files did not cure it: whatever state the starved
  builder shares with the evictor waits on it in turn, a chunk it left
  mid-fill first. Beside the builds, `supdb-cipher`'s scan after the
  ten-percent burst, ycsb-D and ycsb-E lean slower for it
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
- [ ] **A settled layout on record.** `README.md` says the layout is not
  settled, and nothing yet holds a later release to this one's stores.
  `tests/data` has no store: the upgrade path is tested on files this tree
  writes with a marker rewritten, and a layout changed with no magic moved
  passes every test. Spare fields are not checked on read, so none can be
  given a meaning without a magic moved. An open upgrades an older store in
  place, for good, and says nothing. `STORE_FORMAT_OLDEST` is 1, a promise of
  versions no release wrote and no fixture holds. The one-file layout's
  version, 3, is on the line a plain store's next version would take, and
  its head's version word is read by no open
  (`release/findings/format.md` at `07dec03b`: F2, F4, F8, F11, F12). Done,
  with the store in one file, when a clean store and a crashed one of the
  settled version are checked in and read by a test and by `web/`; today's
  writer is held to a checked-in segment byte for byte; each spare field is
  checked zero or has a written rule; the oldest version promised is one a
  fixture holds; and `README.md` says what an open does to an older store.
- [ ] **`flatindex`'s in-place variants out of the public API.** `plan`,
  `plan_inline`, `encode` and `encode_inline` are public and take
  `insert_slack` and `record_slack`, the knobs of a store updated in place,
  which no engine path writes and the readers still parse
  (`release/findings/format.md` at `07dec03b`, F6). Done when the knobs are
  the crate's own and a reader may refuse a section that carries them.
- [ ] **The forms stood down through point operations.** Under the held log
  the point mixes on one thread trail FASTER (A, B, F and the scrambled
  mixes, in the quick row at `33bc663`), because the scans' forms are kept
  current beside every commit. Stand them down while the workload is point
  operations and bring them back when scans come. Done when A, B and F read
  level with `supdb-heldinplace` in both orders at a hundred and three
  hundred thousand keys, with E and the scan passes no slower. Design:
  `docs/engine.md`, "The point mixes on one thread, by what is taken away".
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
  the forms down onto the shared table. Design: `docs/engine.md`, "Past
  FASTER: what an operation costs".
- [ ] **The held log's small bursts.** The one-percent burst at ten
  thousand keys reads 0.85x of FASTER and the full rewrite at a hundred
  thousand 0.96x in the quick row at `33bc663`. Done when both read level
  or ahead in both orders.
- [ ] **The held log's shuffled load reads two shapes.** At three million
  keys under `supdb-heldnoframes` the shuffled load ends in 1.1 to 1.3 s or
  in 2.4 to 3.0 s, at `80ca119` and at `31a8362` alike, ten loads of
  thirty-six the short one in each: the commits take 0.53 to 0.65 s in both
  shapes, and the closing `sync` waits a quarter to two fifths of a second
  or one and a half to two, with under fifty milliseconds of the writer's
  own CPU (`bench/scripts/pair.sh SUPDB_LOAD_PHASES=1 supdb-heldnoframes
  supdb-heldnoframes 3000000 --passes load --reps 8`, its `loadphases`
  lines). The ordered load beside it ends in 0.58 to 0.85 s in every one.
  Done when what the closing `sync` waits for is counted beside the shapes,
  and the load ends in the short shape or the wait is shown to be work the
  sync owes.
- [ ] **The buffered arm against LMDB without sync.** The quick row at
  `33bc663` reads its scan pass at 0.93x to 0.96x, its scrambled E at
  0.89x and the pass after a full rewrite at 0.88x at three hundred
  thousand keys. Done when each is paired in the row's order and won or
  decomposed.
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
  roster. Design: `docs/engine.md`, "Out of core: the second form".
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
  `docs/engine.md`, "Out of core: keys that are no run of numbers".
- [ ] **The crossing off the landings' thread.** The crossing's asks run
  on the thread every landing goes through, beside the first reads. Done
  when they run off it and the read pass after the load reads one shape.
- [ ] **The memos of decoded groups in slabs.** `zpages_memo_slab`
  returns the memos' memory and is off, since the hot-raw policy's room is
  drawn from memory the slab moves. Done when the room is drawn from
  something else and the slab is priced again at both ten-million bounds.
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
- [ ] **Keys and working buffers out of swap and core files.** A store
  under a cipher wipes its keys and what it unwraps them through, and asks
  that its cache be left out of a core file (`MADV_DONTDUMP`, in `pager`
  and over a finished file's kept plaintext in `crypt`); no key's memory is
  asked out of one. Left: the pages that hold keys left out of a core file
  and locked so the kernel never writes them to swap; each key
  made where it stays, so no copy of it is left behind a move; the buffers
  that hold plaintext for a while (a merge's stream, the log as it is
  replayed, a writer's view of a file not yet sealed) wiped where they are
  given up and left out of a core file; and the cipher's contract saying
  that a cipher wipes its own key. The cache itself can reach swap, which
  is the machine's to encrypt or turn off; a setting that locks it is open.
  None of it is on a read or a write. With the cipher the crate supplies,
  below. Done when a core file and the swap of a store that ran hold no
  key, by a test that looks.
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
  cipher keeps no reader of an earlier layout (`README.md`), so the way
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
- [ ] **A log under a cipher bound to its history.** A log file put back
  from a history the store left after a cut (the copy taken before the
  cut, the store run on from it) replays where no later file holds the
  sequences it holds, the newest file for one: its records are under its
  own key, and the open splices the two histories into a state it never
  held. Where a later file overlaps it, the open refuses already. Wanted: each log file bound to what comes before it (its
  first sequence and a value from the file before it in its key's wrap, or
  an epoch an open draws and the sealed slot carries). Done when the case
  is refused in a store test, every crash window of a rotation still opens,
  and the README's sentence on it goes.
- [ ] **Nonces under a cipher, over a store's life and across copies of a
  process the process cannot see.** A store's key never changes, and each
  open draws eight random bytes as its nonces' prefix: two opens share one by
  chance, one chance in 2^32 by about ninety-two thousand opens, and a
  finished file's key over as many objects has the same count by the hash of
  each object's id. A fork draws a fresh prefix; a virtual machine's snapshot
  resumed twice, or a process restored from a checkpoint, goes on from one
  count in both copies. Wanted: a key of each open's own, derived by a vetted
  crate's hash (as the envelope's commitment is, above) from the store's key
  and a wide random value kept beside what it seals, so that a nonce has only
  to be unique within one open, which its count makes it. That answers the
  opens and not the copies, which hold one open's key and one count between
  them. For those (the owner, 2026-11-29), what costs a write nothing: a
  generation the platform gives, such as vmgenid, at which the store draws
  its prefix again as it does after a fork. A cipher that a nonce used twice
  does not break (AES-GCM-SIV, which `aws-lc-rs` has) seals in two passes: it
  is for what no commit and no read waits on, a key's wrap and a manifest's
  slot, and for a log's records or a file's chunks only where the suite's
  cells under a cipher read it level with the comparators' in two sittings.
  Open, for review: the derivation and what is kept beside it, and what a
  platform with no such generation is told. Done when neither two opens nor
  two such copies can share a nonce to any harm, a test resumes one state
  twice, and no cell under a cipher reads slower for it.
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

- [ ] **RocksDB's durable cells on macOS with the drive flushed.** The
  macOS rows banked before RocksDB was built with its own build's macros
  (`quick/20261203T023728Z-d01d0aa`, `quick/20261203T061025Z-8047cc6`) hold
  `rocksdb-tuned`'s commits synced with `fsync`, which leaves them in the
  drive's cache, beside an engine and an LMDB that flush it: its durable
  load, A and F read at 0.39x to 0.73x of its unsynced arm where LMDB's
  read 0.06x to 0.31x of its own and the engine's 0.04x to 0.38x. Done when
  a hosted macOS row taken after the change is banked with RocksDB's
  durable-to-unsynced ratios in line with the other two engines'.
- [ ] **Hashes under keys chosen against them.** No hash in the store is
  keyed. A segment's index hashes a key by FNV-1a, takes a slot from the
  hash's low bits and walks a run of taken slots with no bound
  (`flatindex`): keys chosen to share those bits lay one run, which the
  flush that builds the index and every read of one of them walks whole.
  The live table hashes a sixteen-byte key by a fold of its two words
  against two constants (`fold_hash16`), so every key whose first word is
  the first constant has one hash, and any other key by a finish of the
  same FNV word (`mem_hash_of`), so a slot is anyone's to compute. A seed
  in a segment is a field of the file, decided before the layout is
  settled ("A settled layout on record", above). A seed in the live table
  alone is not free either: the fold is a multiplicative hash of a key's
  second word among keys that share their first, so its spread over a run
  of numbers, the suite's keys, follows the multiplier, and a drawn one
  makes the suite's cells a property of the draw; and `cost` holds two
  builds to one walk of the index, which a drawn seed does not give it.
  Done when a segment carries a seed drawn where the file is written and
  the live table one drawn for the process, a reader of the layout before
  it refuses the file by its magic, a test builds the keys that collide
  today and holds a load, a flush and a read of them to the counts random
  keys take, the walk past a key's own slot over numbered keys is counted
  over many draws and its worst is no longer than today's, and no cell of
  the suite reads slower in two sittings.
- [ ] **The bounded figure across what it turns on.** Under the bound the
  default arm reads the compact form, a compressed second copy of each
  partition which the bound nearly holds at the suite's values, half of
  each a repeated phrase (`Plan::compress`), where the bound holds neither
  the raw form nor LMDB's file; the raw form alone reads below LMDB there,
  and the copy is paid for on disk (`bench/runs/ooc/`: the point reads,
  their major faults per read and the load's bytes on disk per byte stored,
  under `supdb`, `supdb-nozpages` and `lmdb-nordahead`). The rows are of
  one ratio of store to bound and one compressibility, so the lead they
  show is of a copy that fits beside a file that does not. Done when the
  bounded roster is banked at stores of two, five and ten times the bound
  and at values that do not compress, and `README.md`'s bounded figure is
  drawn from that set.
- [ ] **RocksDB read as a tree of levels.** Its tuned arms flush once two
  128 MB write buffers have filled and compact at eight level-0 files, so
  every `quick` cell reads its memtable and the `full` top rung one file
  beside a memtable, and no banked row is known to have compacted
  (`bench/DESIGN.md`, "What the suite's shape reaches in each engine"),
  while supdb is read drained into the shape it reads best. Beside it,
  LMDB's ordered load is made without `MDB_APPEND`, and under a bound
  RocksDB's block cache is 256 MB whatever the bound, where supdb sizes
  itself from the group. Done when a banked row's RocksDB store has
  compacted before its reads, by buffers sized to the rung or by an arm
  that compacts, an LMDB arm loads in order with `MDB_APPEND`, RocksDB's
  cache under a bound is sized from the bound, and the figures are of those
  cells.
- [ ] **Rows the defaults were not chosen on.** A default lands where the
  suite reads it better (`CLAUDE.md`), and every row's keys hold one
  100-byte value each, inline, most rows' keys an exact run of numbers at
  one width: the stride form, the 16-byte paths of `key_hash` and
  `fold_hash16` and `Options::inline_bytes` are shaped to that, and no row
  reads a key of several values, a value past `inline_bytes` or a value
  block (`bench/DESIGN.md`, the same section), which is what the store is
  named for. Done when the roster carries a workload of keys with several
  values, a rung of 1 KB values, and the rows of ids ("Keys that are no run
  of numbers", below) beside every figure of numbered keys, and one
  workload is kept out of every default's pairing and read only at a
  release.
- [ ] **The first mixes called what they are.** `ycsb-A..F` draw their keys
  from a Zipfian over the key space itself, whose hot keys lie together, D
  uniformly, and scan a fixed length; `ycsbs-A..F` is the family with
  YCSB's distributions (`bench/src/run.rs`, `YCSB` and `YCSBS`). The rows
  keep their names. Done when the figures' titles and `bench/DESIGN.md`
  call only the second family YCSB's, as `README.md` does.
- [ ] **An interval that is one, and a gate that sees a tenth.** A cell's
  interval is a bootstrap of the median of three, five or seven samples,
  which is the samples' range (`bench/src/lib.rs` says so), and `bench
  gate` fails a quantity only where it is worse than every row of its
  window with no overlap. Done when a cell's interval is of enough
  alternated samples to exclude a tenth, by the rule `CLAUDE.md` holds a
  pairing to, and the gate is held to failing a row made a tenth slower by
  hand and to passing its own history.
- [ ] **Latency past one quantity.** A row carries a one-thread read's p99
  and no other tail: none of a commit's, of a read beside a seal or a
  merge, or of several writers'. Done when the rows carry the tails of a
  commit and of a read while the segment work runs, drawn as figures, with
  the comparators' beside them.
- [ ] **The tests' seams behind a feature.** `Options` and `Db` carry the
  tests' seams as public items hidden from the docs: failures to inject
  (`fail_open_slot_sync`, `tear_open_slot_write`, `zpages_inject`, the
  `fail_next_*` methods), holds, and counters; and the library reads its
  environment, `SUPDB_FENCE_TARGET` changing what a writer puts on disk.
  There is no cargo feature, so every build ships them and an option's
  name is a promise. Done when the seams and the environment's switches
  compile only under a `testing` feature the tests and the suite turn on,
  a build without it has none of them and `cost` reads it no dearer, and
  the options a finished or a refuted experiment left are gone or are the
  suite's own.
- [ ] **A file layer that loses what no sync covered, under the fuzz.**
  `Db::crash` and a kill keep the page cache, the power-cut tests cut
  copies to the lengths the engine's own trace says it synced
  (`Db::trace_wal_syncs`), and the fuzz's crash is a drop: a sync, a
  directory barrier or an order nobody thought to trace is seen by none of
  them. Every file call in the library goes through seven modules (the
  door), the seam a file layer of the tests' own needs: one that keeps, for
  each file and each directory, only what a sync of it covered, and at a
  crash drops or tears the rest. Done when the fuzz runs over it with a
  crash at any step, a sync and a directory barrier taken out of the engine
  each fail it, and the items on devices below confirm it where today they
  are the only plan.
- [ ] **A run of ordered ingest held to its last commit.** An open refuses
  a run with a commit a returned sync covered missing, where a marker past
  the damage names it (`DIRECT_MARK`, `Db::run_refusals`). Three cases it
  does not hold. Damage to the last commit synced, or damage that takes
  every marker after a commit with it, reads as the file's end, as the
  log's last page does: nothing outside the file says how far a sync
  reached. A value that holds a whole marker, with a CRC true of the bytes
  its length names, names an offset of its writer's choosing, and an open
  after a crash that tears before it refuses; the walk cannot tell it from
  a marker once a record's boundary is lost. And a damaged run the history
  never reaches, which an open removed before, is refused with the others,
  since every run is asked before anything is changed. Done when damage to
  a run's last synced commit is refused, a marker's bytes in a value name
  nothing whatever CRC they carry, a run the history does not reach is
  removed as it was, each by a test its mutant fails, and no function of
  the ordered load's commit counts over this entry's commit (`sh
  scripts/check.sh cost`).
- [ ] **A run's file cut beside its log, and its upgrade under a cipher.**
  `cut_matrix` (`tests/durable.rs`) cuts the files named `wal-`; the run's
  own matrix (`run_cut_matrix`, `tests/runlog.rs`) cuts the run's file with
  no log beside it and its name never lost. A store of the format before
  the markers that name is opened and rewritten as this one as files and
  in one file (`mod store_format`), not under a cipher. Done when one
  matrix cuts a run with a log beside it and loses the run's name, and a
  store under a cipher of the format before opens as this one's.
- [ ] **A state with a fence past sixteen bytes is searched by bytes.**
  `State::part_of` takes the fences' words only where every upper fence
  fits one (`fence_words_of`), so a store whose keys agree past sixteen
  bytes is routed by a binary search of its partitions' fences, a pointer
  and a compare a step, where a store of short fences compares two
  integers a step. It is held correct (`cargo test --profile checked
  --test fences`, and the fuzz's long-prefix shapes) and its rate was never
  measured: no key of the suite reaches it. A search by the words and then
  the bytes past them was built and taken out, since wherever it stood it
  moved an instruction among the read's functions (`Reader::read_sources`
  one an operation in `work`: `sh scripts/cost.sh 80ca119 work read read_z
  read_s shared_read` at `403eeef`). Done when the suite has a row of keys
  that agree past sixteen bytes, the point read and the scan of such a
  store are paired against the byte search, and a search that wins stands
  where `sh scripts/check.sh cost` reads every read probe at the base's
  count.
- [ ] **A long name met once slows the door for the process's life.**
  `vault::LONG_NAMES`, a bit of the word the door already loads, is set
  where a fence that could take a name past 200 bytes is written
  (`vault::fence_named`) or such a name is read off a slot
  (`vault::fitted`), and is never cleared. From then on every door call in
  the process, for every store in it, leaves `behind`'s one load for
  `behind_slow`, which takes the registries' two locks to answer a plain
  path. Not measured: no probe of `cost` and no row of the suite holds a
  long name. Done when the door's calls are counted in a process that has
  set the bit (a `cost` probe over a store of long-prefix keys, and a
  store of short keys opened beside one), and the count is either stated
  in `bench/DESIGN.md` as a price or gone, the bit kept by directory.
- [ ] **Keys that agree for 1,024 bytes stay in one partition.**
  `FENCE_CAP` is 1,024: no fence is made past it (`fence_len_above`), the
  slicer holds such a key in the run of the key before it, and the run is
  one partition whatever its size, as keys that agreed in sixteen bytes
  were. The cap is there because a name carries its fences in hex and a
  manifest holds a name under a sixteen-bit length. No store of such keys
  was loaded to a size, so what one partition of them costs a merge is not
  measured. Done when a fence of any length a key can have (`MAX_KEY_LEN`)
  has a home, or the cap is stated in `bench/DESIGN.md` as an acceptable
  loss with the key shapes it gives up.
- [ ] **A slot grows with its fences.** A manifest names each partition by
  a name that carries both fences in hex, four bytes of slot a byte of
  fence, written at every publish. Neither the slot's bytes nor a
  publish's time was measured for a store of long fences at any size. Done
  when both are read for a store of long-prefix keys at a few thousand
  partitions (the two slots' lengths, the landing's phases) and the names
  are either kept or given a denser form.
- [ ] **A partition past the flat index's limit, and a failed merge's temp
  file.** Read from the source and not run, since no test builds a key
  section of 4 GiB. The segment writer refuses a key section past
  `flatindex::MAX_RECS`. A merge that meets the refusal returns it from
  its thread with its inputs live and nothing published, and nothing marks
  the range, so the next landing, idle plan or flush plans the same merge
  again. Its `compact-<id>.tmp` is removed by nothing: the orphans an open
  removes are the segments no slot names (`Db::open`), and no `compact-`
  or `seal-` temp name. A seal that meets the limit stops the seal queue
  until reopen. Nothing keeps a partition under the limit by its bytes.
  Keys that agree past `FENCE_CAP`, and a `partition_bytes` of 4 GiB or
  more, can reach it. Done when a test reaches the limit through a seam (a
  `MAX_RECS` a test lowers), holds a merge that meets it to being refused
  once and not planned again until its inputs change, holds its temp file
  to being removed, and the open sweeps `compact-*.tmp` and `seal-*.tmp`.
- [ ] **A fence past sixteen bytes, and what came with it, paired under a
  bound.** The base was paired against the tree with it at 300,000 and
  3,000,000 keys in core, the suite's keys, two binaries alternated over two
  sittings, and no cell leaned one way past a tenth in both. The bounded
  rung was not run. For the suite's sixteen-byte keys the fences, the names
  and `cost`'s counts are the base's; what a bound could show that the runs
  in core do not is the door's and the slicer's memory, which nothing has
  read. Done when `bench ab --arms supdb,supdb --size 10000000 --bound
  1342177280 --ops-div 10 --passes load,read,scan,mixes,lag` has been run
  with the two binaries alternated, two sittings, and its cells read.
- [ ] **The range cache across a machine crash.** The browser's cache
  (`web/cache.mjs`) keeps its map true across a worker killed between any
  two of its writes, by their order (`web/cache.test.mjs`): the pages a
  plan writes are in the file before the map names them. It flushes the
  map and not the pages, so after a machine crash a map on the device can
  name a slot whose page never reached it, and the next session serves the
  slot's old bytes as that page. The two cures each cost a path that is
  fast today: a sum per slot checked at a page's first read in a session,
  or a flush of the data file before the map's. Done when a session that
  begins after such a crash serves no page the map names wrongly, by a test
  over a storage that drops what no flush covered, with a plan's fill and a
  reloaded session's first reads no slower than at this entry's commit
  (`node web/cache.test.mjs` beside a timing of both).

## Low priority

- [ ] **The ARM Linux runners' class names no CPU.** The suite reads the
  CPU model from `model name` in `/proc/cpuinfo`, which Linux on ARM does
  not print, so every ARM Linux row reads `unknown` and two machines share
  one class: the row `bank-row` run 47198850542 took read an L2 of 3 MiB,
  an L3 of 96 MiB and an NVMe device where the class's twelve rows read 1
  MiB, 128 MiB and a rotational disk, and every floor 1.15-3.3x theirs. It
  was left out. Done when an ARM Linux row's class names its CPU (the
  implementer and part `/proc/cpuinfo` does print), the rows already
  banked keep the class they have, and a test holds both.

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
- [ ] **`src/db.rs` in modules.** The engine is one file of sixty-six
  thousand lines, five thousand of them its unit tests. A split changes
  nothing a store does and was put after the first tag (the owner,
  2026-11-29), to go with the store in one file, which reshapes the log
  and the door's side of it anyway. What moves with it: `cost` compares by
  a function's name, and eighty-six lines of `scripts/cost-hot.txt` name an
  item of `supdb::db`, so a file of renames read by `scripts/cost-diff.py`,
  with a red input of its own, lands before anything moves; the wall's list
  is kept by file, and its two hundred and thirty-two rows for `src/db.rs`
  follow their code; `scripts/cost-red.sh` and the checks of
  `tests/source.rs` that read the file by name follow it in the same
  commit. Done when no file of the engine holds more than one of its parts
  (the log, the tables, the segment writer, the reader, the writer, the
  segment work), `cost` reads green by the renames with no count moved, and
  the gate passes.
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
- [ ] **A failed sync of a store in one file's table is looked at again.**
  After the segment work's sync of the data file through the table's
  description fails, its look does not ask again until something new
  rides or syncs, so a file that rode stays unlisted until then: rebuilt
  at the next open, not lost. Done when a failed table sync is followed
  by another within `ONE_RIDE_WAIT`, held to by
  `tests/onefile.rs::a_failed_sync_of_the_tables_description_lists_nothing_it_was_for`
  reading the listing after it.
- [ ] **The browser's reader says whether it verified a file's blocks.**
  `Blob::block_checksums` has no export in the wasm module (`web/README.md`).
  Done when the module answers it and `web/` tests a file written without
  checksums.
- [ ] **The first scan after a burst.** It waits for the upkeep thread's
  pass in flight and settles what the thread trailed by, and a merge the
  idle plan starts can run beside it. Done when that scan costs what the
  scans behind it do, at three million keys in memory and under both
  bounds, with no burst slower. Design: `docs/engine.md`, "The first scan
  after the buffered burst".
- [ ] **The settle's cost a key.** Filing a write into its block's form
  is what E's commit and a burst's first scan pay. The buffered scrambled E
  at ten thousand keys reads level with LMDB and E's commit costs twice
  LMDB's. Done when both are ahead under both policies. Design:
  `docs/engine.md`, "What filing a write costs".
- [ ] **A light form's conversion with a trigger of its own.** A form under
  the dense count is converted only on a walk something else started, so a
  store of light forms converts none. Done when the conversion is started
  by scans reading the form, priced on the scrambled E at every rung.
  Design: `docs/engine.md`, "A settle's conversion leaves the fill its
  walk".
- [ ] **The index layouts the study found.** Done when one is built behind
  an option and priced in the suite's shape, or refuted there. Design:
  `docs/index-theory.md`.
- [ ] **The writer's reads in the census.** No arm differs from the
  default in `zpages_writer_census` alone. Done when one does and the A and
  F mixes are priced with it.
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
  Design: `docs/engine.md`, "Out of core: keys that are no run of numbers".
- [ ] **A budget read where the load ends.** The selector's buy reads the
  budget with the process at its smallest. Done when it counts what the
  engine's structures are set to hold, as the stride choices do.
- [ ] **The trim under a bound.** `forms_to_fit`'s trim returns freed
  memory while the store runs. Done when it is priced under a bound and
  made the default there or refuted.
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
- [ ] **Concurrent writers with conflict detection.** Transactions from
  several threads that commit or are refused on a conflict, as RocksDB's
  `TransactionDB` does, where today one writer applies every batch.
  Builds on the conditional write.
- [ ] **Reverse and bounded scans.** `scan` is forward from a start key
  with a count. Add an end bound and reverse order, beside `scan_page`.
- [ ] **Range delete.** Deleting a key range without a tombstone per key.
- [ ] **Batched point reads (`MultiGet`).** Several keys in one call, and a
  workload for it.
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
- [ ] **A log's device errors held on a device that makes them.** A failed
  log write is written again and a failed log sync kept until reopen
  (`SyncPolicy`), held only through seams that model Linux's. Done when a
  dm-flakey or dm-error target under the store's filesystem (a loop device,
  as `scripts/fscrypt.sh` sets one up) fails the log's writeback mid-stream
  and the store answers every later commit with it and reopens at a prefix
  of what it acknowledged; when after ENOSPC it commits once space is freed;
  and the same for a direct run's file and its helper's sync.
- [ ] **A log's power cuts held on a device that loses pages.** The tests
  build each state a power cut leaves by hand, from a copy of the page cache
  and the engine's trace of its syncs (`Db::trace_wal_syncs`); which states
  ext4 and xfs reach is reasoned, and the first-sector rule takes a sector
  to be kept or lost whole. Done when a dm-flakey target that drops
  unflushed writes, or a dm-log-writes replay, cuts power after a kill, a
  reopen, a `sync`, a fresh store, a rotation and an unsynced flush, and
  every open reads what was acknowledged. Design: `docs/engine.md`, "Crash
  injection".
- [ ] **A reopen with nothing replayed held to no fdatasync at the
  syscall.** The tests read the log's syncs through the engine's own trace
  (`Db::trace_wal_syncs`), so a sync written straight into the open's path
  records nothing and passes every test; `strace` over
  `a_reopen_with_nothing_replayed_owes_its_log_no_sync` was read by hand.
  Done when a test counts the process's fdatasyncs of the store's files
  across an open, with no seam the path must remember to call.
- [ ] **A seal's failed sync held on a device.** The tests inject each
  failure of a seal through seams that skip the step they fail; none has met
  a real writeback error under a seal, or a directory fsync that fails while
  the filesystem goes on. Done when a dm-flakey or dm-error target fails a
  seal's fsync after its readable landing and the store, no manifest naming
  the seal, reopens to every acknowledged write. A store that writes the
  failed table again under a new name and goes on is built only if one asks
  for it.
- [ ] **A torn manifest slot on a device that tears one.** A publish writes
  the slot that does not hold the newest manifest known durable, and an open
  fdatasyncs both as it found them (`SlotChoice`); the tests build the tear
  by hand (`Db::watch_slot_writes`), and no device here has been seen to
  tear a slot. Done when a dm-flakey target drops or tears the writes after
  a chosen point inside a drain with its slot owed and a merge publishing
  behind it, and the store opens to every acknowledged write. Design:
  `docs/engine.md`, "The manifest in two slots".
- [ ] **The open's directory fsync held on a device.** An open that adopts
  pending segments (`Options::manifest_pending`) fsyncs each, its ordered
  index under `ord_durable`, and the directory before the slot that names
  them durable; the tests hold the order through the open's own records
  (`Db::open_synced_files`, `Db::trace_dir_io`) and, as root, the kernel's
  page flags, and nothing reads what reached the device. Done when a
  dm-flakey target that drops unflushed writes cuts the power after such an
  open and the store reopens with every acknowledged write, the directory
  fsync removed as the control.
- [ ] **What a guard does not cover.** A failed directory barrier on the
  writer's path is made good by guards (`vault::guard`) and the writes go
  on, or the store leaves `dir-lost` for the next open to guard and sync.
  The segment work's own directory fsyncs, a seal's landing and the rename
  shape's publish, stop the seal queue where they fail instead: every write
  stays durable and the store takes none until it is reopened. Done when
  those are guarded and the store goes on writing, with a test at each crash
  window the guard adds.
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
- [ ] **The stride readers' borrow held by its type.** Under a cipher the
  stride form's readers index a borrow that spans the store cache's whole
  range, among pages other threads fill, so it is sound because each page is
  asked for before it is read (`MmapBytes::lend_asked_map`'s safety note),
  not because of the borrow's type. Done when the readers are generic over a
  source that hands each range, as `flatindex`'s are over `Sect`, with the
  plain store's eight readers counted beside it.
- [ ] **A one-file build's reads bounded to its own extent.** In the one
  data file a build's reads through a mapping are read around and ahead by
  the kernel past its own file into the next, so a second build ahead reads
  the first's dropped file back as fast as it drops it, and that form file
  is attached checked page by page instead of trusted. The tests that hold
  every word take one build at a time there (`one_build_ahead_in_one_file`).
  Done when every read a build makes in the data file is bounded to its
  extent, the mapping advised random and asked ahead in pieces, and the
  one-file arm's builds are priced with it.
- [ ] **The hosted gates green on main.** Two hosted failures have a
  mechanism forced and fixed here and a hosted cause not named:
  `a_build_ahead_bought_while_in_flight_is_trusted_at_once_where_its_read_back_read_the_device`
  (ARM, the `onefile` group: a build left without its word, both known ways
  for `zfile::reads_device` to be wrong fixed since) and
  `builds_ahead_under_a_cipher_seal_their_form_files_and_keep_them_cold` (a
  drop that took nothing). The first prints the counts that tell its causes
  apart (`drops_again`, `drops_short`). At #35's head the ARM leg had failed
  a `tests/durable.rs` case not reached. The door's libc test fails a
  vendored or offline registry. Done when every job of `ci.yml` passes at
  main's head; a failure of either test before then is read by its counts.
- [ ] **The count's verdict by function.** `sh scripts/cost.sh` exits red by
  function, so a function the other build inlines reads as a gain beside the
  caller that lost more; loop-head padding counts as instructions
  (`work_probe::main`, `compact_run` red with no hot instruction changed); a
  monomorph over a renamed type reads as two functions; and the block form's
  open path stands over upstream from an unchanged source. Done when
  `scripts/cost-diff.py` holds declared groups of functions to their net
  against one named base, sums leave padding out, each with a red input, and
  a tree that pays nothing reads green.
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
- [ ] **What no second reader has read.** The last repair of several units
  of the encryption work was read only by whoever launched it: the wall, the
  door, the count, the lists' check, the count against the other line, the
  seal's rebuild, the `cross-arm` group's repair and five durability pricing
  units; `a39aaaa5` had one reader. Done when `git diff 99d44af 09cadec --
  src tests/source.rs scripts` has had a review by someone who did not write
  it.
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
- [ ] **A threat model, written down.** A `SECURITY.md`: how to report; who
  is trusted (the embedding process, the live store's directory) and who is
  not (keys and values through the API, any file handed to the read-only
  readers or the wasm module); what each `Encryption` mode protects; what
  counts as a vulnerability; what an embedder must do; and what is said and
  not fixed: the unkeyed index hash, a blob replaced only by rename, the
  browser's short-lived read-only credentials and its running `supdb.wasm`
  unhashed; under a kernel key, that a device read at several moments shows
  which blocks changed and can be put back block by block, and that `lock`
  gives the kernel the key again to learn its identifier; under a cipher,
  what stays in the clear beside names and sizes (each envelope's plaintext
  length, the manifest's sequence, the logs' ids, the suffix that tells an
  index from a form file). Done when it is written,
  after the reporting channel and whether `Db::open` of a copied store is in
  scope are decided.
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
- [ ] **A damaged ordered index under a cipher, rebuilt.** A changed byte in
  an ordered index's envelope fails its tag, and every read and write after
  it answers the error, where a store in the clear rebuilds the index
  (`Db::ord_rebuilt`): the cache takes only a form file as one it can do
  without (`pager.rs`, `regenerable`). Done when a failed tag on an ordered
  index is answered by a rebuild, held by a test with a changed byte.
- [ ] **A segment lent from an unaligned buffer.** The block table's parse
  and a record tail's refuse bytes not aligned for `BlockRec` or `Ext`
  (`src/flatindex.rs`), so a valid segment lent from a buffer at an odd
  address is refused at open ("the block table is not readable"), and six
  `flatindex` tests fail under Miri for it. Done when the table is read
  unaligned, or copied where it is not aligned, and a segment opens at every
  offset of eight.
- [ ] **`Db::crash` gives back the store's memory.** The tests' crash keeps
  mappings of each store it ends, for good, and a process that crashes
  stores by the thousand runs out of them
  (`release/findings/hostile-input/harness` at `07dec03b`: `hostile leak 0 501
  crash` beside `hostile leak 0 501 close`). Done when a crash frees the
  store's anonymous memory once its threads have ended, or its doc says what
  it keeps.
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
- [ ] **The store's threads joined at close.** ThreadSanitizer reports the
  `go_away` thread and the upkeep thread running after a test's store is
  dropped (`tests/share.rs`, `tests/jobs_mapped.rs`;
  `release/findings/unsafe.md` at `07dec03b`, US-9); `scripts/tsan.sh` reads
  data races, so nothing fails. Done when `close` and `Drop` join both, or
  each is said detached where it is spawned.
- [ ] **Miri in a gate.** Miri found the memtable's index freed under a live
  borrow, fixed since, and runs in no gate. Four tests need their case counts
  cut under `cfg(miri)`, eight ran out of their ten minutes and were not run
  again, and two tests of the put index have no verdict
  (`release/findings/unsafe/miri.sh` and `release/findings/unsafe.md` at
  `07dec03b`). Done when a group of `scripts/check.sh` outside the default set
  runs the lib's tests under Miri and is green.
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
- [ ] **An open past one damaged segment.** One segment whose key section
  fails its checksum refuses the whole store, and nothing says how the rest
  is reached. Done when an open sets a segment aside on the caller's word,
  naming what it leaves out, held by a test.
- [ ] **What a publish ships.** `publish = false` stands until the owner
  says otherwise. A publish with no `include` ships the suite, the documents
  and the web reader with the crate; `crate-type` names `cdylib`, so every
  dependent links a native library it does not use; and `cargo audit` has
  not been run. Done before a publish: an `include` of the sources, the
  examples, the manifest, the license and the README; the wasm build in a
  crate of its own, or the `cdylib` said; `cargo audit` in a workflow.
- [ ] **The workflows' leftovers.** There is no `dependabot.yml`. A fork's
  pull request saves caches `pr-caches.yml` cannot delete. `.localmostrc`
  lets a job on the owner's runner write all of `~/.cargo`; narrowing it to
  `registry` and `git` refuses cargo's own cache files, and has to be tried
  on the runner (`release/findings/supply-chain.md` at `07dec03b`: SC4, SC8).
  Done when each is changed, or accepted in the file it
  concerns.
- [ ] **An S3 key outside the plain characters.** The browser's S3 reader
  signs the path encoded and fetches it raw (`web/s3.mjs`), so a key with
  `?`, `#` or `%` does not reach its object. Done when the path fetched is
  the path signed, encoded as S3 encodes it, held by a test with such keys.
- [ ] **A budget for the wasm module's size.** `web/build.sh` prints the
  module's size and holds it to nothing. Done when the build fails past a
  declared size.
- [ ] **Structures nothing fills, and a field nothing reads.** Phase 1 took
  out the paths that filled `Seg.ranks` and `BlockTable.dense`, and their
  readers stand: a settle still prefetches a line of `dense` for a block
  ahead and takes from it at each block. `SegmentWriter::last_value` is set
  at six sites and read at none. Done when each is out and the count reads
  level or under.
- [ ] **A plain merge that asks nothing where its inputs are resident.** No
  test holds it since the test of a plain store's ask went with
  `Options::merge_read_ahead`. Done when a test counts no ask over resident
  inputs, red with the look at residency out.
- [ ] **`SegmentOptions::compact_records`, in or out.** With it off a writer
  keeps full records in a segment of the same format, and only the tests of
  segments full throughout hold the reader of a full record that would have
  been compact. Done when the option is out, or a test reads a segment that
  holds both.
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
- [ ] **The sealed log's write without its copy.** Under a cipher a write of
  the log still lays its records around the page headers in a buffer
  (`wal_lay`), where the plain log hands the file slices. Done when the
  sealed write is slices too, priced on `supdb-cipher`'s write mixes, with
  the cut and damage matrices green.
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
  `DATA_PER_FILE`), which bounds write amplification with two levels, and
  with it the table, the log behind it and an open's replay follow the
  store's size too. Done when a store of a hundred times
  `Options::seal_bytes` is banked with its live table's bytes, its log's
  and its open after a kill beside its rates, and either the growth is
  bounded or `bench/DESIGN.md` names it as the price of two levels.
- [ ] **An open that reads what it needs.** `Options::verify_at_open` is on
  by default, so an open reads every segment whole. Done when an open's
  time and the bytes it reads are quantities of a row at every rung, with
  the check on and off, and the default is chosen by them: verified at the
  open, or at a block's first read with the open's cost flat in the store's
  size.
- [ ] **A snapshot's hold against the comparators.** The `snapshot-hold`
  cell reads what a snapshot held across a rewrite of the store keeps, and
  the comparators keep less: at a hundred thousand keys supdb kept 6.8
  bytes on disk and 5.0 anonymous bytes a byte stored, LMDB 1.5 and none,
  RocksDB 1.0 and 0.2 (`bench run --scale quick --top 100000 --bottom
  100000 --reps 1 --passes load,lag --arms supdb,lmdb,rocksdb-tuned --out
  DIR`, at the commit that removed "A snapshot's hold, counted"). A
  reader's pin holds every state retired after it, whatever the reader
  goes on to read. Done when the cell is no worse than the comparators' at
  every rung, or `bench/DESIGN.md` states what is kept as the price of
  something.
- [ ] **The pins and the stripes under a model checker.** The epoch scheme,
  the sequence locks and the retire lists are held by stress tests and by
  reading; ThreadSanitizer runs over the shared table alone
  (`scripts/tsan.sh`) and Miri in no gate ("Miri in a gate", above). Done
  when the pin, the publish and a stripe's hold are models `loom` explores
  in a group of the gate, each with the mutant that breaks it failing.
- [ ] **A library's manners in a host process.** The upkeep thread wakes
  every 10 ms for the life of a store (`MAINT_POLL`); the store trims the
  host's heap from a thread of its own (`malloc_trim`); a segment is read
  through a mapping, so a file cut short under a running store ends the
  process with `SIGBUS`, which `README.md` says and nothing answers; and
  `MmapBytes::open` is a safe public function over a mapping another
  process can change. Done when an idle store's thread sleeps until it is
  woken, the trim is the caller's to turn on or is held to the store's own
  memory, `MmapBytes::open` is `unsafe` or the crate's own, and a file cut
  short is an error at the read that reaches it, or stays the README's
  contract with the reason it costs a read to answer.
- [ ] **The clear store's price held by its types.** "A store in the clear
  pays nothing for encryption" is held by counting instructions by function
  (`cost`), a group outside the default set whose verdict moves with
  inlining ("The count's verdict by function", above), and the read path
  carries shapes made for the count. Done when the cipher's paths are
  compiled out of a store in the clear by a type or a feature, so that the
  property is the build's, and the count is of a whole operation, held to
  a hundredth.
- [ ] **The layout written down.** With "A settled layout on record",
  above: nothing describes a store's files outside the code. Done when a
  document gives each file's layout to the byte and a second reader written
  from it alone reads the checked-in store.
- [ ] **A design a newcomer can read.** `docs/engine.md` is the record of
  the measurements each decision cites, and the words the code, the tests
  and the errors share (form, stride, landing, settle, look, door) are
  defined nowhere. This file cites notes under `release/findings/` and
  `scratch/` that no tree of `main` holds. Done when a glossary defines
  each word once, a design of a length to be read in a sitting says what
  the store is and why, the measurements kept beside it, and every note
  this file cites is at a path and a commit a clone of `main` reaches.
- [ ] **Generated files beside the source.** The figures and the rows are
  most of the tracked files, so a clone, a diff and a search are mostly of
  them. Done when they live where `bench figures`, the checks and the
  README's links still find them and a clone of the source does not carry
  them; the place is the owner's to choose.
- [ ] **An API a caller can program against.** An error is an `io::Error`
  with words, which the tests match on; a `Txn`'s read of its own writes
  searches them in order; a scan is given to a callback and there is no
  iterator; and no job builds the crates at the manifests' `rust-version`.
  Done when errors are a type whose kinds a caller matches, a `Txn` reads
  its writes by key, a scan can be held as an iterator with the callback's
  rate unmoved, and a job builds at `rust-version`.
- [ ] **Tests that wait for a count, and runs nobody starts.** Tests sleep
  where a count would say the event happened, the test files each carry a
  copy of the scratch-directory helper, nothing measures which lines the
  tests reach, and the fuzz runs for as long as a gate lets it. Done when a
  sleep in a test is an item with its reason, as an allowance is,
  `tests/common` has the one helper, a coverage run names the engine's
  lines no test reaches, and a scheduled job runs the fuzz for hours under
  each switch and banks what it finds.
- [ ] **A read-modify-write's closure that reads the store.** `Reader::rmw`
  runs its closure inside the hold of the key's stripe where the live table
  holds the key whole, and a read or a write of that key from the closure
  waits for that hold for good: the doc says the closure must not, and
  nothing refuses it, since a check on the read path is an instruction
  every read pays. Done when a build with debug assertions refuses it by
  words a test holds and `cost` reads the release build no dearer.
- [ ] **A batch that overwrote in place cannot be dropped.** Under
  `Options::put_in_place` (the prototype `supdb-heldinplace`) a put writes
  over the value the table holds, so a failed commit or a `rollback` of a
  batch in which a put did so has no value to put back: the failure is
  kept (`Db::lost`, `in_place_at`) and the store commits nothing more
  until it is reopened, where any other batch is dropped and the store
  goes on. A handle is refused while anything is staged (`Db::reader`). An
  undo image is a copy on the arm's put, the write the arm exists to price
  without one. Done when a dropped batch's overwritten values are put back
  at no cost to the put, the live table made again from the log its
  commits went to as an open's replay makes it, and the drop is tested
  under the arm at each of its crash windows; or, where only a copy can do
  it, the put is paired with and without the copy (`supdb-heldinplace`
  beside `supdb-heldnfinline`), and where the copy loses the cell the arm
  refuses `rollback` where the store opens.
