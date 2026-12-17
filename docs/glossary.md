# Glossary

The words the code, the tests, the errors and the rules share, each defined
once. A word with two meanings has both, numbered. Each entry ends with
where the word is defined in the source, by the item's name;
`scripts/named.py` holds every name here to the source.
[`docs/design.md`](design.md) uses these words as defined here.

## Data

- **key, value.** A key is a byte string of at most `MAX_KEY_LEN` bytes, a
  value one of at most `MAX_VALUE_LEN`. A key holds values, in the order
  they were appended.
- **run.** (1) A key's values, in order, as one unit: what a read hands
  over and what a segment stores for the key (`Db::read_all`). (2) A *run
  of ordered ingest*: see [The log](#the-log).
- **extent.** One contiguous stretch of a key's run inside a block: which
  block, where, how long, how many values. A key's record carries its
  extents (`index::Ext`).
- **inline run.** A run small enough to be stored in the key's record
  itself, so reading it touches no block (`Ext::INLINE`,
  `Options::inline_bytes`).
- **fixed run.** A run whose values all have one length, stored back to
  back with no length prefixes and read as one copy (`Ext::FIXED`).
- **tombstone.** (1) What a delete writes: a mark that supersedes every
  older value of its key, collected by the merge (`Ext::TOMBSTONE`). (2) In
  the rules of `CLAUDE.md`, any record that a kept copy was dropped.
- **batch.** The writes one commit commits, whole or not at all
  (`Db::commit`).
- **staged.** Written since the last commit and not yet committed
  (`Db::rollback` drops it).
- **commit.** The durability point: the batch is appended to the log and,
  where the sync policy says so, synced. A commit that returns an error has
  committed none of its batch (`Db::commit`).
- **transaction.** A batch built apart from the store and committed as one
  (`Txn`).

## The segment

- **segment.** An immutable file of keys and their runs with its own
  index. Everything sealed is in segments (`Blob` reads one,
  `SegmentWriter` writes one).
- **superblock.** A segment's first 4,096 bytes: the header, written in
  two slots, an extension that says where every region lies, and a run's
  note (`format::SUPER`, `format::SLOT`).
- **records first.** The order of a segment a store writes: the
  superblock page, the key section, the blocks, the block table last
  (`Layout::RecordsFirst`). A reader also reads the shapes a store does
  not write, by offset.
- **magic.** The bytes at the head of a file that say what it is and at
  which version. A magic moves when an older reader would misread the file
  rather than refuse it (`format::MAGIC`).
- **section.** A region of a segment. The *key section* is the key index:
  header, records, fence, directory, hash table and checksum row
  (`flatindex::Header`).
- **record.** One key's entry in the key section: the key, its extents, and
  its inline run where it has one (`flatindex::record_len_tail`).
- **block.** The unit a segment's values are packed, compressed and
  checksummed in. A block holds extents of many keys (`src/block.rs`).
- **chunk.** (1) A fixed-size part of a block's payload, compressed and
  checksummed on its own (`src/block.rs`). (2) Under a cipher, the
  plaintext one stored page of an envelope holds: a page less its tag
  (`crypt::Header`).
- **block table.** The array that says where each block lies
  (`flatindex::block_table_len`).
- **checksum row.** A row of CRC-32C words: one a chunk for the blocks, one
  a piece for the key section (`flatindex::PIECE_SHIFT`).
- **piece.** (1) The part of a key section inside one 16 KiB page of the
  file, the unit its checksum row covers (`flatindex::PIECE_SHIFT`). (2) A
  *level-0 piece*: see [Levels](#levels). (3) *By the piece*: how a byte
  source that cannot lend a whole section lends it (`Bytes::piecewise`).
- **fence.** (1) A partition's boundary: a prefix of the first key above
  it, carried in the segment's name, by which a read picks its partition. A
  fence is only ever widened (`FENCE_MAX`, `State::part_of`). (2) Inside a
  key section, every n-th key copied out so a seek starts near its answer
  (`flatindex::fence_stride`). (3) In a form file, the first key and rank
  of each page (`zpages::ZFence`). (4) A memory fence between two threads,
  in the concurrency rules of `CLAUDE.md`.
- **directory.** The key section's array of record offsets, in key order
  (`flatindex::section_layout`).
- **rank.** A key's position in a segment's key order, from zero.
- **seek.** Finding the rank of the first key at or after a given key
  (`Blob::seek`, `OrdIndex::seek`).
- **ordered index.** A companion file to a segment holding one head a key,
  so a scan's seek compares words where it would walk records. It is made
  from its segment and made again where it is missing (`OrdIndex`).
- **head.** (1) In the ordered index, the eight bytes of a key after the
  segment's common prefix (`src/ordindex.rs`). (2) The first megabyte of a
  one-file store's data file, which no extent is given (`onefile::HEAD`).
- **head reserve.** Room left after the superblock for the block table, the
  checksum row and copies of the fence and directory, so a reader over a
  network opens in one round trip. A segment written for publishing may
  carry one; a store's own carry none (`SegmentWriter::set_head_reserve`,
  `reserve::Planner`).
- **probe, wave.** A sparse reader's *probe* is the leading bytes its open
  must see; a *wave* is one round of range fetches. An open that the head
  reserve covers is one wave (`blob::open_probe`, `SparseBlob`).
- **Bloom filter.** A blocked filter over a level-0 piece's keys, so a read
  skips a piece that does not hold its key. It is held in memory: handed
  over by the piece's writer at its landing, made by a walk of the piece at
  open, or taken from its ordered index's facts. Partitions carry none
  (`BlockedBloom`).
- **facts.** What a level-0 piece's ordered index carries where the store
  checks its keys at first read: the piece's Bloom, its tombstone flags and
  its checksum row's CRC, so the open need not walk the piece unverified
  (`piece_facts`).
- **key check.** When a key section's checksum row is verified: at the
  open, piece by piece at the first read that touches each, or never
  (`KeyCheck`, `Options::key_check`).
- **seed.** (1) Two words a segment's key section carries, under which its
  keys hash, so keys cannot be chosen in advance to share a slot
  (`flatindex::Seed`). (2) A log file's, drawn from its id, which every
  commit frame's check and every page header's is xored with, so a frame
  of another file, or of the file's last life, fails there (`wal_seed`).
- **the three readers.** `Blob` over a source that lends, `Blob` over one
  that copies, and `SparseBlob`, which fetches only what a read plans. They
  are tested against each other (`tests/blob.rs`).
- **byte source.** What a reader reads a segment through: a mapping, bytes
  in memory, a page cache over a network, an envelope (`Bytes`,
  `MmapBytes`, `VecBytes`).
- **lend, slice.** A byte source *lends* when it hands out a borrow of its
  own memory and copies nothing (`Bytes::slice_at`). A reader that borrows
  everything is *zero-copy* (`Blob::zero_copy`). See also *lend* under
  [Forms](#forms).

## Levels

- **level-0 piece.** A segment a seal wrote: it may overlap other pieces,
  and a Bloom filter guards it. Named `pcs-` or `seg-` (`PieceWriter`).
- **tail.** The level-0 pieces over the partitions, kept few by the merge
  (`Options::l0_trigger`).
- **partition.** A segment a merge wrote, or a piece promoted: partitions
  are disjoint by key range and together cover the key space. Named `par-`,
  with its fences in the name (`Options::partition_bytes`).
- **merge.** Rewriting pieces and the partitions under them into new
  partitions. A *range merge* rewrites only the ranges it chose
  (`MergePlan`, `Merging`).
- **promotion.** A piece whose keys all lie above its partition's last key
  becomes a partition by rename, with nothing rewritten
  (`Options::promote`).
- **bare.** Of a record: holding no value. A merge writes none; a
  partition the slot does not mark clean is walked for one at open
  (`Seg::bare`).
- **job.** One piece of the segment work's background work: a merge, or a
  form file's build (`MergePlan`, `ZJob`).

## The log

- **log, WAL.** The files, `wal-<n>`, a commit appends to (`Wal`).
- **frame.** One record of the log: a put, a delete or a commit. A batch is
  the frames up to a commit frame (`WAL_PUT`, `WAL_DEL`, `WAL_COMMIT`).
- **sequence.** The number each logged record takes, continuous across the
  log's files and across runs of ordered ingest. A manifest says which
  sequence its segments cover (`Manifest::covered`).
- **page.** (1) The log is laid in 4,096-byte pages, each beginning with a
  header that names the sequence a sync had made durable when the page was
  begun (`WAL_PAGE`, `WAL_PAGE_HEAD`). (2) One page of a paged scan
  (`Page`, `Reader::scan_page`).
- **torn.** Cut short by a crash. A *torn tail* is a last batch whose check
  fails: replay stops before it. A torn manifest slot is ignored for the
  other slot (`Sealed::Torn`).
- **loose, chained.** A log file is *loose* when the file before it still
  held frames no sync had covered when it began, and *chained* when
  everything before it was synced; *loose behind a run* when a run closed
  before it with records no sync covered. The kind byte after the file's
  magic says which, and so what a gap at the file's start means
  (`WAL_LOOSE`, `WAL_CHAINED`, `WAL_LOOSE_RUN`).
- **recycle, spare.** A retired log file kept (a *spare*, `spare-<id>`)
  and taken again as a later log file, its header written over its last
  life's, and under `SyncPolicy::Always` written ahead of the commits, so
  a commit's sync writes over blocks already allocated
  (`Options::recycle_wal`, `Options::wal_ahead_bytes`).
- **aside.** A copy of a log file whose first sector read zero, kept beside
  the store and never replayed (`wal-<id>.aside`).
- **rotation.** The live log file swapped for the next one, by size
  (`Db::rotate_wal`).
- **sync policy.** When a commit syncs: at every commit, at every n-th, or
  only when asked (`SyncPolicy`).
- **held log.** Under `SyncPolicy::Explicit` a commit's frames stay in the
  process, a *held batch*, until a sync, a rotation or a cap writes them. A
  held batch a durable manifest covers is dropped unwritten. Writing the
  held batches to the file is a *spill* (`WalHeld`,
  `Options::wal_hold_bytes`).
- **barrier.** A sync the device must complete: of a file's data, or of the
  directory to make a name durable, a *directory barrier* (`Db::owes_sync`).
- **presync.** The sync of a closing run's records that the writer makes on
  its own thread while the seal thread finishes the file
  (`a_failed_presync_is_the_flushs_answer`).
- **run of ordered ingest.** Keys arriving above the store's greatest go to
  a segment open for append, one sync a commit, and not to the log. The
  file is a *run* until it closes and joins as a piece
  (`Options::direct_ingest`, `Direct`).
- **commit marker.** What closes a batch inside a run's file, as a commit
  frame closes one in the log. Each names what a returned sync of the file
  had covered, so an open refuses a run cut short of it
  (`DIRECT_MARK_NAMED`).
- **run note.** The 32 bytes in a run's superblock page, twice, that say
  the sequence the run starts at, its seed and whether everything before it
  was synced as it began (`run_note`).
- **coverage file.** An empty file, `cov-<a>-<b>`, that says a piece an
  open took from a run holds the sequences from `a` to below `b`
  (`Db::cov_name`).
- **greatest key.** The largest key the store has been written, deletes
  included; a key must be above it to join a run (`Db::max_key`).
- **replay.** At open, applying every batch of the log that no manifest
  covers (`Wal::replay`).
- **sweep.** (1) At open, removing files the manifest does not name
  (`Db::open`). (2) Freeing retired structures that no pinned reader can
  still hold (`RetireList::sweep`).

## Tables and seals

- **memtable, table.** Where unsealed writes live in memory (`MemTable`).
- **live table.** The table being written (`State::mem`).
- **frozen table.** A table handed to a seal: nothing writes it, and it
  stays readable until its seal lands (`State::frozen`, `FROZEN_CAP`).
- **shared table.** A live table that handles on any thread write, an
  experiment. Its write locks are *stripes* (`SharedTable`,
  `Options::shared_writers`).
- **seal.** (1) Writing a frozen table out as a segment, on a *seal
  thread*, off the commit path. The *seal threshold* is the table size at
  which a commit starts one (`Db::seal`, `Options::seal_bytes`,
  `Reader::seal_threshold`). (2) Under a cipher, *sealed* means encrypted
  and authenticated (`WAL_HEAD_SEALED`).
- **landing.** The segment work taking a finished seal or merge into the
  store. A seal lands twice: *readable*, when its segment is published to
  readers and its table retired, and *durable*, when its sync has returned
  and a manifest names it. Seals land in the order they were handed
  (`Maint::land_front_readable`, `Db::land_seal`).
- **settle.** (1) Wait for the seals and merges in flight (`Db::settle`).
  (2) Filing recent writes into the block cache's forms
  (`Reader::settle_pending`, `tests/settle.rs`).
- **the segment work.** Everything that changes the set of segments: seals'
  landings, merges, promotions, manifests. One of the two publishers
  (`Maint`).
- **retire.** Take out of use what something newer has replaced: a log file
  a durable manifest covers, a merge's inputs, a replaced state
  (`Maint::retire_covered`, `Maint::retire_seg`, `RetireList`).
- **owed.** Left for a later step and recorded where it was left: a sync
  not yet made, a fill not yet done (`Db::owes_sync`).
- **kept, lost.** A failed sync or barrier of any of the store's files, a
  seal that fails at any step, or a write of the log that cannot be cut
  back is *kept*: stored as the store's lost durability and answered, in
  the first failure's words, to every later commit, `sync`, `flush` and
  `settle` until the store is reopened. Nothing is retried; reads go on
  (`Db::lost`, `Db::keep_lost`, `KEPT_SYNC`).
- **wedge.** The segment work's kept failure: its seal queue stops, no
  manifest is written, and the writer takes the failure as its own at its
  next look (`Shared::wedge`, `Db::keep_wedged`).
- **guard, dir-lost.** Where the directory's sync a new log file's or
  run's name needs fails, each such name is given a *guard*, a hard link
  `<name>.guard`, and the directory is synced again; an open gives a
  guarded file whose own name a cut took its name back. Where no guard can
  be made, the failure is kept, and the empty file `dir-lost` asks the next
  open to guard and sync (`Db::guard_names`, `DIR_LOST_MARK`).

## The manifest and the open

- **manifest.** The list of the store's live segments and the log sequence
  they cover. What it names is the store; what it does not is swept
  (`Manifest`).
- **slot.** (1) One of the two files, `manifest` and `manifest.alt`, a
  manifest is written to. A publish never writes the slot holding the
  newest manifest known durable (`SlotChoice`). (2) A reader's place in the
  reader table, where it records its pin (`Readers::pin`). (3) A place in a
  key section's hash table, which a key's seeded hash picks.
- **pending.** Of a name in a slot: a segment named at its seal's landing
  before its sync, which the open takes only once it reads back whole. An
  arm (`Options::manifest_pending`).
- **needs log.** The oldest log file a slot needs; an open refuses a store
  that lacks it (`Manifest::needs_log`).
- **fall back.** An open taking the older slot because the newer fails its
  check (`MANIFEST_SLOTS`, `Db::open`).
- **store format version.** One number for the layout of a store's files,
  recorded in every manifest slot: 4 for a store of files, 5 for one kept
  in one file. An open also reads 2, a store of files, and 3, one in one
  file, and rewrites their slots at 4 or 5; it refuses any other, version 1 and a
  store with no slot among them, with an error that names the store's
  version and the ones it reads, before it changes anything
  (`STORE_FORMAT`, `STORE_FORMAT_ONE`, `STORE_FORMAT_OLDEST`,
  `MANIFEST_VERSIONS_OF_1`). `docs/layout.md` gives formats 4 and 5 to the
  byte.
- **refused.** Of an open: ended with an error that names what it found,
  before anything in the directory is changed, so the directory is left as
  found (`check_store_format`, `Wal::behind_mark`).
- **lock.** The file `LOCK`, held under `flock` while a store is open
  (`StoreLock`).
- **checkpoint.** The store as of the call, made a store of its own at
  another path (`Db::checkpoint`).
- **crash.** For tests: the store left as a killed process leaves it
  (`Db::crash`).
- **one-file.** A store whose segments, ordered indexes and form files are
  extents of one *data file*, `store.one`, listed by each slot's *table of
  places*, and not files of their own; an experiment
  (`Options::one_file`, `onefile::One`).
- **fitted name.** A short name the door gives a file whose name is too
  long for a directory; the manifest holds the whole name (`vault::fitted`).

## Forms

- **form.** (1) A representation of a partition's records. The *raw form*
  is the segment itself; a second form is derived from it and may be
  dropped and built again (`ZPages`). (2) In the block cache, a built
  block (`Cached`).
- **raw form.** The segment as written. Every path can read it, and every
  other form falls back to it (`zselect::GATE_RAW`).
- **compact form, z form, block form.** A partition's records in groups
  that each compress into one 4,096-byte page. It costs CPU on a read and
  saves page faults. Beside the stride form it is called the *block form*
  (`zpages::ZPAGE`, `src/db/zpages.rs`).
- **form file.** The file that holds a partition's compact form, named
  `zpg-` (`ZFile`).
- **group.** (1) The records compressed together inside a form file's page
  (`zpages::ZMAX_GROUPS`). (2) A check group: see [Checks](#checks). (3)
  The memory control group a process runs in.
- **trailer.** A form file's last page: what it holds and which segment it
  was made from (`zpages::Trailer`).
- **attach.** Opening a form file, checking it against its segment and
  putting it in service (`ZFile::attach`).
- **stride form.** A form file's other body, for a partition whose keys are
  an exact run of numbers and whose values have one width: a value lies at
  its rank times the width, and nothing is searched (`ZStride`,
  `zpages::StrideTrailer`). The `stride` group runs the tests with it
  forced (see *switch*); a key section's fence has a stride of its own
  (*fence* (2)).
- **convert.** (1) Move a partition between the stride form and the block
  form as its reads change; each move is a build (`ZFile::stride_heat`,
  `Options::zpages_stride_convert`). (2) In the block cache, turn a sparse
  form a settle grew dense into a merged copy (`settle_converted`).
- **warm.** Read a form file into the page cache once it is attached, on
  the builder's thread at idle priority, so a restarted store's first
  reads of it do not fault (`zfile::warm_file`, `Options::zpages_warm`).
- **hot raw.** Under the controller, with the compact form serving, the
  partitions whose reads cost the most served from the raw form instead,
  within the memory budget (`Options::zpages_hot_raw`).
- **sparse.** (1) The stride form for keys with gaps
  (`zpages::StrideSparse`). (2) A reader that fetches only the ranges a
  read plans (`SparseBlob`). (3) A block cache form that holds a few keys
  over a partition's own (`Cached::Sparse`).
- **gate.** (1) The store-level word that says which form reads are served
  from (`ZGate`). (2) A check: see [Checks](#checks). (3) The suite's gate:
  see [The suite](#the-suite).
- **controller, selector.** The state machine behind `ZPages::Auto` that
  sets the gate from what the store measures about itself (`ZSelect`). Its
  phases are fits, suspect, building, compact and trial (`zselect::Phase`).
- **census.** The controller's count of operations and major faults,
  taken by the handles (`zselect::Input`).
- **trial.** The controller serving the raw form again, form files still
  attached, to see whether it now fits (`Phase::Trial`).
- **dwell.** The least time between two switches of the gate
  (`ZSelect::dwell`).
- **memo.** A handle's cache of decoded groups (`ZMemo`).
- **cursor.** A position in a form file for a walk a key at a time
  (`ZCursor`).
- **out of service.** Of a form file: a check failed, and reads go to the
  raw form (`ZRead::Out`).
- **stand down.** Of a mechanism: switched off while another is in use.
- **block cache.** Merged copies of the partition blocks that scans read
  over unsealed keys, so a scan walks one sorted copy. Each built block is
  a form: *clean*, no unsealed key in it, the partition walked as it is;
  *sparse*, a few slipped in at their ranks; a merged copy where they are
  dense; or *wide*, the open last block, whose sources are merged as they
  are walked (`Cached`, `Options::scan_block_cache`, `BlockTable`).
- **shed.** Drop a built block of the block cache past its budget, the
  least recently touched of a few sampled; a scan that wants it builds it
  again (`Options::scan_cache_bytes`).
- **upkeep.** Keeping the block cache's forms and the scan snapshot current
  with each commit's writes (`Upkeep`, `FormsState`).
- **lend.** (1) The writer handing its upkeep to the upkeep thread through
  one atomic word, and taking it back (`Lend`). (2) A byte source handing
  out a borrow: see [The segment](#the-segment). (3) Under a cipher, the
  cache handing a reader plaintext it must not free while the reader holds
  it (`Reader::unlent`).
- **look.** A periodic check a thread makes between units of its work: the
  upkeep's, the controller's, a builder's (`Reader::looks`).
- **ahead.** Asking for bytes or work before the walk reaches them: an
  advice to the kernel, or a builder running before a reader
  (`MERGE_AHEAD_WINDOW`, `Ahead`).
- **trim.** Give the allocator's free pages back to the system, on a thread
  of its own, once forms freed enough (`trim_free_memory`, `heap::trim`).
- **fill.** (1) Packing records into a form file's page
  (`zpages::fill_page`). (2) Building a block cache form
  (`FormsState::fill_owed`).
- **rest.** Under a cipher, a point where a thread holds nothing the cache
  lent it, so the cache may give memory back (`Hold::rest`).
- **lean.** (1) The memtable's short path for a key whose record holds its
  values (`LeanRead`). (2) In measuring, the drift a sitting shows between
  identical arms.

## Readers and publishing

- **state.** What a reader reads: the live segments and tables as of one
  publish (`State`).
- **publish.** Replace the state with a new one, by one compare-and-swap.
  The writer and the segment work both publish (`Db::swap_state`).
- **pin.** A reader recording the epoch it read at, for the length of an
  operation (`Readers::pin`).
- **epoch.** A counter bumped at each publish that replaces something. What
  was replaced is freed once no reader is pinned before the bump
  (`Readers`).
- **quiet sweep.** The sweep a background thread makes once, before it
  sleeps, over every list of what is retired, so nothing waits on a
  sleeper to be freed (`Shared::sweep_quiet`).
- **handle.** The read API on another thread (`Reader`, `Db::reader`).
- **snapshot.** (1) The store as of now, held until released
  (`Reader::snapshot`). (2) The *scan snapshot*: the unsealed keys, sorted,
  for scans (`Snapshot`).
- **isolation.** What a handle sees of the writer: every commit, a held
  snapshot, or the staged batch as well (`Isolation`).
- **read-modify-write.** Read a key and put a value with no write of the
  key between (`Reader::rmw`).

## Encryption

- **in the clear.** Of a store: under no key (`Encryption::None`).
- **envelope.** A finished file wrapped so that its bytes are hidden and
  any change is refused: a header, then chunks each under its own tag
  (`crypt::Header`, `crypt::Aead`).
- **marker.** (1) The file `supdb.cipher`, which says a store is under a
  cipher and holds its wrapped key (`vault::MARKER`). (2) A *commit
  marker*: see [The log](#the-log).
- **vault.** The module a store under a cipher keeps its files through
  (`src/db/vault.rs`).
- **door.** The rule that every file, mapping, advice, sync and `/proc`
  read in the library goes through seven modules: `vault`, `bytes`,
  `pager`, `crypt`, `dirkey`, `blocks` and `onefile`
  (`scripts/door/`, `tests/data/door.txt`).
- **wall.** The rule that no form module names the encryption and no
  encryption module names a form (`tests/data/couplings.txt`).
- **pager.** The cache of plaintext a store under a cipher reads through
  (`Pager`).
- **unit.** What the pager gives back at once: a megabyte of chunks
  (`pager::unit_chunks`).
- **evictor.** The pager's thread that gives units back
  (`Pager::mark_dropped`).
- **hold.** What a thread with no reader slot takes so the evictor waits
  for it (`pager::Hold`).
- **room.** (1) The memory the process may still use, as the platform
  reports it (`pager::Room`). (2) In a one-file store, free space a writer
  is given (`One::expect`).
- **budget.** A bound in bytes on what one owner may hold
  (`StoreCipher::cache_bytes`, `Options::scan_cache_bytes`).
- **memory file.** A file being written under a cipher, held in memory
  until it is finished and has its envelope (`Vault::persist`).
- **rewrap.** Hand a store from one of the caller's keys to another by
  rewriting the one wrapped key (`vault::rewrap`).
- **key wrap.** How the caller's key protects the store's own key: any
  cipher of the caller's, or a key service's wrap (`crypt::KeyWrap`).
- **mark.** (1) A *cipher mark*: the store's id and a sequence below which
  every commit was durable when a call that promised it returned, kept by
  the caller and handed back to the open, which refuses a store taken back
  past it or another store (`CipherMark`, `StoreCipher::expect`). (2) The
  file `supdb.cipher`: see *marker*.
- **key id.** The caller's name for its key, stored unencrypted
  (`vault::key_id`).

## Checks

- **gate.** The checks a change must pass (`scripts/check.sh`).
- **group.** One named part of the gate: `build`, `test`, `stride`,
  `onefile`, `lint`, `wasm`, `bench`, `lists`, and those outside the default
  set.
- **base.** The commit a change is made on (`scripts/base.sh`).
- **lists.** The lists under `tests/data` that may only shrink. A *raise* is
  a growth declared in `scripts/raises.txt` (`scripts/ratchet.py`).
- **cost.** The group that counts, by function, the instructions a store in
  the clear pays an operation, against the base (`scripts/cost.sh`).
- **switch.** An environment variable that reruns the tests in another
  shape: the `stride` group sets `SUPDB_TEST_STRIDE`, the stride form
  forced, and the `onefile` group `SUPDB_TEST_ONEFILE`, the store in one
  file.
- **arm.** (1) An option kept so that the suite can price a shape against
  the default in one process (`Options`). (2) In the suite: see below.
- **experiment, prototype.** Marks in an option's doc, `EXPERIMENT` and
  `PROTOTYPE`: not a default, and not promised.
- **cut, power cut.** The tests' file layer under the whole test binary
  keeps of each file and directory only what a sync covered; a *cut* at a
  step lays in the store's directory a state a power cut could leave,
  dropped or torn by 512-byte sector. It fails a sync as Linux does
  (`tests/cutfs`, `Session::cut_at`, `Mode::Tear`, `tests/power.rs`).
- **step.** A call the cut layer numbers: a write, a truncation, a sync, a
  rename, an unlink, a link or a `mkdir` (`Session::steps`).
- **model, litmus.** A *model* runs a lock-free protocol's own code under
  the model checker [loom](https://github.com/tokio-rs/loom) across every interleaving its bounds admit
  (`src/db/loom_models.rs`, `sh scripts/check.sh loom`); a *litmus* is a
  test of one ordering that fails without the fence it holds
  (`quiet_litmus`).
- **fixture.** A store checked in under `tests/data` to be read by each
  release: `tests/data/v0.1.0` of format 2, `tests/data/v4` of formats 4
  and 5, clean and killed.
- **second reader.** A reader of a store written from `docs/layout.md`
  alone, which reads the fixtures in the `lists` group (`scripts/layout.py`).

## The suite

Each is specified in [`bench/DESIGN.md`](../bench/DESIGN.md).

- **arm.** One named engine configuration a run measures: a supdb
  configuration or a comparator. The *roster* is the arms of a run
  (`bench/src/engines.rs`).
- **ladder, rung.** The store sizes a run measures, and one of them.
- **scale.** Which ladder: `quick`, `full`, or `ooc`, under a memory bound.
- **rep.** One repetition of the arms at a rung.
- **row.** One run's file of raw samples, under `bench/runs/`
  (`bench/src/row.rs`).
- **cell.** One quantity of one arm in one workload at one rung.
- **class.** The machine a row was taken on, by which rows are comparable.
- **gate.** A row fails where a cell is worse than every row in its
  class's window (`bench/src/gate.rs`).
- **band.** The spread of the window's rows a new row is judged against.
- **bank.** Commit a row into `bench/runs/`.
- **floor.** A measurement of the host with no engine in it.
- **pairing.** Two arms alternated in one process
  (`bench/scripts/pair.sh`).
- **sitting.** One uninterrupted session of alternated runs.
- **control.** What a change cannot reach, read first.
- **guarantee-matched.** Compared at the same promise: durable against
  durable, buffered against buffered.
- **ordered load, shuffled load.** The same keys loaded in key order and in
  shuffled order. Quoted together.
- **mix.** A workload of [YCSB](https://github.com/brianfrankcooper/YCSB)'s proportions, `ycsb` over the key space and
  `ycsbs` under YCSB's own distributions.
- **acceptable loss.** A quantity the design is willing to lose, stated
  with what it buys.
