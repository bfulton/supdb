//! `Options`: every setting a store is opened with, and its default.

use super::*;

/// How a store is kept under a key (`Options::encryption`).
///
/// The two ways are for two callers and are not layers. The kernel's keeps
/// the page cache, so a store larger than memory works and an open decrypts
/// nothing, on a filesystem that can encrypt. The caller's cipher goes
/// anywhere, authenticates every byte, and holds the store's plaintext in
/// memory. A store under both would pay the kernel's cipher on every byte
/// it writes and reads back for bytes that are ciphertext already, and get
/// nothing for it, so there is one choice and not two switches.
#[derive(Clone, Debug, Default)]
pub enum Encryption {
    /// A store in the clear, or one whose directory the kernel already
    /// holds the key of.
    #[default]
    None,
    /// The store's directory encrypted by the kernel under this key
    /// (`dirkey`, Linux's file encryption): every file the store writes is
    /// ciphertext on the device and plaintext in the page cache, so no
    /// read path changes and a store under a key reads as one without.
    /// `Db::create` encrypts the directory before it writes anything, and
    /// refuses where the directory cannot be encrypted; `Db::open` holds
    /// the directory to the key, and refuses a directory that is not
    /// encrypted under it. The kernel holds the key from then until
    /// `dirkey::lock` gives it up, past the store's close.
    Kernel(dirkey::DirKey),
    /// The segments and what is built from them, the log's records and the
    /// manifest sealed under a cipher of the caller's (`vault`), each
    /// authenticated, on any filesystem. A segment, its ordered index and its
    /// form file go under a token in place of their names; the log, the
    /// manifest, the lock and the marker keep theirs. The store reads its files
    /// through a cache of plaintext of its own (`StoreCipher::cache_bytes`),
    /// decrypting a chunk of a file where it is first read and giving back what
    /// has not been read lately, as the kernel's page cache does for a plain
    /// store: a store of any size runs in the cache it is given, and an open
    /// decrypts only what an open reads. A file's bytes are checked where they
    /// are decrypted, so a file changed on the device is refused at the read
    /// that first wants the changed bytes, with an error that every read after
    /// it answers with too, and every call that is to make a write durable. An
    /// option means what it means for a store in the clear, but for three.
    /// `Options::seal_sync_every` and `SegmentOptions::sync_ahead` change
    /// nothing, since a segment is written in memory and its envelope synced
    /// once, and `Options::key_check` checks nothing apart, since each chunk is
    /// checked by its tag as it is read. The compact form is built there as
    /// anywhere (`Options::zpages`). `Db::create` makes a store under the
    /// cipher in an empty directory; `Db::open` refuses a store that is not
    /// under it, and a store under a cipher is refused where none is given.
    #[cfg(feature = "cipher")]
    Cipher(vault::StoreCipher),
}

/// A test's hook into `Db::create` (`Options::create_seam`).
#[cfg(feature = "testing")]
#[doc(hidden)]
#[derive(Clone)]
pub struct CreateSeam(pub std::sync::Arc<dyn Fn() + Send + Sync>);

#[cfg(feature = "testing")]
impl std::fmt::Debug for CreateSeam {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CreateSeam")
    }
}

/// When a segment's key section is held to its checksum row
/// (`Options::key_check`): the CRC-32C of every 16 KiB piece of the
/// section, four pieces hashed at a time (`block::crc32_x4`).
///
/// What stays checked under each: a value in a block against its block's
/// checksum at the first read of it through an open reader
/// (`SegmentOptions::checksums`), the superblock,
/// the manifest and the log. A store under a cipher has each chunk of an
/// envelope checked by its tag when it is read, under each of the three, and
/// its open leaves the key sections to the reads (`Bytes::authenticated`):
/// damage in one is a later read's to answer.
///
/// An open that is to remove a file a crash left, which may hold the one
/// other copy of a segment's records -- a merge's input, or a run's file --
/// reads more under `AtOpen` and `AtFirstRead`: each segment that may hold
/// those records is read whole first, its block table held to every run its
/// records name, its value blocks to their checksums and under a cipher the
/// whole file to its tags, and where one does not read the store is refused
/// with every such file standing. That open takes as long as reading those
/// segments does. Under `AtFirstRead` an open that removes such a file holds
/// every segment's key section to its row too. A store in the clear written
/// or opened with `SegmentOptions::checksums` off has nothing to hold a plain
/// block's bytes to, and such a block is not read: damage inside a value of
/// one is found by nothing, at that open either. Under `Never` nothing is
/// held: an open after a crash removes what a merge replaced without having
/// read what the merge wrote.
///
/// The one open that takes a store an older release wrote (0.1.0's among
/// them) writes its manifest anew, and first, under each of the three, holds
/// every segment's key section in the clear to its row: one that fails
/// refuses the open, with the store as it was. Under `AtOpen` and
/// `AtFirstRead` it also reads whole, as above, each segment that the older
/// of the manifest's two slots does not name, where that slot still leads to
/// the store another way, as a crash may leave it: by the log, or by a
/// merge's inputs, in one file their bytes still at the places it lists. Of a
/// store closed in order it leads nowhere, and no segment is read whole: a
/// damaged value block is answered at its reads. Under `Never` none is read
/// whole.
///
/// A merge verifies its inputs' sections
/// whatever this says: damage a read passed over is refused where a merge
/// next takes the segment, that merge is not made, and nothing unverified
/// is written again under a new checksum. A `flush` whose merge is so
/// refused answers the refusal (`ErrorKind::Damaged`, the input named),
/// and the refusal is kept, the store's damage: every flush after it that
/// asks for a merge of the input answers it without reading the input
/// again, and so does every `Db::settle`, until the store is opened again.
/// The records it would have merged stay where they were. In the clear commits
/// go on, but for one refused after each seal that lands while that merge is
/// due (`Db::commit`), and so do reads, but under `AtFirstRead`, where each
/// answers the damage unless every piece had been checked before it; under a
/// cipher the damage is answered as `Encryption::Cipher` says. A form file's
/// build verifies too, of the pieces nothing has verified: every piece under
/// `Never`, the pieces left to the reads under `AtFirstRead`, through the
/// segment's own checks, and none where the open verified them; a piece that
/// fails is the store's damage, answered as a read's meeting it is
/// (`Db::settle`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KeyCheck {
    /// Every piece at the open, which so reads every segment's key section
    /// whole: the open's time and its reads follow those sections' size.
    #[default]
    AtOpen,
    /// Each piece at the first read that touches it, through the segment's
    /// reader (`blob::Blob::check_as_read`), and the pieces the open itself
    /// reads at the open: a segment's header, its first key and its last. A
    /// segment whose first or last key lies in a piece that fails its word
    /// refuses the open. A read that meets a piece that fails its word is
    /// answered with the damage, and so is every read of the store after it
    /// until the store is opened again, since a piece that failed stays
    /// failed; the read does not answer from the damaged bytes, nor take them
    /// for an absent key. A level-0 piece's Bloom is taken from its ordered
    /// index, where a store that checks so writes it; one whose index carries
    /// none that checks out is opened verified, as `AtOpen` opens it. So is
    /// every segment by the one open that takes a store of an older version
    /// and writes its manifest anew. The ordered indexes are checked at the
    /// open under every setting.
    AtFirstRead,
    /// Never, but by an open that has to compose a segment's ordered index
    /// again, which verifies the section it takes the keys from, as the one
    /// that takes a store of an older version does of every segment: what it
    /// holds is read unchecked by any other open and by
    /// every read after it -- its keys, each record's extents and every
    /// value held inline in a record -- so damage there is answered as the
    /// store's, a key or a value that was not written or a key not found, or
    /// refused where a read's bounds check meets it. A scan that comes to a
    /// record it cannot read is refused, and never ends there as if the keys
    /// had; so may one be that ends short of it or begins past it, since a
    /// cached block is made whole, and a level-0 piece laid whole against the
    /// partition under it. The open still reads each segment's first and last
    /// key, and refuses the store where the last one's record does not parse,
    /// or the first one's where the segment's keys begin with the same bytes,
    /// and an open that removes a file refuses for either.
    Never,
}

/// `Options::ahead_in_core_scans_div` as the library ships it; a test sets
/// the field, under `testing`.
pub(super) const AHEAD_IN_CORE_SCANS_DIV: u64 = 8;

/// `Options::ahead_out_of_core_scans` as the library ships it; a test sets
/// the field, under `testing`.
pub(super) const AHEAD_OUT_OF_CORE_SCANS: u64 = 100_000;

/// `Options::direct_map_bytes` as the library ships it; a test sets
/// the field, under `testing`.
pub(super) const DIRECT_MAP_BYTES: usize = 0;

/// `Options::forms_settle_backlog_pct` as the library ships it; a test sets
/// the field, under `testing`.
pub(super) const FORMS_SETTLE_BACKLOG_PCT: usize = 2;

/// `Options::merge_bytes_cap` as the library ships it; a test sets
/// the field, under `testing`.
pub(super) const MERGE_BYTES_CAP: u64 = 64 << 20;

/// `Options::merge_parallel` as the library ships it; a test sets
/// the field, under `testing`.
pub(super) const MERGE_PARALLEL: usize = 2;

/// `Options::scan_cache_ahead_min_blocks` as the library ships it; a test sets
/// the field, under `testing`.
pub(super) const SCAN_CACHE_AHEAD_MIN_BLOCKS: usize = 1024;

/// `Options::scan_cache_auto_bytes` as the library ships it; a test sets
/// the field, under `testing`.
pub(super) const SCAN_CACHE_AUTO_BYTES: usize = 0;

/// `Options::scan_forms_off_ghost_bits` as the library ships it; a test sets
/// the field, under `testing`.
pub(super) const SCAN_FORMS_OFF_GHOST_BITS: u32 = 10;

/// `Options::scan_forms_off_stale_writes` as the library ships it; a test sets
/// the field, under `testing`.
pub(super) const SCAN_FORMS_OFF_STALE_WRITES: u32 = 512;

/// `Options::scan_forms_off_window` as the library ships it; a test sets
/// the field, under `testing`.
pub(super) const SCAN_FORMS_OFF_WINDOW: u32 = 512;

/// `Options::upkeep_keep_bytes` as the library ships it; a test sets
/// the field, under `testing`.
pub(super) const UPKEEP_KEEP_BYTES: usize = 0;

/// `Options::zpages_ahead_builders` as the library ships it; a test sets
/// the field, under `testing`.
pub(super) const ZPAGES_AHEAD_BUILDERS: usize = 2;

/// `Options::zpages_retry_ms` as the library ships it; a test sets
/// the field, under `testing`.
pub(super) const ZPAGES_RETRY_MS: u64 = 60_000;

/// `Options::zpages_min_bytes` as the library ships it; a test sets
/// the field, under `testing`.
pub(super) const ZPAGES_MIN_BYTES: usize = zfile::ZMIN_RECS;

/// What a store is made or opened with. `Options::default()` is the shape the
/// README's figures of synced commits are of, and a program sets what it needs
/// beside it: `sync`, when a commit is durable, and `memory_budget`, what the
/// store may hold in memory, are the two most programs look at. A value out of
/// its bounds, or a combination no store can be opened in, is refused where the
/// store opens (`ErrorKind::Unsupported`).
#[derive(Clone, Debug)]
pub struct Options {
    /// When a commit is made durable (`SyncPolicy`): `Always`, the default,
    /// syncs the log at every commit; `EveryN` every `n` commits; and
    /// `Explicit` and `Unlogged` only at a `sync`, a `flush` or the close, the
    /// first keeping a log of the commits since and the second none.
    pub sync: SyncPolicy,
    /// What is seen and kept whole (`Atomicity`): the writes of a commit
    /// (`Batch`, the default), or each write by itself, made from any thread
    /// (`Write`), which `SyncPolicy::Unlogged` alone takes.
    pub atomicity: Atomicity,
    /// How the store is kept under a key, if it is: in the clear, under
    /// the kernel's encryption of its directory, or under a cipher the
    /// caller supplies (`Encryption`). One of the three, and the choice is
    /// the store's for its life: `Db::open` refuses a store that is not
    /// kept the way it is asked to open it. The one exception is a store
    /// under the kernel's encryption opened with `Encryption::None`, which
    /// opens for as long as the kernel holds its key (`dirkey`).
    pub encryption: Encryption,
    /// Memtable bytes that seal it at the next commit, 32 MiB by default,
    /// until the store has a partition. From then on the seal grows with the
    /// store: a commit seals at the larger of this and the store's size over
    /// `4 * l0_trigger`, one gigabyte at most, so that a merge takes in at
    /// least a quarter of what it rewrites and level 0 stays a few pieces a
    /// range. Where a tenth of the store's estimated size (1 MiB at the
    /// least) is less than that, it seals there: a store of less than about
    /// seven times this many bytes of keys and values seals sooner, and
    /// raising this changes nothing there. Under a bound on memory a table
    /// is sealed once its blocks fill the room the bound leaves it, with a
    /// mebibyte of records in it or more. Whatever is asked, a table is full with a gibibyte of records, a
    /// quarter of what one segment's may take; but the one a handle's writes go
    /// to, under `Atomicity::Write`, is as large as `shared_table_bytes` asks.
    /// An ordered load there whose commits the device refuses is not sealed: once
    /// its table would be, it takes no write more until the device takes it.
    pub seal_bytes: usize,
    /// The share of the store's bytes the memtable may reach
    /// before a commit seals, as a cap on `seal_threshold` rather than a
    /// floor under it; zero is no cap.
    ///
    /// `seal_bytes` and the grown seal are both floors, so on a store
    /// smaller than the floor the memtable can hold the whole of it and
    /// never seal: a hundred thousand keys are six megabytes against a
    /// 32 MiB seal, so the lag sweep's every point sits unsealed. That is
    /// the axis where this engine is not competitive -- drained it reads
    /// 1.35x-1.64x of LMDB and with a tenth of the store unmerged
    /// 0.24x-0.35x -- and a B-tree has no such axis because it pays for
    /// every write where the write happens. The cap moves that cost back
    /// to the writer, which is what it buys and what it costs, so the
    /// load and the lag sweep are priced together or not at all.
    ///
    /// It engages only once something has been sealed, since a store of
    /// no bytes has no share to take, so a first load runs uncapped and
    /// the load axis does not move: measured, `device_bytes_per_byte` is
    /// identical with it and without.
    ///
    /// Ten percent, floored at `SEAL_CAP_FLOOR`, is what the sweep left.
    /// At a hundred thousand keys it reads ycsb-E at 1.302x-1.421x of the
    /// uncapped arm (9/9 and 11/11, p<=0.004) and the fully unmerged lag
    /// point at 5.66x-5.96x, for ycsb-F at 0.834x-0.907x. That trade is
    /// one-sided on the ladder: ycsb-E is the only mix this engine loses
    /// to LMDB, at 0.74x-0.87x, and ycsb-F it wins by 2.84x-6.27x.
    #[doc(hidden)]
    pub seal_max_pct: usize,
    /// Ordered ingest goes straight into a segment. Keys arriving above the
    /// store's greatest, with values the record holds inline
    /// (`inline_bytes`), while the memtable holds nothing, fill an ordered
    /// memtable -- appended in key order and searched by binary search,
    /// never hashed -- and each commit streams them to a segment open for
    /// append: one fdatasync on it instead of the WAL, and no seal or
    /// partitioning pass after, since they are in their final order above
    /// every partition. At the seal threshold, or at the first write the
    /// run cannot take, the segment closes on the seal thread and joins as
    /// a piece for promotion by link, as a seal's does. `false` is the
    /// path before it, every batch through the WAL and the seal, kept as
    /// the comparison arm.
    #[doc(hidden)]
    pub direct_ingest: bool,
    /// A put of a key above the store's greatest is written as an append
    /// is, since there is nothing there for it to replace: it may open a
    /// run of ordered ingest or go into the open one, and in the log it is
    /// one frame. `false` is the path before it, every put a delete's frame
    /// and an append's in the log, kept as the comparison arm.
    #[doc(hidden)]
    pub direct_puts: bool,
    /// How the store writes its segments (`SegmentOptions`): the block size,
    /// the checksums and the write piece a seal's and a merge's writers use.
    /// Its `seed` is the store's to draw, one for each seal, merge and run,
    /// and is not read here.
    pub segment: SegmentOptions,
    /// When each segment's key section is held to its checksum row
    /// (`KeyCheck`): the CRC-32C of every 16 KiB piece of the section,
    /// which with inline values is the whole segment. `AtOpen`, the
    /// default, verifies every piece at the open; `AtFirstRead` verifies a
    /// piece at the first read that touches it, so that an open reads the
    /// sections' headers and each one's first and last key, and nothing
    /// else of them; `Never` reads them unchecked. See `KeyCheck` for what each leaves checked.
    pub key_check: KeyCheck,
    /// The seed the store's hashes are keyed by, pinned: every table and
    /// every segment the store writes takes the seed of these two words,
    /// where without them each draws its own that nobody can predict
    /// (`Options::draw_seed`). For a count that must walk the same index in
    /// two builds (`scripts/cost.sh`) and a test that holds two stores to
    /// one byte, and for nothing a store anyone can reach should run under:
    /// a one-file store gives up with it what tells one job's file from
    /// another's in the same place (`Db::segment_opts`).
    /// The suite sets it from `SUPDB_HASH_SEED=A,B` where that is set.
    #[doc(hidden)]
    pub hash_seed: Option<[u64; 2]>,
    /// Whether the store's threads may fall asleep with no deadline when
    /// nothing is asked of them (`Maint::fall_asleep`, the upkeep thread's
    /// `LEND_ASLEEP`), on by default. Off, they poll at their floors as
    /// they did before they slept: for the instruction count
    /// (scripts/cost.sh), whose probes count one tree twice and hold it to
    /// no move, where a sleep, and the read or commit that wakes it, land
    /// inside a probe's toggle or outside it by the wall clock against
    /// valgrind's. Off, the forms' looks at the memory are made at every
    /// ask too, and not once a period (`Reader::looked_at`). The suite sets it off from `SUPDB_IDLE_SLEEP=off`.
    #[doc(hidden)]
    pub idle_sleep: bool,
    /// The memory the store may take, in bytes, stated by the caller in place
    /// of the platform's reading. Stated, it bounds what the store counts of
    /// its own and not the process, and the store reads no limit of the
    /// platform: a statement above the limit of the container the process runs
    /// in is not cut to it. The process holds more than is stated, by the
    /// amounts below and by what the allocator keeps free, and one past its
    /// container's limit is killed. So in a container leave at least 256 MiB of
    /// the limit beside the statement, and more where a scan or a snapshot
    /// stands long beside writes; where the container has not that much to
    /// leave, state nothing.
    ///
    /// `None`, the default, reads the platform: the limit of the control group
    /// the process runs in, or the machine's memory where there is none, and
    /// the group's file refaults where it counts them, less what the process
    /// and the group hold beside the store, at the open and again as the store
    /// works. One that nobody writes reads nothing, and keeps what it held when
    /// a neighbour grew. Stated, every quantity the store sizes by the memory
    /// (the scan cache's share, the table pool, the frozen tables' bound, the
    /// compact form's budget, and under a cipher the cache of its files'
    /// plaintext where `StoreCipher::cache_bytes` is not set) is sized by this.
    /// For a caller that knows its memory better than the platform says, and
    /// for a measurement that has to read the same in two runs. At least 16
    /// MiB, and an open refuses less: what a table may hold before it is sealed
    /// comes out of it, and each merge rewrites a partition for the share of
    /// one such table that falls in it, so under a small budget the cost of
    /// writing a store grows faster than the store.
    ///
    /// What the store counts of its own is held within it together: the
    /// memtables, the block caches of the writer and of the callers'
    /// handles with their tables, the groups of the compact form every
    /// handle keeps decoded, a sixteenth for them all, the freed blocks it
    /// keeps, and under a cipher the files' plaintext; what those leave is
    /// for the file pages. A handle opened once the sixteenth is taken
    /// keeps no group, and decodes one at each read.
    ///
    /// Five things may pass it. The block a memtable takes as it comes to its
    /// part, four megabytes at most, and what the commit it is in writes
    /// after. What no owner counts, which a twentieth is
    /// left for: the segments' own structures, the kernel's part, and what
    /// a merge and a build hold while they run, whatever is stated. A merge
    /// holds the smaller part of each segment it writes, its keys or its
    /// values, half of `partition_bytes` at most, and arrays of under
    /// twenty-four bytes for each key it writes; and one of pieces that span
    /// the key space, the first that partitions a store among them, may
    /// write every key: at ten million that is up to 240 MB, several times a
    /// memory of 64 MiB, until the merge ends. The least a store runs with, for as long as a
    /// smaller memory is stated: three fresh memtables, and one more for
    /// each that lands for as long as a read holds it, or a thread of the
    /// store's past a tenth of a second, which the next freeze waits; an eighth for
    /// the writer's block cache and one for the handles' together, and
    /// under a cipher a quarter for the plaintext, an eighth of it past what
    /// the others leave where they fill the memory. The block forms that only
    /// a snapshot's state still has, once the writer has replaced them: for
    /// each state a held snapshot keeps, as much as the writer's block cache
    /// held. And under a cipher the
    /// plaintext, which gives way to the others at its cache's next look, a
    /// fraction of a second behind them.
    ///
    /// Under a cipher the segments a seal or a merge writes stand in memory
    /// until their envelopes are written, over the cache's bound where it is
    /// smaller than they are: after a flush answered before that
    /// (`Db::flush`) for a moment longer than the call. A merge writes files
    /// of up to `partition_bytes`, whatever is stated here. A caller who has
    /// to hold near a small budget states `partition_bytes` as a share of it.
    pub memory_budget: Option<u64>,
    /// How many overlapping level-0 segments a range takes before a
    /// partitioning merge, 4 by default. Fewer are merged where the deletes
    /// in them come to a quarter of the range's keys.
    pub l0_trigger: usize,
    /// The measurement instrument: false keeps every segment in the
    /// unrouted L0 fan, which is milestone 3's behaviour exactly.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub compact: bool,
    /// Whether `flush` partitions what it sealed before it returns, on by
    /// default. Partitioning leaves every later read touching one segment
    /// instead of a Bloom check on each of several overlapping ones, at the
    /// price of rewriting, inside the flush, every partition that a new write
    /// falls in, however few the writes. Off, the flush promotes what it can
    /// by link and leaves the rest to a merge in the background, which it
    /// starts, or which starts when the one already running lands. A merge
    /// that fails for want of room is made again, and told to no call but a
    /// `settle` or a `close` that waits for it (`Stats::merges_put_off` counts
    /// it).
    pub partition_on_flush: bool,
    /// The store's open fixes glibc's mmap threshold for the process at
    /// this many bytes (`mallopt(M_MMAP_THRESHOLD)`), where zero leaves the
    /// process's policy alone. The threshold starts at 128 KB and rises to
    /// the size of the largest chunk the process has mapped and freed, so
    /// after the first large free every buffer under it comes from an
    /// arena's heap and stays resident once freed. Fixed at 128 KB, every
    /// allocation that large is mapped and given back at its free. A
    /// ceiling: it prices what the freed, resident bytes cost the cells
    /// out of core (`bench/scripts/pair.sh supdb-mmapthr supdb 10000000
    /// --bound 1073741824` with the row's passes, `--keys ids --reps 2
    /// --ops-div 10` at `b1ffdf6`, both orders; `docs/measurements.md`),
    /// and is no default, since an allocator's threshold is the process's
    /// to set and not a store's. Zero; the arm is `supdb-mmapthr`.
    #[doc(hidden)]
    pub malloc_mmap_threshold: usize,
    /// A merge under a cipher asks the kernel for each input's key section
    /// this many bytes ahead of the walk that reads it, a window at a time
    /// (the next window asked as the walk comes within half a window of
    /// the asks' frontier, `blob::ahead_span`), each window only where its
    /// first page is not resident, so in core a merge costs a residency
    /// probe a window and no advice. The walk is the open's verification of
    /// the section's checksum row (`BlobOptions::read_ahead`), and the
    /// second pass over the records asks the same way behind it
    /// (`MergeAhead`, `Blob::willneed_at`); the asks are counted
    /// (`Db::merge_ahead`). On, at `MERGE_AHEAD_WINDOW`. A plain store's
    /// merge asks nothing: it maps its inputs afresh at the kernel's
    /// readahead. A merge under a cipher reads its inputs through the
    /// store's cache, which fills a chunk from the envelope's mapping, and
    /// the mapping is advised for reads far apart, so with nothing asked
    /// each page of ciphertext a merge read that the kernel did not hold
    /// was a device round trip of its own: at ten million keys under 1.25
    /// GiB the full rewrite's merges moved 50 MB of input a second with a
    /// major fault for half the pages they read, and the pass after the
    /// burst met 144 pieces still being merged where a plain store meets
    /// 41 and nothing merging. Asked a window ahead, a window whole
    /// (`Blob::willneed_at`), 74 MB a second, a seventh of the faults, and
    /// 39 pieces. Zero asks nothing; `supdb-cipherautomergeapart` is the
    /// shape before.
    #[doc(hidden)]
    pub merge_read_ahead_cipher: usize,
    /// A merge's asks ahead (`merge_read_ahead_cipher`)
    /// by each input's share of the walk and over its directory as well as
    /// its records (`MergeAhead`). The walk takes the inputs in key order,
    /// so each moves at its share of the merge's pace, and one window for
    /// every input asked a piece of a twentieth of the merge whole at its
    /// first rank, read over the whole merge: under a bound its pages were
    /// reclaimed before the walk came to them. And the directory the walk
    /// places each record by was asked by nobody, which over a store under
    /// a cipher, whose envelopes are advised for reads far apart, was a
    /// fault a page: at ten million keys under 1.25 GiB the full rewrite's
    /// merges took 23,000 major faults on their partitions' directories
    /// and 14,000 on their pieces' records, against 530 in all with both
    /// asked. False is the shape before, one window for every input and
    /// the records alone: `supdb-cipherautoaheadflat`.
    #[doc(hidden)]
    pub merge_ahead_shares: bool,
    /// The I/O priority of the seal and merge threads: `Normal`, the default,
    /// leaves them the process's, and `Low` asks for the lowest level of the
    /// best-effort class, which a scheduler that weighs levels serves after
    /// the store's other threads' requests and never starves. Linux only,
    /// and nothing under a scheduler that weighs none.
    pub background_io: BackgroundIo,
    /// The bytes a segment's writer hands its file between fdatasyncs of its
    /// own, so its dirty pages leave in slices rather than in one flush at
    /// the end; it hands them a piece at a time
    /// (`SegmentOptions::write_piece`), so a value below one syncs at each. Zero,
    /// the default, leaves them to the writer's helper thread
    /// (`SegmentOptions::sync_ahead`) and the end. A run of ordered ingest
    /// takes none: its commits' syncs are its spread. Under a cipher it
    /// changes nothing: the writer's file is one in memory, and the envelope
    /// written after it is synced once, at its end.
    pub seal_sync_every: usize,
    /// Promote pieces instead of merging them when nothing needs merging:
    /// a range's pieces whose keys all lie above its partition's last key,
    /// mutually disjoint, become partitions by link, and the partition's
    /// fence closes below them. Nothing is rewritten. Ordered ingest -- a
    /// log -- is all promotion; uniform keys never qualify.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub promote: bool,
    /// Whether small neighbouring partitions are made one, and an empty one
    /// gives its range to a neighbour (`Maint::join_ranges`). False leaves
    /// each as the promotion or the merge that made it did, for a test that
    /// needs one to stand.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub join_partitions: bool,
    /// Whether a flush that does not partition (`partition_on_flush`
    /// false) schedules the partitioning it skipped: what promotion alone
    /// turns into partitions -- a lone tombstone-free piece that fits one,
    /// or pieces that tile the space -- at once, since promotion rewrites
    /// nothing and is not the second pass the option defers, and the rest
    /// by a merge started in the background, which the segment work lands
    /// once it finishes where it has a thread of its own
    /// (`publish_in_background`), and the writer at its first commit after
    /// it finishes where it has none. Without it the
    /// background never got there: before the first partitioning a merge
    /// waits for `l0_trigger` pieces, so a store of fewer seals stayed
    /// pieces for good, its every scan took the merge path, and the block
    /// cache, which caches partition blocks, had nothing to hold. `false`
    /// is that shape, kept as an arm.
    #[doc(hidden)]
    pub flush_schedules: bool,
    /// The pin is a plain store and a load, and the sweep
    /// that frees fences for it, once, through `membarrier` (`Readers`);
    /// off, every pin fences -- a sequentially consistent store of the
    /// slot, a full fence on every read -- and no sweep does. Priced as
    /// the pair `supdb` against `supdb-asympin` and not resolved: two
    /// sittings at a hundred thousand keys read the fence's removal
    /// 1.1x and 0.97x on reads, so the fence stays and this is the arm.
    /// A kernel without `membarrier` has the fence whatever this says.
    #[doc(hidden)]
    pub asym_pins: bool,
    /// A point read of a partition whose ordered index holds
    /// whole keys (`OrdIndex::uniform`: every key one length, no longer
    /// than the common prefix and eight bytes) finds its rank through the
    /// index's heads (`OrdIndex::seek_exact`) and reads the values there
    /// (`Blob::values_at`), and does not probe the segment's hash. The
    /// hash is a region every read touches once, so it keeps cache the
    /// records could have had, and the records are what a read past the
    /// page cache misses on; the heads and the directory, which a seek
    /// touches instead, are the smaller pair. The rank is checked against
    /// the record before its values are returned, since the record is read
    /// for them anyway, and a record that does not hold the key sends the
    /// read to the hash (`Reader::ord_point_reads` counts both). A key the
    /// heads place nowhere is answered absent without a record, as the
    /// scans' seeks are believed. A partition whose keys are not of one
    /// short length, the level-0 pieces and `count` read as before. In
    /// memory the seek costs more than the probe it replaces, so this is
    /// chosen by hand for a store that does not fit and is not the
    /// default. `supdb-nocacheordread`.
    #[doc(hidden)]
    pub point_via_ord: bool,
    /// The partitions' second form (`ZPages`). `Auto`, the default: a
    /// controller builds and reads the form where the store's reads block past
    /// the page cache and leaves it where they do not, and in memory a read
    /// pays its checks and nothing else. `Off` is the raw form alone, and a
    /// memory limit that moves is followed as segments land. `Always`
    /// builds the form for every partition and answers every read of one from
    /// its form file.
    pub zpages: ZPages,
    /// The record bytes below which `ZPages::Always` declines a partition
    /// and writes no file. A test's: it lowers the floor to build form files
    /// of partitions a test can afford to write.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub zpages_min_bytes: usize,
    /// Whether a form file's build drops the raw records and directory it
    /// reads from the page cache as it passes them. On, the build leaves
    /// the partition's records cold, which is what a store that does not
    /// fit wants of a pass that read them once. It costs the build an
    /// `madvise` and an `fadvise` a window, and it leaves the raw form cold
    /// for a scan of a store that does fit and follows the build. Off is the
    /// shape the drop is priced against: the sum of a load's phases says
    /// what it costs.
    #[doc(hidden)]
    pub zpages_drop_behind: bool,
    /// How long after a form file's build fails the partition is tried
    /// again, in milliseconds; doubled at each failure up to an hour. A
    /// disk that was full or a transient error is not the segment's for
    /// life. A test's knob at zero: the next settle tries again.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub zpages_retry_ms: u64,
    /// A test's: the store opens with the builder's holds set
    /// (`Db::hold_zpage_build`, `Db::hold_zpage_rename`), so a build the
    /// open's landings start is held before a test can call them.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub zpages_hold_build: bool,
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub zpages_hold_rename: bool,
    /// A test's: the open's fdatasync of the manifest slot it takes fails,
    /// as a device error would, before the open has changed anything; the
    /// error names the inode of the file the sync was for.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fail_open_slot_sync: bool,
    /// A test's: the open's fdatasync of the manifest slot it does not
    /// take fails, as a device error would, before the open has changed
    /// anything; the error names the inode of the file the sync was for.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fail_open_other_slot_sync: bool,
    /// A test's: the open's fsync of the directory after it made a
    /// missing slot file (`manifest_make_slots`) fails as a device error
    /// would, with that file made and the directory fsynced once before it.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fail_open_dir_sync: bool,
    /// A test's: a merge cuts its outputs by its count of keys alone, as
    /// before the key section's limit was a cut of its own, so that the
    /// writer's refusal behind the cut is reached and its answer held
    /// (`SegmentOptions::max_recs`). Off but in a test.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub merge_past_recs: bool,
    /// A test's: a run of ordered ingest opens at a key above the store's
    /// greatest even where that key lies below the last partition's low
    /// fence (`Db::run_opens_at` passed over), as a writer before the
    /// check did, so that a test makes the store such a writer left.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub run_opens_below_fence: bool,
    /// A test's: the store opens with the hold before a merge reads its
    /// inputs set (`Db::hold_merge_start`), so that a merge the open's
    /// first plan starts writes nothing before a test lets it go.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub merge_hold_start: bool,
    /// A test's: the first manifest slot the open writes is torn, the
    /// first half of its image written and the write failed, and the open
    /// answers that failure (`Db::tear_next_slot_write` is the segment
    /// work's).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub tear_open_slot_write: bool,
    /// A test's: called by `Db::create` between its first listing of the
    /// directory and the store's lock, where another process could finish
    /// a store in the directory. `None` but in a test.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub create_seam: Option<CreateSeam>,
    /// Under `ZPages::Always`, a partition's form file is built as soon as the
    /// partition lands, on the builder's thread at the lowest best-effort I/O
    /// level, rather than at the next settle of the form, which then waits for
    /// the builds in flight and starts the ones no landing did. Priced in core
    /// at three million keys, the load pass alone, two sittings with the arms
    /// swapped: the ordered load 1.2-1.3x, its closing sync a third of what it
    /// was with the builds in it while the commits rose by a tenth of the
    /// difference; the shuffled load level, with a fifth of its builds
    /// superseded by the merges that rewrite their partitions.
    /// `supdb-nocachezpagessettle` is the arm that leaves every build to the
    /// settle.
    #[doc(hidden)]
    pub zpages_eager: bool,
    /// Whether a form file is read into the page cache once it is attached, by
    /// a job on the builder's thread at the lowest best-effort I/O level
    /// (`zfile::warm_file`): `MADV_WILLNEED` and a touch of each page in chunks
    /// of eight megabytes, the chunks `mincore` reports resident skipped,
    /// cancelled where a merge retires the partition. A form file just built is
    /// resident already and the job skips it whole; one on disk at a restart is
    /// cold, and a divided read pass over a cold file faults as the raw form
    /// does. Once per form file per process, and the settle of the form waits
    /// for it as it waits for a build. A store whose form files are more than
    /// the page cache can hold reads none of them (`Maint::z_warm`).
    /// `supdb-nocachezpagesnowarm` is the arm with it off.
    #[doc(hidden)]
    pub zpages_warm: bool,
    /// Whether a compressed page of a form file is opened through the
    /// thread's memo of decoded groups (`zfile::Memo`): a thousand and
    /// twenty-four entries capped at eight megabytes of decoded bytes a
    /// thread, keyed by the form file's attach identity and the page, so a
    /// read of a page the thread decoded before pays the walk of the group
    /// and not the decode. Counted on the handle's line (`memo_hits`,
    /// `memo_misses`). `supdb-nocachezpagesnomemo` is the arm with it off.
    #[doc(hidden)]
    pub zpages_memo: bool,
    /// On, the writer's settle files a write into a partition served raw under
    /// the block the ordered index's samples name, without looking for its
    /// place in the block, as a caller's handle's does out of core. The
    /// build that walks the block finds the place. A key whose head ties a
    /// sample's (`OrdIndex::floor_stride`), and one over a form that a patch
    /// needs the place for, are looked up at once. The
    /// exact resolve was a seek of the heads a written key: the scrambled
    /// E mix's first scans at three million keys in core settled the
    /// 40,827 writes the scrambled write mixes before it left, scattered
    /// over 24,459 blocks, in 43 of its 235 ms of scans, for blocks most of
    /// which E never builds (`docs/measurements.md`, "Reading"). Paired in
    /// the row's whole order at three million keys the scrambled E read
    /// 1.06x and 1.02x for it in two sittings, every rep its way and both
    /// under what a pairing resolves, with 44,000 keys a sitting filed so:
    /// unresolved, so the exact resolve, the shape before, is the default
    /// and `supdb-settlelazyraw` is the arm.
    #[doc(hidden)]
    pub settle_lazy_raw: bool,
    /// A copy's claim that its entries are its partition's records
    /// (`CachedBlock::identity`) is of the partition's keys and not of its
    /// file: a merge that rewrites a partition over the same keys -- every
    /// key it wrote there one the partition held, and as many of them --
    /// gives its output the partition's key sequence (`Seg::keyseq`), and
    /// a copy carried across it (`Db::same_blocks`) starts a scan and takes
    /// a patch at a rank as it did before the merge. The claim was of the
    /// blob the copy's build read, since a carry over the same block
    /// boundaries can move the keys between them (a delete and an insert
    /// in one block), so every copy carried across any merge searched its
    /// entries for a scan's start and for every patch from then on: after
    /// the lag sweep's full rewrite at three hundred thousand keys, whose
    /// merges fold updates alone, all three thousand of the pass's starts
    /// were searches, and each landing of a burst's merges left the
    /// settle's patches searching where they had indexed. Off is the claim
    /// by blob, the shape before; `supdb-identityblob` and
    /// `supdb-ingestidentityblob` are the arms.
    #[doc(hidden)]
    pub identity_by_keys: bool,
    /// A copy of a block whose keys are of one length, each with one value
    /// of one length, is held as one stream of fixed-size records, key then
    /// value (`CachedBlock::fixed`), where it is three buffers: sixteen
    /// bytes of entry a record, the keys, and the values each behind a
    /// length word. A walk of the three reads three streams in each block
    /// it crosses and 136 bytes an entry of the suite's shape; of the one,
    /// one stream and 116, with no entry to decode and no length to read.
    /// A patch that writes a value of the block's length over its key's
    /// writes it in place; any other -- an insert, a delete, a second
    /// value, another length -- makes the block the three buffers again
    /// first (`CachedBlock::unpack`), and it stays so until it is built
    /// again. On; off is the three buffers for every copy,
    /// `supdb-copythree` and `supdb-ingestcopythree`.
    #[doc(hidden)]
    pub copy_packed: bool,
    /// A handle's memo keeps its decoded groups in the cells of
    /// a slab of its own, one block mapped by the engine and unmapped when
    /// the handle drops (`blocks::Slab`, `zfile::memo_cell_bytes`), each
    /// cell the bytes a group is cut at and the decoder's room past them.
    /// From the allocator a group's buffer is a chunk of its own in whole
    /// pages, 4 KB for a group of two, so a memo budgeted at eight
    /// mebibytes (`zfile::ZMEMO_BYTES`), which counts the groups' bytes, held twice
    /// that: a thread reading through the block form held 18 MB at its
    /// most at six hundred thousand keys, by an allocator that counts by
    /// thread (`tests/alloc_peaks.rs`), and when the thread ended its
    /// handle's buffers stayed in its arena, resident and nobody's -- at
    /// ten million keys under 1 GiB the arenas of the threaded passes'
    /// readers held most of the 57-68 MB free beside a group at its limit
    /// (`docs/measurements.md`, "The allocator's threshold is the process's").
    /// A group of one record longer than a cell keeps a buffer of the
    /// allocator's. Off; `supdb-zmemoslab` turns it on.
    #[doc(hidden)]
    pub zpages_memo_slab: bool,
    /// A point read's first touch of a block-coded group of a
    /// verified page decodes the group into the read's own buffer only as
    /// far as the walk for its key reads (`zpages::seek_group_partly`,
    /// `zlz4::decompress_more`), and the handle's memo takes a group at
    /// its second touch (`zfile::Memo::admit`), decoded whole as before.
    /// A read wants one record and the decoder is sequential: every miss
    /// of the memo decoded its group whole, into a buffer of the memo's
    /// last written thousands of decodes ago, and displaced a group that
    /// may have been read again -- and a store larger than its caches
    /// reads most of its groups once. On; off, a test's seam, is the whole
    /// decode into the memo at every miss, the shape before.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub zpages_point_part: bool,
    /// A handle keeps where the keys it read through the memo
    /// lie -- the form file, the page, the group and the record's offset,
    /// by the key's hash (`zfile::Memo::key_at`) -- and a point read asks
    /// it first: the group asked of the memo and the record's key
    /// compared where it lies, with no filter, fence, page view or walk
    /// of the group for a key read again. A megabyte a handle that reads
    /// the compact form by key, asked at every such read: where no key is
    /// read again it is a probe of a table the core's cache does not
    /// hold, for nothing, the pairing in `docs/measurements.md`, "The
    /// handle's memo of decoded groups". `supdb-znopointkeys` has no
    /// table.
    #[doc(hidden)]
    pub zpages_point_keys: bool,
    /// A point read through a form file asks the form file's filter before
    /// its fence, so a key the partition does not hold is answered with no
    /// page touched: a probe of the filter's block at every read, a line
    /// the core's cache does not hold for a read of a cold key, for the
    /// reads of absent keys alone. Off is the read without it, which finds
    /// an absent key absent at its page; `supdb-nocachezpagesnofilter` is
    /// the forced form without it.
    #[doc(hidden)]
    pub zpages_point_filter: bool,
    /// A point read through a form file asks for its filter's block at
    /// the read's start and searches the fence while the line comes in,
    /// the filter asked after the fence where it was asked before it: the
    /// filter's probe was a line the core's cache did not hold, waited for
    /// on its own at every read of a cold key. The answers are the same,
    /// an absent key answered with no page touched either way. Off: the
    /// filter first, the shape before; `supdb-nocachezpagesfilterahead`
    /// prices it on the forced form and `supdb-zfilterahead` on the
    /// default.
    #[doc(hidden)]
    pub zpages_filter_ahead: bool,
    /// The bulk walk asks for the head of the next entry's page at the
    /// last group of a page it walks on past (`zfile::ZFile::ask_next_group`),
    /// the cursor's ask (`zfile::ZCursor::ask_group_ahead`) on the path the cursor's was
    /// never given: the core's prefetcher streams a page's bytes and stops
    /// at its end. `supdb-zbulknoahead` asks for nothing, the shape before.
    #[doc(hidden)]
    pub zpages_bulk_ahead: bool,
    /// The bulk walk's ask made for the next group of the same page too,
    /// at every open it walks on past. Paired at ten million keys under
    /// 1.25 GiB it read the threaded scans 1.04-1.06x and the
    /// single-threaded scan 0.94-0.97x in two sittings, the next group's
    /// bytes following the one being walked, which the core's prefetcher
    /// already fetches. `supdb-zbulkaheadwithin` is the arm.
    #[doc(hidden)]
    pub zpages_bulk_ahead_within: bool,
    /// The block path's cursor over a form file
    /// (`zfile::ZCursor`) steps the fence to the next entry where its walk
    /// ran off the end of one, as the bulk walk does:
    /// the cursor's `next_group` at a page's last record placed itself by
    /// the rank, a binary search over the fence's first ranks at every page
    /// a walk crossed. The bulk walk serves a partition with nothing
    /// unsealed over it and the cursor every other -- each block of a
    /// partition the write mixes have left a key in, the overlay walk and
    /// the merge path -- so the store the mixes leave searched at every
    /// page where the store as loaded stepped: a ninth of the cursor's own
    /// time in a profile of the threaded scans after the mixes at ten
    /// million random ids under 1.25 GiB. The steps are counted
    /// (`ZCounts::cursor_steps`). Off; `supdb-zcursorsteps` is the arm.
    #[doc(hidden)]
    pub zpages_cursor_steps: bool,
    /// A walk of a sparse stride form steps its key by writing
    /// the next key's field where it lies (`zpages::KeyCodec::render_field`):
    /// the digits made a word at a time and stored once over the field, the
    /// prefix standing from the key before. A sparse form holds each key's
    /// number, so every record of a walk renders one, where a whole run's
    /// walk adds one to the key in place; the step before rendered the whole
    /// key a byte a digit into a buffer of its own and copied it over the
    /// key, a load of sixteen bytes from sixteen stores of one that nothing
    /// forwards -- a quarter of the threaded scan pass in the render and a
    /// ninth in that copy, in a profile at ten million random ids under
    /// 1.5 GiB. Off; `supdb-zsparsebuildstep` is the arm.
    #[doc(hidden)]
    pub zpages_stride_step_direct: bool,
    /// A scan's blocks over a covered partition read through one cursor
    /// held across the blocks the scan walks in that partition
    /// (`PartReader`): the clean runs, the sparse blocks' runs between
    /// their keys, and the builds of the blocks the walk reaches, each
    /// group the scan crosses opened once. Off is the shape before: a
    /// cursor placed for each block's walk and each block's build, and a
    /// clean run dispatched into the form file afresh
    /// (`Reader::cache_scan`), each placement a rank search over the
    /// fence, the group opened again and the page's header checked. The
    /// write mixes leave a few unsealed keys in every cold partition, so a
    /// covered scan of fifty in ycsb-E at ten million keys under 1.25 GiB
    /// crossed a sparse block in two of three and placed 2.5 cursors or
    /// dispatches, 66,000 for 26,000 scans, and opened 7.5 groups where it
    /// spans 2.7 -- the decode of the groups opened twice was a tenth of
    /// its thread. On; off is a test's seam, for counting a scan's
    /// dispatches a block (`tests/zpages.rs`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub zpages_scan_cursor: bool,
    /// A scan of a covered partition that wants more keys than
    /// its first page holds asks the kernel for the pages it will cross
    /// after it, at once (`MADV_WILLNEED`, `zfile::ZPREFETCH_PAGES` of them
    /// at most, the keys still wanted over the mean a page), so that out
    /// of core the walk finds them coming in instead of faulting on each;
    /// in core the advice is a syscall for pages that are there. Off, a
    /// handle asks by its own census, as the design gates it: while the
    /// last window it closed with scans in it counted a fault in twenty
    /// scans or more (`ZSCAN_AHEAD_PER`), and not otherwise. On, every
    /// such walk asks, the arm `supdb-nocachezpagesprefetch`'s shape. Both
    /// counted `prefetches`. Off. A form file that is read by asking for each
    /// page, a store's under a cipher, asks whatever this says: its pages
    /// are bytes of an envelope mapped for reads far apart, so nothing
    /// reads ahead of its walk but the ask (`zfile::ZFile::attach`).
    #[doc(hidden)]
    pub zpages_scan_prefetch: bool,
    /// Whether the writer's own reads are counted by the controller's
    /// census, as a handle's are, through the writer's engine slot, while
    /// the gate is the census's -- the controller deciding -- and not while
    /// the form serves, where the exits read the handles' windows. Off,
    /// only handles were counted, so a store read through its writer gave
    /// the controller nothing to buy on: the suite's single-threaded passes
    /// read through the writer, and under `Auto` the rent waited for the
    /// threaded passes, eight to ten seconds after the reads began at five
    /// million keys under 640 MiB.
    #[doc(hidden)]
    pub zpages_writer_census: bool,
    /// Whether the controller buys on the model's prediction, as the eager
    /// entry buys a build (`zpages_build_eager`), where the sampler finds
    /// form files on disk for the share of the partitions' keys whose
    /// attach installs the form (`zselect::COVERED_ENOUGH`), so that the
    /// purchase is mostly an attach (`zselect::ZSelect::set_attach_eager`):
    /// once, before any exit or cancel, with the partitions settled, every
    /// other clause of the buy standing, and the model's predicted saving
    /// past the selector's line to enter where the rent would take the
    /// group's pressure for it: after a load the group's refaults are the
    /// load's as much as the store's, and a store a few percent past its
    /// budget was bought under them and cancelled a second later by the
    /// vanish rule. The rent waits for the group's refaults to pass half
    /// the faults over a trailing window, and the records a build ahead
    /// drops past the line come back as faults
    /// the kernel does not count as refaults, so after a load past the
    /// budget the evidence came eight to nine seconds after the load's end
    /// with eighteen or nineteen of nineteen files on disk, where the entry
    /// buys two seconds after it; paired at five million keys under 640 MiB
    /// the entry read the read pass 1.8x the rent's in both orders. On as
    /// shipped; off, the rent alone, is a seam the tests set.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub zpages_attach_eager: bool,
    /// Under `ZPages::Auto`, the builds ahead start once
    /// the raw form's populations pass this percent of the store's budget,
    /// read at every tick, and go on while seals land -- a merge in flight
    /// still holds them, since its landing would supersede what they build
    /// -- oldest first, since the page cache gives up its oldest pages first
    /// and the builder outruns the landings, and only for a partition whose
    /// records the page cache still holds (`LAND_RESIDENT` of them, by
    /// `mincore`): a partition that lands while the store is past the line
    /// is built from memory, where a build after the load reads its records
    /// back from the device beside the readers' faults (a tenth of its wall
    /// CPU at five million keys under 640 MiB, the rest the device), and one
    /// the load has pushed out is left to the controller's build
    /// (`ZCounts::ahead_cold`). The files stay dormant until the controller
    /// buys, which then attaches them (`zpages_attach_eager`). A build ahead
    /// leaves the raw form's cache as it found it: it drops no record
    /// behind it, and while the raw populations are under the budget its own
    /// file is written back and dropped a piece at a time, so a store that
    /// stays under its budget pays for the bet in its load and nothing else.
    /// Fifty as shipped: at five million keys under 640 MiB the builds ahead
    /// at fifty take eighteen or nineteen partitions of nineteen from memory
    /// and the install comes two seconds after the load's end in most reps,
    /// where seventy-five takes twelve to seventeen, installs three to
    /// twenty-five seconds after it and reads the read pass at 0.56-0.60x
    /// of fifty's in both orders, for a load a tenth cheaper; a hundred
    /// starts later still. The price is the ordered load's tenth, at five
    /// million keys and at three million, which fits and buys nothing.
    /// Zero, off: no build ahead.
    #[doc(hidden)]
    pub zpages_land_pct: u32,
    /// The builds ahead at landing (`zpages_land_pct`) wait while scans
    /// are near -- from the store's first scan until a writer's seal finds
    /// two stores' worth of writes since the last one
    /// (`Shared::scans_far_at`) -- since the controller
    /// buys on its point reads' faults and a store that is scanned and not
    /// point-read gives it nothing to buy on, so a form file built ahead
    /// there waits dormant until a merge replaces its partition. Over the
    /// bounded roster at ten million keys under 1.25 GiB the store the lag
    /// sweep runs on was never bought and built ninety-three files ahead
    /// through its bursts and passes, each a partition read from the device
    /// and a file written beside the scans: the ten-percent pass read
    /// 580-680 MB and wrote 380-450 MB at the device against 64-105 and
    /// none with no builds ahead (`supdb-noland`), and ran at half its
    /// rate; and the store the ordered load made built its files in the
    /// load and the point-read pass after it, before any scan, where they
    /// are what let the controller install a second after it bought --
    /// with none ahead, the read and scan passes after the load ran at a
    /// fifth and a tenth. Paired against the shape before it over the whole
    /// roster in two sittings, the ten-percent pass read 2.2x and 1.4x, the
    /// sweep's weighted sum 1.71x and 1.03x, the passes after the load
    /// level or ahead, and the mixes, half a second each at that rung,
    /// either way by sitting. Off, the builds ahead take no account of the
    /// scans, a seam the tests set.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub zpages_land_scans_far: bool,
    /// A merge's output partition is given its form file as it
    /// is finished, by a builder the merge's thread starts while the pages
    /// it just wrote are in the page cache -- at most `zpages_ahead_builders`
    /// at once, the merge waiting for a slot, which keeps it at the
    /// builders' pace and its outputs resident for them -- where the store
    /// is past the share of its budget the builds ahead at landing start
    /// at (`zpages_land_pct`) or the form is installed; the landing finds
    /// the files on disk, and a build's end has the selector's reading
    /// refreshed against the files where they cover the keys
    /// (`Maint::z_sample_refresh`), so the attach follows. The builds ahead at
    /// landing wait for the landing, for the scans around them and for the
    /// builder's slot, and read the partition back from the device once
    /// the merge's later outputs have pushed it out: at ten million keys
    /// under 1.25 GiB the lag sweep's store came out of the shuffled load's
    /// last merge with two files of twenty-four and its first pass walked
    /// the raw form, and the full rewrite's pass read the merges' outputs
    /// back for their builds, a third of the 3.7 GB it read at the device
    /// (`docs/measurements.md`, "Form files built at a merge's finish"). On;
    /// off is a seam the tests set.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub zpages_build_at_finish: bool,
    /// Whether a build ahead past the selector's line to enter takes a partition whatever share of its
    /// records the page cache holds, one found cold before included. Below
    /// the line the bar stands (`LAND_RESIDENT`), since a store that fits
    /// would read records back from the device for a bet it loses; past it
    /// the bet is the controller's to win, and the controller builds the
    /// same partitions from the device after its buy, later and under the
    /// readers -- at five million keys under 640 MiB three or four
    /// partitions went cold in about a third of the reps, the files on disk
    /// at the sample covered too little of the keys for the attach entry,
    /// and the install came at eleven to twenty-six seconds where it comes
    /// at two. Paired against the bar kept past the line, every rep of eight
    /// had every file on disk and installed at 2.2-3.7 s, where the bar's
    /// arm installed two of its eight at eighteen. On as shipped; `supdb-cache64tofitautozpagesdropland50coldskip` is the
    /// bar past the line too.
    #[doc(hidden)]
    pub zpages_land_cold_past: bool,
    /// Under a cipher the builds ahead at landing start past this percent
    /// of the store's own cache of plaintext as well, by what its
    /// partitions' files come to against the cache's budget, whichever
    /// line is met first; zero for the controller's budget alone. That
    /// budget is of the kernel's page cache by the raw form's populations,
    /// which is where a plain store's records leave memory; a store under a
    /// cipher's leave where its own cache gives them back, and the kernel
    /// has let their ciphertext go long before. The cache holds the
    /// partitions whole and beside them what is in flight -- a run's file,
    /// a merge's outputs, the builds' own form files until their envelopes
    /// -- so it reaches its budget with some four fifths of it in
    /// partitions; and a percent of the controller's budget is a percent
    /// of a page cache the store's own cache stands in. At five million
    /// keys under 640 MiB, started at half the cache the builder met a
    /// backlog of eight to twelve partitions as the cache first gave back
    /// and the store read in two shapes, by whether the selector's
    /// crossing came inside the load; at a quarter, in one.
    #[doc(hidden)]
    pub zpages_land_cache_pct: u32,
    /// The crossing asks for the raw pages of the partitions
    /// it has no form file for, ahead of the form files it asks back
    /// (`Maint::z_cross`). A partition whose
    /// records the cache let go during the load is one no build ahead
    /// takes while the store is under the line, and after the crossing it
    /// waits for the builder behind the builds in flight; until its form
    /// file is built its reads go to the raw form, a fault on a hash page
    /// and one on a record page each. At ten million keys under 1.25 GiB
    /// there is one such partition at the load's end, a fifth to two
    /// fifths resident, and with the dropped files asked back
    /// (`zpages_ask_dropped`) its raw records took 14,874 of the 18,285
    /// major faults of the one-thread read pass over stride files, the
    /// reader at nothing else for a second and a half of 2.3 (`perf
    /// record -e major-faults -c 1 -d` over `bench ab --arms
    /// supdb-zstrideroomconvaskhot,supdb-zaskdropped --size 10000000
    /// --bound 1342177280 --passes load,read --reps 1 --ops-div 10`, at
    /// `1e7ba94`). The build reads those records anyway, a window ahead of
    /// its walk; asked for whole and first, they are one stream at the
    /// head of the device's queue, and the reads and the build both find
    /// them. Priced with `zpages_ask_dropped`, whose doc has the cells.
    /// On; `supdb-znocrossraw` asks for the form files alone.
    #[doc(hidden)]
    pub zpages_cross_asks_raw: bool,
    /// The drop of a served partition's ordered index from the
    /// page cache (`zpages_drop_raw`) is made again a second later, for the
    /// pages the first left: one under writeback, or held for a moment by
    /// another. They stand in
    /// the page cache, read by nothing, until a reclaim takes them. Where
    /// the group is at its limit that is soon. Where it is not they stay:
    /// at ten million keys under 1 GiB the store whose load is built in
    /// the stride form (`zpages_stride`) held 20 MB of ordered indexes
    /// through every pass to the scrambled mixes, where the block form's
    /// store, whose read pass runs at the limit, held 6
    /// (`scripts/resident.py` at each pass's start), and the hot-raw
    /// policy's room (`zpages_hot_raw_slack`), which counts the group's
    /// cache whatever it is, came out short of the Zipfian's head
    /// partition by about that: no release in four reps of six where the
    /// block form's store released it in every one, and A 0.79x in six
    /// pairs of six (`docs/measurements.md`, "The raw files dropped once a
    /// form serves"). The second drop is the file's advice alone, and it
    /// is made of no partition the hot-raw policy has asked for or
    /// released, whose seeks read the index, nor of a merge's input or a
    /// build's. On the block form's engine alone it was a trade, some
    /// mixes a tenth ahead and others a tenth behind in both orders at
    /// each ten-million bound; beside the stride form it is what lets the
    /// hot-raw policy make its release under 1 GiB, and it is on with the
    /// form (`zpages_stride`, whose doc has the cells).
    /// `supdb-zstrideallcdrop` is the engine without it.
    #[doc(hidden)]
    pub zpages_drop_again: bool,
    /// The builder's turn comes when a job of its ends, and
    /// not only at the controller's next step. The controller steps once a
    /// census interval, a tenth of a second, and takes a finished build or
    /// warm in and starts the next at its step alone, so a chain of the
    /// builder's jobs ran one a step however short each was: at ten
    /// million keys under 1 GiB the warms of 29 form files the cache held
    /// already took two and a half seconds, a job a step, with the
    /// conversions that were due behind them (`zpages_stride_convert`),
    /// and each of the 24 conversions was taken in 20-90 ms after it
    /// ended, a second and a half of the nine and a half they took
    /// (`SUPDB_ZPAGES_TRACE` over `bench ab --arms
    /// supdb-zstrideroomconvaskhot,supdb --size 10000000 --bound
    /// 1073741824` in the row's passes, at `1e7ba94`). A job's thread
    /// wakes the segment work's as it ends; with the option the turn it
    /// wakes into takes the job in and starts the next, under the levels
    /// of the controller's last decision and none of its pulses. Priced
    /// with `zpages_ask_dropped`, whose doc has the cells. On;
    /// `supdb-znodriveend` is the turn at the controller's step alone.
    #[doc(hidden)]
    pub zpages_drive_at_job_end: bool,
    /// The hot-raw policy (`zpages_hot_raw`) runs beside the
    /// stride form, over the partitions a block file serves. It stood
    /// down wherever the stride form was asked for, since a stride file
    /// counted no decode or open and sat at nothing in the median a
    /// block file's skew is read against; a stride file counts its reads
    /// as the groups a block file would have opened now, where the look
    /// asks it to (`ZFile::ask_stride_heat`). A partition a stride file
    /// serves is rated with the rest and never released: its reads are a
    /// raw partition's already, in two thirds of the room. At ten million
    /// keys under 1 GiB, where the store's stride files are converted out
    /// (`zpages_stride_convert`) and every partition ends in the block
    /// form, the stand-down was what the arm read B at 0.76-0.84x of the
    /// default by, which serves its hottest partition raw there
    /// (`docs/measurements.md`, "The stride form"). On with the form
    /// (`zpages_stride`); `supdb-zstrideroomconvask` is the stand-down.
    #[doc(hidden)]
    pub zpages_hot_raw_beside_stride: bool,
    /// A form file whose build dropped it from the page cache
    /// as it wrote it is asked back of the kernel whole when the build is
    /// taken in with the store past the selector's line. A build ahead
    /// begun under the line writes its output back and drops it, so that
    /// a raw form that fits keeps its cache (`zpages_land_pct`); the
    /// crossing drops the records of every such file on disk and asks
    /// for the files the budget holds
    /// (`Maint::z_cross`), and a build in flight at the crossing is
    /// not on disk yet. Taken in after it, its file was attached with none
    /// of its pages in the cache, and under the random advice each came by
    /// a fault of its own: at ten million keys under 1.25 GiB the two
    /// builds ahead in flight as the load ended, the largest two
    /// partitions of the store's tail, took 22,000 of the default's 26,400
    /// major faults over the one-thread read pass and 30,300 of 40,100
    /// where the files are stride files, every page of both files, while
    /// the 24 files asked for at the crossing took none (`perf record -e
    /// major-faults -c 1 -d` over `bench ab --arms
    /// supdb-zstrideroomconv,supdb --size 10000000 --bound 1342177280
    /// --passes load,read --reps 1 --ops-div 10`, each fault laid to its
    /// file by the process's maps, at `c24b7cd`). With the option the file
    /// is asked for before the attach where the form is wanted, and where
    /// it lands dormant after the crossing its records are dropped and it
    /// is asked for as the crossing did for the rest. With the two options
    /// about the load's end beside it (`zpages_drive_at_job_end`,
    /// `zpages_cross_asks_raw`) and against the engine before the three,
    /// the one-thread read pass after the load read a third to a quarter
    /// faster at ten million keys under 1 GiB in every pair of both
    /// sittings, and level to a third faster under 1.25 GiB by which shape
    /// the default's pass took; no other cell was apart in both orders at
    /// either bound or at three million keys, the lag sweeps among them,
    /// and in core none of the three acts (`docs/measurements.md`, "The
    /// load's end: dropped files asked back, the crossing's raw ask"). On;
    /// `supdb-znoaskdropped` leaves a dropped file to its faults, and
    /// `supdb-zblock` is the three off together.
    #[doc(hidden)]
    pub zpages_ask_dropped: bool,
    /// The form file's groups in the record coding
    /// (`zpages::ZCODING_RECORD`), every record's tail stored raw and LZ4
    /// never tried on one: the heads
    /// front-coded against the group's first record as that coding has
    /// them, the values the records' own bytes, so a decode is a copy a
    /// record and a point read copies one. About 108 bytes a record at the
    /// suite's shape against 120 stored whole and 68 under LZ4: at five
    /// million keys under 640 MiB the stored-whole form did not fit beside
    /// the process (0.31 major faults a scan in the scan pass) and this one
    /// should, at about 556 MB of 594 available. Off;
    /// `supdb-nocachezpagesrecordraw` is the forced arm and
    /// `supdb-cache64tofitzpagesrecordraw` the forced form with the block
    /// cache, against `supdb-cache64tofitzpages`.
    #[doc(hidden)]
    pub zpages_raw_tails: bool,
    /// Once a form file serves a partition, the partition's raw
    /// file and its ordered index are dropped from the page cache: the
    /// store's own mappings of them unmapped (`MADV_DONTNEED`), since a cache
    /// drop skips a mapped page and the open's check of the key section's
    /// checksum row maps all of it, then the files' clean pages dropped
    /// (`POSIX_FADV_DONTNEED`). The build drops the records behind it
    /// already; what it left was the raw key section the raw point read
    /// probes and the ordered index, 120 MB of the 500 the store's files
    /// held at five million keys under 640 MiB, which the form's point
    /// reads and scans never touch, while the form four partitions
    /// raw-tailed faulted 0.013 a read for its last 21 MB. A raw read after
    /// it -- a merge's, the controller's trial -- reads them back from the
    /// device. Under `Auto` at its install (`z_drop_now`), five
    /// million keys under 640 MiB in both orders: the mixes after the
    /// install read C 1.24-1.43x, D 1.41-1.69x and E 1.20-1.35x, A level,
    /// their faults gone from 0.001-0.018 an operation to none, and the
    /// passes before it level; in core the form serves nothing and nothing
    /// is dropped. On; off is `supdb-cache64tofitautozpages` and the
    /// `cache64tofit` arms named without `drop`, which pin the shape before
    /// it; the suite's other arms follow the engine.
    #[doc(hidden)]
    pub zpages_drop_raw: bool,
    /// Whether the controller buys its first form at SUSPECT on the model's
    /// prediction, once the sampler has priced it and the partitions have
    /// stood for `zselect::EAGER_SETTLE` with nothing of the segment work in
    /// flight (`zselect::Input::rewriting`: a merge, a promotion or a seal,
    /// whose landing would supersede the build), instead of after the ski
    /// rental's wait for the readers to waste the build's price; every
    /// purchase after a cancel or an exit is the rent's. Off as shipped: the
    /// rent bounds the loss of a workload that stops at twice the price,
    /// and the eager entry's loss case is a store that is loaded, outgrows
    /// the budget and is never read. `supdb-nocacheautozpageseager` is the
    /// arm.
    #[doc(hidden)]
    pub zpages_build_eager: bool,
    /// A test's seam for what the controller reads from the platform
    /// (`zfile::ZInject`): the budget, the refault rate and the clock,
    /// per store.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub zpages_inject: Option<std::sync::Arc<zfile::ZInject>>,
    /// The store's segment work (`Maint`) -- a seal's
    /// landing, the merges, the promotions, the manifest and the WAL
    /// retirement -- runs on a thread of its own and publishes from there,
    /// so a commit joins nothing and a seal's publish is off the writer's
    /// thread. `false` is the shape before it: the writer drives the same
    /// work inline, at its commits, seals and flushes.
    #[doc(hidden)]
    pub publish_in_background: bool,
    /// A store with pieces and no partition is partitioned by
    /// the segment work rather than when `l0_trigger` pieces have piled
    /// up: every scan over it takes the merge path and every read consults
    /// every piece, and a partitioning happens once in a store's life. A
    /// promotion rewrites nothing and happens as soon as it can -- at a
    /// landing, at open -- and a seal over an empty store names the first
    /// partition itself; a merge is a rewrite and waits until something
    /// reads the store. A `sync` hands its live table to a seal as well,
    /// whenever the table holds anything, no table is handed already and
    /// the segment work runs on its thread (`publish_in_background`), seal
    /// in flight or not, and without waiting for room or freezing it
    /// (`Db::hand_tail`): the table stays the live one until the landing
    /// installs an empty one in its place or the writer's next write
    /// freezes it under a fresh one, whichever publishes first, and a
    /// piece whose keys lie above its partition's last is promoted by link
    /// at its landing. Everything but the durable write is the segment
    /// work's, and inline the writer would be doing it itself.
    #[doc(hidden)]
    pub adaptive_shape: bool,
    /// Whether a seal rotates the WAL, the shape before seals kept it.
    /// Rotating, the seal syncs the log, starts the next file and syncs
    /// the directory on the writer's thread -- 2.8 ms of a 5-6 ms freeze
    /// commit at a hundred thousand keys, the fdatasync on a buffered
    /// store whose commits never sync -- and the landing retires the
    /// file. Off, the default, a write only logs: the seal takes its end
    /// from the live file's sequence and leaves the file open: replay skips every record below the manifest's covered
    /// sequence inside a file as it does across files, and a seal ends
    /// on a commit frame, so a file that spans a landed seal replays as
    /// one that does not. The log rotates by size instead, at a commit
    /// past `seal_bytes` of it, leaving what the policy left unsynced to
    /// the policy's next sync (`Db::rotate_wal`): replay carries each
    /// file's sequence into the next, refuses a gap where
    /// the file before was synced when the next began, and ends the log
    /// at one where it was not. A closed file retires at the landing of
    /// the next seal, which covers every record in it. A seam for the
    /// tests that build a retired log file. Its own code, the seal's sync
    /// of the log whatever the policy (`Db::seal_log_synced`) and its
    /// rotation at the seal (in `seal_table`), is compiled only under
    /// `testing`; what it shares with the default is the size rotation's
    /// (`rotate_wal`: the next file, its directory barrier and its
    /// header), the retirement of closed files at a landing
    /// (`closed_wals`), and the replay of a log of several files.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub seal_rotates_wal: bool,
    /// A commit under the seal threshold seals anyway when no
    /// seal is writing a table -- the frozen list empty and no table
    /// handed -- and the live table holds `SEAL_CAP_FLOOR` or more: the
    /// sealer runs whenever it is idle, so the unsealed backlog at any
    /// moment is at most what was written while one seal ran, and a
    /// `sync` finds a small table to hand rather than up to `seal_bytes`
    /// of one. Hashed tables alone: a direct run writes its segment as it
    /// goes and closes at the threshold. Only where the segment work has
    /// a thread of its own, since inline every seal is joined. And only
    /// in a stretch of writes nobody reads (`Db::read_mode`): a store
    /// being read, by key or by range, keeps its writes in the table,
    /// where a point read is one hash probe and a scan reads them through
    /// the forms, both cheaper than over a piece in flight and then a
    /// piece; sealed meanwhile, a backlog left by a point-read phase met
    /// the scans of the phase after as a frozen table and then a piece,
    /// and ycsb-E read 0.88-0.91x. While the idle seals run the threshold
    /// is `seal_bytes` alone, the cap left off, since the idle seals keep
    /// the backlog small; with reads around the cap stands. A commit in
    /// such a stretch with no scan near files no backlog into the forms
    /// either, since the idle seals put partitions under a load nobody
    /// reads.
    #[doc(hidden)]
    pub seal_idle: bool,
    /// Runs of values up to this many bytes, 256 by default, are stored
    /// inline in the index record rather than in a block, so a point read of
    /// such a key touches the hash slot and the record and nothing else. Zero
    /// stores every value in a block. No more than 1,073,741,823, a quarter
    /// of what a segment's records may take, since a merge ends a partition
    /// where one more run of this size could take it past that; an open
    /// refuses a larger one.
    pub inline_bytes: usize,
    /// Target bytes per partition: how many partitions the first partitioning
    /// cuts, and how many keys one holds before a merge splits it. A target
    /// below 4 MiB is not held to where it would leave a partition fewer
    /// than a thousand keys. 64 MiB by default; `None` takes `seal_bytes`, or
    /// 1 KiB where that is less, and an open refuses less than 1 KiB. A
    /// partition is a file, an index and a mapping, and a seal whose keys
    /// touch every partition writes a piece for each, so partitions much
    /// smaller than the default are for small stores: the first partitioning
    /// cuts no more than one for each thousand keys, or 4,096 where that is
    /// more.
    pub partition_bytes: Option<usize>,
    /// How reads advise the kernel about the segment mappings (`ReadAdvice`);
    /// `Adaptive` by default.
    pub read_advice: ReadAdvice,
    /// Under `ReadAdvice::Adaptive`, the bytes a scan must expect to walk
    /// before the kernel's readahead is asked for it, 256 KiB by default. The
    /// span is the scan's limit times the mean bytes a key takes in the live
    /// segments, and for a scan with an end (`Reader::scan_range`,
    /// `Reader::scan_prefix`) the keys it has walked times that; a scan below
    /// it reads under `MADV_RANDOM`, where a short scan's seeks pay for no
    /// readahead they never read, and one at or above it under the kernel's
    /// default, where the readahead is what the scan goes on to use. It is not
    /// the device's readahead window.
    ///
    /// Under any advice, a scan at or above it is a long one. Outside
    /// `Isolation::Dirty` and another call of its handle's, one keeps no more of
    /// the tables and files the store replaces while it runs than a snapshot
    /// does, until a write is made through that handle or an isolation set there
    /// (`Reader::scan`). Where nothing is sealed there is
    /// no such mean: a scan of no limit alone is long, and one with an end once
    /// it has walked about a thousand keys.
    pub scan_readahead_bytes: usize,
    /// Recycle retired WAL files instead of removing them, and pre-write a
    /// file not yet written through ahead of the commits that gain by it
    /// (`wal_ahead_bytes`), so every block such a
    /// commit's fdatasync touches is already allocated and written. On
    /// ext4 an fdatasync of an append that grows the file
    /// commits an inode change through the journal; an overwrite does not,
    /// and LMDB's commit is an overwrite. The write mixes' commits are where
    /// it pays, and the loads, whose commits are few and large, are where it
    /// was first priced and read a tie (`docs/measurements.md`, "Recycled
    /// log files, written ahead a run of small commits at a time"). Off is
    /// the log grown by its appends and a retired file removed: a seam for
    /// the tests that build a log that is not recycled.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub recycle_wal: bool,
    /// Under `recycle_wal`, where every commit syncs
    /// (`SyncPolicy::Always`), how far past a commit's end a file not yet
    /// written through is pre-written at once, and never further than
    /// `seal_bytes`, the size the log rotates at: zeros in page-sized
    /// writes, which the commit's fdatasync flushes with its frames, one
    /// journal commit for the file's growth where every append paid one
    /// (a commit of at most 32 KiB, once its run of such commits has
    /// written the reach itself; a larger one appends). Zero
    /// pre-writes the whole file to `seal_bytes` when it is made, the live
    /// file and a spare at `Db::create` and a file at a rotation that
    /// finds no spare, the shape first priced: 64 MiB written and synced
    /// to create a store, and 32 MiB at rest in every store however
    /// little it holds. Under any other policy only the retired files are
    /// recycled, whose blocks their last life wrote.
    #[doc(hidden)]
    pub wal_ahead_bytes: usize,
    /// Whether the store keeps merged copies of the partition blocks that
    /// scans read over unsealed keys, so a scan over them walks one sorted copy
    /// instead of merging the partition with the writes above it; on by
    /// default. A block is built at a scan's first read of it and kept current
    /// with the writes to the keys it owns. A block with a key whose values
    /// pass 256 KiB, or whose values together pass a few megabytes, is merged
    /// at each scan and not copied. What the cache costs is memory, bounded by
    /// `scan_cache_bytes`. Off, every scan merges.
    pub scan_block_cache: bool,
    /// The most bytes the block cache holds in built blocks: the writer's,
    /// which every handle's scans read while they are whole, and beside
    /// them the same again for the blocks the caller's handles build for
    /// themselves, together. A handle has of that what the others leave, or
    /// an even part of it where they leave less: a handle that filled the
    /// cache before the others came keeps what it built until it next
    /// builds or drops, and while such handles sit idle the handles hold up
    /// to twice the budget between them. A handle that holds its part builds
    /// one block in eight of those its scans come to past it, in place of
    /// one it held, and merges the rest as with the cache off; one left
    /// room for fewer than four blocks merges them all. Zero, the default,
    /// starts from an eighth of the memory the store may use
    /// (`Options::memory_budget`), with no bound where that cannot be read, and
    /// grows past it into what the store's files leave free. A block
    /// that collected far more keys than its records is copied where the copy
    /// stays within an eighth of the budget and its build, whose memory is
    /// given back, takes no more than is free of the budget or than the
    /// eighth, the builds of every handle at one time no more than half of
    /// it; otherwise each scan merges it.
    /// Past its budget a build sheds the least recently touched of a few
    /// sampled blocks until it is under, and a shed block is built again from
    /// the partition, the pieces and the memtables when a scan next wants it.
    /// A budget below what the scans touch sheds blocks the next pass builds
    /// again, so the bound is the caller's to set from the memory it has.
    pub scan_cache_bytes: usize,
    /// Whether a store with no `scan_cache_bytes` budgets its block cache
    /// from the memory available: `scan_cache_auto_bytes`, by default an
    /// eighth of `zfile::read_budget`'s limit -- the cgroup's bound, or the
    /// machine's memory -- with forms counted by their buffers' capacity,
    /// as `forms_to_fit` counts them. Below the budget the cache is the
    /// unbounded one exactly: the commit's fill, the tables called
    /// complete, no per-block bookkeeping. Where it passes the budget and
    /// the memory leaves none to grow into it binds, until there is room for
    /// what it held then and a quarter: a shed drops the writer's
    /// claim that its tables are complete (a reader finds the shed block's
    /// mark and builds it), the bookkeeping the shed chooses by starts,
    /// the commit's fill stops, and forms are built and grown to fit with
    /// the budget kept after a patch, as `scan_cache_bytes` with
    /// `forms_to_fit` has them from the start. A budget that binds from
    /// the start cost the lag sweep's full rewrite three quarters of its
    /// rate in core, at sizes where it never bound, which is why this one
    /// waits; unbounded, the default's cache after the sweep's tenth
    /// rewrite at ten million keys was the store's own size and the group
    /// of 1.5 GiB killed the process for it. Off, a test's: no budget.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub scan_cache_auto: bool,
    /// The automatic budget (`scan_cache_auto`), or 0, the default, for an
    /// eighth of the memory available, and no budget where that cannot be
    /// read.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub scan_cache_auto_bytes: usize,
    /// Where the cache passes the store's own budget, the budget grows into
    /// the room the partitions leave of the page cache's, instead of binding
    /// (`Reader::grow_auto_budget`): the controller's budget -- the group's
    /// limit less its anonymous and its shared memory and the margin, which
    /// counts the cache it has already -- less what the partitions' raw
    /// forms or form files take (`settle_room_bytes`) and what another cache
    /// was granted and has not filled. It grows by an eighth of that budget
    /// at a time, the room read again at every crossing, and binds only once
    /// the room is under an eighth of what it already allows. What it has
    /// grown by gives way where the tables, the forms pins keep or anyone
    /// else come to hold half the margin (`Reader::hold_grown`), and comes
    /// back by the same steps. An eighth of the limit bound at three million keys
    /// under 1.25 GiB, where the store and a cache of its own size fit:
    /// after the lag sweep's full rewrite the pass's working set was 388 MB
    /// of forms against a budget of 160, and the bound cache shed what the
    /// scans and the builder ahead built and built it again, 11,000 blocks
    /// in a pass of 3,000 scans with the allocator's arena locks between
    /// the threads, 450-560 ms where the arm with no budget read the pass in
    /// 36-38 (`docs/measurements.md`, "The block cache's budget grows into
    /// the room"). A budget given (`scan_cache_auto_bytes`) is held as given
    /// unless the test's seam gives the page cache's budget
    /// (`zpages_inject`). Off, a test's: the eighth as it was.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub scan_cache_auto_room: bool,
    /// Where the store's own budget would bind for want of room
    /// beside the raw form, a store no point read is near may hold its
    /// block cache in the raw records' place instead
    /// (`Reader::grant_copies`): the budget becomes what the bound leaves
    /// once the unserved partitions' key sections are given up -- the page
    /// cache's budget and the cache it already counts, less the ordered
    /// indexes and the served partitions' form files -- where a copy of
    /// every block of those partitions fits in it. It is granted by the
    /// same steps, and never to a store whose files are memory files, whose
    /// pages make no place. The room
    /// (`scan_cache_auto_room`) reserves the whole raw form beside the
    /// cache, and a block's copy stands in for its records for every scan:
    /// at three million keys under 1 GiB the lag sweep's full rewrite bound
    /// the budget twenty to sixty megabytes short of a copy for every block,
    /// the fill and its conversions stop while it is bound, and the pass
    /// after it walked a quarter of its blocks as sparse forms over records
    /// the bound had pushed out, 410-520 ms where the arm with no budget
    /// read it in 30 and LMDB in 23-35. A point read needs the records a
    /// copy does not replace, so the grant waits for a store far from them
    /// (`Shared::points_far`: none in its life, or as many writes since the
    /// last as there were of them) and is taken back at the first that comes,
    /// the budget returning to what it was before the grant. Off, a
    /// test's: the budget binds beside the raw form.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub scan_cache_copies_fit: bool,
    /// With the block cache, build ahead of the reader on a
    /// thread of its own. At the writer's first scan over a published
    /// state, a reader handle pins the store as of the last commit and
    /// builds every block a piece or an unsealed key overlays, sending
    /// each form back as it is built; the store installs the forms at
    /// its scans, while the state is the one they were built over, and
    /// splices in the keys written after the builder's commit, which its
    /// own read of the write log lists. The scans after find the blocks
    /// built. Once per state: an installed form is kept current by the
    /// settle of every write after. Under `scan_cache_bytes` the builder
    /// stops at the budget, and a store whose partitions hold fewer than
    /// `scan_cache_ahead_min_blocks` gets none. On; off, no thread, is a
    /// test's seam.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub scan_cache_ahead: bool,
    /// A block wide by its count of keys above the partition -- the last
    /// block, where every insert past the store's greatest key lands --
    /// copied once its walks have paid for the copy, and the copy kept past
    /// the wide bound, the settle appending each later insert to it, for as
    /// long as it takes no more than a part of the cache's budget: every
    /// scan that started among the inserts merged a window of the block's
    /// sources, about 50,000 instructions where a copy's walk takes a tenth
    /// of that, 385 such walks in the scrambled E at a hundred thousand
    /// keys. The block was a copy once and stopped being one because the
    /// copy was rebuilt after every inserting commit; a patch splices into
    /// a copy now, so the build is paid once. The scrambled E's wide walks
    /// fell from 385 to 17 at a hundred thousand keys and from 2,250 to 62
    /// at three hundred thousand, and it read 1.07-1.08x and 1.07-1.13x in
    /// both orders (`sh bench/scripts/pair.sh supdb-ingest
    /// supdb-ingestwidewalks 300000 --reps 12` at `b3a043dc`), once a patch stopped
    /// summing the copy's every run (`CachedBlock::dead`) and a walk
    /// stopped asking for the whole of it ahead. Off walks the block wide
    /// for as long as it is.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub forms_copy_hot_wide: bool,
    /// The partitions' blocks below which no builder starts.
    /// Measured on the probe's E, six rounds interleaved, the builder
    /// against none: at ten thousand keys, 160 blocks, 310k-351k against
    /// 598k-699k ops/s; at thirty thousand, 470 blocks, 588k-635k against
    /// 529k-772k; at a hundred thousand, 1,560 blocks, 702k-773k against
    /// 682k-758k. A test that wants the builder on a small store sets 0.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub scan_cache_ahead_min_blocks: usize,
    /// Out of core the builder ahead starts only once this many scans have
    /// been made over the state it would build for; in core it starts at
    /// the first, as before. Its forms repay their build through the
    /// scans after it, and a pass of a few thousand scans does not repay
    /// a build of a hundred thousand forms: at ten million keys under
    /// 1.25 GiB the lag sweep's passes, 20,000 scans each over a store a
    /// burst had just rewritten, ran up to twice as long with the builder
    /// starting at their first scan, the one-percent pass taking 0.5
    /// major faults an operation for the forms' pages where it took none,
    /// while E, 1.6 million scans over one state, read 1.07-1.10x. A state
    /// scanned a hundred thousand times is one being scanned, and the
    /// builder's bet is placed where the scans that pay it are
    /// (`docs/measurements.md`, "The builder ahead, started by the scans
    /// it serves"). A test sets zero to start it at the first scan.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub ahead_out_of_core_scans: u64,
    /// In core the builder ahead starts at a scan once the scans over the
    /// state number its blocks over this: by then the scans have walked
    /// about a fifth of the blocks themselves, which is the evidence that
    /// the state is being scanned and that forms built ahead of the scans
    /// will be walked. It started at the state's first scan, and its
    /// forms come back to the scanning thread in one install: at three
    /// million keys under 1.25 GiB the pass after the lag sweep's
    /// ten-percent burst, three thousand scans in thirteen milliseconds
    /// over a ninth of the store's blocks, read 20-32 ms in seven passes
    /// of twelve with the builder, 3-7 ms of it the install of thirty
    /// thousand forms the pass never walked, and 13-20 ms in twelve of
    /// twelve without; in core at a hundred thousand to a million keys
    /// the builder moved no lag pass either way, and what it buys is E,
    /// a hundred thousand scans over one state and 1.22x at a million
    /// keys (`docs/measurements.md`, "The builder ahead, started by the
    /// scans it serves"). Out of core `ahead_out_of_core_scans` is the
    /// count. Zero starts it at a state's first scan, a seam the tests
    /// start the builder with.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub ahead_in_core_scans_div: u64,
    /// The range-read structure written at ingest. The writer
    /// keeps a canonical form of every block an unsealed key overlays
    /// current at each commit, the builder ahead having made the first
    /// ones, and a reader at the last commit walks them as one structure
    /// and builds nothing; see `CanonicalForm`. On; off, every handle
    /// builds and settles its own, is a test's seam.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub commit_forms: bool,
    /// Scans over a state, through handles the caller made, before the
    /// writer keeps the canonical forms current at its commits. The
    /// structure is built once and read by whoever holds a handle, so
    /// its cost is the writer's and its benefit divides among the
    /// readers: measured over two roster positions, forms read 1.280x
    /// and 1.441x of the arm without them on the threaded scan mix and
    /// 0.849x and 0.879x on ycsb-E, which is the writer scanning its own
    /// store. One such scan is the evidence that the first case is the
    /// one this store is in.
    ///
    /// One, and it is a trade rather than a win. `bench ab` over fifteen
    /// pairs at a hundred thousand keys: maintaining regardless reads
    /// 1.075x on the threaded scan mix, thirteen pairs of fifteen, p
    /// 0.007, and 0.859x on `scan-lag` at full lag, fourteen of fifteen,
    /// p 0.001, with ycsb-E a wash. One stands because the loss is the
    /// larger and comes with twice the memory: 3,099 forms and 2.8 MB
    /// held at the end of a pass against 1,537 and 1.3 MB.
    ///
    /// Reads take a form 24,225 times over a pass, on 6,000 of the
    /// 12,000 scans through a caller's handle, and the same in both
    /// arms -- which is not evidence that maintaining is idle, though it
    /// was read that way here once. Both arms maintain by the end of a
    /// pass; the gate moves when that starts, not whether. What settles
    /// it is `supdb-settle`, which keeps the settle and builds no form:
    /// takes fall to zero and the threaded scan mix to 0.585x on four
    /// threads, fifteen pairs of fifteen. The forms built at a commit
    /// are the forms a read takes, and they are worth 1.71x on that
    /// workload against not building them at all.
    ///
    /// Zero now, where it was one. One waits for a handle the caller made
    /// to have scanned, on the reasoning that the forms lose where the
    /// writer reads its own store; measured against the seal cap that is
    /// no longer true. Eleven pairs each: at ten thousand keys the lag
    /// sweep reads 1.369x at a hundredth unmerged, 3.352x at a tenth and
    /// 5.643x at all of it (10/11 and 11/11, p<=0.012), and at a hundred
    /// thousand 1.398x at a hundredth (11/11, p=0.001), with every mix
    /// and the load within noise and the forms' bytes unchanged there.
    /// Before the cap the same flip lost 0.869x at the fully unmerged
    /// point and cost 2.18x those bytes: capping the seal leaves less
    /// unsealed, so the fill it pays for is smaller and the reads that
    /// use it are the same. The cost that is left is memory on a small
    /// store -- 162 KB of forms against 1.52 MB at ten thousand keys --
    /// and `scan_cache_bytes` is the bound for a caller who minds.
    #[doc(hidden)]
    pub forms_from_reader_scans: usize,
    /// Whether the writer, having settled its batch into the blocks it
    /// landed in, also builds a form for every block an unsealed key
    /// overlays and publishes what it touched. Off keeps the settle and
    /// the install of the builder ahead's forms and stops there.
    ///
    /// It was added to test a wrong guess -- that the forms built here
    /// are not the ones read, since adoption did not move between the
    /// gated arm and the ungated one -- and it refuted it: off, a read
    /// takes no form at all (24,225 to none) and the threaded scan mix
    /// falls to 0.585x on four threads and 0.638x on two, fifteen pairs
    /// of fifteen. It is kept because it prices the whole mechanism in
    /// one option: what the forms at a commit are worth is 1.71x there,
    /// against 1.172x on `scan-lag` at full lag and 1.130x on ycsb-E for
    /// not paying for them.
    #[doc(hidden)]
    pub commit_forms_build: bool,
    /// Publish the scan snapshot in the state, where every handle adopts
    /// it instead of sorting the unsealed keys again. Off is the shape
    /// before it, kept as the comparison arm: measured against it over
    /// two roster positions, the threaded scan mix read 1.145x and
    /// 1.212x and nothing else moved, so this is on.
    #[doc(hidden)]
    pub share_snapshot: bool,
    /// Unfiled writes, as a share of the partitions' keys,
    /// past which a commit settles into the forms whether or not a scan
    /// has preceded it; zero never does.
    ///
    /// A run of writes with no read between them settles only its first
    /// batch, and the first read after the run files every batch since:
    /// on the lag sweep at a hundred thousand keys that is nine thousand
    /// writes filed by the first of a thousand scans, about 13 ms charged
    /// to the scans, and it is what the sweep measures at a tenth
    /// unmerged. A B-tree pays that at the write. Settling at every
    /// commit instead reads that point at 3.56x and ycsb-E at 1.14x
    /// (11/11, p=0.001) and costs ycsb-A 0.68x and ycsb-F 0.67x (0/11),
    /// because a commit in a write-heavy mix then rebuilds the sorted
    /// snapshot every time. A bound on the backlog caps what the first
    /// read pays without paying at every commit.
    ///
    /// A share and not a count: five thousand writes is a twentieth of a
    /// hundred thousand keys and there it reads the lag point at 1.90x
    /// (11/11, p=0.001) with every mix within noise, and it is a sixtieth
    /// of three hundred thousand, where the same count reads the lag
    /// point at 3.59x and ycsb-A at 0.66x and F at 0.80x (0/7), because
    /// the mixes there write five times over it. Five percent was the
    /// default while a settle copied every published block it touched.
    ///
    /// Two percent is the default now that a settle publishes nothing
    /// for readers that are not there. Against five, eleven pairs at a
    /// hundred thousand keys read the lag point at 2.31x (11/11,
    /// p=0.001) and ycsb-D at 0.86x (1/11, p=0.012), A, E and F within
    /// noise; seven at three hundred thousand read 2.11x (7/7, p=0.016)
    /// and D at 0.82x (0/7). D's loss is not a slower read: it is the
    /// one commit of its twenty-five where the backlog crosses the bound
    /// -- six thousand writes at three hundred thousand keys, most of
    /// them F's tail, 5 ms against 0.4 for every other commit -- while
    /// the reads on either side of it take what they took. The bound
    /// decides who files a burst's tail, the mix that commits when it
    /// crosses or the first read after it, and the point that reads
    /// after a tenth of the store rewritten was at half of LMDB either
    /// way this engine charged it to the reads.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub forms_settle_backlog_pct: usize,
    /// A commit near reads (`reads_around`: a scan in the
    /// store's life and no more than two stores' worth of writes since)
    /// settles its batch into the forms whatever the backlog, as if
    /// `forms_settle_backlog_pct` were one write. The writes of a mix with
    /// no scan between its commits are then filed, and their blocks' forms
    /// built, by the commits that make them -- on the upkeep thread through
    /// a durable commit's fsync -- instead of by the first scans after the
    /// mix, which is what a B-tree pays at the write: out of core the
    /// suite's ycsb-E inherits the update mixes' 49,000 keys and files and
    /// builds over them in its first scans, a sixth of its thread. Alone
    /// it moves only the filing: a settle patches the blocks a scan has
    /// formed and the update mixes' Zipfian head is mostly blocks none
    /// has, so E builds as many blocks as before, and at five million keys
    /// under 640 MiB its scans read 1.01-1.04x while F read 0.88-0.96x and
    /// D 0.93-0.95x in both sittings, the thread re-reading entries the
    /// writer is rewriting. With `forms_settle_builds` it is the shape that
    /// pays, and the two ship on together; off, a commit's batch is left
    /// to the backlog bound and the first scans after it, a shape the
    /// tests set.
    #[doc(hidden)]
    pub forms_settle_every: bool,
    /// The commit's fill builds a form for every block its
    /// settle filed a write into that held none, as the scan that first
    /// walks the block would, under the cache's budget: with
    /// `forms_settle_every` the update mixes' blocks then hold their forms
    /// before ycsb-E's first scan, which otherwise builds them -- a tenth
    /// of its thread at five million keys under 640 MiB, where the settle
    /// patches only the blocks a scan has formed, and the update mixes'
    /// Zipfian head is mostly blocks none has. Paired with
    /// `forms_settle_every` on the forced form with the first eight
    /// partitions raw-tailed and the raw pages dropped, at five million
    /// keys under 640 MiB in four sittings: E 1.07-1.17x in every one, its
    /// settle phase gone and its blocks built down from 24,000 to 15,000,
    /// with A, C, D and F level or faster and B either side by sitting;
    /// nothing faulted. On the combined arm, which stands at its fit line,
    /// the same forms cost D a quarter in every pair on 0.008 major faults
    /// an operation: they stay in memory from the write to E's scans. So
    /// the fill builds only while the bound leaves room past what the reads
    /// keep resident (`Reader::settle_room_bytes`) and the memory group's
    /// file refaults hold still, and sheds what it built unwalked when they
    /// move (`SettleRoom`); and with no room a commit files only what the
    /// backlog bound asks, since filing alone costs F and D a tenth. Gated
    /// so, the combined arm reads every cell level and hot8 with the drop
    /// reads E 1.07x. On with `forms_settle_every`: on the default arm in
    /// the row's order at three and ten million keys under 1.25 GiB the
    /// scrambled E mix, which inherits the scrambled write mixes' scattered
    /// keys, read 1.20-1.56x in every pair of four sittings and E
    /// 1.05-1.29x, where the scrambled A mix, whose commits do the filing,
    /// read 0.81-0.86x and the one-percent burst after a pass of scans at
    /// ten million keys 0.68x -- cells the comparators trail by three
    /// times and more (`docs/measurements.md`, "A commit near reads files
    /// its batch and builds what it filed into").
    #[doc(hidden)]
    pub forms_settle_builds: bool,
    /// A commit that files the first batch after a scan on the
    /// writer's own path (`Options::upkeep_inline_bursts`, `Hand::File`)
    /// runs the settle's builds (`forms_settle_builds`) and the commit's
    /// fill as well; off, it files the batch into the forms that stand and
    /// leaves the blocks with none to the walks that meet them, as the
    /// settle leaves them with no room, and the table incomplete for the
    /// next fill. The batches of a burst after its first, filed in the
    /// commit for being over the pace's share, fill as before: skipped at
    /// every one of them, the full rewrite's thirty commits at thirty
    /// thousand keys built nothing and its pass read 0.66x. A burst of one
    /// commit at thirty thousand keys -- the lag sweep's one-percent point,
    /// three hundred writes -- spent half of its 0.4-0.8 ms in the commit's
    /// own settle and fill, a form for each of 212 overlaid blocks, for a
    /// pass whose scans walk a third of the store. Paired on the buffered
    /// arm in both orders, the one-percent burst read 1.19-1.25x off at
    /// thirty thousand keys, 1.35-1.46x at a hundred thousand and 1.05-1.08x
    /// at three hundred, and the pass after it 0.75-0.81x at the first two
    /// and level at the third, with the other points within the lean of
    /// the point no option here reaches (the lag sweep's first, 3-6%); the
    /// ten-percent burst at ten thousand keys, one commit of a thousand,
    /// read 1.00-1.04x. The work moves from the burst to the scans after
    /// it, the one-percent point's burst and twice its pass 0.88x at thirty
    /// thousand keys, and every cell of both stays ahead of the
    /// comparators (`pair.sh supdb-ingest supdb-ingestsettlebuildsfiled
    /// 30000 --reps 12`, the same at 10000, and at 100000 and 300000 with
    /// `--reps 8`). `supdb-settlebuildsfiled` and
    /// `supdb-ingestsettlebuildsfiled` build in the commit.
    #[doc(hidden)]
    pub forms_settle_builds_filed: bool,
    /// Who keeps the writer's upkeep current (`Upkeep`): by default a thread
    /// of the store's own at level 1, to which the commits hand their writes.
    ///
    /// With no scan near, no commit waits for it, and the first reads after
    /// a burst pay for what the thread has not yet filed. With a scan within
    /// the last two stores' worth of writes and the store in memory, a
    /// commit that syncs returns once the thread trails it by at most a
    /// quarter of a percent of the store's keys, or by its own batch where
    /// that is more, and by nothing where a scan has usually come next.
    /// Past fifty milliseconds of waiting, four times the share or the batch
    /// is close enough, and in all the commits wait for it no longer than one
    /// second and a quarter of the time. One that does not
    /// sync files its writes itself where a scan came since
    /// the last commit, and a batch of 256 writes or more whenever scans are
    /// near, except under `SyncPolicy::Explicit` and `SyncPolicy::Unlogged`,
    /// whose large batches the thread files. None of it is filed while the
    /// store has given the scans' copies up, as it does where keeping them
    /// costs more than scans save.
    pub upkeep: Upkeep,
    /// The upkeep thread stays alert after work: for `UPKEEP_ALERT` after
    /// its last pass or hand-over it parks for at most `UPKEEP_ALERT_POLL_US`
    /// at a time, and climbs its back-off to `UPKEEP_POLL_MAX` only once
    /// that has passed, so a batch lent without a wake -- one too small to
    /// wake it for, a hundred writes of a mix -- is filed within a poll
    /// and the thread builds the forms the next scan would have. The
    /// writer wakes nobody: the thread's own timer runs on its own core,
    /// where a wake from the writer was a VM exit on this guest, seven
    /// microseconds a commit, and the mixes that write paid more than the
    /// mix that scans gained. Before this the back-off, climbed during the
    /// read passes, slept through two milliseconds of mixes, and ycsb-E's
    /// first scans filed seventeen hundred writes and built a hundred and
    /// fifty blocks at ten thousand keys, 0.93x of the comparator where
    /// the durable store, whose fsyncs gave the thread its window, read
    /// 1.3x. Off, the arm `supdb-noalert` and `supdb-ingestnoalert`: the
    /// back-off as it was.
    #[doc(hidden)]
    pub upkeep_alert: bool,
    /// With reads around, a commit that does not sync and whose batch is
    /// large enough to wake the upkeep thread for files the batch itself
    /// before it returns, whatever the settle bound says, and lends the
    /// thread nothing of it; a commit that syncs lends as ever, since the
    /// thread works through the fsync, and so does a smaller batch.
    /// Filing a burst's writes is a fixed bill, about the same a write on
    /// whichever thread pays it, and a buffered commit has no barrier for
    /// the thread to work beside: a burst of one commit -- the lag
    /// sweep's bursts at ten thousand keys -- left the thread no window
    /// at all, and a burst of three hundred left it a commit or two
    /// behind at the end, so the bill fell to the first scan after,
    /// which read the burst's tail into the forms before it walked
    /// anything, and that settle was all of the pass's loss against LMDB
    /// while the scans after it ran at the drained store's rate. Paid in
    /// the commit, the burst keeps the margin a buffered commit has over
    /// a page-copying one and the pass starts clean; what it gives up is
    /// the share the thread filed beside the burst, which a durable
    /// commit keeps because its thread works through the fsync. Off,
    /// every commit lends, a seam the tests hold that shape with
    /// (`docs/measurements.md`, "Bursts lent to the upkeep thread under
    /// the held log").
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub upkeep_inline_bursts: bool,
    /// Under `SyncPolicy::Explicit` and `SyncPolicy::Unlogged`, a burst's batches --
    /// the commits `upkeep_inline_bursts` would file themselves -- are
    /// lent to the upkeep thread and never filed by the commit or waited
    /// for: the writer runs at its own rate, the thread files behind it
    /// in passes as long as its trail, and what it has not filed when a
    /// scan comes is that scan's to wait out and settle. Filing a write
    /// into its block's form costs two to three times what the write
    /// does, on whichever thread pays, so a burst filed as it goes runs
    /// at a third to a fifth of the writer's rate; a store whose log is
    /// held has been told that its writes come first, and its bursts are
    /// what a store with no scans at all is measured by. The scans
    /// straight after a burst pay for it: the pass after a full rewrite
    /// runs at a tenth to a third of its rate behind a burst that was
    /// filed, and the burst and twice that pass together still take less
    /// time (`docs/measurements.md`, "Bursts lent to the upkeep thread
    /// under the held log"). A batch too small to wake the thread for is
    /// handed as under every policy. Off: a burst under the held log
    /// filed by its commits, as under any other; `supdb-heldfiles` is
    /// the arm.
    #[doc(hidden)]
    pub held_bursts_lend: bool,
    /// Under `SyncPolicy::Explicit` and `SyncPolicy::Unlogged`, a run of
    /// ordered ingest writes its file in whole pieces of `HELD_RUN_PIECE`, or
    /// of what `SegmentOptions::write_piece` asks for: a commit's
    /// records stay in the run's table until their piece is whole, as its
    /// frames would stay in the log, and what is left of a piece goes to the
    /// file at a `sync`, where the run closes and where the store is dropped.
    /// The run's helper writes the pieces, so no commit waits for one, unless
    /// more than `wal_hold_bytes` would be left to it; one it is refused the
    /// writer makes. What the device refuses the writer stays in the table, for
    /// the next call that needs it on the file to write (`Db::run_tail_out`).
    /// The page cache keeps a file in pages the size of the writes that made
    /// it, so a run written a commit at a time is read through pages of 4 KiB
    /// and one written so through pages of 2 MiB, a table entry each, which a
    /// point read of a store larger than the processor's own tables pays for
    /// twice (`docs/measurements.md`, "Beside FASTER in memory"). A store of
    /// one file writes its runs so too, each a file of the directory's
    /// (`one_file`). Not a run under a cipher, whose file is one of memory
    /// until it closes, nor one where the process has one processor, the
    /// options ask for no helper (`SegmentOptions::sync_ahead`) or
    /// `wal_hold_bytes` is less than two of its pieces. Off: every commit
    /// written as it returns, as under `EveryN`; `supdb-heldrunout` is the arm.
    #[doc(hidden)]
    pub held_runs_whole: bool,
    /// A syncing commit's batch of a burst lent and paced, within this
    /// share of the store's keys in basis points, while the store is in
    /// core: the commit returns, after its fsync, once the upkeep thread
    /// trails by at most the share or the batch, whichever is larger, or by
    /// at most four of these once it has waited fifty milliseconds. In all
    /// the commits are held for one second and a quarter of the time and no
    /// more, so that a writer beside a handle that never stops scanning is
    /// not held for as long as the thread files. A syncing commit
    /// lends every batch, since the thread works through the
    /// fsync, and nothing bounded how far it trailed, so the first scan
    /// after the lag sweep's full rewrite at three million keys met the
    /// burst's last stretch unfiled: it waited up to 40 ms for the thread's
    /// pass in flight or settled up to a hundred of the residue itself, in
    /// passes of 38-175 ms where LMDB's took 24. Paced at a quarter of a
    /// percent, that pass read 3.29x and 2.43x in two sittings, the tenth's
    /// and the hundredth's 1.02-1.41x, and the bursts 0.70-0.86x, above
    /// RocksDB's in every point (`docs/measurements.md`, "A syncing commit
    /// paced in core"). Out of core a resolve is a major fault, and paced at
    /// ten million keys under 1.25 GiB the bursts ran at 0.29-0.86x, the
    /// writer held to the thread's faults, so the share applies in core
    /// alone. At a twentieth of a percent the passes after the bursts at
    /// three million keys read 1.09-1.75x and the bursts 0.75-0.88x, the
    /// full rewrite's under RocksDB's, since every batch was then a pass of
    /// the thread's (`supdb-pacesyncs5`). Zero lends unpaced, the shape
    /// before: `supdb-nopacesyncs`.
    #[doc(hidden)]
    pub upkeep_pace_syncs_bp: usize,
    /// The head asks that are for a store out of core -- the
    /// settle's ahead of its resolves (`OrdIndex::willneed_heads`) and the
    /// bounds' ahead of their walk (`ask_bounds_heads`) -- made where the
    /// compact form is installed (`zselect::GATE_Z`), the controller's
    /// verdict, and not wherever the gate has left the raw form: the lag
    /// sweep's store at three million keys under 1.25 GiB sits at the census
    /// from its load on, and asked for the heads of a resolve 580,000-690,000
    /// times in its sweep with 1,500 of them submitted, a `mincore` each, five
    /// percent of the upkeep thread over the full rewrite's burst. The asks
    /// for a block's pieces and records, the seal's floor, the builder
    /// ahead's stop and the chain through writes read the census as out of
    /// core still: there the store refaults under its bound, and keyed on
    /// the form installed with the head asks the row at that rung read A
    /// 0.63x and the scan pass 0.82x, with the record asks alone E 0.95x.
    /// The head asks alone read F 1.13-1.22x and A 1.03-1.20x in three
    /// sittings of the row's order there, and E 0.86-0.98x: unresolved, so
    /// it is off, and `supdb-oocz` is the arm with it on.
    #[doc(hidden)]
    pub out_of_core_installed: bool,
    /// Time the phases a scan runs before its walk -- the upkeep taken
    /// back, the log read, the settle, the snapshot's refresh, the builder
    /// started and its forms installed -- into `Db::scan_phases`, for the
    /// suite's counters lines. A scan made ten clock reads for them, 17%
    /// of its instructions over a store of ten thousand keys (ycsb-E, by
    /// callgrind), so the phases are timed only when asked for: the suite
    /// asks under `SUPDB_LAG_COUNTERS` and `SUPDB_MIX_COUNTERS`, and
    /// `supdb-timers` and `supdb-ingesttimers` price the asking.
    #[doc(hidden)]
    pub scan_timers: bool,
    /// Out of core -- the compact form installed -- the writer whose scans
    /// start in the blocks recent scans started in under an eighth of the
    /// time keeps no block forms and takes the merge path, as the arm with
    /// no block cache does, until that share passes a quarter, the store is
    /// back in core, a handle the caller holds keeps block tables, whose
    /// scans walk the forms the writer publishes, or the reading has gone
    /// stale under a stretch of
    /// small commits (`scan_forms_off_stale_writes`). The block path builds a form
    /// for every block a scan walks, and repays the build only where a
    /// later scan walks the block again: at ten million keys under
    /// 1.25 GiB the lag sweep's passes start uniformly over 156,000
    /// blocks, meet each about once, and read 1.17-1.69x without a block
    /// cache, while ycsb-E's Zipfian starts meet the same blocks over and
    /// over and read 0.38x without one. The share is measured at every
    /// scan's start, on either path, as whether its block -- the ordered
    /// index's stride for the key, read off the samples in memory -- was
    /// a recent scan's start, in a direct-mapped table of
    /// `scan_forms_off_ghost_bits` slots, over windows of
    /// `scan_forms_off_window` scans. Forms are given up and taken back
    /// the way a change of generation drops them (tables, backlog and
    /// snapshot), so the two paths' filing never meets in one snapshot,
    /// and while they are off the writer's commits maintain none. Paired
    /// at ten million keys under 1.25 GiB, in the lag sweep alone and in
    /// the row's whole order over five sittings, the full rewrite's pass
    /// read 2.2-2.6x, the ten-percent pass 1.4-2.2x and the one-percent
    /// pass 1.3-1.5x, the bursts level or faster, ycsb-E level and
    /// ycsbs-E about a twentieth slower (`docs/measurements.md`, "Scan
    /// forms given up where blocks are not reused"). On; `supdb-formson`
    /// keeps the forms on.
    #[doc(hidden)]
    pub scan_forms_off_unreused: bool,
    /// An arm: `scan_forms_off_unreused`'s reading counts a scan that
    /// starts in a block the writer holds a form for already as a reuse, as
    /// it counts one that starts where a recent scan started. The rule
    /// gives the forms up because a build is repaid only where a later scan
    /// walks the block again, and a form the burst's fills built is paid
    /// for: walking it costs no build. At three million keys under 1 GiB
    /// the lag sweep's full rewrite had the upkeep thread build a form for
    /// every block, 330 MB of copies and 60 of sparse forms, beside which
    /// the controller's budget, the limit less the process, fell from 794
    /// MB to 288 and the compact form was installed; the pass's uniform
    /// starts then gave every form up at its 512th scan, the merge path
    /// read partitions the crossing had dropped from the cache, and the
    /// process ended the pass holding 589 MB with 15 in use. Off;
    /// `supdb-formsoffbuilt` counts the built forms.
    #[doc(hidden)]
    pub scan_forms_off_counts_built: bool,
    /// `scan_forms_off_unreused`'s reading taken as stale: the writer that
    /// gave its forms up takes them back at the commit that makes this many
    /// writes in a row in commits under `UPKEEP_WAKE_WRITES` each, with no
    /// scan of the store between them. The reading is of the writer's last
    /// window of scans, and it stood for as long as the writer made no
    /// scan: the row's uniform scan pass gave the forms up, the write mixes
    /// after it -- B, A, F and D, a hundred writes a commit beside point
    /// reads -- filed nothing for want of forms to file into, and E, the
    /// first mix that scans, took the forms back at its 512th scan with
    /// every write since the pass unfiled and built its whole block cache
    /// inside its own window, fifteen thousand sparse forms and seven
    /// thousand first touches by the scanning thread at ten million keys
    /// under 1.25 GiB, where the arm that keeps its forms built none and
    /// took four hundred. A burst's batches, the lag sweep's, are larger
    /// than the line and leave the reading standing: filing a burst is the
    /// writer's cost, where a mix's commits are filed by the upkeep thread
    /// beside its reads. Zero keeps the reading until a scan.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub scan_forms_off_stale_writes: u32,
    /// The scans a window of `scan_forms_off_unreused`'s share is taken
    /// over. A test sets a few.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub scan_forms_off_window: u32,
    /// The slots of `scan_forms_off_unreused`'s table of recent start
    /// blocks, as a power of two: 1,024, which a uniform pass over a store
    /// of a hundred thousand blocks or more hits a hundredth of the time
    /// at most and a Zipfian's hot head fills. A test's store, of a few
    /// thousand blocks, sets fewer.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub scan_forms_off_ghost_bits: u32,
    /// A test's: `scan_forms_off_unreused` flips at the end of every
    /// window whatever the share, so that every switch is reached, and a
    /// live handle leaves the writer's regime as it is. Its own code, the
    /// flip (`Db::forms_off_flipped`), is compiled only under `testing`;
    /// what it shares with the default is the regime's entry and exit
    /// (`forms_off_enter`, `forms_off_leave`) and the window's count
    /// (`reuse`, `scan_forms_off_window`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub scan_forms_off_flip: bool,
    /// The writer's scan snapshot carried across a publish
    /// rather than dropped, by the cases `carry_snapshot` knows: whole
    /// across a merge, and its live entries made frozen ones across a
    /// freeze, which keeps the bounds every partition was walked
    /// against.
    ///
    /// Dropped, the next commit due sorts every unsealed key again:
    /// fifteen builds over the hundred-thousand lag burst at about 2 ms
    /// each, eight at three hundred thousand at 4-7 ms. What the carry
    /// moves is where the work lands -- a snapshot in hand at a commit
    /// is one the fill walks its bounds against there rather than at the
    /// first scan after -- so what it buys is the pass and what it costs
    /// is the burst. `supdb-snapcarry` prices it.
    #[doc(hidden)]
    pub snapshot_carry: bool,
    /// The bytes the live tables kept for the writer's upkeep's next look
    /// (`State::replaced`) may take, each counted at twice its capacity,
    /// the table and the snapshot copy a seal near reads makes of it; the
    /// newest are kept, one at least and `REPLACED_CAP` at most. Zero,
    /// the default, is an eighth of the memory available to the process
    /// (`zfile::read_budget`'s limit: the cgroup's bound, or the
    /// machine's memory), and where that cannot be read the count alone
    /// bounds them. A look further behind than the tables kept drops the
    /// writer's tables, as it does past the count.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub upkeep_keep_bytes: usize,
    /// The bytes the frozen tables may take, each counted as
    /// `upkeep_keep_bytes` counts a kept one, at twice its capacity, the
    /// table and the snapshot copy a seal near reads makes of it: a
    /// commit whose seal would freeze the live table past them waits for
    /// the oldest frozen table's readable landing first, as it waits
    /// where `FROZEN_CAP` tables are frozen, and one table is frozen
    /// whatever it holds. Zero, the default, is an eighth of the memory
    /// available to the process (`zfile::read_budget`'s limit), and where
    /// that cannot be read the count alone bounds them; `usize::MAX` is
    /// the count alone. A table freezes at the seal's threshold, which
    /// grows with the store, a hundred megabytes at ten million keys, and
    /// a writer whose commits wait for no sync fills one in half a
    /// second where its seal takes longer: under 1 GiB the live table and
    /// three frozen ones stood at 140 MB each with the seals' sorts and
    /// copies beside them, 620 MB of mapped blocks two seconds into a
    /// full rewrite, and the group killed the process in one sweep of
    /// four. `supdb-frozencount` and `supdb-heldpartfrozencount` are the
    /// arms bounded by the count alone. Beside a room in reach the
    /// allowance is the live table's top where that is less
    /// (`Db::frozen_room`); the seal itself is held by the room and not by
    /// these bytes (`Options::room_top`).
    #[doc(hidden)]
    pub frozen_bytes: usize,
    /// The upkeep thread's settle hears the ask to give its forms up
    /// between the writes it applies, every sixty-four, as it hears it
    /// between the writes it resolves (`Reader::settle_each`). An apply
    /// out of core reads the partition's records -- a conversion's walk of
    /// its block, a patch's run -- a major fault each, which at a bound
    /// waits on the group's reclaim; heard only after the batch, the pass
    /// held its pin for seconds past the writer's ask, and every table
    /// landed behind the pin with its copy for scans, until at ten million
    /// keys under 1.25 GiB the group was killed in the lag sweep's full
    /// rewrite. Off, the shape before, `supdb-applydeaf` and
    /// `supdb-heldpartapplydeaf`.
    #[doc(hidden)]
    pub settle_apply_looks: bool,
    /// A memtable's hash index, a zeroed block mapped fresh at every
    /// doubling, is populated for writing as it is mapped
    /// (`blocks::Source::alloc`, `MADV_POPULATE_WRITE`), so that the
    /// first touch of each of its pages is a write. An insert probes its
    /// slot with a load before its store, and a load is a fresh page's
    /// first touch: it maps the kernel's shared zero page, read-only, and
    /// the store after it is a copy-on-write fault that replaces a PTE
    /// already present, which flushes the TLB of every CPU the process
    /// runs on. With the upkeep thread alert on another core that flush is
    /// an IPI and its answer through the hypervisor: after a scan pass at
    /// three hundred thousand keys the updates over the fresh table took
    /// 157-165 shootdowns in every run unpopulated and 0-4 populated, and
    /// an update read 182-246 ns populated against 186-337, five pairs of
    /// six run in both orders (`POINT_OPS_FAULTS=1 POINT_OPS_SCAN=1
    /// point_ops supdb-heldnoframes 300000 1 zipf-plain 6` beside
    /// `supdb-heldindexzeropage`). FASTER zeroes its index at its open.
    /// Off, the index's pages fault as they are probed:
    /// `supdb-indexzeropage`, and `supdb-heldindexzeropage` under the held
    /// log with no frames.
    #[doc(hidden)]
    pub index_populated: bool,
    /// The name `Atomicity::Write` had in the suite this one is timed
    /// against: with `held_frames` off, the open takes it for that
    /// (`Options::respell`), and alone it says nothing.
    #[doc(hidden)]
    pub put_in_place: bool,
    /// With `held_frames` off, and `put_in_place` off, handles may write and
    /// the writer still commits batches in a table of its own: the live table
    /// is shared once a handle asks to write (`Options::shares`). It is the
    /// shape `supdb-heldnoframes` had in the suite this one is timed against.
    #[doc(hidden)]
    pub share_on_write: bool,
    /// Nothing: an arm that is gone from the suite, named by the suite this
    /// one is timed against.
    #[doc(hidden)]
    pub shared_fall_always: bool,
    /// The name `SyncPolicy::Unlogged` had in the suite this one is timed
    /// against: off, under `SyncPolicy::Explicit`, the open takes it for that
    /// (`Options::respell`), and refuses it under a policy that logs.
    #[doc(hidden)]
    pub held_frames: bool,
    /// The live table takes writes from handles on any thread
    /// at once, beside the writer's and with no lock but the key's own
    /// (`Reader::put`, `Reader::append`, `Reader::delete`; `SharedTable`).
    /// A write lays its chunks down where nothing reads them and swaps them
    /// in at the head of its key's chain, but for a put of its value's length,
    /// which goes over the value where it lies (`SharedTable`), and a new key's
    /// entry is published by a compare-and-swap of its index slot; no read is
    /// isolated from the
    /// writers, and a handle reads every write as it lands. A table that
    /// fills answers a handle's write with `false` and is frozen by the
    /// writer's next commit, which closes it to writes and waits out the
    /// handles still writing it before it publishes it frozen
    /// (`Db::close_shared`). It needs the held log with no frames,
    /// since nothing logs a handle's write, and nothing that reads a live
    /// table's values beside the writer or keeps a copy of them:
    /// `Upkeep::Inline`, and `scan_block_cache` and `direct_ingest`
    /// off, beside `Atomicity::Write`. A shared table stages
    /// nothing, the writer's own writes included: each is in the table as
    /// it lands, there is no batch for a commit to fail or a
    /// `Db::rollback` to drop, and a commit's `Err` drops no write the
    /// table took (`Db::commit`). Off: the one writer's table, and a
    /// handle that writes is refused.
    #[doc(hidden)]
    pub shared_writers: bool,
    /// Under `Atomicity::Write`, the bytes of keys and values, with some fifty
    /// beside each key, the live table takes before it is full and is written
    /// out as a segment. Zero, the default, takes what `seal_bytes` comes to in
    /// a store of its size. Each handle claims its part ahead of its writes, as
    /// many bytes again as it has claimed and 64 KiB at the most, so a table
    /// that many handles each write a little of may be full with about half of
    /// it used.
    ///
    /// A value put over one of the same length is written where that one
    /// stands while its key is in the table, and takes no more room. A key
    /// whose table was written out is looked for in the table and then in the
    /// segments, and its next value is written anew. So a program that writes
    /// the same keys over and over is faster with a table that holds them all,
    /// and pays for it in memory. A table made for handles that ask to write
    /// takes that memory whole as it is made, by the first `Db::writer` or the
    /// commit that makes it, and before anything is written: these bytes, an
    /// index of a sixteenth to a half of them (`shared_index_slots`), and the
    /// entries of its keys, three eighths of them at the most, in blocks of a
    /// few mebibytes. One that follows a table the handles filled takes its
    /// index so and the rest as it is written, and so does one made for the
    /// `Db`'s own puts.
    ///
    /// Under a bound on memory a table is written out sooner, once it has the
    /// room the bound leaves it, as `seal_bytes` says; and where that room does
    /// not hold it whole, no more than half the room is taken before a write
    /// needs it. A `sync` or a `flush` writes the table out, whatever it holds.
    ///
    /// It is the size of the table a handle's writes go to, and the `Db`'s puts.
    /// What the `Db` appends, or puts above every key of the store, as a load
    /// does, goes to one that `seal_bytes` fills, until a write of the other
    /// kind. The first table the `Db`'s own puts ask for, and one after the
    /// scans of a store no handle writes had the table before it written out,
    /// has an index for no more than four times what `seal_bytes` comes to,
    /// and where this asks for more is written out once that is full.
    /// No more than 4,294,967,294, since the table's records are named by
    /// thirty-two-bit offsets.
    pub shared_table_bytes: usize,
    /// Under `Atomicity::Write`, the slots of the index of the table that
    /// `shared_table_bytes` sizes, eight bytes each and rounded up to a power of
    /// two. Zero, the default, takes two for each record that table holds, at the
    /// mean size of the store's own, held between 64 and 256 bytes: at 64 in a
    /// store with none.
    ///
    /// A table whose keys pass half its slots is written out as one whose bytes
    /// are full is. So a program that knows how many keys it writes over and over
    /// gives it three slots a key or more, and a put or a read of one of them then
    /// looks at fewer slots. The index is zeroed whole as the table is made.
    /// Under a bound on memory it is no larger than one for the records that half
    /// of the room the bound leaves the table would hold, whatever is asked for
    /// here.
    ///
    /// Beside its index a table keeps an entry of 24 bytes for each key. One
    /// made for handles that ask to write has them from the start, for half of
    /// its slots, but for no more keys than its bytes hold at 64 each; any other
    /// has them made as its keys come.
    pub shared_index_slots: usize,
    /// Whether a shared table's index keeps two bits a slot beside its
    /// slots, a mark by each key's hash, and a read asks the mark before it
    /// probes: a key no record is marked for is read below the table at
    /// once. The marks are a thirty-second of the slots, so they lie in a
    /// core's own cache where the slots do not.
    #[doc(hidden)]
    pub shared_marks: bool,
    /// A new store's segments kept in one file. A seal's and a
    /// merge's outputs, their ordered indexes and their form files are
    /// extents of the store's data file (`store.one`) and no file of the
    /// directory's: the manifest lists each one's place behind the names it
    /// lists already, a landing makes no name durable, and what a merge
    /// retires is room the next file is written into, where a file of its
    /// own is freed, a device round trip its size on a disk that discards
    /// (`db::onefile` has the rules it keeps). The log, the manifest's
    /// slots and a run of ordered ingest are files of the directory still.
    ///
    /// The store's, chosen where it is made: a store opens the way its
    /// manifest says it is kept, whatever this says, and a store of files
    /// is not rewritten. A checkpoint of a store kept so is a store of
    /// files: what the data file holds is copied out, and a run's segment,
    /// a file of the directory's, is linked as a store of files links it. Under `Encryption::Cipher` the files kept
    /// there are the store's envelopes, a segment's, its ordered index's
    /// and its form file's, each an extent under the name it had in the
    /// directory, and the manifest that lists their places is sealed as a
    /// slot is (`vault::Vault::one`); `supdb-cipheronefile` and
    /// `supdb-ingestcipherautoonefile` are those arms. Off; `supdb-onefile` is the arm.
    #[doc(hidden)]
    pub one_file: bool,
    /// Whether a fill on the upkeep thread leaves the rest of its
    /// conversions of dense forms the moment a newer commit is posted or
    /// the writer wants the upkeep back, so that through a burst the
    /// thread converts in the gaps between commits and never in the pass
    /// a reader is waiting for; off, a fill converts every dense form it
    /// meets. On by default, for the store whose thread runs behind its
    /// writer; one whose thread has slack would convert every dense form
    /// through the burst and read the pass after it sooner. A yield only
    /// while the thread is behind would take both. `supdb-noyield` and
    /// `supdb-ingestnoyield` keep the fill that does not yield
    /// (`docs/measurements.md`, "The fill gives the upkeep back").
    #[doc(hidden)]
    pub forms_convert_yield: bool,
    /// Whether a sparse form outlives the merge that rewrites its
    /// partition over the same blocks, as a copy does. A delta names its
    /// place by a rank in the partition's records, and a rewrite moves the
    /// ranks inside a block, so the look that carries a table across one
    /// (`Reader::rebase_tables`) dropped every sparse form of the
    /// partition and left the blocks to be built again. On, it resolves
    /// each delta's cut again against the partition as it stands -- the
    /// block is the same one, since the boundaries are -- and keeps the
    /// form with the runs it holds, which are the keys' whole runs and
    /// newer than anything the merge folded in. Off, the drop: a test's
    /// seam, for a store whose rewrites drop their sparse forms.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub rebase_recuts_sparse: bool,
    /// Whether a drain that does not partition on flush names its first
    /// seal's piece as the partition at the close, where it fits one and
    /// holds no tombstone, rather than landing it as a piece and promoting
    /// it by link under a second manifest. The store after the drain is
    /// the same partition either way; the second publish -- a manifest
    /// written, fsynced and renamed and the directory fsynced -- was 2.3
    /// ms of a drain of 8.5 at ten thousand keys on the buffered arm, whose
    /// seals leave pieces so that its reads take the piece path, and whose
    /// drain then promoted the one piece the load left. Off, the two
    /// publishes: a seam for the tests that hold a drain's piece.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub drain_names_partition: bool,
    /// A flush whose writes were all durable before it -- every commit
    /// synced, by `SyncPolicy::Always`, so that nothing is owed a sync
    /// (`Db::owes_sync`) and the drain's own run of ordered ingest, if it
    /// closed one, has every commit synced and its name behind a barrier
    /// -- is answered once its seal's segments are written, and the rest
    /// follows behind the answer: the segments' syncs, on the seal's
    /// thread, their opens and the directory's fsync of their names beside
    /// those in the segment work's loop, and then the landings. The
    /// segments take over from the table once their syncs have returned, or
    /// from copies in memory where reads ask before that (`drain_lands_copied`),
    /// so a reader is given bytes from memory or from a file whose sync
    /// answered `Ok`; what reports the store's segments waits for that
    /// moment (`Shared::await_owed_landing`). The flush's durability never
    /// rested on them: a run of ordered ingest synced its records and
    /// markers at every commit and keeps its temp name until a slot names
    /// its segment, so an open after a crash finishes the run again from
    /// it, and a memtable's frames were synced in the log, which retires
    /// only behind that slot and replays where it was not. A sync that
    /// fails behind the answer is kept and told as every kept failure is
    /// (`Db::lost`). Answered behind the segments' sync instead, the loads
    /// of ten thousand to a hundred thousand keys, which end in a flush,
    /// waited for the device to take the whole segment once more than
    /// they had to.
    /// Only where the segment work has a thread of its own (inline, nothing
    /// would land the seal until the writer's next operation), where the
    /// drain's seal is the one in flight and leaves no level-0 piece and no
    /// merge to join -- a load's own drain, whose seal is named the
    /// partition -- and for a flush alone: a checkpoint, a settle and a
    /// close land every seal whole, and a store dropped with such a seal in
    /// flight lands it whole at its stop. Off, every flush waits for its
    /// seal's fsync and slot, as before: `supdb-drainstrict`.
    #[doc(hidden)]
    pub drain_answers_readable: bool,
    /// The segments of a flush answered early (`drain_answers_readable`)
    /// take over from the table before their syncs have returned, where
    /// reads ask for it: some tens of them by one handle over that table
    /// have the segment work read the segments back into memory, their
    /// ordered indexes with them, and readers are lent the copies, each held
    /// to its file's checksums, or its blocks to their writer's where the
    /// store keeps none, and once every sync has answered `Ok` the files are
    /// put in the copies' places under them. Where a sync fails the copies
    /// stay for as long as a reader has the segments, and the failure is
    /// kept as any seal's is. Waited for instead, the reads after a load were the
    /// table's for the tens of milliseconds a device takes over the segment;
    /// made unasked, the copies were a tenth of a load nobody read after.
    /// Not for segments past one `seal_bytes` together, nor where the room
    /// the tables were last left does not hold the copies beside the live
    /// table, nor in a store under a cipher or kept in one file, nor off
    /// Linux: those publish behind their syncs. Off, every flush does.
    #[doc(hidden)]
    pub drain_lands_copied: bool,
    /// The ordered index of a seal, and of a merge a flush waits for, is
    /// written behind its landing: kept in memory, which the segment's
    /// readers read, and written, synced and named by the segment work a
    /// moment after a flush has been answered, a second after the landing
    /// where none is, or where a `settle`, a checkpoint or the close asks.
    /// One an open composes again is written so too.
    ///
    /// No flush waits for the index's bytes. A store that dies before they
    /// are written composes the index again at its next open, and a segment
    /// merged away before has none written. A failed write, sync or rename
    /// is kept as a seal's is (`SyncPolicy`); of a merge's index and one an
    /// open composed a failed sync alone. Any other leaves it in memory for
    /// the segment's life and the next open to compose it, and so does a
    /// write there is no room for, whoever made the index.
    ///
    /// Up to 16 MiB of them stand in memory, less where the store is near
    /// its memory's limit; one past that is written at its landing. So is
    /// every one under a cipher, in a store kept in one file, off Linux,
    /// under `KeyCheck::Never`, whose open may compose none, and where the
    /// segment work has no thread (`publish_in_background`). Off, every one
    /// is.
    #[doc(hidden)]
    pub ords_behind: bool,
    /// A flush over writes no sync has covered pays the sync it owes on
    /// the writer's thread while the seal thread writes the segment --
    /// the frames of the log, the files and runs left loose before it and
    /// the directory's barrier, by `sync_wal` -- and is then answered as
    /// `drain_answers_readable` answers a flush whose writes were durable
    /// before it. Without it a buffered store's drain is answered behind
    /// its slot's fdatasync, since nothing before that makes its writes
    /// durable, and at ten thousand keys the shuffled load's drain read
    /// 6.5 ms, its seal 3.8 of it, where RocksDB's sync is an fdatasync of
    /// its log alone; the writer waits for the drain anyway, so the sync
    /// it pays runs beside the seal's work. A
    /// drain that closed a run of ordered ingest the policy left unsynced
    /// is answered so too, on the sync of the run's records its close makes
    /// on that thread and, where the run's temp name stands behind none, a
    /// barrier of the directory (`Db::drain_run_covered`): what a crash
    /// leaves then is what it leaves of a synced policy's run. Not where the drain's seal is not the store's
    /// first partition: the pieces and merges beside it keep the drain
    /// strict whatever is synced, and at three hundred thousand keys,
    /// where the shuffled load seals before its drain, the sync paid beside
    /// such a seal was a fsync of the whole log for nothing. Nor under
    /// `SyncPolicy::Explicit`, whose log is held in the process and a
    /// frameless drain writes to no file. On by default; off, a buffered
    /// drain waits for its slot as before: a seam for the tests that hold
    /// a drain behind its slot.
    #[doc(hidden)]
    pub drain_syncs_beside: bool,
    /// A drain's close of a direct run whose every commit is synced runs
    /// on the writer up to the segment being in place -- the trailer, the
    /// ordered index, the link -- with the seal's thread spawned before it
    /// starts and left the fsyncs and the readable signal alone. The
    /// writer waits for the drain anyway, the run owes no records' sync to
    /// work beside, and the seal thread spawned at the hand-over cost the
    /// close its spawn and its first turn ahead of the finish, 120 µs of a
    /// 1.2 ms drain at ten thousand keys. Its readable signal
    /// may come before the flush's ask for the drain, so the seal carries the
    /// ask's early answer as a hint and the loop leaves its readable
    /// landing to the ask (`SealJob::early_hint`). The drain is answered
    /// 0.12 ms sooner at ten thousand keys, and the ordered load reads
    /// 1.03-1.05x of the seal thread's in both orders. On; off, the seal
    /// thread's: a seam for the tests that fail a presync.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub close_readable_inline: bool,
    /// A run of ordered ingest begins in a file made ahead of it: an empty
    /// file under the run's temp name whose entry in the directory is
    /// behind a sync before the run asks for it, so the run's first commit
    /// is a commit like the rest. Without one a run made its file at that
    /// commit, whose fdatasync then carried the new inode, and the first
    /// sync that acknowledged anything fsynced the directory for the name
    /// (`Db::dir_barrier`): 0.78 ms and 0.29 against the 0.45 to 0.57 ms
    /// of a run's later fdatasyncs at ten thousand keys under `strace -T`.
    /// The store's first is made as the store is created, ahead of the
    /// manifest's own sync of the directory. The writer reserves the next
    /// run's id as each run begins and the segment work makes that file
    /// where it syncs the directory anyway, at a landing, or once at its
    /// first turn in a store opened (`RunSpare`): made as the last one
    /// was taken, its sync ran beside the run's first commits, which wait
    /// on the same journal, and gave back there two thirds of what the
    /// file had saved the first -- 0.3 ms off the first commit and 0.2
    /// back over the nine after it, the load 1% faster in both orders. A
    /// run that finds no file ready makes its own, with its own barrier.
    /// A file nobody began in is an empty file under a temp name, which
    /// the open removes as it removes a run with no committed record, and
    /// a store closed removes behind the segment work's join. The durable
    /// ordered load reads 6.7-6.9 ms against 7.4-7.6 for the arm at ten
    /// thousand keys in both orders, its first commit 0.72-0.75 ms
    /// against 1.00-1.04, and 3-9% faster at thirty thousand
    /// (`bench/scripts/pair.sh SUPDB_LOAD_PHASES=1 supdb supdb-runcreate
    /// 10000 --passes load --reps 24`); the buffered load, whose commits
    /// sync nothing, reads level. On; off, the file made at the run's
    /// first commit, `supdb-runcreate` and `supdb-ingestruncreate`.
    #[doc(hidden)]
    pub run_spare: bool,
    /// A seal far from reads builds its snapshot copy as any seal does.
    /// Off, the default, a seal of a table frozen with
    /// no scan around (`reads_around`: none in the store's life, or two
    /// stores' worth of writes since the last) builds none and writes its
    /// records from the table's chains with the copy's lookahead; a copy
    /// someone set on the table already is taken as it is. The copy is the table's key and
    /// value bytes again, freed with the table, and
    /// a load whose seals fall behind holds it for every table frozen:
    /// a shuffled load of five million keys under 640 MiB held three
    /// frozen tables and their three copies, 380 MB of the bound, and
    /// the bound killed it, where the arm without the block cache, its
    /// seals landing ahead of the next freeze, held one. A drain's seal
    /// builds its copy, far from reads or not: one table's copy at a drain
    /// is not what the bound killed. A seam for the tests that hold a
    /// seal's copy.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub seal_snapshot_far: bool,
    /// Whether the store keeps a room for its tables: a table's top read
    /// from the platform's limit over the tables that may stand
    /// (`Options::room_top`), read again at a freeze and a landing where
    /// the tables stand in reach of it, less what a merge's cuts will hold
    /// and the seals' copies standing, and a trim asked where a reading
    /// lowered it. Off, a table has no top, nothing reads the limit for
    /// one, and a seal is the threshold's alone: the arm the suite prices
    /// the room against.
    #[doc(hidden)]
    pub seal_room: bool,
    /// A merge's landing plans the next merge while reads are around -- a
    /// scan since the last landing -- as a seal's durable landing plans
    /// one (`Maint::collect`): the planner ran at a seal's landing alone,
    /// so after a burst's last seal the pieces it left stood for as long as
    /// nothing wrote, the whole of a read pass under a bound, 336 of them
    /// at the full rewrite of ten million keys under 1.25 GiB, seventeen a
    /// range, a page of each in every block's build, with one merge in
    /// flight and nothing to start the next. A write-only stretch keeps
    /// its seals' plans until a range holds twice the trigger's pieces or is
    /// due by its deletes (`Reader::range_behind`): chained through a burst as well, the merges ran
    /// beside the burst's writes and the burst paid a seventh. The chain
    /// plans at the base trigger (`l0_trigger`) and not the one reads
    /// lower, which paces the seals' plans and gave a chain no pace: it
    /// rewrote partitions to fold a piece or two each while the
    /// ten-percent pass read, a quarter slower for it. Off, a test's: a
    /// landing plans nothing, and neither an open nor a settle merges what
    /// is due by its deletes.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub merge_chains: bool,
    /// The most bytes of partitions one merge rewrites, under
    /// `merge_chains`: the due ranges are taken in key order up to it, at
    /// least one, and the rest wait for the next plan, so a store out of
    /// core lands a range or a few at a time where one merge over every
    /// due range landed them all at once at its end -- chained without a
    /// cap, the pass after a full rewrite met the same 336 pieces as
    /// without the chain, the one merge in flight through the whole of it.
    /// Zero, a test's, takes every due range. A wide piece's ranges stay
    /// one merge whatever the cap (`Maint::cover_inputs`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub merge_bytes_cap: u64,
    /// The most partition merges in flight at once, each over ranges no
    /// other holds -- its partitions, and every piece over them, no other
    /// merge's input. At one a merge waits for the one in flight to land,
    /// and under a bound the full rewrite's merge debt drained one capped
    /// merge at a time, each a few seconds of the thread's CPU in ten of
    /// wall, through the first third of the pass after it. The first
    /// partitioning, which takes every segment, runs alone whatever this
    /// says. Two
    /// was first priced level, its pass after the merges moved by the cold
    /// form files and the settle's decodes as much as by the merges; with
    /// those fixed, at ten million keys under 1.25 GiB the full rewrite's
    /// pass read 1.56x and 1.88x in two sittings and the clean store's
    /// 1.14x and 1.53x, and in core at three million keys every lag pass
    /// 1.13-1.80x and its bursts 1.05-1.11x (`docs/measurements.md`, "Two
    /// merges in flight"). One, a test's, is the shape before.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub merge_parallel: usize,
    /// The most partition merges in flight while the writer's commits see
    /// no read at all -- no scan and no point read through the writer or
    /// any handle since the commit before (`Db::read_mode`, published as
    /// `Shared::write_quiet` and cleared by the first read) -- where it is
    /// above `merge_parallel`; zero, or no more than it, leaves the room
    /// at `merge_parallel` always. A burst of writes nobody reads makes
    /// merge debt faster than two merges retire it once nothing stalls
    /// the writer: under 1.25 GiB at ten million random ids, with the
    /// bounds walk no longer faulting (`Options::bounds_by_heads`), the
    /// full rewrite's burst ran six seconds shorter and the chain was
    /// still writing at the device through the pass after it, 0.45x and
    /// 0.54x of LMDB's where the writer's stall had let it finish. Three
    /// merges at all times brought that pass level with the shipping
    /// engine and cost the mixes after it a tenth to a quarter, the third
    /// merge running beside their reads (`docs/measurements.md`, "A third
    /// merge in quiet stretches"); in a stretch nobody reads, the third
    /// merge's device and CPU are no reader's. A merge started under the
    /// room runs to its landing whatever comes after it. Three; zero is the
    /// shape before, `supdb-quiet0`. The room rises only
    /// where the compact form is installed (`zselect::GATE_Z`), the store
    /// out of core by the controller's verdict: at any gate the third merge
    /// read ahead in one cell alone, the pass after the full rewrite over
    /// random ids at ten million under 1.25 GiB, where the form is
    /// installed from the load on, so the room is kept to where the debt
    /// it retires is a device's.
    #[doc(hidden)]
    pub merge_parallel_quiet: usize,
    /// Under `merge_chains`, a merge's landing plans the next merge out of
    /// core -- the controller's gate away from the raw form -- whether or
    /// not a scan has come since the last landing, so the merges a burst's
    /// seals left are chained through the burst's own writes and not first
    /// through the scans after it. The suite's divided pass after the full
    /// rewrite is the first tenth of its scans, where the chain's drain
    /// sits: at ten million keys under 1.25 GiB it read 3.1x and 3.0x in
    /// two sittings (488,000 and 443,000 entries a second against 157,000
    /// and 150,000), the burst it chains through 0.74x and 0.68x of the
    /// default's rate, twenty times LMDB's still, and undivided the pass
    /// 1.47x with the suite's weighted sum level (`docs/measurements.md`,
    /// "The merge chain runs through a burst's writes"). No merge lands in
    /// the suite's mixes, so they run the same code. An earlier pairing,
    /// before the default's own loop planned a merge when none is in flight
    /// (`merge_plan_idle`), read the undivided weighted sum 1.06x of the
    /// default's time and kept it off. In core the gate is at raw and
    /// nothing changes. The chain runs only where the writer's block forms
    /// do not cover the store (`Maint::forms_uncovered`): no block cache, a
    /// budget given or bound, the forms given up for the merge path, scans
    /// far, or a point read near, since a writer that holds a form for
    /// every block a piece overlays walks no piece at all. Off, a test's:
    /// the chain only while reads are around.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub merge_chains_writes: bool,
    /// Under `merge_chains`, the segment work's own loop plans a merge
    /// when none is in flight and a scan has come since its last look,
    /// at the base trigger as a landing's chain does, unless the store is
    /// as the last such plan left it, having started none: the chain plans
    /// only at a merge's landing, so where no merge was in flight when a
    /// burst ended nothing started one while the store was only read,
    /// and the pieces stood through the pass. The full-rewrite pass at
    /// ten million keys under 1.25 GiB, undivided, read 31.6 s with six
    /// pieces left at its end in one round and 76.6 s with 286 in the
    /// other. One merge is all the look starts: its landing's publish
    /// makes the next scan count, and the chain goes on from there. Off,
    /// only a landing plans: `supdb-noidleplan`,
    /// `supdb-ingestnoidleplan`.
    #[doc(hidden)]
    pub merge_plan_idle: bool,
    /// A walk of a source's keys against a partition's block boundaries
    /// (`block_bounds_of`) places a boundary by its head where the head is
    /// not the whole of its key, and reads the boundary's record only
    /// where a key of the source falls inside what the head leaves open
    /// (`OrdIndex::head_bracket`). The top level has every boundary's head
    /// in memory; where every key is one length a head covers, the head is
    /// the key and the walk has read no record since `whole_key_at`. Keys
    /// longer than their common prefix and eight bytes -- random ids, any
    /// key with a tail -- had no such path: every boundary of every
    /// partition a piece met was a record read, a cold line in core and a
    /// page of the raw form out of core, 156,000 of them at each landing
    /// of a seal at ten million ids, on the thread every landing goes
    /// through. Under 1 GiB there the first landing of the lag sweep's
    /// ten-percent burst took 76,000 major faults in five seconds and had
    /// not published, the tables frozen behind it stood with their
    /// snapshot copies, and the group killed the process in the full
    /// rewrite (`docs/measurements.md`, "Block boundaries placed by the
    /// ordered index's heads"). The bounds are the same vector either way.
    /// On; off, the record at every boundary: `supdb-boundsbyrecord`, and
    /// `supdb-boundsold` with the landing's walks.
    #[doc(hidden)]
    pub bounds_by_heads: bool,
    /// A landing takes its pieces' bounds before its publish
    /// (`Maint::rank_before_publish`) only where a table stands to read
    /// them: not while no handle is live and either the writer has given
    /// its block forms up (`scan_forms_off_unreused`) or no block table
    /// stands at all (`StoreBytes::block_tables`), when nothing makes a table
    /// and the walks are the landing thread's time and, out of core, its
    /// faults, for nobody -- and their vectors held by pieces until the
    /// merges that retire them. A handle claimed later, or the
    /// writer taking its forms back, walks the bounds its tables need as
    /// a reader far from the landing always has (`BuildCtx::table_bounds`).
    /// On; off, every landing near reads walks them:
    /// `supdb-landboundsalways`, and `supdb-boundsold` with the records.
    #[doc(hidden)]
    pub land_bounds_read: bool,
    /// A seal from the table's copy whose piece holds one value and no
    /// tombstone a key, each inline -- every piece a load's seals write --
    /// lays the piece's records a batch at a time in the writer's layout
    /// and writes each batch in one write, accounted at once, with the
    /// keys left in the copy for the finish, which hashes them and
    /// composes the ordered index from them in its one pass, as a direct
    /// run's finish takes them from its table (`Db::seal_lay_runs`); where
    /// the one-value path staged each record, wrote it a record at a time
    /// and copied its key, hashed it and kept its spans as it went. The
    /// same bytes, a quarter fewer instructions on the seal's thread, and
    /// the shuffled load's drain at ten thousand keys 0.2 to 0.4 ms
    /// shorter (`docs/measurements.md`, "The seal lays runs a batch at a
    /// time"). Off, the record at a time: `supdb-sealputone` and
    /// `supdb-ingestsealputone`.
    #[doc(hidden)]
    pub seal_lays_runs: bool,
    /// Bytes the mapping of a direct run's segment starts with; zero, the
    /// default, twice `seal_bytes`. The mapping grows when the run's file
    /// outgrows it. For a test of the growth.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub direct_map_bytes: usize,
    /// Whether the freeze carries the forms itself, as the carry first
    /// did: it takes the upkeep home, waiting for a pass in flight, files
    /// the backlog and publishes it, and only then swaps the tables --
    /// every part of it work for the reads on the writer's path. Off, the
    /// freeze swaps the tables and touches nothing else, and whoever holds
    /// the upkeep next carries the tables across it at its look at the
    /// log, as a landing is carried (`rebase_tables`), with the frozen
    /// table's unsettled writes kept to settle through that table.
    /// Off by default: on the buffered arm's fully rewritten burst the
    /// settling freeze found a landing between its prepare and its swap
    /// at most freezes and dropped the writer's tables, twelve to sixteen
    /// times a burst, so every form the thread had made was thrown away
    /// and the pass after built the store; and its wait for the pass in
    /// flight was the one place the writer still waited on work done for
    /// the reads. On, a test's seam: the settling freeze stands a scan over
    /// carried forms with no snapshot of its state. Its own code, the
    /// settling freeze (`Db::freeze_settling`, `freeze_prepare`,
    /// `freeze_carry`), is compiled only under `testing`; what it shares
    /// with the default is the frozen state's publish over a fresh table
    /// (`frozen_over`, `close_shared`, `ask_abandon`), the carry of the
    /// published forms and of the snapshot a look also makes
    /// (`carry_published`, `carry_snapshot`), and the backlog's settle
    /// (`settle_pending`, `publish_dirty`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub freeze_settles: bool,
    /// A copy's prefetch asks for the lines its walk reads and
    /// no others: the entries from the one the walk starts at, as many as
    /// the scan still wants, and the keys and the first kilobyte of values
    /// of those entries, placed by the block's mean lengths so that no
    /// entry is loaded to place them (`CachedBlock::prefetch_span`). The
    /// whole prefetch asks for every entry and key of the block and the
    /// first kilobyte of its values, wherever the walk starts: a scan of
    /// fifty that starts at a copy's fortieth entry by rank was asked for
    /// thirty-two lines of entries
    /// and keys of which it reads twelve, and for the values of the
    /// block's first ten entries, none of which it reads, while the value
    /// it reads first was left to a miss; and the block it walks into
    /// next was asked for whole where the scan wants its first few
    /// entries. A copy the walk searches is asked for whole as before.
    /// Off; `supdb-copyspan` and `supdb-ingestcopyspan` are the arms.
    #[doc(hidden)]
    pub copy_prefetch_span: bool,
    /// The deltas a sparse form the patches grew must hold before a fill
    /// converts it to a merged copy; zero is `CACHE_DENSE`. A copy is walked
    /// as one buffer, where a sparse form alternates the partition's
    /// records with its deltas, and the scrambled E walks the write mixes'
    /// light forms, a few deltas over every block: at the dense count the
    /// buffered arm's walks there were 3,443 copies to 23,638 sparse forms
    /// at a hundred thousand keys, at four 26,839 to 242. A light form,
    /// under `CACHE_DENSE`, converts on the upkeep thread alone, off a
    /// burst's pass (`Reader::burst_pass`) and while the store is in core:
    /// the writer's inline fill of a burst's first batch converted every
    /// light form the burst had made, the upkeep thread's pass over a
    /// burst's batches 1,146 of them in eight milliseconds of a
    /// ten-percent burst the pace held the writer to (0.56x), and out of
    /// core a copy's memory is the page cache's. The scrambled E read
    /// 1.07-1.45x at thirty thousand keys over three sittings, 1.20x at a
    /// hundred thousand and 1.10x at three hundred thousand on the
    /// buffered arm, 1.11x and 1.03-1.09x at a hundred and three hundred
    /// thousand on the durable one (`pair.sh supdb-ingest supdb-ingestconvert16
    /// 100000 --reps 20`). The conversions it makes run in the write mixes
    /// before the scrambled E, which itself fills nothing, its commits each
    /// filed inline after a scan; converted on the scan's own path at a
    /// count of entries read (by the walk that took it across, an option
    /// since gone) the scrambled E read 0.85x, as the promotion did. `supdb-convert16`
    /// and `supdb-ingestconvert16` keep the dense count.
    #[doc(hidden)]
    pub forms_convert_from: usize,
    /// Entries the walks must have taken from a light sparse
    /// form, one under `CACHE_DENSE` deltas and at least
    /// `forms_convert_from`, since its last write halved the count, before
    /// a fill converts it, so that a light form is converted where the
    /// scans ask for it. The scans that ask are the scrambled E's, which
    /// leave a fill no window -- its commits are filed inline after a scan,
    /// and the upkeep thread is taken back by the next scan -- so at 128
    /// the copies walked there were 1,513-1,562 of 8,199 walks at thirty
    /// thousand keys against the default's 1,303. Zero, the default,
    /// converts by the deltas alone.
    #[doc(hidden)]
    pub forms_convert_reads: u32,
    /// The block cache costs what its forms' buffers allocate, and its
    /// budget (`scan_cache_bytes`) bounds that. A form's bytes were
    /// counted by what its vectors held, and the vectors cost more: a
    /// build asked for room for every overlay key, one that replaces a
    /// record as much as one that adds, a sparse form grew to the dense
    /// count at once and doubled past it, and a block a burst patched
    /// kept the capacity of its last doubling. Nothing in the budget
    /// could see the difference, so a cache budgeted at a quarter of the
    /// store cost the process well over that.
    ///
    /// On: a form is counted by its buffers' capacity, built to the size
    /// it came out (the vectors shrunk to what they hold when a build
    /// ends) and, where a patch grows it, grown by a quarter at a time
    /// and not by doubling, so the slack the budget cannot see is a
    /// fraction of a form and not a half of it. A sparse form reaches the
    /// dense count in several reallocations where it took one, which is
    /// what the slack costs. Three more parts come with it, each with an
    /// option of its own so that it can be priced apart:
    /// `forms_fit_shed`, `forms_fit_sweep` and `forms_trim_bytes`. Off:
    /// the contents are counted, a build has room for every overlay key
    /// and a sparse form grows to the dense count at once, and none of
    /// the three is done. Beside a budget this bounds the cache, and
    /// without one it is the slack alone.
    ///
    /// A shed from another partition's table retracts the form it
    /// published, as a shed from the table in hand does, whatever this
    /// option says: left standing, the form was one the writer filed
    /// nothing into, and a reader's handle took it as the block.
    #[doc(hidden)]
    pub forms_to_fit: bool,
    /// With `forms_to_fit`: the budget is kept where forms grow and not
    /// only where a scan builds one or an install adds one -- after a
    /// patch, which is what grows a form in a burst -- so a burst no
    /// longer builds the cache to the size of the store for the first
    /// scan after it to shed. Off: the budget is kept at a scan's build
    /// and an install.
    #[doc(hidden)]
    pub forms_fit_shed: bool,
    /// With `forms_to_fit`: the snapshots and forms a publish replaced
    /// are swept when an engine thread's operation ends -- the writer's,
    /// the segment work's, the upkeep thread's pass -- and not at the
    /// writer's next commit, so the last of a pass's retirements does not
    /// wait for a write. Only by a thread that holds its upkeep, as the
    /// commit's sweep is. An operation end that finds the same number
    /// waiting as the last sweep left does not sweep again, a reader's
    /// pin having kept them then, until `FIT_SWEEP_RETRY` operation ends
    /// have gone by, so a pin that has gone is found. Off: they wait for
    /// the commit's sweep or the next publish's.
    #[doc(hidden)]
    pub forms_fit_sweep: bool,
    /// The stride the memory a store has freed goes back to the system by
    /// (`malloc_trim`): where what is resident beyond the allocator's use
    /// has come to this much more than the last trim left. The segment work
    /// asks once a second, by a count of the kernel's that takes no lock of
    /// the allocator's, and before it sleeps; and a handle that has freed
    /// this many bytes of forms, by a snapshot's release or, with
    /// `forms_to_fit`, by a shed or by dropping its tables, asks at once.
    /// Forms given up until a scan that come to a stride ask as well,
    /// fitted or not, and the raw form's files are asked back into the
    /// page cache after that trim.
    /// Where what a trim gave back was taken again by the next time one is
    /// due, twice as much is let stand, from a sixty-fourth of the memory
    /// available up to a sixteenth, so a cache that frees what its next
    /// build takes again is left its pages; a store that has gone quiet
    /// gives back all but the stride. A close gives back what the store leaves, past a stride.
    /// A freed form goes back to the arena its thread took it from,
    /// and an arena gives memory to the system only from its top: the
    /// forms a burst's patches built on the upkeep thread and the scans
    /// after it shed stay as small free chunks in an arena nothing
    /// allocates from any more, resident beside a cache that has shrunk.
    /// The trim runs on a thread of its own, so the segment work (a
    /// seal's landing, a flush's answer, a merge's publish) does not wait
    /// for it; but it returns each arena's pages with that arena's lock
    /// held, tens of milliseconds for an arena of tens of thousands of
    /// small free chunks, and a thread that allocates or frees in it
    /// waits meanwhile -- the thread that freed the forms among them.
    /// Zero is never: the thread then only frees what replaced states leave. There is no trim where the allocator is not
    /// glibc's, or is older than 2.33, which has no `mallinfo2` to count
    /// the free bytes by; the engine does not link against it, so such a
    /// build still links.
    #[doc(hidden)]
    pub forms_trim_bytes: usize,
    /// The forms are built and grown to fit, with their three parts
    /// (`forms_fit_shed`, `forms_fit_sweep`, `forms_trim_bytes`), while
    /// the store is short of memory and not otherwise: while its
    /// partitions' raw bytes, the hash slots and the records a read
    /// touches, exceed the memory available to cache them -- the limit in
    /// effect, the group's or the machine's, less the anonymous memory
    /// charged against it and a margin, and no more than the machine's
    /// `MemAvailable` less the margin (`zselect::Budget`), the budget the
    /// compact form's controller is decided by. The segment work looks
    /// once a second and publishes what it finds; inline, it never looks
    /// and the forms are not fitted. A store that fits is never short, so
    /// in core the option changes nothing; the trim thread starts at the
    /// look that first finds the store short, where forms are given up, or
    /// where a replaced state leaves more than its sweep frees itself.
    /// Under 1.25 GiB at ten
    /// million keys it read E 1.11x and 1.31x in two sittings, the
    /// point-read mixes 0.78-1.11x, unresolved, and the lag sweep's
    /// weighted sum 0.89x of the time with no compact form in either arm
    /// (`docs/measurements.md`, "Forms fitted when the store is short of
    /// memory"). Off: fitted only by `forms_to_fit` or a bound budget;
    /// `supdb-nofitshort` is that shape, and `supdb-nozpagesnofitshort`
    /// beside `supdb-nozpages`.
    #[doc(hidden)]
    pub forms_fit_when_short: bool,
    /// Under `SyncPolicy::Explicit`, the most bytes of committed frames
    /// the log keeps in the process before it writes them to its file,
    /// unsynced: the bound on the memory a store that never calls `sync`
    /// holds for its log, and the size of the one write that then stands
    /// in for a write a commit. The frames a durable segment has covered
    /// are dropped first and never written, so a store whose seals keep
    /// up with its writes reaches the cap in a burst alone.
    ///
    /// Under it and `SyncPolicy::Unlogged` a run of ordered ingest keeps its
    /// commits in memory until a piece of them is whole
    /// (`SegmentOptions::write_piece`), and this is the most of them that wait
    /// to be written: a commit past it waits for the thread that writes them.
    /// At less than two pieces, or than 4 MiB where a piece is shorter than
    /// two, a run keeps none, and writes each commit as it returns. Writes that
    /// the device has refused stand past it where no write is taken back
    /// (`Atomicity::Write`), to the size of a table (`seal_bytes`). It is no
    /// bound on what a process's death takes, which is at most every commit
    /// since the last `sync`: a run that began behind frames the log still
    /// holds goes with them, and what it had written too. Nothing under the
    /// other policies.
    pub wal_hold_bytes: usize,
    /// How many of the controller's builds ahead run at once
    /// (`zpages_land_pct`): the second in a slot of its own beside the
    /// builder's, which the controller's own jobs keep. An ordered load of
    /// ten million keys under 1.25 GiB lands its last partitions at its
    /// drain, and with the two the builds passed over as cold, seven of
    /// twenty-nine waited after the load for one builder at 0.25-0.6 s
    /// each, beside C's reads, and the install waited for them; with two
    /// the install came a second into C where it had come three to four,
    /// and C read 1.46x and 1.39x in two sittings (`docs/measurements.md`,
    /// "Builds ahead at the landings"). The second waits while the writer
    /// commits with no read between (`Maint::z_loading`) and the first keeps
    /// up with the landings (`Maint::z_ahead_queue`), and has the drain. 1
    /// is the one builder.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub zpages_ahead_builders: usize,
    /// A partition with no form file attached whose raw records
    /// are resident (at least `LAND_RESIDENT` of them, by `mincore`), or
    /// whose build ahead is in flight, counts as covered beside a form at
    /// least half there (`stands_in`): where the sampler weighs an attach
    /// of the files on disk (`zselect::Sampler::attach`) and prices the buy,
    /// and in the coverage the install waits for (`zselect::COVERED_ENOUGH`).
    /// Its reads, left to the raw form until its
    /// file lands, fault little or nothing, and its build is paid whether
    /// the controller buys or not. With it the sample waits for no build
    /// ahead, and the buy attaches the files on disk while a build ahead
    /// holds the builder's slot. An ordered load lands its last partitions
    /// at its drain, written a moment ago, and the install waited for their
    /// builds ahead while C's reads of the partitions built long before took
    /// the raw form's faults, half of C's time at ten million keys under
    /// 1.25 GiB. On as shipped, with `zpages_suspect_at_crossing`; off counts
    /// attached partitions alone.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub zpages_cover_resident: bool,
    /// Whether the controller chooses the compact form for a store under
    /// a cipher (`Encryption::Cipher`): with it off, `ZPages::Auto` reads
    /// there as `Off`, and `Always` builds the form as it does anywhere.
    ///
    /// On as shipped, as it is for a store in the clear. It was off for as
    /// long as the form the controller bought there was the block form: a
    /// form page is four kibibytes and an envelope's chunk sixteen bytes
    /// less, so a page lies across two chunks, and at five million keys
    /// under 640 MiB the form read at 0.73x of the raw form it replaced.
    /// Numbered keys take the stride form since, which fits that bound, and
    /// the cache of plaintext follows the room: with it on, the same store
    /// reads at 3x to 4x of the store with it off, its threaded reads at
    /// 44x to 55x, its scans at 15x to 33x and its mixes at 2.2x to 62x,
    /// in both orders (`bench/scripts/pair.sh supdb-cipherauto
    /// supdb-cipher 5000000 --bound 671088640 --passes
    /// load,read,read-threaded,scan,scan-threaded,mixes,scan-mixed,mixes-scrambled,lag
    /// --reps 2 --ops-div 10`, at `9b5c4f5`), where encrypted RocksDB reads
    /// at 1.3x of the store with it off. What it costs, in both orders: the
    /// loads at 0.79x to 0.92x, the full rewrite's burst at 0.57x to 0.62x
    /// and the lag sweep's passes over the clean store and after the one-
    /// and ten-percent bursts at 0.24x to 0.85x, the plain store's out-of-core
    /// regime (`ROADMAP.md`). In memory it builds nothing and steps alone.
    /// `supdb-ciphernoauto` and `supdb-ingestciphernoauto` are the arms with
    /// it off.
    #[doc(hidden)]
    pub zpages_under_cipher: bool,
    /// The controller suspects at the moment the store crosses
    /// the selector's line to suspect, where it suspected on two hot model
    /// readings a second apart: the look the builds at landing take at every
    /// tick (`Maint::z_land_look`) reads the model at the tick its raw
    /// prediction first reaches the line, and one hot reading suspects
    /// (`zselect::ZSelect::set_suspect_at_reading`). An ordered load past
    /// its budget crosses at its drain's landing, the moment C's reads
    /// begin, and the install came with the second reading, one to two
    /// seconds into C's raw faults. With it no sample starts while a seal is
    /// in flight, and the attach on the prediction counts as settled at a
    /// step whose census saw reads (`zselect::ZSelect::set_attach_on_reads`),
    /// where it waited for the partitions to stand two seconds after the
    /// drain. On as shipped, with `zpages_cover_resident`; off waits for the
    /// ticks.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub zpages_suspect_at_crossing: bool,
    /// Under the controller (`ZPages::Auto`), once the form is installed,
    /// the hot-raw policy: the partitions whose reads cost the most are
    /// served from the raw form, their pages held in the page cache beside
    /// the form files of the rest, while the form files and the raw
    /// partitions together stay within `HOT_RAW_FILL` of the budget; the
    /// coldest raw partition's form file is attached again, its raw pages
    /// dropped, once they pass `zselect::FORM_FILL` of it, or where a served
    /// partition reads `RECODE_SWAP` times hotter than it and would fit in
    /// its room. A partition is hot when the look's window read it, a key,
    /// half again over the median partition; its heat is its form file's
    /// decodes a second, or its raw reads a second (`Seg::hot_read`),
    /// priced at the store's mean decode, risen at once and decayed over a
    /// second, and kept by the partition's lower fence, so a merge's output
    /// over a released
    /// partition's range inherits it and is released at the look after its
    /// landing. A release is two looks: the raw pages asked of the kernel
    /// first, the form file taken out of its cell once they are resident,
    /// so the reads sent raw find their pages and not the device; the
    /// file stays on disk for the way back. The
    /// compact form answers a point read or a scan in core at two to three
    /// times the raw form's time, and the suite's Zipfian puts four fifths
    /// of its reads on one partition of twenty-nine at ten million keys, so
    /// under a bound LMDB's B-tree fits whole the form that fits the bound
    /// lost the mixes to the decode (`docs/measurements.md`, "The hot
    /// partitions served raw"). On as shipped; off, every covered partition
    /// served from its form file, is a test's seam. Stands down beside the
    /// stride form (`zpages_stride`), whose files count no decode or open:
    /// rated at no heat, each was a partition of the median a block file's
    /// skew is read against at nothing, until the heat and the median are
    /// counted by form.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub zpages_hot_raw: bool,
    /// With the hot-raw policy, a release's room is the group's
    /// unused memory -- its limit less its anonymous memory and its page
    /// cache as the platform counts them (`zselect::Budget::slack`), the
    /// margin, and `HOT_RAW_GROWTH` of the budget for the process's growth
    /// through a write mix -- and a partition is asked for where its raw
    /// bytes fit in it, under the fill share the way back is taken at
    /// (`zselect::FORM_FILL`). Off, the ask is where the form files and the
    /// raw partitions together would stay within `HOT_RAW_FILL` of the
    /// budget: a model's share for the page cache's other tenants, which
    /// left three or four partitions raw at ten million keys under 1.25 GiB
    /// with 270-370 MB of the group unused through E, the tenants measuring
    /// a quarter of the share (`docs/measurements.md`, "The hot partitions
    /// served raw"). Where the platform gives no page cache count the line
    /// stands. And the skew a candidate is rated on is read over the last
    /// `HOT_RAW_WINDOW` looks' sampled events and not the look's own: the
    /// Zipfian's fourth to eighth partitions read forty to eighty samples a
    /// look under the point-read mixes against the floor of
    /// `HOT_RAW_MIN_SAMPLES`, so under the line nothing past the third was
    /// released before E's own scans made them hot, and E's half second is
    /// too short for the asks to land. On; `supdb-zhotline` is the line and
    /// the look's own window.
    #[doc(hidden)]
    pub zpages_hot_raw_slack: bool,
    /// With `zpages_hot_raw_slack`, the share of the budget a release leaves
    /// of the group's unused memory for the process's growth through a
    /// write mix, in percent: ten as shipped (`HOT_RAW_GROWTH`), what the
    /// budget fell by through the suite's write mixes at ten million keys
    /// under 1.25 GiB. `supdb-zhotgrowth5` leaves five, a release more
    /// where the room allows.
    #[doc(hidden)]
    pub zpages_hot_growth_pct: u8,
    /// How many of a settle's keys ahead the header of the block form a
    /// key will be patched into is asked for, before the form's buffers
    /// are, one group ahead (0: the buffers alone, as it was). The patch
    /// loop asks for the next group's form while it patches this one's,
    /// and the ask reads the form's header to find its buffers: over a
    /// batch whose every key is another block's, a full rewrite's, that
    /// header is a line nothing has touched since the block's last patch,
    /// so the ask for the buffers waited a miss for it -- a fifth of the
    /// loop's own samples on the load of the form's kind and a sixth on
    /// the first prefetch behind the buffer's address, a tenth of the
    /// upkeep thread over a full rewrite at three million keys. Asked a
    /// few keys ahead by the slot's pointer alone, which is in the table,
    /// the header is in the core when the buffers are asked for.
    /// `supdb-settleformnear` is the one ask.
    #[doc(hidden)]
    pub settle_form_ahead: usize,
    /// How many of a settle's keys ahead the stride of heads a raw
    /// resolve will search is named from the ordered index's top level,
    /// in memory, and asked of the core (`OrdIndex::plan_seek`; 0: each
    /// key's seek gallops from the rank the key before it resolved to, as
    /// it did). The gallop was built for a batch dense in its partition,
    /// keys a few ranks apart over heads the last seek left warm. A full
    /// rewrite's passes under the syncing pace hold a few thousand keys
    /// of a store of millions, a few thousand ranks apart, and the gallop
    /// over that distance is a dozen probes and a binary search of ten
    /// more, a line each and each waiting on the one before: a sixth of
    /// the upkeep thread over the burst at three million keys, nine
    /// tenths of it on the two head loads. A seek from the top level
    /// reads one stride, eight lines, and pays their miss at the seek,
    /// which priced level against the gallop for keys two hundred ranks
    /// apart (`docs/measurements.md`, "The settle's asks ahead"); named a
    /// few keys ahead, the lines arrive while the keys before are
    /// resolved. `supdb-settlegallop` is the gallop.
    #[doc(hidden)]
    pub settle_seek_ahead: usize,
    /// A settle's patch into a copy block asks for the lines it touches
    /// by the key's cut, in place of the whole form. The patch loop asked
    /// for the next group's form whole while it patched this one's -- a
    /// copy's entries, its keys and the first kilobyte of its values,
    /// forty-eight lines -- which is what a search over the copy reads. A
    /// patch whose cut is the key's own record in a copy whose entries are
    /// the block's records (`CachedBlock::identity`) searches nothing: it
    /// reads the one
    /// entry at the rank and writes the run that entry names, three lines,
    /// two of them past the first kilobyte for five records in six and so
    /// never asked for. Over a full rewrite under the syncing pace every
    /// visit to a block is one key's, three in four of them such a patch:
    /// the copy of the run into the form was an eighth of the upkeep
    /// thread waiting on its destination, behind forty-eight lines the
    /// patch did not read. The entry's line is asked for three keys ahead,
    /// once the form's header has arrived (`Options::settle_form_ahead`),
    /// and the run it names one key ahead; every other form, and a group
    /// with a key the copy must be searched for, is asked for whole as it
    /// was. `supdb-settlepatchwhole` asks for every form whole.
    #[doc(hidden)]
    pub settle_patch_at_cut: bool,
    /// The bytes of a written value a settle asks for with the chunk's
    /// header, four keys ahead of the patch that copies the value into its
    /// run (0: the header alone, as it was). The chunk is the writer's
    /// last store to that memory and the upkeep thread's first read of it,
    /// a line the writer's core holds: the header's line was asked for
    /// and the value's other lines were the copy's to wait on.
    /// `supdb-settlevaluenear` asks for the header alone.
    #[doc(hidden)]
    pub settle_value_ahead: usize,
    /// How many of a settle's keys ahead the block table's own lines for
    /// a key are asked for: the slot that names its block's form, the
    /// promoted copy's and the reads' beside it, and for a key the table
    /// files as created since the snapshot the header of its block's list
    /// (0: none, as it was), with the list's end asked for one key ahead.
    /// The table keeps a block's state in an array a field, a megabyte
    /// and more over a store of millions of keys, and a settle whose
    /// every key is another block's reads a line of each: with the form's
    /// own lines asked for ahead, the loop's samples sat on these -- the
    /// list's header a seventh of them, the slot's load ahead of the
    /// form's header as much again. `supdb-settletablenear` asks for
    /// none.
    #[doc(hidden)]
    pub settle_table_ahead: usize,
    /// Whether a settle that converted a form leaves
    /// the fill its walk of the tables, as the patch that left a form at
    /// the dense count had. That walk is where the fill meets the light
    /// forms (`forms_convert_from`), and in a store whose every block
    /// holds a form nothing else starts one: a write into a block with no
    /// form does, and there is none. Converted by the settle with no walk
    /// left, the forms the scrambled write mixes leave under the dense
    /// count stayed deltas -- 98 of 157 blocks at ten thousand keys, where
    /// the walk a dense form started had left one -- and the scrambled E
    /// walked them. `supdb-settleconvertquiet` is the conversion with no
    /// walk left.
    #[doc(hidden)]
    pub settle_convert_fills: bool,
    /// Whether a partition's ordered-index heads are held in anonymous
    /// memory while the store reads as out of core and the controller
    /// leaves the partition to the raw form (`Maint::z_heads_look`), and
    /// given back where a form file comes to serve it. The index is eight bytes a key that
    /// every seek of a raw partition reads -- a scan's start, each key a
    /// settle resolves -- and under a memory bound its mapping's pages
    /// leave the cache between two of them however often they are read,
    /// each one gone a wait on the device at the seek that finds it. In
    /// the process's own memory they are not the cache's to take, and the
    /// bound counts them either way. In core nothing moves: the copy is
    /// made away from the raw gate alone, and only while scans are near.
    /// Under a cipher no copy is made: the copy is taken from the mapping
    /// as it lies, and a store under a cipher reads its index by the piece
    /// through its own cache (`OrdIndex::mapped_heads`).
    /// `supdb-headsmapped` reads the mapping throughout.
    #[doc(hidden)]
    pub heads_owned: bool,
    /// Under the hot-raw policy with its room read from the
    /// group (`zpages_hot_raw`, `zpages_hot_raw_slack`), the policy fills
    /// the room with raw partitions whatever their skew: at each look the
    /// served partitions are taken hottest first and their raw pages asked
    /// for together while the bytes of them not resident fit the room less
    /// what the asks in flight will bring in, and each is released once its
    /// pages are in, several in one look -- so a uniform pass, where no
    /// partition is hotter than the median and the skew releases none, is
    /// served raw over as much of the store as the memory holds, and the
    /// first look jumps to the room's estimate where the skew went a
    /// partition a look. A look fills only where the store is quiet --
    /// nothing committed since the last look and no merge in flight -- since
    /// the room a stretch of writes or a merge chain leaves is the room it
    /// takes back a moment later, and a fill there paid its device reads
    /// inside the lag sweep's passes and the write mixes; and it stops a
    /// partition short of the room, where a partition skewed over the
    /// median by `HOT_RAW_SKEW` may be asked for at any look into the whole
    /// of it, one at a time outside a quiet stretch. The room is the
    /// measure and its own feedback: where
    /// it is gone the raw partition read least over the window goes back,
    /// and while writes come only once they have taken half the growth
    /// share the room is measured past.
    /// The group's refaults are no check of it -- under a bound they count
    /// the pages the load evicted as they are read again, with room to
    /// spare, and held the first version through the read pass. Where the
    /// room is full and a served partition reads `HOT_RAW_SKEW` times the
    /// median over the window, the raw one read least, under the median,
    /// makes way for it: the mixes' skew, and not one look's spread among
    /// partitions read alike, which swapped on noise in the first version. The raw form at ten million keys with
    /// memory to spare reads 1.4-2.0x LMDB's where the form's decode reads
    /// under it (`pair.sh supdb lmdb-nordahead 10000000 --bound 4294967296`
    /// in the row's passes, at `1846b85`). Paired against the policy
    /// without it in the row's passes, two sittings with the arms listed
    /// both ways (`pair.sh supdb supdb-zhotfill 10000000 --bound 1342177280
    /// --passes load,read,read-threaded,scan,scan-threaded,mixes,scan-mixed,mixes-scrambled
    /// --ops-div 10 --reps 2`, the same with `--passes load,lag`, and under
    /// `--bound 1073741824`, at `19f151d`): under 1.25 GiB the threaded
    /// reads 1.07-1.13x, the threaded scans 1.01-1.12x, and A, B, C, E and
    /// F ahead in both orders, the lag sweep's passes level to 1.2x with
    /// fewer major faults in every one; under 1 GiB, where the room holds a
    /// partition or two, B 1.17x and the rest level; no cell behind in both
    /// orders by more than the loads, which it cannot reach, leaned. On;
    /// off, the shape before it, is a test's seam.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub zpages_hot_fill: bool,
    /// Under the fill (`zpages_hot_fill`), a quiet look --
    /// nothing committed since the last and no merge in flight -- fills
    /// the room with the growth share in it (`zpages_hot_growth_pct`), the
    /// share kept for a write mix's growth and so idle while nothing
    /// writes. A census at the threaded scan pass at ten million keys
    /// under 1.25 GiB read 917 MB of page cache and 139 MB of process
    /// memory under the limit's 1,342, the fill stopped a partition short
    /// of the room past the share and the reserve: seven partitions raw of
    /// twenty-nine, the threaded scans a quarter raw and the rest decoded.
    /// When writes come the room is measured past the share again and a
    /// look short of half of it sends the raw partition read least back.
    /// Paired in the row's whole order (`pair.sh supdb supdb-zhotfillquiet
    /// 10000000 --bound 1342177280 --passes
    /// load,read,read-threaded,scan,scan-threaded,mixes,scan-mixed,mixes-scrambled
    /// --ops-div 10 --reps 4`, at `5e58056`) it held twelve partitions raw
    /// through the threaded scans where the default held eight, and the
    /// three-thread scans read 1.03x and 1.01x: on three threads a raw
    /// entry cost most of a decoded one, its walk stalled on the record
    /// lines (`Shared::raw_ahead`); the threaded reads read 1.11x and 1.15x,
    /// and F 0.83x and 0.87x for the give-backs the write mixes take. Off;
    /// `supdb-zhotfillquiet` turns it on.
    #[doc(hidden)]
    pub zpages_hot_fill_quiet: bool,
    /// The rewarm gives the allocator's free pages back to the
    /// system (`malloc_trim`) before it asks for the cold form files, so
    /// the pages it brings in have the room the process's resident free
    /// chunks held: after the lag sweep's full rewrite at ten million keys
    /// under 1.25 GiB the process held 431-445 MB of anonymous memory with
    /// 152 in use, beside 945 MB of form files in a cache of about 800, and
    /// that pass took 0.45-0.98 major faults an operation where the arm
    /// with no block cache took 0-0.14. A trim returned 79-170 MB at each
    /// rewarm, and paired at ten million keys under 1.25 GiB in two
    /// sittings the full rewrite's pass read 1.29x and 1.12x with a third
    /// of the faults -- and the ten-percent pass 0.80x and 0.73x, under
    /// RocksDB's where the default is level with it, and the bursts level
    /// and 0.84-0.88x: the rewarm after the load trims the free chunks the
    /// bursts after it would have taken again, and every page they touch
    /// is a fresh one the host prices (`docs/measurements.md`, "Files asked
    /// back for the scans"). On the rewarm's own thread; an arena's lock is
    /// held while its pages go. Off; `supdb-rewarmtrim` trims.
    #[doc(hidden)]
    pub zpages_rewarm_trims: bool,
    /// The rewarm's look (`Maint::z_rewarm_look`) is taken at every turn of
    /// the segment work's loop, a hundredth of a second, where off it is
    /// taken at the controller's step alone, once a census interval
    /// (`zselect::CENSUS_INTERVAL`): the scans that come back after a quiet
    /// stretch have their cold form files asked for at the turn after the
    /// first of them, where the step came 0-100 ms later, 50 on average. At
    /// ten million keys under 1 GiB the pass after the ten-percent burst
    /// spent its first 40 ms in the first scan's sort of the burst's
    /// unsealed keys and the next 80-120 in major faults on form files the
    /// burst had pushed out, while the rewarm read 225 MB of them back
    /// under it, its asks made at the step after the first scan. The look
    /// is a few loads where nothing is due, and it fires as designed: the
    /// rewarm at the full rewrite's pass came 4-30 ms after the pass's
    /// start where the step's came 32-115. Priced at ten million keys
    /// (`SUPDB_SCAN_OPS=1 SUPDB_LAG_COUNTERS=1 bench/scripts/pair.sh
    /// supdb-zrewarmturn supdb 10000000 --bound 1073741824 --reps 3
    /// --ops-div 10 --passes load,lag`, the same under 1342177280, at
    /// `29fa571`), the ten-percent pass read 1.10x and 1.12x under 1 GiB
    /// and 1.17x twice under 1.25 GiB; five reps an order under 1 GiB
    /// (`--reps 5`) read it 22% ahead in one order and level in the other,
    /// with the clean store's pass and the one-percent pass 6-22% behind
    /// in both orders where the three-rep sittings had read them level or
    /// ahead, and the row's whole order (`--reps 2`, both bounds) read
    /// every cell by the arms' position and the hot-raw policy's coin.
    /// Unresolved, so off, which looks at the step alone:
    /// `supdb-zrewarmturn` looks at every turn.
    #[doc(hidden)]
    pub zpages_rewarm_every_turn: bool,
    /// Whether a partition's form file may be the stride form (`ZStride`).
    /// `Forced`, the default, asks every build of a form file for it
    /// (`Options::z_stride_ask`), where the store in it fits
    /// (`zpages_stride_room`), and attaches one found on disk; a partition
    /// whose keys are not one run of numbers at one width, or whose records
    /// are not one fixed value each, declines it and is built in the block
    /// form. `Off` is the engine before the form: nothing is built in it,
    /// and a stride file found under a partition's name is refused at its
    /// attach and built again in the block coding. With the options beside
    /// it -- the room, the conversion between the forms
    /// (`zpages_stride_convert`) with a conversion's file dropped and asked
    /// back (`zpages_convert_drops_output`), the hot-raw policy beside the
    /// form (`zpages_hot_raw_beside_stride`) and the ordered indexes' second
    /// drop (`zpages_drop_again`) -- and against the engine before them, at
    /// ten million keys under 1.25 GiB every cell of the row read ahead in
    /// both orders but the ordered load, 0.94x and 0.99x: the read passes
    /// 2.2x to 3.8x, the scans 1.8x to 2.2x, C 3.8x and 2.4x, the scrambled
    /// B, C, D and E 2.0x to 3.1x, A, B, E and F 1.05x to 2.1x; the lag
    /// sweep's weighted sum took 0.95x of the time in both, the pass after
    /// the full rewrite 1.13x and 1.54x and the pass after the ten-percent
    /// burst 0.87x and 0.94x. Under 1 GiB, where the store converts every
    /// partition back to the block form through the read and scan passes,
    /// the read passes read 1.1x to 2.2x and the one-thread scan 1.2x and
    /// 1.4x, the lag sweep level, A and the last two scrambled mixes went
    /// with the order, and F and E read 0.90x to 0.98x by the pass the
    /// hot-raw policy's way back fell in; the ordered load read 0.93x to
    /// 1.01x. At three million keys, where the raw form fits, nothing of
    /// it acts in the row's passes; in the lag sweep the builds ahead ask
    /// for the stride form and nothing installs one, the sweep's weighted
    /// sum level and the pass after the one-percent burst 0.88x and 0.82x.
    /// In core nothing of it acts (`docs/measurements.md`, "The stride form",
    /// has the commands). `supdb-zloadend` is the engine before them,
    /// `supdb-zstridealldropagain` and `supdb-zstrideallcdrop` each take one
    /// back. Every read path serves a stride partition from its file: the point
    /// reads, the counts and a scan's walks by rank by its arms
    /// (`ZFile::stride`), and the block cache's reads, the merge path's walks
    /// and the covered walk of a scan over the partitions alone through the
    /// form file's cursor, which stands at a rank there (`zfile::ZCursor`).
    /// Under a cipher the stride form is built from its segment's records read
    /// by the piece and read back, attached and served through the store's
    /// cache, a page of the file asked for where a read holds it to its check,
    /// at every read (`zfile::ZFile::asks`).
    #[doc(hidden)]
    pub zpages_stride: ZStride,
    /// With `zpages_stride` at `Forced`, a build on the segment
    /// work's thread -- a partition's own, a build ahead, a merge output's
    /// at its finish -- asks for the stride form only where the store in
    /// that form fits the room as it is at the build
    /// (`zselect::stride_fits`): the partitions' values alone, which is the
    /// stride form's size, with the level-0 pieces' payload beside them,
    /// within the platform's budget, the limit less the process's memory
    /// and the margin (`zfile::read_budget`; a test's injected one), or is
    /// past it by no more than the block form's decodes are worth. Where
    /// it does not, the partition is built in the block form as a plan that
    /// asks nothing builds it, counted (`ZCounts::stride_no_room`) and with
    /// no reason kept on the segment, since none was found. With no budget
    /// to read the form is asked for. A stride file on disk is attached
    /// whatever the room, as `zpages_stride` attaches one, so the store is
    /// in two forms wherever the room has moved between its builds. The
    /// selector's own budget counts none of the page cache's other tenants,
    /// and its model predicted no fault for a stride form the pass after a
    /// full rewrite found a quarter short of its pages
    /// (`docs/measurements.md`, "The stride form"); the pieces are the
    /// tenant a burst adds, and the process's growth is in the budget read
    /// at the build. On, priced with `zpages_stride`, whose doc has the
    /// cells; `supdb-zstrideroom` is the arm beside `supdb-zstride`, which
    /// asks at every build.
    #[doc(hidden)]
    pub zpages_stride_room: bool,
    /// Under `zpages_stride` `Forced`, a stride file whose build
    /// in this process read every rank back through the reader's body before
    /// its name (`zfile::check_stride`), and read it from the device -- none
    /// of the file's pages in the page cache as the read-back began
    /// (`zfile::Built::left_seal`), what a build that writes its output back
    /// and drops it leaves (`zfile::BuildPlan::drop_output`) -- is installed
    /// with every value page marked verified, once its attach has found
    /// under the name the trailer that build wrote -- the row's CRC in it,
    /// so the row too -- and so the build's file: the attach that follows
    /// the build, or for a file the build left on disk -- built ahead and
    /// not wanted yet, or at a merge's output finish -- the attach that
    /// first installs it (`Shared::z_left_seals`). A build that kept its
    /// pages read back the page cache, and an attach marks a page verified
    /// for the file's life, so a page the cache gives up after it is read
    /// from the device's copy, which no read of this process has seen -- the
    /// build read its writeback's error before its read-back
    /// (`zfile::read_writeback`), so the device acknowledged every page, and
    /// a write it acknowledged and misplaced is seen only by a read of it --
    /// at the attach that follows the build as at a later one: its file is
    /// checked as a file found on disk is. A file found on disk at an open,
    /// or by a build's look before it builds where no build of this process
    /// left a word for it, and any later attach of a file already
    /// installed, checks each value page against its row at the page's
    /// first touch, as the block form checks its pages; the reads count
    /// those checks (`ZCounts::stride_page_checks`). That check is of the
    /// copy the first touch reads and stands for the file's life: it sees
    /// the device's copy of a page first touched after the cache gave the
    /// page up, and the cache's of one first touched before. Off, the file a
    /// build made is checked so too. On.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub zpages_stride_trust_built: bool,
    /// Under the controller, with `zpages_stride` not `Off`, a
    /// served partition is converted between the block form and the stride
    /// form while it serves (`ZKind::Convert`, `Maint::z_convert_look`).
    /// Once the form is installed and the builder has nothing due, a look
    /// every `CONVERT_PERIOD` takes each served partition's reads a second
    /// -- a block file's decodes, a stride file's reads counted as the
    /// groups a block file would have opened (`zfile::ZFile::opens16`) --
    /// and asks `zselect::conversions` which moves pay: what the reads of
    /// the store as it stands cost, the block form's decodes at the time a
    /// decode has measured and the faults `zselect::model_populations`
    /// predicts over every partition's bytes in the form it is in at the
    /// fault's price, against the same with one partition in the other
    /// form. The cache the model is given is the platform's budget less
    /// what stands beside the forms, the level-0 pieces' payload and the
    /// partitions no form serves; a move into the stride form is judged in
    /// `zselect::FORM_FILL` of the budget, a move out in the whole of it,
    /// so the budget's fall through a write mix does not take back the move
    /// just made. The budget is held at the most anonymous memory the
    /// process has lately been read holding (`Maint::z_budget_grown`), here
    /// and where `zpages_stride_room` asks whether the store fits, since a
    /// room read with the memtables empty is taken back by the next write
    /// mix. A stride file's reads are counted only once this policy has
    /// looked at it (`zfile::ZFile::ask_stride_heat`).
    /// A move is made once what it would have saved since it
    /// first paid comes to what its build costs, a ski rental as the form's
    /// own purchase is: the build's wall at the builds' measured rate a
    /// byte, with the displacement `zselect::ski_rental_price` adds. A move
    /// in asks for the stride form alone, and a partition the form declines
    /// keeps the reason and is not asked again; a move out builds the block
    /// form a build of the partition's own would, in the coding the pick
    /// stands at; each way is a build, and nothing of the form replaced is
    /// kept. Nothing is decided while
    /// a seal or a merge is rewriting the partitions, and nothing without a
    /// budget. The hot-raw policy stands down beside the stride form as it
    /// did. On, priced with `zpages_stride`, whose doc has the cells;
    /// `supdb-zstrideconv` is the arm under `ZStride::Chosen`, where the
    /// load is built in the block form, and `supdb-zstrideroomconv` under
    /// `Forced` with `zpages_stride_room`.
    #[doc(hidden)]
    pub zpages_stride_convert: bool,
    /// A conversion's build (`zpages_stride_convert`) writes its
    /// file back and drops it from the page cache as it goes, as a build
    /// ahead under the selector's line does (`zfile::BuildPlan::drop_output`),
    /// and the turn that takes it in asks the file back whole before it
    /// attaches it. A page the cache holds because it was written carries
    /// the filesystem's buffer heads, a hundred and four bytes a block of
    /// kernel memory charged to the memory group for as long as the page
    /// stays; a page read back from the device carries none. A store's own
    /// form files are dropped as they are built and asked back at the
    /// crossing, and a conversion's file was written whole into the cache
    /// and kept, to serve at once. At ten million keys under 1 GiB the
    /// stride arm converts its 29 partitions back to the block form through
    /// the read and scan passes, and from there on its group held 22 MB of
    /// kernel memory where the default's held 11, a hundred and eleven
    /// thousand buffer heads more by the kernel's own count: its group
    /// reached the limit a mix earlier, and the scrambled D and E mixes took
    /// the major faults for it (`docs/measurements.md`, the group's kernel
    /// memory; `memory.kmem.usage_in_bytes` of the pass's group and
    /// `buffer_head` in `/proc/slabinfo`, sampled beside one traced rep). By
    /// itself, beside the stride form's other options, it read nothing
    /// behind in both orders there and the threaded reads 1.2x to 1.3x, the
    /// scrambled E 1.35x and 1.20x. On; `supdb-zstridealldropagain` keeps a
    /// conversion's file in the cache as it is written.
    #[doc(hidden)]
    pub zpages_convert_drops_output: bool,
    /// Whether the form builder's thread and the warm thread ask the block
    /// layer for the best-effort class at its lowest level, seven, which
    /// they do: the forms are derived data, written and read behind the
    /// store's other I/O. Neither thread leaves the store's scheduling
    /// class: each takes locks the store's other threads wait on, and a
    /// thread of the idle class holding one is a wait as long as the
    /// busiest core's work (`onefile::idle_class_refused`). A test's seam:
    /// false keeps both in the store's I/O class. The class and level the
    /// kernel reports are counted (`ZCounts::build_io_class`,
    /// `ZCounts::build_io_level`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub zpages_build_low_io: bool,
    /// The stride form takes a partition whose keys are numbers with gaps
    /// between them, and keys of hex digits with it (`zfile::BuildPlan::
    /// stride_sparse`, `zpages::StrideSparse`). The form as it shipped holds
    /// a partition whose keys are every number of a run, so that a key's
    /// rank is arithmetic and the file is the values alone; keys that are
    /// numbers no run -- random ids, a sequence with deletions -- decline as
    /// holes or as no shape, and the block form serves them, whose point
    /// read is a group's decode where the stride form's is a load. The
    /// sparse form holds each key's number after the values, a word a rank
    /// in order, and every sixty-fourth of them again in memory: a key's
    /// rank is searched for, the samples first, from the place a straight
    /// line through the first number and the last puts it and within the
    /// error the build measured that line to have, then the one run of
    /// numbers the sample opens. Eight bytes a key more than the values,
    /// against the block form's compression of them, so which partitions
    /// take it is the room's and the conversion's to say
    /// (`zpages_stride_room`, `zpages_stride_convert`), which price it by
    /// its bytes as they price the form that holds no number. Under the
    /// controller a build takes such a partition only once a reader has
    /// come (`Maint::z_sparse_now`): before one the store is partway
    /// through its first writing, a build's room is the room of the store
    /// so far, and the partition is built in the block form and left for a
    /// conversion to ask when reads come, at no rent where the forms with
    /// it in the sparse form still fit the fill whole, and for the rent
    /// like any other move where the model says it pays past that
    /// (`zfile::StrideNo::Deferred`, `Maint::z_convert_look`). A forced store's builds take it where
    /// they are made, having no conversion to leave it to. A partition
    /// whose keys are a whole run is built as it was, byte for byte; a
    /// sparse file is a second version of the stride trailer, which a
    /// reader from before refuses. Off: `supdb-zsparse` is the arm.
    #[doc(hidden)]
    pub zpages_stride_sparse: bool,
    /// With `zpages_stride_sparse` under the controller, a build made
    /// before any reader has come leaves a run with gaps in the block form
    /// and its ask of the sparse form to a conversion
    /// (`Maint::z_sparse_now`, `zfile::StrideNo::Deferred`). Off, a build
    /// asks where it is made, as the stride form's own ask is made: every
    /// build that finds the store so far to fit the room takes the sparse
    /// form, which is the shape the ask first had. It is the better of the
    /// two where the store whole comes to fit -- nothing is converted
    /// beside the first readers -- and the worse where it does not: at ten
    /// million random ids under 1 GiB forty-four partitions were built
    /// sparse and twenty-four converted back through the read and scan
    /// passes (`docs/measurements.md`, "The sparse stride form, an arm").
    /// On; `supdb-zsparsebuild` asks at the build.
    #[doc(hidden)]
    pub zpages_stride_sparse_waits: bool,
}

impl Options {
    /// Whether a point read takes the two-source or the layered read
    /// where the store allows one: none of the arms that read a partition
    /// another way.
    #[inline(always)]
    pub(super) fn point_lone_on(&self) -> bool {
        !self.point_via_ord
    }

    /// Whether a form file times one decode in sixteen and counts a
    /// raw-tailed group's opens (`zfile::ZFile::time_decodes`): the heat the
    /// hot-raw policy and the conversion read.
    pub(crate) fn z_times_decodes(&self) -> bool {
        self.zpages_hot_raw() || self.zpages_stride_convert
    }

    /// The form file's group coding the options ask for: the record coding
    /// where its tails are stored raw (`zpages_raw_tails`), the block coding
    /// otherwise, as the builder's plan and the sampler take it.
    pub(crate) fn z_coding(&self) -> u8 {
        if self.zpages_raw_tails {
            zpages::ZCODING_RECORD
        } else {
            zpages::ZCODING_BLOCK
        }
    }

    /// What a build of a partition's form file asks of the stride form
    /// (`zpages_stride`): the one definition every plan built for a
    /// partition's form takes its `stride` from (`zfile::BuildPlan::stride`)
    /// -- `z_give`'s, `z_start`'s builds and rebuilds and its builds ahead,
    /// the builds at a merge's output finish -- so that no site restates
    /// the option. A conversion's plan asks for the form its partition is
    /// not served in (`Maint::z_start`).
    pub(super) fn z_stride_ask(&self) -> zfile::StrideAsk {
        match self.zpages_stride {
            ZStride::Off | ZStride::Chosen => zfile::StrideAsk::No,
            ZStride::Forced => zfile::StrideAsk::OrBlock,
        }
    }

    /// What an attach takes of a stride file found under a partition's
    /// name (`zfile::StrideAttach`): nothing under `ZStride::Off`, which
    /// refuses it as an engine from before the form does; checked page by
    /// page at first touch otherwise.
    pub(super) fn z_stride_attach(&self) -> zfile::StrideAttach {
        match self.zpages_stride {
            ZStride::Off => zfile::StrideAttach::Refuse,
            ZStride::Forced | ZStride::Chosen => zfile::StrideAttach::Check,
        }
    }

    /// `z_stride_attach` for the file the build `b` just made and named:
    /// `z_stride_attach_sealed` of the word the build leaves
    /// (`zfile::Built::left_seal`), the one a later attach of a file left on
    /// disk is given, since the attach that follows the build reads the
    /// device's copy of a page the cache gives up as a later attach does.
    pub(super) fn z_stride_attach_built(&self, b: &zfile::Built) -> zfile::StrideAttach {
        self.z_stride_attach_sealed(b.left_seal())
    }

    /// `z_stride_attach` for a file a build of this process wrote as a
    /// stride file, the word `seal` its read-back of the device leaves
    /// (`zfile::Built::left_seal`, at once or kept by name until its attach,
    /// `Shared::z_left_seals`): trusted where `zpages_stride_trust_built`
    /// says so, since the build's read-back held every rank to its records
    /// as the attach will read them, and so its pages need no check at their
    /// first touch once the attach has found the trailer the build wrote
    /// under the name. No word, the file found on disk.
    pub(super) fn z_stride_attach_sealed(&self, seal: Option<u32>) -> zfile::StrideAttach {
        match (self.z_stride_attach(), seal) {
            (zfile::StrideAttach::Check, Some(seal)) if self.zpages_stride_trust_built() => {
                zfile::StrideAttach::Trust(seal)
            }
            (a, _) => a,
        }
    }
}

impl Options {
    /// Whether the block cache counts a form by its buffers' capacity:
    /// `forms_to_fit`, or a budget the store sets itself
    /// (`scan_cache_auto`). A function of the options alone, so that every
    /// count of one store is made the same way from its open.
    pub(super) fn counts_capacity(&self) -> bool {
        self.forms_to_fit || (self.scan_cache_auto() && self.scan_cache_bytes == 0)
    }
}

impl Options {
    /// The cell a handle's memo keeps a decoded group in, where it keeps
    /// them in a slab (`zpages_memo_slab`), for the cut the store's form
    /// files are built at (`zfile::memo_cell_bytes`); none leaves the
    /// groups' buffers the allocator's.
    pub(super) fn memo_cell(&self) -> Option<usize> {
        self.zpages_memo_slab
            .then(|| zfile::memo_cell_bytes(zpages::ZGROUP_BYTES))
            .flatten()
    }

    /// A handle's memo of decoded groups as these options have it: the
    /// writer's, a reader's and each of the store's own threads' is made
    /// here and nowhere else, so an option of the memo's is every
    /// handle's or none's.
    /// Of a memory stated it has the part `own` gives it.
    pub(super) fn handle_memo(&self, own: &std::sync::Arc<StoreBytes>) -> zfile::ZMemo {
        zfile::ZMemo::sized(zfile::ZMEMO_BYTES)
            .slab(self.memo_cell())
            .within(self.memory_budget.map(|_| own.clone()))
            .point(self.zpages_point_part(), self.zpages_point_keys)
            .point_filter(self.zpages_point_filter)
            .filter_ahead(self.zpages_filter_ahead)
            .scans(true, true)
            .bulk(true, self.zpages_bulk_ahead)
            .bulk_within(self.zpages_bulk_ahead_within)
            .bulk_steps(true)
            .cursor_steps(self.zpages_cursor_steps)
            .stride_direct(self.zpages_stride_step_direct)
    }
}

/// Whom a live table is made for (`Options::table_of`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum TableFor {
    /// The one writer, which alone writes it.
    Writer,
    /// Every handle at once: a shared table (`SharedTable`).
    Handles,
    /// The writer's own puts, in a store that shares on demand: a shared
    /// table as the handles' is, whose index is sized for this many bytes of
    /// values where the options size it for more (`Db::share`) and whose
    /// memory comes as they write it (`MemTable::paged`).
    OwnPuts(usize),
}

impl Options {
    /// A fresh live table: shared by the handles' writes where
    /// `shared_writers` says, its value arena capped at `cap` bytes, the
    /// seal's threshold when it is made, and the one writer's otherwise.
    pub(super) fn live_table(
        &self,
        pool: &TablePool,
        cap: usize,
        standing: Standing<'_>,
        landings: &AtomicU64,
        platform: Platform<'_>,
    ) -> std::io::Result<MemTable> {
        let of = if self.shared_writers {
            TableFor::Handles
        } else {
            TableFor::Writer
        };
        self.table_of(of, pool, cap, standing, landings, platform)
    }

    /// A fresh live table for whoever is to write it (`TableFor`).
    /// `live_table` asks for what `shared_writers` says, and a store that
    /// shares on demand (`Atomicity::Write`) for what its writer last chose
    /// (`Db::fresh_table`).
    ///
    /// Its top is the room's, read here where the tables that stand are in
    /// reach of the top last read (`room_near`) over what `standing` names, the
    /// set a merge would walk among it (`merge_reserve`); out of reach it is the top last read.
    /// An open hands down the one reading it took (`Platform`).
    ///
    /// Read before the table is made, since a shared one's index is never
    /// grown: sized for a cap the top is far under, it is most of what the
    /// table may take, in this one and in the one made while it seals. So it
    /// is sized for half the top's bytes where the cap is more, the entries'
    /// blocks and its own being the rest, and for `SEAL_CAP_FLOOR` at least. Slots
    /// asked for by number (`shared_index_slots`) are held to the same: taken as
    /// asked, three slots a key of a store of ten million were 256 MiB in one
    /// write, and under a bound of 1 GiB ended the process.
    pub(super) fn table_of(
        &self,
        of: TableFor,
        pool: &TablePool,
        cap: usize,
        standing: Standing<'_>,
        landings: &AtomicU64,
        platform: Platform<'_>,
    ) -> std::io::Result<MemTable> {
        let room = blocks::Charge::new(&Default::default());
        if Options::room_near(pool) {
            self.room_for(pool, &room, standing, landings, platform);
        } else if let Some(last) = &pool.2 {
            room.set_room(
                last.top.load(AtomicOrdering::Relaxed),
                last.reserve.load(AtomicOrdering::Relaxed),
            );
        }
        let mut t = if of != TableFor::Writer {
            let cap = cap.max(4 * SHARED_STRIDE);
            let slots_for = |bytes: usize| {
                2 * bytes.min((room.top() / 2).max(SEAL_CAP_FLOOR))
                    / shared_entry_bytes(standing.segs)
            };
            let whole = match self.shared_index_slots {
                0 => slots_for(cap),
                slots => slots.min(slots_for(usize::MAX)),
            };
            MemTable::new_shared(
                self.block_shape(pool),
                cap,
                match of {
                    TableFor::OwnPuts(bytes) => whole.min(slots_for(bytes)),
                    _ => whole,
                },
                true,
                true,
                true,
                true,
                true,
                true,
            )
            .map(|t| if self.shared_marks { t } else { t.unmarked() })
            .and_then(|t| match of {
                TableFor::OwnPuts(_) => t.paged(),
                _ => Ok(t),
            })?
        } else {
            MemTable::new(self.block_shape(pool))?
        };
        t.put_asks |= self.puts_share();
        t.charge.set_room(room.top(), room.reserve());
        Ok(t)
    }

    /// Whether the store's tables, as it counts their bytes, stand within
    /// reach of the top its room last gave one (`Room`): asked at a freeze,
    /// a landing and a seal's hand-off before any reading. A store with no
    /// room is never near one.
    #[inline]
    pub(super) fn room_near(pool: &TablePool) -> bool {
        match (&pool.1, &pool.2) {
            (Some(tables), Some(room)) => {
                tables.load(AtomicOrdering::Relaxed) >= room.reach.load(AtomicOrdering::Relaxed)
            }
            _ => false,
        }
    }

    /// A table's top read from the room into its charge, in the room's order; where
    /// another thread is reading, the top last read, as out of reach: the
    /// reading in flight, and the one it makes for this ask, set the top of
    /// the table that is live then, and this one is read for again where
    /// its seal is handed off or the next landing finds it.
    #[cold]
    #[inline(never)]
    pub(super) fn room_for(
        &self,
        pool: &TablePool,
        charge: &blocks::Charge,
        standing: Standing<'_>,
        landings: &AtomicU64,
        platform: Platform<'_>,
    ) {
        let Some(room) = pool.2.as_ref() else {
            return;
        };
        let reserve = merge_reserve(standing.segs, self.partition_limit(), self.merges_most());
        let read = room.ordered(&mut || {
            let top = self.room_top(
                pool,
                reserve,
                landings.load(AtomicOrdering::Relaxed),
                standing,
                platform,
            );
            charge.set_room(top, reserve);
        });
        if !read {
            charge.set_room(
                room.top.load(AtomicOrdering::Relaxed),
                room.reserve.load(AtomicOrdering::Relaxed),
            );
        }
    }

    /// The store's room, where it keeps one (`Options::seal_room`).
    pub(super) fn room(&self, piece_bytes: u64) -> Option<std::sync::Arc<Room>> {
        self.seal_room.then(|| {
            std::sync::Arc::new(Room {
                piece_bytes,
                ..Room::default()
            })
        })
    }

    /// The top of a fresh table's blocks, in the allocator's bytes: the
    /// room the platform reads over the tables that may stand, read once
    /// as the table is made and never at a commit. The room is the group's
    /// limit less what the process's other owners hold that the kernel
    /// cannot take back -- its anonymous bytes that are not the store's
    /// tables' own blocks, its shared memory -- and less what the kernel
    /// holds charged, and less what the next merge's cuts will hold of the
    /// keys it walks, `reserve` (`merge_reserve`), which grows after the
    /// reading where the tables would have taken it; the live table, the
    /// one frozen and the one kept for the upkeep's look share what is
    /// left (`TABLES_AT_THE_FLOORS`). The tables are
    /// what this moves, so their own bytes are taken out of what it reads:
    /// left in, a table's blocks would shrink the next table's top, and the
    /// tops would walk down to the floor. What is taken out is the blocks'
    /// mapped lengths, where the platform's reading is of resident bytes: a
    /// block not yet written to its end is taken out whole, so the others
    /// read smaller by its untouched part and the top larger by a third of
    /// it -- 6 to 27 MB of the tables' blocks mapped and not resident at
    /// thirty million keys under 332 MiB (`SUPDB_BLOCKS_WATCH`, mapped
    /// against resident), inside what the step holds back. The page cache
    /// is the kernel's to take back and is not subtracted. Of a group's
    /// limit an eighth is left out, 64 MiB at most (`zselect::tables_limit`),
    /// and of the machine's memory and a stated one nothing. No limit read,
    /// no top; and a table of ordered ingest, which is its run's file and no
    /// block of the store's, takes none either.
    ///
    /// Three things more are left out. The seals' copies of frozen tables
    /// standing (`CopyCharge`), which are the tables' bytes by their charge
    /// and none of the three, with the next seal's ahead of it. The tables
    /// replaced that a pin still holds, which are the tables' bytes too and
    /// none of the three (`Standing`). And, in the reserve's place where it
    /// is the larger, the step: the most the others and the kernel have
    /// grown between two readings of this store (`Room`); under a memory
    /// stated, whose owners are counted and not read, the reserve alone.
    /// What the block caches were granted and have not filled
    /// (`StoreBytes::unfilled`) is not: it is out of what another cache may
    /// be granted, and gives way to the tables (`Reader::hold_grown`).
    #[cold]
    #[inline(never)]
    pub(super) fn room_top(
        &self,
        pool: &TablePool,
        reserve: u64,
        landings: u64,
        standing: Standing<'_>,
        platform: Platform<'_>,
    ) -> usize {
        let pieces = pieces_standing(standing.segs);
        let Some(kept) = pool.2.as_ref() else {
            return usize::MAX;
        };
        let tables = pool
            .1
            .as_ref()
            .map_or(0, |t| t.load(AtomicOrdering::Relaxed)) as u64;
        // The seals' copies standing: charged to their tables, so in the
        // tables' bytes and out of the others', and taken out of the room
        // here, since a copy stands beside the three tables and is none of
        // them.
        let copies = kept.copies.load(AtomicOrdering::Relaxed);
        // And a table replaced that a pin still holds, with its copy: it is
        // none of the three either, and stands until the pin goes.
        let (replaced, copies) = standing.replaced(tables as usize, copies);
        // And the copy the next seal will make, of the live table at the top
        // this gives it, while fewer than two stand: the kept table's and
        // the frozen one's are the most that do, one frozen table standing
        // at a time in reach (`Db::frozen_room`). A top given with one
        // copy standing was given the room the next took half a second
        // later, in the full rewrite of thirty million keys under 332 MiB.
        let coming = match kept.copies_n.load(AtomicOrdering::Relaxed) {
            0 | 1 => kept.copy_share.load(AtomicOrdering::Relaxed),
            _ => 0,
        };
        let unread = || {
            kept.unread();
            usize::MAX
        };
        let (limit, anon, kernel) = match self.inject().and_then(|i| i.room()) {
            // The seam reads as the platform does: the group's anonymous
            // bytes hold the tables' beside the other owners', and the
            // pieces standing where the seam feeds them back.
            Some(Some((limit, others, kernel))) => {
                let fed = self
                    .inject()
                    .map_or(0, |i| i.room_piece())
                    .saturating_mul(pieces as u64);
                (
                    zselect::tables_limit(limit),
                    others.saturating_add(tables).saturating_add(fed),
                    kernel,
                )
            }
            Some(None) => return unread(),
            None => match platform.room(self) {
                Some(b) => (
                    if b.grouped {
                        zselect::tables_limit(b.limit)
                    } else {
                        b.limit
                    },
                    b.anon
                        .saturating_sub(b.gives)
                        .saturating_add(match self.memory_budget {
                            Some(memory) => pool.3.grant(memory, self.scan_cache_bytes > 0),
                            None => b.shmem.unwrap_or(0),
                        }),
                    b.kernel.unwrap_or(0),
                ),
                None => return unread(),
            },
        };
        // Not what the block caches were granted and have not filled: a
        // grant is no byte held, and is cut as the tables' bytes come
        // (`Reader::hold_grown`).
        let others = anon.saturating_sub(tables);
        let held = others.saturating_add(kernel);
        // What the others may take before the next reading: the most they
        // have between two so far, or the merge's cuts where a store with
        // no such history yet would hold more.
        let step = kept.stepped(held, landings);
        // No step measured yet: the others are supposed able to grow by
        // what they hold, an eighth of the limit at most, so a store whose
        // tables are a small part of its room asks nothing until they are
        // not, and one opened beside a large neighbour has a room.
        let back = match (self.memory_budget, step) {
            // A memory stated counts its owners by their own bytes, with what
            // those that fill are about to take (`StoreBytes::grant`), so
            // a step stands for nothing but the block the live table takes
            // as it comes to its top.
            (Some(_), _) => reserve.saturating_add(1 << ARENA_SHIFT),
            (None, 0) => reserve.max(held.min(limit / 8)),
            (None, step) => reserve.max(step),
        };
        let room = limit
            .saturating_sub(held)
            .saturating_sub(back)
            .saturating_sub(copies as u64)
            .saturating_sub(replaced as u64);
        let parts = (TABLES_AT_THE_FLOORS * COPY_WHOLE).saturating_add(coming);
        let top = u128::from(room) * u128::from(COPY_WHOLE) / u128::from(parts);
        let top = usize::try_from(top).unwrap_or(usize::MAX - 1);
        kept.read(top, reserve, back);
        let part = self.memory_budget.map_or(0, zselect::stated_least);
        let each = self.inject().map_or(0, |i| i.room_piece());
        kept.pieces(pieces, held, top, part, each);
        top
    }

    /// Whether the sweep fences for the pins (`Readers`): the arm's, and that
    /// of a store that takes each write by itself (`Atomicity::Write`), whose
    /// writer says with a plain store that a write of its own is in flight
    /// (`own_write_begins`), and whose every write by itself is an operation.
    pub(super) fn sweep_fences(&self) -> bool {
        self.asym_pins || self.atomicity == Atomicity::Write
    }

    /// Whether the store shares its live table on demand: where it takes each
    /// write by itself (`puts_share`), or its handles alone do (`held_frames`
    /// off beside `share_on_write`). The three things a shared table
    /// stands down while it stands -- the block cache, the upkeep thread
    /// and ordered ingest -- are no part of this: they are stood down by
    /// the state (`Reader::sharing`), not refused at the open.
    pub(super) fn shares(&self) -> bool {
        let handles = !self.held_frames && self.share_on_write && !self.adaptive_shape;
        self.puts_share() || (handles && !self.shared_writers)
    }

    /// Whether the writer's own puts ask for the shared table as a handle's
    /// writes do: where the store takes each write by itself
    /// (`Atomicity::Write`), but for the arm whose every table is shared.
    pub(super) fn puts_share(&self) -> bool {
        self.atomicity == Atomicity::Write && !self.shared_writers
    }

    /// The modes said by the names they had in the suite this one is timed
    /// against, which sets them on both engines: `held_frames` off is
    /// `SyncPolicy::Unlogged`, and `put_in_place` or `shared_writers` beside
    /// it `Atomicity::Write`.
    pub(super) fn respell(&mut self) -> Result<()> {
        if self.held_frames {
            return Ok(());
        }
        if !matches!(self.sync, SyncPolicy::Explicit | SyncPolicy::Unlogged) {
            return Err(unsupported(
                "held_frames off keeps no log: it needs SyncPolicy::Explicit",
            ));
        }
        self.sync = SyncPolicy::Unlogged;
        if self.put_in_place || self.shared_writers {
            self.atomicity = Atomicity::Write;
        }
        Ok(())
    }

    /// The cap a fresh shared live table's values take: `shared_table_bytes`
    /// where it is set, and otherwise the seal's `threshold`.
    pub(super) fn shared_cap(&self, threshold: usize) -> usize {
        if self.shared_table_bytes > 0 {
            self.shared_table_bytes
        } else {
            threshold
        }
    }

    /// The tests' seams the options carry (`testing`): each read through
    /// its accessor, which is the field under the feature and nothing in a
    /// build without it, where the option does not exist.
    #[cfg(feature = "testing")]
    pub(crate) fn seal_rotates_wal(&self) -> bool {
        self.seal_rotates_wal
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(crate) fn seal_rotates_wal(&self) -> bool {
        false
    }
    #[cfg(feature = "testing")]
    pub(crate) fn freeze_settles(&self) -> bool {
        self.freeze_settles
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(crate) fn freeze_settles(&self) -> bool {
        false
    }
    #[cfg(feature = "testing")]
    pub(crate) fn scan_forms_off_flip(&self) -> bool {
        self.scan_forms_off_flip
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(crate) fn scan_forms_off_flip(&self) -> bool {
        false
    }
    #[cfg(feature = "testing")]
    pub(crate) fn zpages_suspect_at_crossing(&self) -> bool {
        self.zpages_suspect_at_crossing
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(crate) fn zpages_suspect_at_crossing(&self) -> bool {
        true
    }
    #[cfg(feature = "testing")]
    pub(crate) fn zpages_cover_resident(&self) -> bool {
        self.zpages_cover_resident
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(crate) fn zpages_cover_resident(&self) -> bool {
        true
    }
    #[cfg(feature = "testing")]
    pub(crate) fn scan_cache_copies_fit(&self) -> bool {
        self.scan_cache_copies_fit
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(crate) fn scan_cache_copies_fit(&self) -> bool {
        true
    }
    #[cfg(feature = "testing")]
    pub(crate) fn scan_cache_auto_room(&self) -> bool {
        self.scan_cache_auto_room
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(crate) fn scan_cache_auto_room(&self) -> bool {
        true
    }
    #[cfg(feature = "testing")]
    pub(crate) fn forms_copy_hot_wide(&self) -> bool {
        self.forms_copy_hot_wide
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(crate) fn forms_copy_hot_wide(&self) -> bool {
        true
    }
    #[cfg(feature = "testing")]
    pub(crate) fn zpages_hot_raw(&self) -> bool {
        self.zpages_hot_raw
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(crate) fn zpages_hot_raw(&self) -> bool {
        true
    }
    #[cfg(feature = "testing")]
    pub(crate) fn scan_cache_ahead(&self) -> bool {
        self.scan_cache_ahead
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(crate) fn scan_cache_ahead(&self) -> bool {
        true
    }
    #[cfg(feature = "testing")]
    pub(crate) fn commit_forms(&self) -> bool {
        self.commit_forms
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(crate) fn commit_forms(&self) -> bool {
        true
    }
    #[cfg(feature = "testing")]
    pub(crate) fn scan_cache_auto(&self) -> bool {
        self.scan_cache_auto
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(crate) fn scan_cache_auto(&self) -> bool {
        true
    }
    #[cfg(feature = "testing")]
    pub(crate) fn drain_names_partition(&self) -> bool {
        self.drain_names_partition
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(crate) fn drain_names_partition(&self) -> bool {
        true
    }
    #[cfg(feature = "testing")]
    pub(crate) fn seal_snapshot_far(&self) -> bool {
        self.seal_snapshot_far
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(crate) fn seal_snapshot_far(&self) -> bool {
        false
    }
    #[cfg(feature = "testing")]
    pub(crate) fn zpages_hot_fill(&self) -> bool {
        self.zpages_hot_fill
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(crate) fn zpages_hot_fill(&self) -> bool {
        true
    }
    #[cfg(feature = "testing")]
    pub(crate) fn zpages_point_part(&self) -> bool {
        self.zpages_point_part
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(crate) fn zpages_point_part(&self) -> bool {
        true
    }
    #[cfg(feature = "testing")]
    pub(crate) fn zpages_scan_cursor(&self) -> bool {
        self.zpages_scan_cursor
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(crate) fn zpages_scan_cursor(&self) -> bool {
        true
    }
    #[cfg(feature = "testing")]
    pub(crate) fn zpages_land_scans_far(&self) -> bool {
        self.zpages_land_scans_far
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(crate) fn zpages_land_scans_far(&self) -> bool {
        true
    }
    #[cfg(feature = "testing")]
    pub(crate) fn zpages_build_low_io(&self) -> bool {
        self.zpages_build_low_io
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(crate) fn zpages_build_low_io(&self) -> bool {
        true
    }
    #[cfg(feature = "testing")]
    pub(crate) fn rebase_recuts_sparse(&self) -> bool {
        self.rebase_recuts_sparse
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(crate) fn rebase_recuts_sparse(&self) -> bool {
        true
    }
    #[cfg(feature = "testing")]
    pub(crate) fn merge_chains_writes(&self) -> bool {
        self.merge_chains_writes
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(crate) fn merge_chains_writes(&self) -> bool {
        true
    }
    #[cfg(feature = "testing")]
    pub(crate) fn merge_chains(&self) -> bool {
        self.merge_chains
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(crate) fn merge_chains(&self) -> bool {
        true
    }
    #[cfg(feature = "testing")]
    pub(crate) fn zpages_attach_eager(&self) -> bool {
        self.zpages_attach_eager
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(crate) fn zpages_attach_eager(&self) -> bool {
        true
    }
    #[cfg(feature = "testing")]
    pub(crate) fn close_readable_inline(&self) -> bool {
        self.close_readable_inline
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(crate) fn close_readable_inline(&self) -> bool {
        true
    }
    #[cfg(feature = "testing")]
    pub(crate) fn upkeep_inline_bursts(&self) -> bool {
        self.upkeep_inline_bursts
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(crate) fn upkeep_inline_bursts(&self) -> bool {
        true
    }
    #[cfg(feature = "testing")]
    pub(crate) fn zpages_build_at_finish(&self) -> bool {
        self.zpages_build_at_finish
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(crate) fn zpages_build_at_finish(&self) -> bool {
        true
    }
    #[cfg(feature = "testing")]
    pub(crate) fn recycle_wal(&self) -> bool {
        self.recycle_wal
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(crate) fn recycle_wal(&self) -> bool {
        true
    }
    #[cfg(feature = "testing")]
    pub(crate) fn promote(&self) -> bool {
        self.promote
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(crate) fn promote(&self) -> bool {
        true
    }
    #[cfg(feature = "testing")]
    pub(crate) fn join_partitions(&self) -> bool {
        self.join_partitions
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(crate) fn join_partitions(&self) -> bool {
        true
    }
    #[cfg(feature = "testing")]
    pub(crate) fn compact(&self) -> bool {
        self.compact
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(crate) fn compact(&self) -> bool {
        true
    }
    #[cfg(feature = "testing")]
    pub(crate) fn zpages_min_bytes(&self) -> usize {
        self.zpages_min_bytes
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(crate) fn zpages_min_bytes(&self) -> usize {
        ZPAGES_MIN_BYTES
    }
    #[cfg(feature = "testing")]
    pub(crate) fn zpages_retry_ms(&self) -> u64 {
        self.zpages_retry_ms
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(crate) fn zpages_retry_ms(&self) -> u64 {
        ZPAGES_RETRY_MS
    }
    #[cfg(feature = "testing")]
    pub(crate) fn zpages_ahead_builders(&self) -> usize {
        self.zpages_ahead_builders
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(crate) fn zpages_ahead_builders(&self) -> usize {
        ZPAGES_AHEAD_BUILDERS
    }
    #[cfg(feature = "testing")]
    pub(crate) fn upkeep_keep_bytes(&self) -> usize {
        self.upkeep_keep_bytes
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(crate) fn upkeep_keep_bytes(&self) -> usize {
        UPKEEP_KEEP_BYTES
    }
    #[cfg(feature = "testing")]
    pub(crate) fn scan_forms_off_window(&self) -> u32 {
        self.scan_forms_off_window
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(crate) fn scan_forms_off_window(&self) -> u32 {
        SCAN_FORMS_OFF_WINDOW
    }
    #[cfg(feature = "testing")]
    pub(crate) fn scan_forms_off_stale_writes(&self) -> u32 {
        self.scan_forms_off_stale_writes
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(crate) fn scan_forms_off_stale_writes(&self) -> u32 {
        SCAN_FORMS_OFF_STALE_WRITES
    }
    #[cfg(feature = "testing")]
    pub(crate) fn scan_forms_off_ghost_bits(&self) -> u32 {
        self.scan_forms_off_ghost_bits
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(crate) fn scan_forms_off_ghost_bits(&self) -> u32 {
        SCAN_FORMS_OFF_GHOST_BITS
    }
    #[cfg(feature = "testing")]
    pub(crate) fn scan_cache_auto_bytes(&self) -> usize {
        self.scan_cache_auto_bytes
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(crate) fn scan_cache_auto_bytes(&self) -> usize {
        SCAN_CACHE_AUTO_BYTES
    }
    #[cfg(feature = "testing")]
    pub(crate) fn scan_cache_ahead_min_blocks(&self) -> usize {
        self.scan_cache_ahead_min_blocks
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(crate) fn scan_cache_ahead_min_blocks(&self) -> usize {
        SCAN_CACHE_AHEAD_MIN_BLOCKS
    }
    #[cfg(feature = "testing")]
    pub(crate) fn merge_parallel(&self) -> usize {
        self.merge_parallel
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(crate) fn merge_parallel(&self) -> usize {
        MERGE_PARALLEL
    }
    #[cfg(feature = "testing")]
    pub(crate) fn merge_bytes_cap(&self) -> u64 {
        self.merge_bytes_cap
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(crate) fn merge_bytes_cap(&self) -> u64 {
        MERGE_BYTES_CAP
    }
    #[cfg(feature = "testing")]
    pub(crate) fn forms_settle_backlog_pct(&self) -> usize {
        self.forms_settle_backlog_pct
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(crate) fn forms_settle_backlog_pct(&self) -> usize {
        FORMS_SETTLE_BACKLOG_PCT
    }
    #[cfg(feature = "testing")]
    pub(crate) fn direct_map_bytes(&self) -> usize {
        self.direct_map_bytes
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(crate) fn direct_map_bytes(&self) -> usize {
        DIRECT_MAP_BYTES
    }
    #[cfg(feature = "testing")]
    pub(crate) fn ahead_out_of_core_scans(&self) -> u64 {
        self.ahead_out_of_core_scans
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(crate) fn ahead_out_of_core_scans(&self) -> u64 {
        AHEAD_OUT_OF_CORE_SCANS
    }
    #[cfg(feature = "testing")]
    pub(crate) fn ahead_in_core_scans_div(&self) -> u64 {
        self.ahead_in_core_scans_div
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(crate) fn ahead_in_core_scans_div(&self) -> u64 {
        AHEAD_IN_CORE_SCANS_DIV
    }
    #[cfg(feature = "testing")]
    pub(crate) fn zpages_stride_trust_built(&self) -> bool {
        self.zpages_stride_trust_built
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(crate) fn zpages_stride_trust_built(&self) -> bool {
        true
    }
    #[cfg(feature = "testing")]
    pub(super) fn zpages_hold_build(&self) -> bool {
        self.zpages_hold_build
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(super) fn zpages_hold_build(&self) -> bool {
        false
    }
    #[cfg(feature = "testing")]
    pub(super) fn zpages_hold_rename(&self) -> bool {
        self.zpages_hold_rename
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(super) fn zpages_hold_rename(&self) -> bool {
        false
    }
    #[cfg(feature = "testing")]
    pub(super) fn fail_open_slot_sync(&self) -> bool {
        self.fail_open_slot_sync
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(super) fn fail_open_slot_sync(&self) -> bool {
        false
    }
    #[cfg(feature = "testing")]
    pub(super) fn fail_open_other_slot_sync(&self) -> bool {
        self.fail_open_other_slot_sync
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(super) fn fail_open_other_slot_sync(&self) -> bool {
        false
    }
    #[cfg(feature = "testing")]
    pub(super) fn fail_open_dir_sync(&self) -> bool {
        self.fail_open_dir_sync
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(super) fn fail_open_dir_sync(&self) -> bool {
        false
    }
    #[cfg(feature = "testing")]
    pub(super) fn merge_past_recs(&self) -> bool {
        self.merge_past_recs
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(super) fn merge_past_recs(&self) -> bool {
        false
    }
    #[cfg(feature = "testing")]
    pub(super) fn run_opens_below_fence(&self) -> bool {
        self.run_opens_below_fence
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(super) fn run_opens_below_fence(&self) -> bool {
        false
    }
    #[cfg(feature = "testing")]
    pub(super) fn merge_hold_start(&self) -> bool {
        self.merge_hold_start
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(super) fn merge_hold_start(&self) -> bool {
        false
    }
    #[cfg(feature = "testing")]
    pub(super) fn tear_open_slot_write(&self) -> bool {
        self.tear_open_slot_write
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(super) fn tear_open_slot_write(&self) -> bool {
        false
    }
    #[cfg(feature = "testing")]
    pub(super) fn inject(&self) -> Option<&std::sync::Arc<zfile::ZInject>> {
        self.zpages_inject.as_ref()
    }
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(super) fn inject(&self) -> Option<&std::sync::Arc<zfile::ZInject>> {
        None
    }

    /// A seed for a table, or for the segments a merge or a run writes:
    /// one nobody can predict, or the pinned one (`hash_seed`). Drawn where
    /// a table is made and where a writer's keys are about to be fixed,
    /// never on a read.
    pub(super) fn draw_seed(&self) -> flatindex::Seed {
        match self.hash_seed {
            None => flatindex::Seed::draw(),
            Some(w) => flatindex::Seed::from_words(w),
        }
    }

    /// How the store's tables make their blocks, from `pool`, the store's.
    pub(super) fn block_shape(&self, pool: &TablePool) -> BlockShape {
        BlockShape {
            index_populated: self.index_populated,
            seed: self.draw_seed(),
            pool: pool.0.clone(),
            tables: pool.1.clone(),
        }
    }

    /// The most a pool of given-back blocks keeps under a memory limit
    /// (`block_pool`).
    pub(super) fn pool_cap(limit: u64) -> usize {
        (BLOCK_POOL_BYTES as u64).min(limit / 64) as usize
    }

    /// The store's pool of given-back blocks, where it keeps one: on
    /// from the start unless the compact form is forced, which is a store
    /// read out of core (`blocks::BlockPool`).
    ///
    /// Its cap is `BLOCK_POOL_BYTES`, held to a sixty-fourth of the memory limit
    /// the store runs under (`zfile::read_budget`, `Db::limit_moved`): sixteen megabytes
    /// under a gibibyte, its sixty-four from four gibibytes up. A
    /// store under a bound runs at the raw form until the controller's
    /// census, and a shuffled load's tables there are a hundred megabytes
    /// each, so a pool at its whole cap would hold a sixteenth of the
    /// bound through the load, where the loads at ten million keys have
    /// been killed for less.
    pub(super) fn block_pool(
        &self,
        platform: Platform<'_>,
    ) -> Option<std::sync::Arc<blocks::BlockPool>> {
        let limit = platform.budget(self).map_or(u64::MAX, |b| b.limit);
        Some(blocks::BlockPool::joined(
            Options::pool_cap(limit),
            self.zpages != ZPages::Always,
        ))
    }
}

impl Options {
    /// The most partition merges that run at once, whoever reads
    /// (`Maint::merges_room`).
    pub(super) fn merges_most(&self) -> usize {
        self.merge_parallel().max(self.merge_parallel_quiet).max(1)
    }

    /// The most bytes a partition's file is to hold: what the caller says
    /// (`partition_bytes`), and where it says nothing the seal's, no less
    /// than the least a caller may say.
    pub(super) fn partition_limit(&self) -> usize {
        self.partition_bytes
            .unwrap_or(self.seal_bytes)
            .max(bounds::PARTITION_LEAST as usize)
    }

    /// The store's kept mappings for its pieces' own buffers, where it
    /// keeps a room (`Shared::job_buffers`): at the tables' pool's cap
    /// (`Options::block_pool`), a sixty-fourth of the limit the store
    /// runs under and `BLOCK_POOL_BYTES` at most, which the tables' pool
    /// has read; and on from the start, a store being out of reach of its
    /// room until a reading says so.
    pub(super) fn piece_pool(
        &self,
        tables: &TablePool,
    ) -> Option<std::sync::Arc<blocks::BlockPool>> {
        tables.2.as_ref()?;
        let cap = tables.0.as_ref()?.cap();
        Some(blocks::BlockPool::joined(cap, true))
    }
}

impl Default for Options {
    fn default() -> Options {
        Options {
            sync: SyncPolicy::Always,
            atomicity: Atomicity::Batch,
            encryption: Encryption::None,
            // 32 MB seals over 64 MB partitions: measured at 1.129x the
            // ingest of 64 MB seals at identical device bytes and identical
            // reads. Smaller still buys nothing and costs 1.5x the device
            // bytes.
            seal_bytes: 32 << 20,
            seal_max_pct: 10,
            direct_ingest: true,
            direct_puts: true,
            segment: SegmentOptions::default(),
            hash_seed: None,
            idle_sleep: true,
            memory_budget: None,
            l0_trigger: 4,
            key_check: KeyCheck::AtOpen,
            #[cfg(feature = "testing")]
            compact: true,
            partition_on_flush: true,
            malloc_mmap_threshold: 0,
            merge_read_ahead_cipher: MERGE_AHEAD_WINDOW,
            merge_ahead_shares: true,
            background_io: BackgroundIo::Normal,
            seal_sync_every: 0,
            inline_bytes: 256,
            partition_bytes: Some(64 << 20),
            #[cfg(feature = "testing")]
            promote: true,
            #[cfg(feature = "testing")]
            join_partitions: true,
            flush_schedules: true,
            asym_pins: false,
            point_via_ord: false,
            zpages: ZPages::Auto,
            #[cfg(feature = "testing")]
            zpages_min_bytes: ZPAGES_MIN_BYTES,
            zpages_drop_behind: true,
            #[cfg(feature = "testing")]
            zpages_retry_ms: ZPAGES_RETRY_MS,
            #[cfg(feature = "testing")]
            zpages_hold_build: false,
            #[cfg(feature = "testing")]
            zpages_hold_rename: false,
            #[cfg(feature = "testing")]
            fail_open_slot_sync: false,
            #[cfg(feature = "testing")]
            fail_open_other_slot_sync: false,
            #[cfg(feature = "testing")]
            fail_open_dir_sync: false,
            #[cfg(feature = "testing")]
            merge_past_recs: false,
            #[cfg(feature = "testing")]
            run_opens_below_fence: false,
            #[cfg(feature = "testing")]
            merge_hold_start: false,
            #[cfg(feature = "testing")]
            tear_open_slot_write: false,
            #[cfg(feature = "testing")]
            create_seam: None,
            zpages_eager: true,
            zpages_warm: true,
            zpages_memo: true,
            settle_lazy_raw: false,
            identity_by_keys: true,
            copy_packed: true,
            zpages_memo_slab: false,
            #[cfg(feature = "testing")]
            zpages_point_part: true,
            zpages_point_keys: true,
            zpages_point_filter: true,
            zpages_filter_ahead: false,
            zpages_bulk_ahead: true,
            zpages_bulk_ahead_within: false,
            zpages_cursor_steps: false,
            zpages_stride_step_direct: false,
            #[cfg(feature = "testing")]
            zpages_scan_cursor: true,
            zpages_scan_prefetch: false,
            zpages_writer_census: true,
            #[cfg(feature = "testing")]
            zpages_attach_eager: true,
            zpages_land_pct: 50,
            #[cfg(feature = "testing")]
            zpages_land_scans_far: true,
            zpages_land_cold_past: true,
            zpages_land_cache_pct: 25,
            zpages_ask_dropped: true,
            zpages_hot_raw_beside_stride: true,
            zpages_drive_at_job_end: true,
            zpages_cross_asks_raw: true,
            zpages_drop_again: true,
            #[cfg(feature = "testing")]
            zpages_build_at_finish: true,
            zpages_raw_tails: false,
            zpages_drop_raw: true,
            zpages_build_eager: false,
            #[cfg(feature = "testing")]
            zpages_inject: None,
            publish_in_background: true,
            adaptive_shape: false,
            #[cfg(feature = "testing")]
            seal_rotates_wal: false,
            seal_idle: false,
            #[cfg(feature = "testing")]
            recycle_wal: true,
            wal_ahead_bytes: 1 << 20,
            read_advice: ReadAdvice::default(),
            scan_readahead_bytes: 256 << 10,
            scan_block_cache: true,
            scan_cache_bytes: 0,
            #[cfg(feature = "testing")]
            scan_cache_auto: true,
            #[cfg(feature = "testing")]
            scan_cache_auto_bytes: SCAN_CACHE_AUTO_BYTES,
            #[cfg(feature = "testing")]
            scan_cache_auto_room: true,
            #[cfg(feature = "testing")]
            scan_cache_copies_fit: true,
            #[cfg(feature = "testing")]
            scan_cache_ahead: true,
            forms_convert_from: 4,
            forms_convert_reads: 0,
            #[cfg(feature = "testing")]
            forms_copy_hot_wide: true,
            #[cfg(feature = "testing")]
            scan_cache_ahead_min_blocks: SCAN_CACHE_AHEAD_MIN_BLOCKS,
            #[cfg(feature = "testing")]
            ahead_out_of_core_scans: AHEAD_OUT_OF_CORE_SCANS,
            #[cfg(feature = "testing")]
            ahead_in_core_scans_div: AHEAD_IN_CORE_SCANS_DIV,
            #[cfg(feature = "testing")]
            commit_forms: true,
            forms_from_reader_scans: 0,
            commit_forms_build: true,
            share_snapshot: true,
            #[cfg(feature = "testing")]
            forms_settle_backlog_pct: FORMS_SETTLE_BACKLOG_PCT,
            forms_settle_every: true,
            forms_settle_builds: true,
            forms_settle_builds_filed: false,
            upkeep: Upkeep::default(),
            upkeep_alert: true,
            #[cfg(feature = "testing")]
            upkeep_inline_bursts: true,
            held_bursts_lend: true,
            held_runs_whole: true,
            upkeep_pace_syncs_bp: 25,
            out_of_core_installed: false,
            scan_timers: false,
            snapshot_carry: false,
            scan_forms_off_unreused: true,
            scan_forms_off_counts_built: false,
            #[cfg(feature = "testing")]
            scan_forms_off_stale_writes: SCAN_FORMS_OFF_STALE_WRITES,
            #[cfg(feature = "testing")]
            scan_forms_off_window: SCAN_FORMS_OFF_WINDOW,
            #[cfg(feature = "testing")]
            scan_forms_off_ghost_bits: SCAN_FORMS_OFF_GHOST_BITS,
            #[cfg(feature = "testing")]
            scan_forms_off_flip: false,
            #[cfg(feature = "testing")]
            upkeep_keep_bytes: UPKEEP_KEEP_BYTES,
            frozen_bytes: 0,
            settle_apply_looks: true,
            index_populated: true,
            put_in_place: false,
            share_on_write: true,
            shared_fall_always: false,
            held_frames: true,
            shared_writers: false,
            shared_table_bytes: 0,
            shared_index_slots: 0,
            shared_marks: true,
            one_file: false,
            forms_convert_yield: true,
            #[cfg(feature = "testing")]
            rebase_recuts_sparse: true,
            #[cfg(feature = "testing")]
            drain_names_partition: true,
            drain_answers_readable: true,
            drain_lands_copied: true,
            ords_behind: true,
            drain_syncs_beside: true,
            #[cfg(feature = "testing")]
            close_readable_inline: true,
            run_spare: true,
            #[cfg(feature = "testing")]
            seal_snapshot_far: false,
            seal_room: true,
            #[cfg(feature = "testing")]
            merge_chains: true,
            #[cfg(feature = "testing")]
            merge_chains_writes: true,
            merge_plan_idle: true,
            #[cfg(feature = "testing")]
            merge_bytes_cap: MERGE_BYTES_CAP,
            #[cfg(feature = "testing")]
            merge_parallel: MERGE_PARALLEL,
            merge_parallel_quiet: 3,
            bounds_by_heads: true,
            land_bounds_read: true,
            seal_lays_runs: true,
            #[cfg(feature = "testing")]
            direct_map_bytes: DIRECT_MAP_BYTES,
            #[cfg(feature = "testing")]
            freeze_settles: false,
            copy_prefetch_span: false,
            forms_to_fit: false,
            forms_fit_shed: true,
            forms_fit_sweep: true,
            forms_trim_bytes: 32 << 20,
            forms_fit_when_short: true,
            wal_hold_bytes: 64 << 20,
            #[cfg(feature = "testing")]
            zpages_ahead_builders: ZPAGES_AHEAD_BUILDERS,
            #[cfg(feature = "testing")]
            zpages_cover_resident: true,
            zpages_under_cipher: true,
            #[cfg(feature = "testing")]
            zpages_suspect_at_crossing: true,
            #[cfg(feature = "testing")]
            zpages_hot_raw: true,
            zpages_hot_raw_slack: true,
            zpages_hot_growth_pct: 10,
            zpages_hot_fill_quiet: false,
            settle_form_ahead: 6,
            settle_seek_ahead: 8,
            settle_patch_at_cut: true,
            settle_value_ahead: 180,
            settle_table_ahead: 12,
            settle_convert_fills: true,
            heads_owned: true,
            #[cfg(feature = "testing")]
            zpages_hot_fill: true,
            zpages_rewarm_trims: false,
            zpages_rewarm_every_turn: false,
            zpages_stride: ZStride::Forced,
            zpages_stride_room: true,
            #[cfg(feature = "testing")]
            zpages_stride_trust_built: true,
            zpages_stride_convert: true,
            zpages_convert_drops_output: true,
            #[cfg(feature = "testing")]
            zpages_build_low_io: true,
            zpages_stride_sparse: false,
            zpages_stride_sparse_waits: true,
        }
    }
}

/// One WAL frame: `len u32 | crc u32 | seq u64 | klen uvarint | key | value`.
/// `len` covers everything after `crc`; `crc` covers the same bytes. The
/// value's length is `len` minus what precedes it, so values cost no second
/// length field.
pub(super) const FRAME_HEADER: usize = 8;

/// A commit marker in a direct segment's record stream: a record head no
/// key produces -- zero key length and zero extents, where every key
/// writes one -- then a tag, a CRC, the length of the records since the
/// previous marker, the count of records before it, and how far into the
/// record section a sync that returned had covered the file when the
/// marker was written: the end of the last marker behind such a sync,
/// zero before the first. The CRC is of the batch's records and of the
/// marker's own three words behind them, since the last is one no walk
/// can make again from the bytes before it. Readers reach records by
/// directory offset and never step on a marker.
///
/// What a run's file promises at an open, and it is the log's promise
/// (`Wal::named_past`): recovery walks the stream to the last marker
/// whose quantities agree with the bytes before it, since a crash can
/// land the page a marker is on and not a page of the batch it closes;
/// and where the walk stops short of the file's end, every marker that
/// stands whole past that point is asked what it names. One that names
/// bytes past where the walk stopped says a commit a sync had covered is
/// not read, and the open refuses with the directory as it found it
/// (`Db::run_refusals`); none does where the walk stopped in what no
/// returned sync covered -- the batch in flight at a crash, and under a
/// policy that does not sync every commit whatever was written since
/// the last sync, a hole before later bytes that reached the device
/// included -- and the file is cut there. Damage to the last commit
/// synced, which nothing yet names, reads as the file's end.
///
/// `DIRECT_MARK` is the marker of a store before format version 4: the
/// CRC of the batch alone, the count in eight bytes and nothing named. A
/// run of such markers is walked as it was, to its last good one.
pub(super) const DIRECT_MARK: [u8; 4] = *b"SUPD";
pub(super) const DIRECT_MARK_NAMED: [u8; 4] = *b"SUPE";
pub(super) const DIRECT_MARK_LEN: usize = 24;

/// Where a run of ordered ingest says which sequence number its first
/// record takes: in the superblock page of its file, past the two slots
/// and the extension, in bytes no reader of a segment reads. The magic,
/// the number, and the CRC of the two. A run's records take one sequence
/// number each, as a WAL record does, and write no frame, so the file is
/// what says where in the history they stand; the open places a run a
/// crash left by this and takes it only where the log reaches its start
/// (`Db::open`). Written with the file's first bytes and again by the
/// finish, which writes the page whole, so it reads the same from a run
/// in progress, a run closed and a segment. A file without one is a run
/// from before runs took numbers, recovered as those were.
///
/// The magic is the note's kind, as a WAL file's header carries one. A run
/// that began with everything before it behind a sync says so
/// (`RUN_NOTE_CHAINED`): nothing before its first record can be lost short
/// of the device losing what it was told to keep, so an open that finds
/// the history ending before such a run's start has found a record lost
/// and refuses, as it refuses a gap at a chained file of the log. A run
/// that began with something before it unsynced (`RUN_NOTE_MAGIC`) may
/// stand past a tail a crash took, and is removed with it, until a sync of
/// the run returns: that one covered everything before the run too, and the
/// run's word (`RUN_SYNCED_OFF`) and its markers (`DIRECT_MARK_NAMED`) name
/// it (`Db::run_left`).
pub(super) const RUN_NOTE_OFF: usize = 2048;
pub(super) const RUN_NOTE_MAGIC: u64 = 0x5355_5044_5255_4e31;
pub(super) const RUN_NOTE_CHAINED: u64 = 0x5355_5044_5255_4e32;
/// The two kinds again, of a run whose note carries a seed: a random word
/// drawn as the run begins, behind its start and under the note's CRC,
/// from which every one of the run's markers' CRCs starts
/// (`DIRECT_MARK_NAMED`). A value's writer does not know it, so the bytes
/// of a marker inside a value, whatever CRC they carry, are no marker of
/// the run's: the search past a walk's end (`RunWalk::named_from`) finds
/// only the run's own. Version 4's runs, and 5's in one file; a run whose
/// note is of the two kinds before is walked unseeded, as it was written.
pub(super) const RUN_NOTE_SEEDED: u64 = 0x5355_5044_5255_4e33;
pub(super) const RUN_NOTE_SEEDED_CHAINED: u64 = 0x5355_5044_5255_4e34;
/// Bytes of the head a note takes: a seeded run's note, magic, start, seed
/// and the CRC of the three; every other note's is the first 24 of them.
pub(super) const RUN_NOTE_BYTES: usize = 32;
/// Where a seeded run's note stands a second time, in a sector of the
/// superblock page of its own: a run whose note is lost has its markers
/// read by the copy's seed, so that a sync the markers name still says the
/// note was on the device (`Db::run_refusals`), and its start read by the
/// copy's.
pub(super) const RUN_NOTE_COPY: usize = 3072;
/// Where a run's file says a sync of it returned, in a sector of the
/// superblock page of its own between the note's two: a magic, the run's
/// start and the CRC of the two, written behind the first sync that covered
/// a commit of the run (`SegmentWriter::say_synced`). A marker names the
/// syncs before its own batch, so a run of one commit has none that names
/// its sync, and this is what says that its note, and everything before the
/// run, was on the device (`RunWalk::names_a_sync`). It reaches the device
/// with the next sync.
pub(super) const RUN_SYNCED_OFF: usize = 2560;
pub(super) const RUN_SYNCED_MAGIC: u64 = 0x5355_5044_5255_5359;

/// Where a merge's output says it is one: in the run note's place, under
/// a magic of its own, with the sequence the output covers, which its
/// name carries too. A merge's records are its inputs', so the sequence a
/// slot covers holds them where the slot names their inputs, and a merge
/// starts only over inputs a slot on the device names durable
/// (`Maint::inputs_named_durable`): no crash leaves an output past what
/// the slot the open takes covers. An open that finds one there has
/// fallen back past the slot that named it, and holds it by its last key
/// as it holds the merge outputs the slot covers, where a seal's is swept
/// as the crash window's (`Db::unnamed_refusals`). Written by the finish,
/// which writes the page whole; a merge's output is named only once it is
/// finished, so no file under the name lacks it.
pub(super) const MERGE_NOTE_MAGIC: u64 = 0x5355_5044_4d52_4731;
