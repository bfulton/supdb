# Glossary

The words the code, the tests, the errors and the rules share, each defined
once. A word with two meanings has both, numbered. Each entry names where
the word is defined in the source: a type, an option, a module's header.
[`design.md`](design.md) uses these words as defined here.

## Data

- **key, value.** A key is a byte string of at most `MAX_KEY_LEN` bytes; a
  value one of at most `MAX_VALUE_LEN`. A key holds values, in the order
  they were appended.
- **run.** (1) A key's values, in order, as one unit: what `read_all` hands
  over and what a segment stores for the key. (2) A *run of ordered ingest*:
  see [The log](#the-log).
- **extent.** One contiguous stretch of a key's run inside a block: which
  block, where, how long, how many values (`index::Ext`). A key's index
  record carries its extents.
- **inline run.** A run small enough (`Options::inline_bytes`) to be stored
  in the key's index record itself (`Ext::INLINE`), so reading it touches no
  block.
- **fixed run.** A run whose values all have one length, stored back to back
  with no length prefixes (`Ext::FIXED`) and read as one copy.
- **tombstone.** (1) What a delete writes: a mark that supersedes every
  older value of its key (`Ext::TOMBSTONE`), collected by the merge. (2) In
  `CLAUDE.md`'s rules, any record that a kept copy was dropped.
- **batch.** The writes one commit commits, whole or not at all.
- **staged.** Written since the last commit and not yet committed. `rollback`
  drops what is staged.
- **commit.** The durability point: the batch is appended to the log and,
  where the sync policy says so, synced. A commit that returns `Err` has
  committed none of its batch.
- **`Txn`.** A batch built apart from the store and committed as one.

## The segment

- **segment.** An immutable file of keys and their runs, with its own
  index, in the format `Blob` reads. Everything sealed is in segments.
- **superblock.** A segment's first 4,096 bytes: the header, written in
  two slots, and an extension that says where every region lies
  (`format.rs`).
- **magic.** The bytes at the head of a file that say what it is and at
  which version. A magic moves when an older reader would misread the file
  rather than refuse it.
- **section.** A region of a segment. The *key section* is the key index:
  header, records, fence, directory, hash table and checksum row
  (`flatindex.rs`).
- **record.** One key's entry in the key section: the key, its extents, and
  its inline run where it has one.
- **block.** The unit a segment's values are packed, compressed and
  checksummed in (`block.rs`). A block holds extents of many keys.
- **chunk.** (1) A fixed-size part of a block's payload, compressed and
  checksummed on its own. (2) Under a cipher, the plaintext one stored page
  of an envelope holds: a page less its tag.
- **block table.** The array that says where each block lies.
- **checksum row.** A row of CRC-32C words: one a chunk for the blocks, one
  a piece for the key section.
- **piece.** (1) The part of a key section inside one 16 KiB page of the
  file, the unit its checksum row covers. (2) A *level-0 piece*: see
  [Levels](#levels). (3) *By the piece*: how a byte source that cannot lend
  a whole section lends it (`Bytes::piecewise`).
- **fence.** (1) A partition's boundary: a prefix of the first key above
  it, carried in the segment's name, by which a read picks its partition
  (`FENCE_MAX`). A fence is only ever widened. (2) Inside a key section,
  every n-th key copied out so a seek starts near its answer. (3) In a form
  file, the first key and rank of each page (`zpages::ZFence`). (4) A
  memory fence between two threads, in the concurrency rules.
- **directory.** The key section's array of record offsets, in key order.
- **rank.** A key's position in a segment's key order, from zero.
- **seek.** Finding the rank of the first key at or after a given key.
- **ordered index.** A companion file to a segment holding one *head* a
  key, so a scan's seek compares words instead of walking records
  (`ordindex.rs`). It is made from its segment and made again where it is
  missing.
- **head.** (1) In the ordered index, the eight bytes of a key after the
  segment's common prefix. (2) The first megabyte of a one-file store's data
  file, which no extent is given.
- **head reserve.** Room left after the superblock for the block table, the
  checksum row and copies of the fence and directory, so a reader over a
  network opens in one round trip (`reserve.rs`).
- **probe, wave.** A sparse reader's *probe* is the leading bytes its open
  must see; a *wave* is one round of range fetches. An open that the head
  reserve covers is one wave.
- **Bloom filter.** A blocked filter over a level-0 piece's keys, so a read
  skips a piece that does not hold its key. Partitions carry none.
- **the three readers.** `Blob` over a source that lends (a mapping), `Blob`
  over one that copies, and `SparseBlob`, which fetches only what a read
  plans. They are tested against each other.
- **lend, slice.** A byte source *lends* when it hands out a borrow of its
  own memory instead of copying (`Bytes::slice_at`). A reader that borrows
  everything is *zero-copy* (`Blob::zero_copy`). See also *lend* under
  [Forms](#forms).

## Levels

- **level-0 piece.** A segment a seal wrote: it may overlap other pieces,
  and a Bloom filter guards it. Named `pcs-` or `seg-`.
- **tail.** The level-0 pieces over the partitions, kept few by the merge
  (`Options::l0_trigger`).
- **partition.** A segment a merge wrote, or a piece promoted: partitions
  are disjoint by key range and together cover the key space. Named `par-`,
  with its fences in the name.
- **merge.** Rewriting pieces and the partitions under them into new
  partitions. A *range merge* rewrites only the ranges it chose.
- **promotion.** A piece whose keys all lie above its partition's last key
  becomes a partition by rename, with nothing rewritten
  (`Options::promote`).
- **bare.** Of a record: holding no value (`Seg::bare`). No partition this
  release writes holds one.
- **job.** One piece of the segment work's background work: a merge, or a
  form file's build.

## The log

- **log, WAL.** The files (`wal-<n>`) a commit appends to. The only thing
  in a store that is written in place.
- **frame.** One record of the log: a put, a delete or a commit. A batch is
  the frames up to a commit frame.
- **sequence.** The number each logged record takes, continuous across the
  log's files and across runs of ordered ingest. A manifest says which
  sequence its segments cover.
- **page.** (1) The log is laid in 4,096-byte pages, each beginning with a
  header that names the sequence a sync had made durable when the page was
  begun. (2) `Page`: one page of a paged scan (`scan_page`).
- **torn.** Cut short by a crash. A *torn tail* is a last batch whose check
  fails: replay stops before it. A torn manifest slot is ignored for the
  other slot.
- **loose, chained.** A log file is *loose* when the file before it still
  held frames no sync had covered when it began, and *chained* when
  everything before it was synced. The header's kind byte says which.
- **rotation.** The live log file swapped for the next one, by size.
- **sync policy.** When a commit syncs (`SyncPolicy`): `Always`, `EveryN`,
  or `Explicit`.
- **held log.** Under `SyncPolicy::Explicit` a commit's frames stay in the
  process (a *held batch*) until a `sync`, a rotation or a cap writes them.
  A held batch a durable manifest covers is dropped unwritten.
- **barrier.** A sync the device must complete: an `fdatasync` of a file,
  or an `fsync` of the directory to make a name durable (a *directory
  barrier*).
- **presync.** The sync of a closing run's records that the writer makes on
  its own thread while the seal thread finishes the file.
- **run of ordered ingest.** Keys arriving above the store's greatest go to
  a segment open for append, one sync a commit, and not to the log
  (`Options::direct_ingest`). The file is a *run* until it closes and joins
  as a piece.
- **commit marker.** What closes a batch inside a run's file, as a commit
  frame closes one in the log.
- **greatest key.** The largest key the store has been written, deletes
  included; a key must be above it to join a run.
- **replay.** At open, applying every batch of the log that no manifest
  covers.
- **sweep.** (1) At open, removing files the manifest does not name. (2)
  Freeing retired structures that no pinned reader can still hold.

## Tables and seals

- **memtable, table.** Where unsealed writes live in memory (`MemTable`).
- **live table.** The table being written.
- **frozen table.** A table handed to a seal: nothing writes it, and it
  stays readable until its seal lands.
- **shared table.** A live table that handles on any thread write
  (`Options::shared_writers`, an experiment). Its write locks are
  *stripes*.
- **seal.** (1) Writing a frozen table out as a segment, on a *seal
  thread*, off the commit path. The *seal threshold* is the table size at
  which a commit starts one (`Options::seal_bytes`). (2) Under a cipher,
  *sealed* means encrypted and authenticated.
- **landing.** The segment work taking a finished seal or merge into the
  store. A seal lands twice: *readable*, when its segment is published to
  readers and its table retired, and *durable*, when its sync has returned
  and a manifest names it. Seals land in the order they were handed.
- **settle.** (1) `Db::settle`: wait for the seals and merges in flight.
  (2) Filing recent writes into the block cache's forms (`tests/settle.rs`).
- **the segment work.** Everything that changes the set of segments: seals'
  landings, merges, promotions, manifests. One of the two publishers.
- **retire.** Take out of use what something newer has replaced: a log file
  a durable manifest covers, a merge's inputs, a replaced state.
- **owed.** Left for a later step and recorded where it was left: a sync
  not yet made, a fill not yet done.
- **kept, lost.** A failed sync, barrier or seal step is *kept*: stored
  (`Db::lost`) and answered to every commit, `sync` and `flush` until the
  store is reopened. Nothing is retried.

## The manifest and the open

- **manifest.** The list of the store's live segments and the log sequence
  they cover. What it names is the store; what it does not is swept.
- **slot.** One of the two files (`manifest`, `manifest.alt`) a manifest is
  written to. A publish never writes the slot holding the newest manifest
  known durable.
- **fall back.** An open taking the older slot because the newer fails its
  check.
- **store format version.** One number for the layout of a store's files,
  recorded in every manifest (`STORE_FORMAT`). An open refuses a version
  outside `STORE_FORMAT_OLDEST..=STORE_FORMAT`, naming both.
- **`LOCK`.** The file a store holds under `flock` while it is open.
- **checkpoint.** `Db::checkpoint`: the store as of the call, made a store
  of its own at another path.
- **crash.** `Db::crash`, for tests: the store left as a killed process
  leaves it.
- **one-file.** A store whose segments, ordered indexes and form files are
  extents of one *data file* (`store.one`) and not files of their own
  (`Options::one_file`, an experiment).

## Forms

- **form.** (1) A representation of a partition's records. The *raw form*
  is the segment itself; a second form is derived from it and may be
  dropped and built again. (2) In the block cache, a built block: see
  *block cache*.
- **raw form.** The segment as written. Every path can read it, and every
  other form falls back to it.
- **compact form, z form.** A partition's records in groups that each
  compress into one 4,096-byte page (`zpages.rs`). It costs CPU on a read
  and saves page faults.
- **form file.** The file that holds a partition's compact form
  (`zfile.rs`), named `zpg-`.
- **group.** (1) The records compressed together inside a form file's
  page. (2) A check group: see [Checks](#checks). (3) The memory control
  group a process runs in.
- **trailer.** A form file's last page: what it holds and which segment it
  was made from.
- **attach.** Opening a form file, checking it against its segment and
  putting it in service.
- **stride form.** A form file's other body, for a partition whose keys are
  an exact run of numbers and whose values have one width: value `r` lies
  at `r * width`, and nothing is searched (`ZStride`).
- **sparse.** (1) The stride form for keys with gaps. (2) `SparseBlob`, a
  reader that fetches only the ranges a read plans. (3) A block cache form
  that holds a few keys over a partition's own.
- **gate.** (1) The store-level word that says which form reads are served
  from (`zselect.rs`). (2) A check: see [Checks](#checks). (3) The suite's
  gate: see [The suite](#the-suite).
- **controller, selector.** The state machine behind `ZPages::Auto` that
  sets the gate from what the store measures about itself (`ZSelect`). Its
  phases are *fits*, *suspect*, *building*, *compact* and *trial*.
- **census.** The controller's count of operations and major faults,
  taken by the handles.
- **trial.** The controller serving the raw form again, form files still
  attached, to see whether it now fits.
- **dwell.** The least time between two switches of the gate.
- **memo.** A handle's cache of decoded groups.
- **cursor.** A position in a form file for a walk a key at a time.
- **out of service.** Of a form file: a check failed, and reads go to the
  raw form.
- **stand down.** Of a mechanism: switched off while another is in use.
- **block cache.** Merged copies of the partition blocks that scans read
  over unsealed keys, so a scan walks one sorted copy
  (`Options::scan_block_cache`). Each built block is a *form*.
- **upkeep.** Keeping the block cache's forms and the scan snapshot current
  with each commit's writes (`Upkeep`).
- **lend.** (1) The writer handing its upkeep to the upkeep thread through
  one atomic word, and taking it back. (2) A byte source handing out a
  borrow: see [The segment](#the-segment). (3) Under a cipher, the cache
  handing a reader plaintext it must not free while the reader holds it
  (`Reader::unlent`).
- **look.** A periodic check a thread makes between units of its work: the
  upkeep's, the controller's, a builder's.
- **ahead.** Asking for bytes or work before the walk reaches them: an
  advice to the kernel, or a builder running before a reader.
- **fill.** (1) Packing records into a form file's page. (2) Building a
  block cache form.
- **rest.** Under a cipher, a point where a thread holds nothing the cache
  lent it, so the cache may give memory back (`Hold::rest`).
- **lean.** (1) The memtable's short path for a key whose record holds its
  values. (2) In measuring, the drift a sitting shows between identical
  arms.

## Readers and publishing

- **state.** What a reader reads: the live segments and tables as of one
  publish (`State`).
- **publish.** Replace the state with a new one, by one compare-and-swap.
  The writer and the segment work both publish.
- **pin.** A reader recording the epoch it read at, for the length of an
  operation.
- **epoch.** A counter bumped at each publish that replaces something. What
  was replaced is freed once no reader is pinned before the bump.
- **handle.** A `Reader`: the read API on another thread, from
  `Db::reader`.
- **snapshot.** (1) `Reader::snapshot`: hold the store as of now until
  `release`. (2) The *scan snapshot*: the unsealed keys, sorted, for scans.
- **isolation.** What a handle sees of the writer (`Isolation`): `Latest`,
  `Snapshot`, or `Dirty`, which includes the staged batch.
- **read-modify-write.** `Reader::rmw`: read a key and put a value with no
  write of the key between.

## Encryption

- **in the clear.** Of a store: under `Encryption::None`.
- **envelope.** A finished file wrapped so that its bytes are hidden and
  any change is refused (`crypt.rs`): a header, then chunks each under its
  own tag.
- **marker.** (1) `supdb.cipher`, the file that says a store is under a
  cipher and holds its wrapped key. (2) A *commit marker*: see
  [The log](#the-log).
- **vault.** The module a store under a cipher keeps its files through
  (`db/vault.rs`).
- **door.** The rule that every file, mapping, advice, sync and `/proc`
  read in the library goes through seven modules (`vault`, `bytes`,
  `pager`, `crypt`, `dirkey`, `blocks`, `onefile`), held by
  `scripts/door/`.
- **wall.** The rule that no form module names the encryption and no
  encryption module names a form, held by `tests/data/couplings.txt`.
- **pager.** The cache of plaintext a store under a cipher reads through
  (`db/pager.rs`).
- **unit.** What the pager gives back at once: a megabyte of chunks.
- **evictor.** The pager's thread that gives units back.
- **hold.** What a thread with no reader slot takes so the evictor waits
  for it (`pager::Hold`).
- **room.** (1) The memory the process may still use, as the platform
  reports it. (2) In a one-file store, free space a writer is given.
- **budget.** A bound in bytes on what one owner may hold.
- **memory file.** A file being written under a cipher, held in memory
  until it is finished and has its envelope.
- **rewrap.** Hand a store from one of the caller's keys to another by
  rewriting the one wrapped key (`cipher_rewrap`).
- **key id.** The caller's name for its key, stored unencrypted.

## Checks

- **gate.** `sh scripts/check.sh`: the checks a change must pass.
- **group.** One named part of the gate: `build`, `test`, `stride`,
  `onefile`, `lint`, `wasm`, `bench`, `lists`, and those outside the default
  set.
- **base.** The commit a change is made on (`scripts/base.sh`).
- **lists.** The lists under `tests/data` that may only shrink. A *raise* is
  a growth declared in `scripts/raises.txt`.
- **cost.** The group that counts, by function, the instructions a store in
  the clear pays an operation, against the base.
- **switch.** An environment variable that reruns the tests in another
  shape: `SUPDB_TEST_STRIDE`, `SUPDB_TEST_ONEFILE`.
- **arm.** (1) An `Options` field kept so that the suite can price a shape
  against the default in one process. (2) In the suite: see below.
- **EXPERIMENT, PROTOTYPE.** Marks in an option's doc: not a default, and
  not promised.

## The suite

- **arm.** One named engine configuration a run measures: a supdb
  configuration or a comparator. The *roster* is the arms of a run.
- **ladder, rung.** The store sizes a run measures, and one of them.
- **scale.** Which ladder: `quick`, `full`, or `ooc` (under a memory
  bound).
- **rep.** One repetition of the arms at a rung.
- **row.** One run's file of raw samples, under `bench/runs/<scale>/`.
- **cell.** One quantity of one arm in one workload at one rung.
- **class.** The machine a row was taken on, by which rows are comparable.
- **gate.** `bench gate`: a row fails where a cell is worse than every row
  in its class's window.
- **band.** The spread of the window's rows a new row is judged against.
- **bank.** Commit a row into `bench/runs/`.
- **floor.** A measurement of the host with no engine in it.
- **pairing.** Two arms alternated in one process (`bench/scripts/pair.sh`).
- **sitting.** One uninterrupted session of alternated runs.
- **control.** What a change cannot reach, read first.
- **guarantee-matched.** Compared at the same promise: *durable* against
  durable, *buffered* against buffered.
- **ordered load, shuffled load.** The same keys loaded in key order and in
  shuffled order. Quoted together.
- **mix.** A workload of YCSB's proportions: `ycsb-A` to `-F`, and `ycsbs-`
  for YCSB's own distributions.
- **acceptable loss.** A quantity the design is willing to lose, stated in
  [`bench/DESIGN.md`](../bench/DESIGN.md) with what it buys.
