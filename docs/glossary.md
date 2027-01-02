# Glossary

The words the code, the tests, the errors and the documents share. Where the
literature has a term for the thing, the entry gives it first. A word with
two meanings has both, numbered. A name in parentheses is where the word is
defined in the source, and `scripts/named.py` holds every such name to the
source. [`docs/design.md`](design.md) explains how the parts work together.

## The standard terms

| standard term | the word here | what is different |
|---|---|---|
| LSM-tree | the store | two levels; level 1 is routed by key range and has no filters |
| value list of a key | run | a key holds an ordered list of values, not one; a *sorted run* is never called a run here |
| WAL record | frame | |
| active memtable | live table | a hash table, not ordered |
| immutable memtable | frozen table | |
| memtable flush | seal | the output is cut at the level-1 boundaries, so one flush writes a file for each range it touches |
| SSTable | segment | indexed by a hash table, small values stored in the index |
| L0 SSTable | piece, level-0 piece | |
| L1 SSTable | partition | |
| partition boundary, separator key | fence | a shortened prefix of the first key above the partition |
| compaction | merge | from level 0 into level 1, or of small partitions into one |
| trivial move | promotion | pieces of ascending keys become partitions by link |
| bulk or direct ingestion | run of ordered ingest | detected by the store, and each commit to it is as durable as the sync policy makes it |
| version, superversion | state | |
| installing a version | landing | in two steps, readable and then durable |
| manifest | manifest | written whole into two slots in turn, not a log of edits |
| page cache, buffer pool | page cache | the kernel's, through `mmap` |
| cache of merged scan results | block cache | holds no disk blocks |
| alternative physical layout, materialized copy | form | derived from a partition, and dropped at will |
| layout advisor, online physical design | controller | one state machine a store |
| epoch-based reclamation | pin, epoch | |
| read view, session | handle | |
| checkpoint by hard link | checkpoint | |

The symbols of the [cost tables](design.md#amplification):

| symbol | what it counts |
|---|---|
| *N*, *D* | the keys a store holds, and their key and value bytes |
| *B* | keys a page of 4,096 bytes |
| *k* | keys a scan reads |
| *M_t* | the seal threshold, in key and value bytes (`Reader::seal_threshold`) |
| *M_p* | the memory for file pages, in the controller's model |
| *L*, *R*, *M* | another LSM-tree's levels, the ratio between their sizes, and its filters' bits |
| *h* | a B-tree's height |

## Data

- **key, value.** Byte strings of at most `MAX_KEY_LEN` and `MAX_VALUE_LEN`
  bytes. A key holds values in the order they were appended.
- **run.** (1) A key's list of values, read and stored as one unit
  (`Reader::read_all`). (2) A *run of ordered ingest*: see [The log](#the-log).
- **extent.** One contiguous stretch of a key's run inside a block
  (`index::Ext`).
- **inline run.** A run small enough to be stored in the key's index record,
  so reading it touches no block (`Ext::INLINE`, `Options::inline_bytes`).
- **fixed run.** A run whose values all have one length, stored back to back
  without length prefixes (`Ext::FIXED`).
- **tombstone.** (1) A deletion marker: it supersedes every older value of
  its key, and a merge drops it. A `put` of a key that may have older values
  writes one under its value (`Ext::TOMBSTONE`). (2) In the rules of
  `CLAUDE.md`, any record that a kept copy was dropped.
- **batch.** The writes one commit commits, whole or not at all
  (`Db::commit`).
- **staged.** Written since the last commit and not yet committed
  (`Db::rollback` drops it).
- **commit.** The durability point: the batch is taken whole, and written and
  synced as the sync policy says (`Db::commit`).
- **transaction.** A batch built apart from the store and committed as one
  (`Txn`).

## The segment

- **segment.** An SSTable: an immutable file of keys and their runs with its
  own index (`Blob` reads one, `SegmentWriter` writes one).
- **superblock.** A segment's first 4,096 bytes: a header, written twice,
  and an extension that says where every region lies (`format::SUPER`).
- **records first.** The order of a segment whose runs lie mostly in its
  records: superblock, key section, blocks, block table
  (`Layout::RecordsFirst`). A seal and a merge write the blocks ahead of the
  key section where they outweigh its records (`Layout::RecordsHeld`), and
  with `Options::inline_bytes` at 0 the blocks always come first
  (`Layout::BlocksFirst`).
- **magic.** The bytes at the head of a file that say what it is and at
  which version (`format::MAGIC`).
- **key section.** The index: header, records, fence, directory, hash table
  and checksum row (`flatindex::Header`).
- **record.** One key's entry in the key section: the key, its extents, and
  its inline run where it has one (`flatindex::record_len_tail`).
- **directory.** The key section's array of record offsets, in key order
  (`flatindex::section_layout`).
- **block.** The unit a segment's larger values are packed, compressed and
  checksummed in. A block holds runs of many keys (`src/block.rs`).
- **block table.** The array that says where each block lies
  (`flatindex::block_table_len`).
- **chunk.** (1) A fixed-size part of a block, compressed and checksummed on
  its own (`src/block.rs`). (2) Under a cipher, the plaintext one page of an
  envelope holds (`crypt::Header`).
- **checksum row.** An array of CRC-32C words: one a chunk for the blocks,
  one a piece for the key section (`flatindex::PIECE_SHIFT`).
- **piece.** (1) A *level-0 piece*: see [Levels](#levels). (2) The part of a
  key section inside one 16 KiB page of the file, which one checksum covers
  (`flatindex::PIECE_SHIFT`). (3) *By the piece*: how a byte source that
  cannot lend a whole section lends it (`Bytes::piecewise`).
- **fence.** (1) A separator key: a partition's boundary, a prefix of the
  first key above it, by which a read picks its partition. It is carried in
  the segment's name, and is only ever widened (`FENCE_MAX`,
  `State::part_of`). (2) Inside a key section, every n-th key copied out so
  that a search starts near its answer (`flatindex::fence_stride`). (3) In a
  form file, the first key and rank of each page (`zpages::ZFence`). (4) A
  memory fence, in the concurrency rules of `CLAUDE.md`.
- **rank.** A key's position in a segment's key order, from zero.
- **seek.** Finding the rank of the first key at or after a given key
  (`Blob::seek`, `OrdIndex::seek`).
- **ordered index.** A file beside a segment holding one head a key in key
  order, so a scan's seek compares words and not records. It is made from
  its segment, and made again where it is missing (`OrdIndex`).
- **head.** (1) In the ordered index, the eight bytes of a key after the
  segment's common prefix (`src/ordindex.rs`). (2) The first megabyte of a
  one-file store's data file (`onefile::HEAD`).
- **head reserve.** Room after the superblock for copies of the small
  regions, so a reader over a network opens in one round trip. Segments
  written for publishing may carry one; a store's own carry none
  (`SegmentWriter::set_head_reserve`, `reserve::Planner`).
- **probe, wave.** A sparse reader's *probe* is the leading bytes its open
  must see; a *wave* is one round of range fetches (`blob::open_probe`,
  `SparseBlob`).
- **Bloom filter.** A blocked Bloom filter over a level-0 piece's keys, held
  in memory, so a read skips a piece that does not hold its key. Partitions
  carry none (`BlockedBloom`).
- **facts.** What a piece's ordered index stores so that an open need not
  walk the piece: its Bloom filter, its tombstone flags and its checksum
  row's CRC (`piece_facts`).
- **key check.** When a key section's checksums are verified: at the open,
  at the first read that touches each piece, or never (`KeyCheck`,
  `Options::key_check`).
- **seed.** (1) The secret a segment's keys are hashed under, so keys cannot
  be chosen in advance to collide (`flatindex::Seed`). (2) A value drawn
  from a log file's id and mixed into its checks, so a frame of another file
  fails there (`wal_seed`).
- **byte source.** What a reader reads a segment through: a mapping, bytes
  in memory, a page cache over a network, an envelope (`Bytes`,
  `MmapBytes`, `VecBytes`).
- **lend.** (1) Of a byte source: to hand out a borrow of its own memory and
  copy nothing (`Bytes::slice_at`). A reader that only borrows is
  *zero-copy* (`Blob::zero_copy`). (2) The writer handing its upkeep to the
  upkeep thread through one atomic word, and taking it back (`Lend`). (3)
  Under a cipher, the cache handing a reader plaintext it must not free
  while the reader holds it (`Reader::unlent`).
- **the three readers.** `Blob` over a source that lends, `Blob` over one
  that copies, and `SparseBlob`, which fetches only what a read plans. They
  are tested against each other (`tests/blob.rs`).

## Levels

- **level-0 piece.** An L0 SSTable: a segment a seal wrote. It may overlap
  other pieces, and a Bloom filter guards it. Named `pcs-` where it was cut
  at the partitions' fences or at the key section's limit, else `seg-`
  (`PieceWriter`).
- **tail.** The level-0 pieces, taken together. The merge keeps them few
  (`Options::l0_trigger`).
- **partition.** An L1 SSTable: a segment a merge wrote, or a piece
  promoted. Partitions are disjoint by key range and together cover the key
  space. Named `par-` (`Options::partition_bytes`).
- **merge.** A compaction: pieces and the partitions under them rewritten
  into new partitions, for the ranges that are due, or small partitions side by
  side rewritten into one (`MergePlan`, `Merging`, `Maint::join_ranges`).
- **promotion.** A trivial move: a piece whose keys all lie above its
  partition's last key becomes a partition by link (`Maint::promote_ranges`).
- **bare.** Of a record: holding no value. A partition holds none
  (`Seg::bare`).
- **job.** One unit of background work: a merge, or a form file's build
  (`MergePlan`, `ZJob`).

## The log

- **log.** The write-ahead log: the files, `wal-<n>`, a commit appends to
  (`Wal`).
- **frame.** One record of the log: a put, a delete or a commit
  (`WAL_PUT`, `WAL_DEL`, `WAL_COMMIT`).
- **sequence.** The log sequence number each record takes, continuous across
  the log's files and the runs of ordered ingest. A manifest says which
  sequence its segments cover (`Manifest::covered`).
- **page.** (1) 4,096 bytes of the log, beginning with a header that names
  the sequence that was durable when the header was last written (`WAL_PAGE`,
  `WAL_PAGE_HEAD`). (2) One page of a paged scan (`Page`,
  `Reader::scan_page`).
- **torn.** Cut short by a crash. A *torn tail* is a last batch whose check
  fails, where replay stops. A torn manifest slot is passed over for the
  other (`manifest_read_all`).
- **sync policy.** When a commit syncs: at every commit, at every n-th, or
  only when asked (`SyncPolicy`).
- **rotation.** The live log file swapped for the next one, by size
  (`Db::rotate_wal`).
- **recycle, spare.** One retired log file is kept as a *spare* and written over
  as a later log file, so a commit's sync finds its blocks already allocated
  (`Options::wal_ahead_bytes`).
- **loose, chained.** A log file is *chained* when everything before it was
  synced as it began, and *loose* when it was not. The kind byte after its
  magic says which, and so what a gap at its start means (`WAL_LOOSE`,
  `WAL_CHAINED`, `WAL_LOOSE_RUN`).
- **aside.** A copy of a log file whose first sector read zero, kept beside
  the store and never replayed (`wal-<id>.aside`).
- **held log.** Under `SyncPolicy::Explicit` a commit's frames stay in the
  process, a *held batch*, until a sync, a rotation or a cap writes them,
  which is a *spill*. A held batch that a durable manifest covers is dropped
  unwritten (`WalHeld`, `Options::wal_hold_bytes`). Under
  `SyncPolicy::Unlogged` a commit has no frames.
- **barrier.** A sync the device must complete: of a file's data, or of the
  directory to make a name durable (`Db::owes_sync`).
- **run of ordered ingest.** Direct ingestion: keys arriving above the
  store's greatest go to a segment open for append, synced as the sync policy
  says, and in the clear not to the log. The file is a *run* until it closes
  and joins level 0 (`Options::direct_ingest`, `Direct`).
- **commit marker.** What closes a batch inside a run's file, as a commit
  frame closes one in the log (`DIRECT_MARK_NAMED`).
- **run note.** 32 bytes in a run's superblock page, written twice, that say
  the sequence the run starts at, its seed, and whether everything before it
  was synced as it began (`run_note`).
- **coverage file.** A file, `cov-<a>-<b>`, that says a piece an open made
  from a run holds the sequences from `a` to below `b`. It holds the run's
  first key under a CRC (`Db::cov_name`).
- **greatest key.** The largest key the store has been written, deletes
  included. A key must be above it to join a run (`Db::max_key`).
- **replay.** Log recovery: at open, applying every batch no manifest covers
  (`Wal::replay`).
- **sweep.** (1) At open, removing files the manifest does not name
  (`Db::open`). (2) Freeing retired structures that no pinned reader can
  still hold (`RetireList::sweep`).

## Tables and seals

- **table.** A memtable: unsealed writes in memory (`MemTable`).
- **live table.** The active memtable (`State::mem`).
- **frozen table.** An immutable memtable: nothing writes it, and it stays
  readable until its seal lands (`State::frozen`, `FROZEN_CAP`).
- **shared table.** A live table that handles on any thread may write, in a
  store that takes each write by itself (`Atomicity::Write`, `SharedTable`).
  Each key's write lock is a word of its record (`MemTable::key_cells`).
- **marks.** Bits beside a shared table's index, one set by each key's hash
  before the key can be found there. A read asks them first and goes below the
  table where its key's is not set (`Index::may_hold`).
- **seal.** (1) A memtable flush: a frozen table written out as segments on
  a *seal thread*, off the commit path. The *seal threshold* is the size at
  which a commit starts one, and it grows with the store (`Db::seal`,
  `Options::seal_bytes`, `Reader::seal_threshold`). (2) Under a cipher,
  *sealed* means encrypted and authenticated (`WAL_HEAD_SEALED`).
- **landing.** Installing the output of a seal or a merge in the state. A
  seal lands twice: *readable*, when its segments are published, their syncs
  returned or their bytes copied in memory (`Options::drain_lands_copied`),
  and *durable*, when a manifest names them. Seals
  land in the order they were handed (`Maint::step_front`,
  `Db::land_seal`).
- **the segment work.** The background thread that changes the set of
  segments: landings, merges, promotions, manifests (`Maint`).
- **settle.** (1) Wait for the seals and merges in flight, and merge what
  was put off and what is due by its deletes (`Db::settle`).
  (2) File recent writes into the block cache (`Reader::settle_pending`,
  `tests/settle.rs`).
- **retire.** Take out of use what something newer has replaced
  (`Maint::retire_covered`, `Maint::retire_seg`, `RetireList`).
- **owed.** Left for a later step and recorded where it was left: a sync not
  yet made, a fill not yet done (`Db::owes_sync`).
- **kept, lost.** A failure [answered until the store is
  reopened](rust.md#commits) (`Db::lost`, `Db::keep_lost`). The segment work's
  own is a *wedge* (`Shared::wedge`).
- **guard, dir-lost.** Where the directory's sync for a new log file's or
  run's name fails, the name is given a second entry, the *guard*
  `<name>.guard`, and the directory is synced again; an open gives a guarded
  file its name back. Where that fails too the failure is kept, and the
  empty file `dir-lost` tells the next open, which makes the names anew
  (`Db::guard_names`, `vault::DIR_LOST_MARK`). Any other failed sync of the
  directory leaves `dir-lost` at once (`vault::sync_dir`).

## The manifest and the open

- **manifest.** The list of the store's live segments and the log sequence
  they cover, written whole each time (`Manifest`).
- **slot.** (1) One of the two files a manifest is written to in turn,
  `manifest` and `manifest.alt`. The one holding the newest manifest known
  durable is never written (`SlotChoice`). (2) A reader's place in the
  reader table (`Readers::pin`). (3) A place in a hash table.
- **pending.** Of a name in a slot: a segment named before its sync, as an
  option of 0.1.0 had it. No slot is written so now, and an open refuses a
  store whose newest one is (`MANIFEST_PENDING`).
- **fall back.** An open taking the older slot because the newer fails its
  check (`MANIFEST_SLOTS`, `Db::open`).
- **store format version.** One number for the layout of a store's files,
  in every manifest slot: 4 for a store of files, 5 for one kept in one
  file. An open also reads 2 and 3, the same two kinds, and rewrites their
  slots; it refuses any other (`STORE_FORMAT`, `STORE_FORMAT_ONE`,
  `STORE_FORMAT_OLDEST`).
- **refused.** Of an open: ended with an error that names what it found,
  with the directory left as found (`check_store_format`).
- **lock.** The file `LOCK`, held under `flock` while a store is open
  (`StoreLock`).
- **checkpoint.** The store as of the call, made a store of its own at
  another path, its segments shared by hard link (`Db::checkpoint`).
- **crash.** For tests: the store left as a killed process leaves it
  (`Db::crash`).
- **one-file.** A store whose segments, ordered indexes and form files are
  extents of one *data file*, `store.one`, listed by each slot's *table of
  places*. An experiment (`Options::one_file`, `onefile::One`).
- **fitted name.** A short name given to a file whose name is too long for a
  directory; the manifest holds the whole name (`vault::fitted`).

## Forms

- **form.** (1) A physical layout of a partition's records. The *raw form*
  is the segment itself; a second form is derived from it and may be dropped
  and built again (`ZPages`). (2) In the block cache, a built block
  (`Cached`).
- **raw form.** The segment as written. Every path can read it, and every
  other form falls back to it (`zselect::GATE_RAW`).
- **compact form.** A partition's records in groups compressed with LZ4 and
  packed into 4,096-byte pages: more CPU a read, fewer page faults. Also
  called the *z form*, and beside the stride form the *block form*
  (`zpages::ZPAGE`, `src/db/zpages.rs`).
- **group.** (1) The records compressed together inside a form file's page
  (`zpages::ZMAX_GROUPS`). (2) A check group: see [Checks](#checks). (3) The
  memory control group a process runs in.
- **stride form.** An array of fixed-width values, for a partition whose
  keys are consecutive numbers and whose values have one width: a value lies
  at its rank times the width (`ZStride`, `zpages::StrideTrailer`).
- **form file.** The file that holds a partition's second form, named `zpg-`
  (`ZFile`).
- **trailer.** A form file's last page: what it holds and which segment it
  was made from (`zpages::Trailer`).
- **attach.** Opening a form file, checking it against its segment and
  putting it in service (`ZFile::attach`).
- **out of service.** Of a form file: a check failed, and its reads go to
  the raw form (`ZRead::Out`).
- **convert.** (1) Move a partition between the stride form and the block
  form as its reads change; each move is a build
  (`Options::zpages_stride_convert`). (2) In the block cache, turn a sparse
  block that has grown dense into a merged copy (`settle_converted`).
- **warm.** Read a form file into the page cache once it is attached
  (`zfile::warm_file`, `Options::zpages_warm`).
- **gate.** (1) The store-level word that says which form reads are served
  from (`ZGate`). (2) A check: see [Checks](#checks). (3) The suite's gate:
  see [The suite](#the-suite).
- **controller, selector.** The cost-based state machine that sets the gate
  from what the store measures of itself. Its phases are fits, suspect,
  building, compact and trial (`ZSelect`, `zselect::Phase`,
  `ZPages::Auto`).
- **census.** The controller's count of operations and major faults, taken
  by the handles (`zselect::Input`).
- **trial.** The controller serving the raw form again, form files still
  attached, to see whether it now fits (`Phase::Trial`).
- **dwell.** The least time between two switches of the gate
  (`ZSelect::dwell`).
- **hot raw.** With the compact form serving, the partitions whose reads
  cost the most served from the raw form, within the memory budget
  (`zselect::Budget`).
- **memo.** A handle's cache of decoded groups (`ZMemo`).
- **sparse.** (1) The stride form for keys with gaps, off by default
  (`zpages::StrideSparse`). (2) A reader that fetches only the ranges a read
  plans (`SparseBlob`). (3) A block of the block cache that holds a few keys
  over a partition's own (`Cached::Sparse`).
- **block cache.** A cache of merged scan results, not of disk blocks: for a
  stretch of a partition that scans read beneath newer keys, one sorted copy. A
  block is *clean*, with no newer key over it in a table or a piece; *sparse*,
  with a few; a merged copy; or *wide*, merged as it is walked: the open last
  block, any whose values are more bytes than a form copies, and at its first
  walk one that newer keys mostly cover (`Cached`, `Options::scan_block_cache`,
  `BlockTable`).
- **shed.** Evict a block of the block cache, the least recently used of a
  few sampled (`Options::scan_cache_bytes`).
- **upkeep.** Filing the writes since into the block cache and the scan
  snapshot, by a thread of the store's behind the commits or by the next scan
  (`Upkeep`, `FormsState`).
- **fill.** (1) Packing records into a form file's page
  (`zpages::fill_page`). (2) Building a block of the block cache
  (`FormsState::fill_owed`).
- **trim.** Give the allocator's free pages back to the system
  (`trim_free_memory`, `heap::trim`).

## Readers and publishing

- **state.** A version of the store: the live segments and tables as of one
  publish, immutable (`State`).
- **publish.** Install a new state by one compare-and-swap. The writer and
  the segment work both publish (`Db::swap_state`).
- **epoch.** A counter bumped at each publish that replaces something. What
  was replaced is freed once no pin older than the bump reaches it
  (`Readers`, `Pins::holds`).
- **pin.** A reader recording the epoch it read at, for the length of an
  operation (`Readers::pin`).
- **handle.** The store's API on another thread: reads and, under
  `Atomicity::Write`, writes (`Reader`, `Db::reader`, `Db::writer`).
- **snapshot.** (1) The store as of now, held by a handle until released
  (`Reader::snapshot`). (2) The *scan snapshot*: the unsealed keys, sorted,
  for scans (`Snapshot`).
- **isolation.** What a handle sees of the writer: every commit, a held
  snapshot, or the staged batch as well (`Isolation`).
- **read-modify-write.** Read a key and put a value with no write of the key
  between (`Reader::rmw`).
- **near reads.** Said of a commit when the store has been scanned since its
  open and no more than twice its keys have been written since the last scan
  (`reads_around`).

## Encryption

- **in the clear.** Of a store: under no key (`Encryption::None`).
- **envelope.** A finished file encrypted and authenticated: a header, then
  chunks each under its own tag (`crypt::Header`, `crypt::Aead`).
- **marker.** (1) The file `supdb.cipher`, which says a store is under a
  cipher and holds its wrapped key (`vault::MARKER`). (2) A *commit marker*:
  see [The log](#the-log).
- **mark.** A *cipher mark*: the store's id and a sequence below which every
  commit was durable, kept by the caller and handed back to the open, which
  refuses a store taken back past it (`CipherMark`, `StoreCipher::expect`).
- **key wrap.** How the caller's key protects the store's own key
  (`crypt::KeyWrap`). To *rewrap* is to move a store to another of the
  caller's keys by rewriting that one wrapped key (`vault::rewrap`).
- **vault.** The module a store under a cipher keeps its files through
  (`src/db/vault.rs`).
- **pager, evictor.** The buffer pool of plaintext a store under a cipher
  reads through, and the thread that frees from it, a *unit* of whole pages
  at a time (`Pager`, `pager::unit_chunks`, `Pager::mark_dropped`).
- **hold.** What a thread with no reader slot takes so that the evictor
  waits for it (`pager::Hold`).
- **memory file.** A file being written under a cipher, held in memory until
  it is finished and has its envelope (`Vault::persist`).
- **room.** (1) The memory the process may still use, as the platform
  reports it (`pager::Room`). (2) In a one-file store, free space a writer
  is given (`One::expect`).
- **nonce.** The number a cipher takes beside the key, which must never repeat
  under one key (`crypt::Aead`).
- **token.** The random name a file of a store under a cipher goes by in the
  directory, bound into its envelope (`vault::disk_name`).
- **budget.** A bound in bytes on what one owner may hold
  (`StoreCipher::cache_bytes`, `Options::scan_cache_bytes`). In the
  measurements of the form files it is the memory for file pages, *M_p* in the
  design.
- **door.** The rule that every file, mapping, advice, sync and `/proc` read
  in the library goes through seven modules: `vault`, `bytes`, `pager`,
  `crypt`, `dirkey`, `blocks` and `onefile` (`scripts/door/`), apart from the
  places `tests/data/door.txt` lists.
- **wall.** The rule that no form module names the encryption and no
  encryption module names a form, apart from the places
  `tests/data/couplings.txt` lists.

## Checks

- **gate.** The checks a change must pass (`scripts/check.sh`).
- **group.** One named part of the gate, such as `build`, `test` or `lint`.
- **base.** The commit a change is made on (`scripts/base.sh`).
- **lists.** The lists under `tests/data`, which grow only by a *raise*, a line
  of `scripts/raises.txt` (`scripts/ratchet.py`).
- **cost.** The group that counts, by function, the instructions a store in
  the clear pays an operation, against the base (`scripts/cost.sh`).
- **switch.** An environment variable that reruns the tests in another
  shape: `SUPDB_TEST_STRIDE`, the stride form forced,
  `SUPDB_TEST_ONEFILE`, the store in one file, or `SUPDB_TEST_FIRST_READ`,
  the key sections checked as they are read.
- **arm.** (1) An option kept so that the suite can price a shape against
  the default in one process (`Options`). (2) In the suite: see below.
- **experiment.** An option that is no default and that no release promises.
- **cut, power cut.** A simulated power loss: the tests' file layer keeps
  only what a sync covered, and a *cut* at a *step*, a numbered file call,
  leaves a state such a loss could leave (`tests/cutfs`, `Session::cut_at`,
  `Session::steps`, `Mode::Tear`, `tests/power.rs`).
- **model, litmus.** A *model* runs a lock-free protocol's own code under
  the model checker [loom](https://github.com/tokio-rs/loom)
  (`src/db/loom_models.rs`, `sh scripts/check.sh loom`); a *litmus* is a
  test of one ordering that fails without the fence it holds
  (`quiet_litmus`).
- **fixture.** A store checked in under `tests/data` to be read by each
  release (`tests/data/v0.1.0`, `tests/data/v4`).
- **second reader.** A reader of a store written from `docs/layout.md`
  alone, which reads the fixtures in the clear (`scripts/layout.py`).

## The suite

Each is specified in [`bench/DESIGN.md`](../bench/DESIGN.md).

- **arm.** One named engine configuration a run measures: a supdb
  configuration or a comparator. The *roster* is the arms of a run
  (`bench/src/engines.rs`).
- **ladder, rung.** The store sizes a run measures, and one of them.
- **scale.** Which ladder: `quick`, `full`, or `ooc`, under a memory bound.
- **bounded row.** A row of the `ooc` scale: each pass runs in a memory cgroup
  of a given size.
- **duet.** The engine with a change timed beside the engine without it, two
  builds run at once on one CPU. It gates a merge (`scripts/check.sh perf`).
- **burst.** A run of updates that the scan passes of the lag sweep follow: one
  percent of the keys, ten, or all of them.
- **lag sweep.** The `scan-lag` workload: each burst, timed beside the scans
  after it. Its first scans come before any burst: the *clean store's* pass.
- **drain.** What a `flush` finishes before it answers: the run's close, the
  seals, their landings and, by default, the merges over them, or the seals
  alone where they make the first partition (`Db::flush_drain`). A `sync` drains
  only a store that keeps no log.
- **refault.** A page the kernel reclaimed under memory pressure and had to
  read back.
- **rep.** One run of every workload by one arm at one rung.
- **round.** The reps taken together, one of each arm.
- **row.** One run's file of raw samples, under `bench/runs/`
  (`bench/src/row.rs`). To *bank* one is to commit it.
- **cell.** One quantity of one arm in one workload at one rung.
- **class.** The machine a row was taken on, by which rows are comparable.
- **gate.** The regression check: a row fails where a cell is worse than
  every row in its class's window (`bench/src/gate.rs`).
- **band.** The spread of the window's rows a new row is judged against.
- **floor.** A measurement of the host with no engine in it.
- **pairing.** Two arms alternated in one process (`bench/scripts/pair.sh`).
- **sitting.** One uninterrupted session of alternated runs.
- **lean.** The drift a sitting shows between identical arms.
- **control.** What a change cannot reach, read first.
- **guarantee-matched.** Compared at the same promise: durable against
  durable, buffered against buffered.
- **ordered load, shuffled load.** The same keys loaded in key order and in
  shuffled order. Quoted together.
- **mix.** A workload of [YCSB](https://github.com/brianfrankcooper/YCSB)'s
  proportions that commits a hundred writes at a time. *Mix A*, also *the
  scrambled A*, draws its keys as YCSB does (`mix100s-A`). *Mix A with adjacent
  hot keys*, also *the plain A*, favours the lowest keys (`mix100-A`), and that
  family's D draws uniformly. YCSB's workloads, a commit an operation, are
  `ycsb1`.
- **acceptable loss.** A quantity the design is willing to lose, stated with
  what it buys.
