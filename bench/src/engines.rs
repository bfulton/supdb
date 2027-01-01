//! Adapters for the comparison field.
//!
//! Every engine here is a native Rust binding, so a measurement crosses no
//! language boundary. The design document's cross-language harness quantified
//! its JNI bias at <=11% of the append gap and controlled for it with a pure
//! Java engine, which is good practice -- but the bias is now avoidable
//! rather than merely bounded.
//!
//! Fairness rules, applied to every engine equally:
//!
//!   * **Batch size is shared.** A transactional engine committing once per
//!     operation is not being compared, it is being handicapped -- the exact
//!     defect the design document confesses to in its own LMDB adapter.
//!   * **No allocation per value on the read path** where the API allows it.
//!     That handicap was worth 2.3x on LMDB when it was removed.
//!   * **Guarantees are matched, and a run refuses a group that is not.** Every
//!     arm reports what it promises from the options it was opened with
//!     (`Features`), and `check_matched` opens each arm of a group before a run
//!     and fails it if two differ on durability, isolation, checksums, reading
//!     their own writes, ordered scans or reopening, but for the gaps
//!     `ALLOWED_GAPS` names by arm and axis. `supdb` and `lmdb` sync each commit;
//!     `supdb-ingest` and `lmdb-nosync-writemap` do not. Checksums are matched
//!     downward, since LMDB has none to turn on. A batch is atomic in every arm
//!     but FASTER's and the one beside it (`supdb-heldpartinplace`), whose
//!     readers see each write as it is made.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The encrypted comparators, a build of their own (feature `enc`).
#[cfg(feature = "enc")]
#[path = "enc.rs"]
mod enc;

/// What an engine actually guarantees. Reported beside every number.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Features {
    pub durable_commit: bool,
    /// Whether a batch handed over is seen whole or not at all, by a read
    /// beside it and after a crash. Where it is not, each write is seen by
    /// itself as it is made, the one isolation FASTER has.
    pub transactions: bool,
    /// Whether a read checks what it fetches against a checksum the engine
    /// could have been opened to leave unchecked. Matched downward, since
    /// LMDB has none, so false for every arm of the rosters.
    /// What is checked elsewhere -- a log's CRC at a replay, a segment's
    /// row at an open, a cipher's tag at a decryption -- is not this axis;
    /// `bench/ARMS.md` lists it per engine (*What each engine verifies*).
    pub checksums: bool,
    pub reopen_for_write: bool,
    pub read_your_writes: bool,
    pub ordered_scan: bool,
    /// Whether every byte the engine writes to its files goes through the
    /// process's write calls, which `/proc/self/io` counts (`wchar`), and
    /// not through a mapping or asynchronous I/O, which it does not: where
    /// it does, the load's device bytes are split into the bytes handed the
    /// kernel and the filesystem's (`run::LoadBytes`); where not, they are
    /// judged whole. Not a matching axis: it is how the engine writes, and
    /// nothing a user is promised.
    pub write_calls: bool,
}

impl Features {
    /// Axes where two engines promise different things and could have been
    /// made to promise the same, restricted to those that bear on this metric.
    ///
    /// A non-empty answer means the pair is not comparable on that metric --
    /// not that the number is noisy, that it is not an ordering. Durability
    /// is an axis like the others: a guarantee group is defined by it, and
    /// for as long as this skipped it on the buffered group -- on the
    /// reasoning that a read does not care when a commit lands, which is
    /// true of a read and not of the group -- `supdb-ingest` sat in that
    /// group committing durably on every batch and the check reported the
    /// group matched.
    pub fn unmatched(&self, other: &Features) -> Vec<&'static str> {
        let mut v = Vec::new();
        if self.durable_commit != other.durable_commit {
            v.push("durable_commit");
        }
        if self.transactions != other.transactions {
            v.push("transactions");
        }
        if self.checksums != other.checksums {
            v.push("checksums");
        }
        if self.read_your_writes != other.read_your_writes {
            v.push("read_your_writes");
        }
        if self.ordered_scan != other.ordered_scan {
            v.push("ordered_scan");
        }
        if self.reopen_for_write != other.reopen_for_write {
            v.push("reopen_for_write");
        }
        v
    }

    /// Whether the engine has the feature `unmatched` names `axis`: what
    /// `check_matched` asks to learn which of two arms that differ on an
    /// axis is the one without it (`ALLOWED_GAPS`).
    fn has(&self, axis: &str) -> bool {
        match axis {
            "durable_commit" => self.durable_commit,
            "transactions" => self.transactions,
            "checksums" => self.checksums,
            "read_your_writes" => self.read_your_writes,
            "ordered_scan" => self.ordered_scan,
            "reopen_for_write" => self.reopen_for_write,
            other => unreachable!("`unmatched` names no axis {other:?}"),
        }
    }
}

pub type Res<T> = Result<T, String>;

/// A batch assembled without an allocation per record: keys and values
/// copied once into two arenas that are reused across batches, and the
/// borrowed pairs built at the flush. What it replaces -- a `Vec` of owned
/// pairs -- allocated and freed two vectors per record, and cachegrind put
/// that at 640 instructions a record, a term every engine paid identically
/// and that therefore sat inside every load ratio the suite reported.
pub struct Batch {
    keys: Vec<u8>,
    vals: Vec<u8>,
    ends: Vec<(u32, u32)>,
}

impl Batch {
    pub fn with_capacity(records: usize, value_size: usize) -> Batch {
        Batch {
            keys: Vec::with_capacity(records * 16),
            vals: Vec::with_capacity(records * value_size),
            ends: Vec::with_capacity(records),
        }
    }

    pub fn push(&mut self, key: &[u8], value: &[u8]) {
        self.put(key, value);
    }

    /// `push` of a key of a pass's width: each width's copy of the key is
    /// of a length the compiler knows, as it was while the suite's keys
    /// had one width. Out of line, as the one-width `push` was, so the
    /// passes take the instructions they took then.
    #[inline(never)]
    pub fn push_key<const N: usize>(&mut self, key: &[u8; N], value: &[u8]) {
        self.put(key, value);
    }

    /// `push` with the value's last byte made `mark`: the workload of
    /// keys of several values marks each value with its round, so that no
    /// key is given two equal values (`multi::append`). An empty value has
    /// no byte to mark.
    pub fn push_marked(&mut self, key: &[u8], value: &[u8], mark: u8) {
        self.put(key, value);
        if !value.is_empty() {
            if let Some(b) = self.vals.last_mut() {
                *b = mark;
            }
        }
    }

    #[inline(always)]
    fn put(&mut self, key: &[u8], value: &[u8]) {
        self.keys.extend_from_slice(key);
        self.vals.extend_from_slice(value);
        self.ends
            .push((self.keys.len() as u32, self.vals.len() as u32));
    }

    pub fn len(&self) -> usize {
        self.ends.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ends.is_empty()
    }

    /// Hand the batch to the engine and empty it, keeping the arenas. A
    /// no-op when empty. One vector of slice pairs per flush -- one
    /// allocation per batch, against two per record before.
    pub fn flush(&mut self, e: &mut dyn Engine) -> Res<()> {
        if self.ends.is_empty() {
            return Ok(());
        }
        let mut pairs: Vec<(&[u8], &[u8])> = Vec::with_capacity(self.ends.len());
        let (mut ks, mut vs) = (0usize, 0usize);
        for &(ke, ve) in &self.ends {
            pairs.push((&self.keys[ks..ke as usize], &self.vals[vs..ve as usize]));
            ks = ke as usize;
            vs = ve as usize;
        }
        e.write_batch(&pairs)?;
        self.keys.clear();
        self.vals.clear();
        self.ends.clear();
        Ok(())
    }

    /// As `flush`, through `Engine::stage_batch`: the batch handed to the
    /// engine and never committed.
    pub fn stage(&mut self, e: &mut dyn Engine) -> Res<()> {
        if self.ends.is_empty() {
            return Ok(());
        }
        let mut pairs: Vec<(&[u8], &[u8])> = Vec::with_capacity(self.ends.len());
        let (mut ks, mut vs) = (0usize, 0usize);
        for &(ke, ve) in &self.ends {
            pairs.push((&self.keys[ks..ke as usize], &self.vals[vs..ve as usize]));
            ks = ke as usize;
            vs = ve as usize;
        }
        e.stage_batch(&pairs)?;
        self.keys.clear();
        self.vals.clear();
        self.ends.clear();
        Ok(())
    }

    /// As `flush_updates`, through a thread's writer
    /// (`ThreadWriter::update_batch`).
    pub fn flush_updates_to(&mut self, w: &mut dyn ThreadWriter) -> Res<()> {
        if self.ends.is_empty() {
            return Ok(());
        }
        let mut pairs: Vec<(&[u8], &[u8])> = Vec::with_capacity(self.ends.len());
        let (mut ks, mut vs) = (0usize, 0usize);
        for &(ke, ve) in &self.ends {
            pairs.push((&self.keys[ks..ke as usize], &self.vals[vs..ve as usize]));
            ks = ke as usize;
            vs = ve as usize;
        }
        w.update_batch(&pairs)?;
        self.keys.clear();
        self.vals.clear();
        self.ends.clear();
        Ok(())
    }

    /// As `flush`, through `Engine::update_batch`: the keys may exist and
    /// the values replace.
    pub fn flush_updates(&mut self, e: &mut dyn Engine) -> Res<()> {
        if self.ends.is_empty() {
            return Ok(());
        }
        let mut pairs: Vec<(&[u8], &[u8])> = Vec::with_capacity(self.ends.len());
        let (mut ks, mut vs) = (0usize, 0usize);
        for &(ke, ve) in &self.ends {
            pairs.push((&self.keys[ks..ke as usize], &self.vals[vs..ve as usize]));
            ks = ke as usize;
            vs = ve as usize;
        }
        e.update_batch(&pairs)?;
        self.keys.clear();
        self.vals.clear();
        self.ends.clear();
        Ok(())
    }
}

/// What `Engine::zpages_state` answers: the second form as the engine holds
/// it at the moment of asking.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ZState {
    /// The form is forced on (`supdb::ZPages::Always`), as the engine's own
    /// options say and not as the arm's name does.
    pub forced: bool,
    /// The form is the controller's to choose (`supdb::ZPages::Auto`): what
    /// it reads through is its decision, and the rows carry it.
    pub auto: bool,
    /// Point reads of a partition answered from a form file, over the
    /// store's life.
    pub reads: u64,
    /// Reads and counts of a partition that went to the raw form instead,
    /// over the store's life: the partition had no form file in service, or a
    /// check of the form file failed on the read.
    pub raw: u64,
    /// The live partitions, those with a form file, and those with none for
    /// being under the floor.
    pub partitions: u64,
    pub form_files: u64,
    pub small: u64,
    /// Form files out of service: a check failed on one of their pages, and
    /// the partition is read raw from then on.
    pub damaged: u64,
    /// What the store's directory holds of the form: files named for a
    /// form file, and other files in the form's prefix (a build's temp name,
    /// or any name the engine's sweep would take). A forced store settled has
    /// one file for each form file and no other: a file nothing claims is disk
    /// the row's `bytes_on_disk_per_byte` counts.
    pub files: u64,
    pub stray: u64,
    /// Every build asks for the stride form (`supdb::ZStride::Forced`), as
    /// the engine's own options say, and the live partitions whose form
    /// file is a stride file: a stride arm whose store holds none has
    /// measured the block form under the stride form's name.
    pub stride: bool,
    pub stride_files: u64,
}

pub trait Engine {
    fn name(&self) -> &'static str;
    fn features(&self) -> Features;
    /// Write a batch and make it visible to this engine's own read path.
    ///
    /// Borrowed, not owned: the first form took `&[(Vec<u8>, Vec<u8>)]`,
    /// and measured, the two allocations, two copies and two frees that
    /// cost per record to be 640 instructions -- as much as the next
    /// engine's whole commit path -- paid alike by every adapter and so
    /// folded into every load ratio the suite reports. `Batch` builds one
    /// without allocating per record.
    fn write_batch(&mut self, items: &[(&[u8], &[u8])]) -> Res<()>;
    /// Write a batch whose keys may already exist, with the value replacing
    /// what was there: YCSB's update. The same as `write_batch` for every
    /// single-value engine, and for `Store`, whose `put` replaces; the next
    /// engine's `write_batch` appends, which is its load verb, and an update
    /// through it accumulated values on hot keys until reads walked them.
    fn update_batch(&mut self, items: &[(&[u8], &[u8])]) -> Res<()> {
        self.write_batch(items)
    }
    /// Stage a batch and do not commit it: the uncommitted tail the
    /// recovery workload's crash finds (`run::crash_load_child`). Nothing,
    /// for an engine whose uncommitted batch never leaves the caller's
    /// memory -- LMDB's write transaction and RocksDB's write batch hold
    /// theirs until the commit -- and for supdb the appends with no commit
    /// behind them.
    fn stage_batch(&mut self, _items: &[(&[u8], &[u8])]) -> Res<()> {
        Ok(())
    }
    /// Bytes returned for the key; 0 for a miss.
    fn get(&mut self, key: &[u8]) -> Res<usize>;
    /// Whether the store holds `value` under `key`, byte for byte: a `get`,
    /// and the copy it left in the thread's buffer (`consume`). For the
    /// checks made outside the clock. An engine that copies its values
    /// somewhere else answers for itself.
    fn holds(&mut self, key: &[u8], value: &[u8]) -> Res<bool> {
        Ok(self.get(key)? == value.len() && sink_holds(value))
    }
    /// Bytes visited scanning `n` entries from `from`.
    fn range(&mut self, from: &[u8], n: usize) -> Res<usize>;
    /// Make everything written durable and readable.
    fn sync(&mut self) -> Res<()>;
    /// Join whatever the engine still does in the background after a
    /// `sync` -- supdb's merges of the pieces a drain left, which the
    /// flush hands to a thread and the writer publishes at its next
    /// commit -- so a pass that wants a store in a known shape has one.
    /// Outside every timed window. Nothing, for an engine whose `sync`
    /// leaves nothing in flight.
    fn settle(&mut self) -> Res<()> {
        Ok(())
    }
    /// Wait, once settled, until the engine starts nothing more of its own:
    /// for supdb the form files its controller has begun or goes on to
    /// begin, which `settle` leaves to it. Answers the last part of the
    /// wait, in which nothing was going: what it took to know. Refused where
    /// a job neither ends nor is followed by another. Nothing, for an engine
    /// whose `settle` leaves nothing to come.
    fn rest(&mut self) -> Res<Duration> {
        Ok(Duration::ZERO)
    }
    /// A probe's step and never the suite's (`SUPDB_MIX_FOLD`): what the
    /// writes since the load left over the store folded into it -- for
    /// supdb the memtable sealed, the merges joined and the compact form
    /// covering the partitions they rewrote again -- so that a mix after it
    /// reads the same data with nothing overlaid. Outside every timed
    /// window. Nothing, for an engine that applies its writes in place.
    fn fold(&mut self) -> Res<()> {
        Ok(())
    }
    fn size_bytes(&self) -> u64;
    /// The snapshot cell's settled store (`run::snapshot_hold`): whatever
    /// the engine does in the background with the writes since the last
    /// sync, done -- supdb's memtable sealed and its merges joined,
    /// RocksDB's memtable flushed and its levels compacted -- so that what
    /// a snapshot kept is read beside a store that kept nothing it did not
    /// have to. After a `sync`, outside every timed window. Nothing, for an
    /// engine that applies its writes in place.
    fn compact(&mut self) -> Res<()> {
        Ok(())
    }
    /// The bytes of the store's files that its next commit may write again,
    /// which `size_bytes` counts: LMDB's free pages that no reader holds.
    /// None, for an engine that gives a file back whole.
    fn reusable_bytes(&self) -> Res<u64> {
        Ok(0)
    }
    /// A snapshot of the store as it stands, held on a thread of its own
    /// until the hold is dropped: supdb's `Reader::snapshot`, LMDB's read
    /// transaction, RocksDB's `GetSnapshot`. What it keeps beside a rewrite
    /// of the store is the `snapshot-hold` cell (`run::snapshot_hold`).
    /// None for an engine with no snapshot to hold, which has no cell.
    fn hold_snapshot(&mut self) -> Res<Option<SnapshotHold>> {
        Ok(None)
    }
    /// A reader for a thread of its own, made here on the thread that
    /// owns the engine and opened on the thread that reads through it.
    /// Two steps because the engines differ in which one binds to a
    /// thread: supdb's `Db::reader` claims a slot in the reader table
    /// here and hands back a `Send` handle; RocksDB's handle is shared,
    /// so the opener carries a reference to it; LMDB's read transaction
    /// is bound to the thread that begins it -- heed's `RoTxn` is not
    /// `Send` without the crate feature that opens the environment with
    /// `MDB_NOTLS` -- so the opener carries the environment and begins
    /// the transaction on the thread. The runner times the reads, never
    /// the opening.
    fn thread_reader(&self) -> Res<ReaderOpener>;

    /// `n` handles that read and write the store from a thread each, at
    /// once: made here, opened on their threads, as `thread_reader`'s
    /// are. Each engine takes writes from several threads the way a user
    /// of it would. FASTER's store is written by every thread through a
    /// session of its own, which is what it is built for. RocksDB's
    /// handle is shared and groups the threads' batches itself. LMDB's
    /// environment is shared and a write transaction is one thread's at a
    /// time, the others waiting on its writer lock. supdb is
    /// single-writer (`Db`'s writes take `&mut`), so its threads read
    /// through a `Reader` each and take turns at the one writer behind a
    /// mutex, a batch a turn. `&mut self`, since the handles together are
    /// the engine's writer while they live.
    fn thread_writers(&mut self, _n: usize) -> Res<Vec<WriterOpener<'_>>> {
        Err(format!("{} takes no writes from threads here", self.name()))
    }

    /// What the engine did to get here, rather than how fast: the counts
    /// a mechanism is made of. Throughput over a whole pass is the noisy
    /// quantity -- a run of it cannot tell a 15% option apart from the
    /// machine -- and a count is exact, so `bench ab` reports these
    /// beside the timings and they are what a mechanism is judged on.
    /// Empty for an engine with nothing to say, which is every
    /// comparator: this is supdb's own instrumentation, not a fairness
    /// axis, and nothing compares an engine to another through it.
    fn counters(&self) -> Vec<(&'static str, f64)> {
        Vec::new()
    }

    /// The ordered load begins (`true`) or has ended (`false`): its keys
    /// come in increasing order, each above every key the store holds.
    /// LMDB is told so as a user who knows it would tell it, by
    /// `MDB_APPEND`, which writes each key at the end of the tree with no
    /// search and leaves its pages full; nothing for an engine with no
    /// such verb.
    fn ordered_load(&mut self, _on: bool) -> Res<()> {
        Ok(())
    }

    /// Turn a fresh store to the engine's own form for keys of several
    /// values, where it has one, before anything is written: LMDB's
    /// `MDB_DUPSORT`, a key's values its sorted duplicates, and RocksDB's
    /// prefix seek, which the store was opened for (`Sizing::prefix`). True
    /// where the store is in that form now and `read_all` reads it;
    /// `multimap_rounds` says whether its keys still carry the round.
    /// False too where the form cannot hold a value of `longest` bytes.
    fn multimap(&mut self, _longest: usize) -> Res<bool> {
        Ok(false)
    }

    /// Whether a store in its multimap form (`multimap`) is given each
    /// value under its key and round, as RocksDB's prefix seek is, rather
    /// than under its key alone, as LMDB's duplicates are.
    fn multimap_rounds(&self) -> bool {
        false
    }

    /// Every value of a key of several values in a store in its multimap
    /// form (`multimap`), their bytes summed as `get`'s are: under `key`
    /// alone, or every key of which `key` is the prefix.
    fn read_all(&mut self, _key: &[u8]) -> Res<usize> {
        Err("no multimap form".to_string())
    }

    /// Whether `write_batch` appends a value to its key rather than
    /// replacing what the key holds, so a key read back hands back every
    /// value it was given: supdb's, the store of several values a key
    /// (`multi`). False for an engine of one value a key.
    fn appends(&self) -> bool {
        false
    }

    /// The count that says the ordered load took the engine's append verb:
    /// the records the engine answered an append of with success, for an
    /// engine that has one (LMDB, whose `MDB_APPEND` refuses a key that is
    /// not above its tree's last).
    fn appended(&self) -> Option<u64> {
        None
    }

    /// The levels of a log-structured tree that hold a file, and the files
    /// below level 0, for an engine that has them (RocksDB): a store with
    /// any of the second has compacted, since only a compaction writes
    /// below level 0.
    fn sst_levels(&self) -> Option<(u64, u64)> {
        None
    }

    /// The capacity of the engine's own block cache, for an engine that
    /// sizes one up front (RocksDB, `rocks_block_cache`): the count that
    /// says it was sized from the bound.
    fn block_cache_bytes(&self) -> Option<u64> {
        None
    }

    /// The microseconds the engine has held writes back since its store
    /// opened, for an engine that throttles its writers (RocksDB's write
    /// stalls): read around a load, the count that says no timed write
    /// waited on the engine's own flushes and compactions.
    fn write_stall_us(&self) -> Option<u64> {
        None
    }

    /// The write buffer the engine's store was opened under, as the engine
    /// records it (RocksDB's newest `OPTIONS` file): the count that says
    /// the buffer was sized as the pass asked.
    fn write_buffer_bytes(&self) -> Option<u64> {
        None
    }

    /// The engine's own work still running in the background, by name, read
    /// where a load's `sync` has returned and outside its clock: what the
    /// load's cell ends before and did not pay. supdb's seal and merge in
    /// flight (`Db::in_flight`), RocksDB's compactions and flushes running
    /// and the compaction bytes it estimates pending; nothing for LMDB,
    /// whose commit does all its work, nor for FASTER, whose adapter
    /// starts no work its writes do not finish.
    fn background(&self) -> Vec<(&'static str, u64)> {
        Vec::new()
    }

    /// The engine's writes held back since its store opened, by the
    /// condition that held them (RocksDB's `cf-write-stall-stats`: its
    /// memtable limit, level 0's file count, the compaction bytes pending,
    /// each as delays and as stops). Read at a load's end beside the time
    /// they cost (`write_stall_us`), so a stalled rep names its cause.
    fn stall_counts(&self) -> Vec<(&'static str, u64)> {
        Vec::new()
    }

    /// The engine's own rewrites of its store so far, a count that only
    /// grows: supdb's seals joined and partition merges landed
    /// (`Db::seal_waits`), RocksDB's flushes and compactions (the `Sum`
    /// row's `Comp(cnt)` of its compaction stats, where a flush is a job
    /// of level 0's). Read around the rewrite's window (`beside`), so a
    /// tail of it says whether the store rewrote itself under it. None for
    /// an engine with no rewrite of its own (LMDB, FASTER).
    fn rewrites(&self) -> Option<u64> {
        None
    }

    /// What the engine has done on its own since its store opened, by name,
    /// each a count that only grows: what a line of `line` is marked with
    /// where one moved. supdb's seals joined, partition merges landed, the
    /// microseconds its writer waited and its controller's switches of
    /// layout (`Db::seal_waits`, `Db::upkeep_counts`, `Db::zpage_counts`);
    /// RocksDB's flushes,
    /// compactions and stalled microseconds (its `cfstats` and `dbstats`).
    /// Read once a second beside a timed pass, so it takes nothing from the
    /// writer. Empty for an engine that starts no work of its own (LMDB,
    /// FASTER).
    fn marks(&self) -> Vec<(&'static str, u64)> {
        Vec::new()
    }

    /// What stands over the store now, by name, each a level and not a
    /// count: the data not yet folded into the store's settled shape, and
    /// for supdb the layout its partitions are read in. Read where `marks`
    /// is, and again once the engine has settled.
    fn standing(&self) -> Vec<(&'static str, u64)> {
        Vec::new()
    }

    /// Delete a batch of keys and commit it under the arm's guarantee: the
    /// shrink of the moving workload (`moves`), which an engine that does
    /// not answer cannot run.
    fn delete_batch(&mut self, _keys: &[&[u8]]) -> Res<()> {
        Err(format!("{} deletes nothing here", self.name()))
    }

    /// The entries the engine holds in its in-memory write buffers rather
    /// than in its table files (RocksDB's active and immutable memtables):
    /// read after the load, the count that says the reads after it are
    /// answered by the tables.
    fn memtable_entries(&self) -> Option<u64> {
        None
    }

    /// PROBE: writes lent to the engine's upkeep thread and not yet filed,
    /// by its last report, read without taking anything back from it.
    fn trail(&self) -> Option<u64> {
        None
    }

    /// What the engine holds in memory, by owner and by capacity: the
    /// bytes behind each structure that a bound on the process is spent
    /// in, which `counters` cannot say since it counts what the structures
    /// hold and not what they cost (`Reader::memory_census`). A name
    /// ending `_n` is a count and the rest are bytes. Walks every block
    /// the store has formed, so it is read at the lag sweep's points under
    /// `SUPDB_LAG_COUNTERS` and nowhere else. Empty for an engine with
    /// nothing to say.
    fn memory_census(&self) -> Vec<(String, u64)> {
        Vec::new()
    }

    /// The block cache by partition (`Db::forms_by_partition`), a probe
    /// read under `SUPDB_LAG_FORMS` at the lag sweep's points; empty for an
    /// engine with nothing to say.
    fn forms_by_partition(&self) -> Vec<String> {
        Vec::new()
    }

    /// The writer's tables dropped whole by the site that asked, and the
    /// rebase's refusals by check (`Stats::forms_drops`), one line, for
    /// the same probe; empty for an engine with nothing to say.
    fn forms_drop_reasons(&self) -> String {
        String::new()
    }

    /// Each form file's keys, megabytes and decodes, by partition in key
    /// order (`Db::zpage_heat`): where a mix's decodes land, printed after
    /// each mix under `SUPDB_MIX_HEAT`. Empty for an engine with no form.
    fn zpage_heat(&self) -> String {
        String::new()
    }

    /// The second form as the engine holds it, or `None` for an engine
    /// that has none. A pass asks between its timed phases whether a forced
    /// arm is what it says it is, and `counters` is not for that: it takes
    /// the writer's upkeep home, which would change the phase after it for
    /// every arm. This reads the reader table's slots and the live
    /// segments and takes nothing.
    fn zpages_state(&self) -> Option<ZState> {
        None
    }
    /// What the open that made this engine replayed, its seal threshold
    /// beside it (`Replayed`), or `None` for an engine that does not say:
    /// the recovery workloads' price of a log and a live table that follow
    /// the store's size (`run::recover_store`).
    fn replayed(&self) -> Option<Replayed> {
        None
    }
}

/// What a supdb open replayed (`supdb::Stats::open_replayed_log_bytes`): the log's bytes
/// it walked, the live table's bytes it rebuilt, and the seal threshold the
/// reopened store holds its live table to (`supdb::Reader::seal_threshold`).
#[derive(Clone, Copy, Debug)]
pub struct Replayed {
    pub log_bytes: u64,
    pub table_bytes: u64,
    pub seal_threshold: u64,
}

/// What a reader thread reads through: the two reads of `Engine`, over a
/// handle the thread opened for itself and drops when it is done. Not
/// `Send`, because it never leaves that thread, which is what lets an
/// LMDB transaction sit in one.
pub trait ThreadReader {
    /// Bytes returned for the key; 0 for a miss.
    fn get(&mut self, key: &[u8]) -> Res<usize>;
    /// Bytes visited scanning `n` entries from `from`.
    fn range(&mut self, from: &[u8], n: usize) -> Res<usize>;
    /// Read what was committed since this handle began reading: nothing
    /// for an engine whose every read takes the state standing at it
    /// (supdb's `Reader`, RocksDB, FASTER), and for LMDB a new read
    /// transaction in place of the one held, which pins the version it
    /// began at and every page a writer frees after it. The reads beside
    /// a writer ask it after each commit (`run::beside_rewrite`), so every
    /// engine's reads see the last commit and no reader holds a writer's
    /// pages back.
    fn fresh(&mut self) -> Res<()> {
        Ok(())
    }
}

/// A snapshot held on a thread of its own (`Engine::hold_snapshot`): the
/// thread takes it, says so, and holds it until the hold is dropped, which
/// joins the thread. A thread, since LMDB's read transaction is bound to
/// the thread that begins it and the arm's own thread holds one of its own,
/// and a borrow of RocksDB's handle cannot outlive the call that took it.
pub struct SnapshotHold {
    stop: Option<std::sync::mpsc::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl SnapshotHold {
    /// `hold` run on a thread of the hold's: it takes its snapshot and
    /// calls `Holding::until_dropped` with the snapshot alive, which says
    /// it was taken and returns once the hold is dropped. The hold is
    /// returned here once the snapshot has been taken.
    pub fn on_thread<F>(hold: F) -> Res<SnapshotHold>
    where
        F: FnOnce(Holding) -> Res<()> + Send + 'static,
    {
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        let (taken, took) = std::sync::mpsc::channel::<Res<()>>();
        let thread = std::thread::Builder::new()
            .name("bench-snapshot".into())
            .spawn(move || {
                let said = taken.clone();
                if let Err(e) = hold(Holding { taken, stopped }) {
                    let _ = said.send(Err(e));
                }
            })
            .map_err(|e| e.to_string())?;
        let hold = SnapshotHold {
            stop: Some(stop),
            thread: Some(thread),
        };
        match took.recv() {
            Ok(Ok(())) => Ok(hold),
            Ok(Err(e)) => Err(e),
            Err(_) => Err("the snapshot's thread ended before it took one".into()),
        }
    }
}

/// The hold's side of a `SnapshotHold`, handed to the thread that holds.
pub struct Holding {
    taken: std::sync::mpsc::Sender<Res<()>>,
    stopped: std::sync::mpsc::Receiver<()>,
}

impl Holding {
    /// The snapshot is taken: said, and held until the hold is dropped.
    pub fn until_dropped(self) {
        let _ = self.taken.send(Ok(()));
        let _ = self.stopped.recv();
    }
}

impl Drop for SnapshotHold {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Becomes a `ThreadReader` on the thread that calls it; see
/// `Engine::thread_reader`.
pub type ReaderOpener = Box<dyn FnOnce() -> Res<Box<dyn ThreadReader>> + Send>;

/// What a thread of the threaded mixes reads and writes through
/// (`run::threaded_mix`): point reads, and updates to keys that exist,
/// from several threads at once over one store. Not `Send`, as a
/// `ThreadReader` is not.
pub trait ThreadWriter {
    /// Bytes returned for the key; 0 for a miss.
    fn get(&mut self, key: &[u8]) -> Res<usize>;
    /// A batch of updates to keys that exist, committed as the engine
    /// commits a batch: `Engine::update_batch`, from this thread.
    fn update_batch(&mut self, items: &[(&[u8], &[u8])]) -> Res<()>;
    /// Read the key's value and replace it, as one operation of the
    /// engine's own where it has one, returning the bytes read: FASTER's
    /// `Rmw`, the operation its own benchmark runs. `None` for an engine
    /// whose read-modify-write is a read and then a write, which the mix
    /// then makes of `get` and `update_batch` as YCSB's F does.
    fn rmw(&mut self, _key: &[u8], _value: &[u8]) -> Option<Res<usize>> {
        None
    }
    /// The end of this thread's share, inside the clock: what the handle
    /// holds back committed now (`SupdbWriter::rmw`'s staged puts).
    /// Nothing for an engine that holds nothing back.
    fn finish(&mut self) -> Res<()> {
        Ok(())
    }
    /// What this handle counted of its own operations, read on its thread
    /// once its share is done and outside the clock: the threaded mixes'
    /// `threadcounters` line (`SUPDB_THREADED_COUNTERS`). Nothing for an
    /// engine that counts nothing a thread.
    fn counters(&self) -> Vec<(&'static str, u64)> {
        Vec::new()
    }
}

/// Becomes a `ThreadWriter` on the thread that calls it; see
/// `Engine::thread_writers`. It borrows the engine, which the threads
/// write through for as long as their handles live.
pub type WriterOpener<'a> = Box<dyn FnOnce() -> Res<Box<dyn ThreadWriter + 'a>> + Send + 'a>;

/// The bytes a file holds of what was written to it: the lesser of the
/// blocks the filesystem has given it and its length to the end of a page.
/// Its length alone runs past them where a store reserves a map it has not
/// filled, as LMDB's writable one, and its blocks alone where a store
/// allocates ahead of its writes, as RocksDB does for its log and its
/// manifest and gives back when it closes the file. Neither is a price of
/// what the store holds, so neither is counted, for any engine.
fn held_bytes(m: &std::fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    (m.blocks() * 512).min(m.len().next_multiple_of(4096))
}

/// Every file under `p` at any depth, each by `held_bytes`.
pub(crate) fn dir_size(p: &Path) -> u64 {
    let mut seen = std::collections::HashSet::new();
    dir_size_into(p, &mut seen)
}

/// `dir_size` over one tree, each inode counted once however many names
/// it has: a direct run's segment is linked under its piece's name while
/// its temp name stays for recovery, and summing by name read the store
/// at twice its size for as long as both names stood.
fn dir_size_into(p: &Path, seen: &mut std::collections::HashSet<(u64, u64)>) -> u64 {
    use std::os::unix::fs::MetadataExt;
    let mut total = 0;
    if let Ok(rd) = std::fs::read_dir(p) {
        for e in rd.flatten() {
            let Ok(m) = e.metadata() else { continue };
            if m.is_dir() {
                total += dir_size_into(&e.path(), seen);
            } else if seen.insert((m.dev(), m.ino())) {
                total += held_bytes(&m);
            }
        }
    } else if let Ok(m) = std::fs::metadata(p) {
        total = held_bytes(&m);
    }
    total
}

// ------------------------------------------------------------------- next --

/// Supdb (`supdb::Db`): a WAL-only commit with sealed segments in
/// today's store format. Durable in the durable arms -- a commit is a WAL
/// append plus one fdatasync, which is LMDB's own boundary -- and buffered
/// in `supdb-ingest`, frames written per commit and fsynced at `sync`, the
/// boundary `lmdb-nosync` and `rocksdb-nosync` commit on. Scans pay the unrouted fan
/// (every segment contributes candidates) until range-partitioned compaction
/// lands; that cost is the arm's to show, not to hide.
pub struct Supdb {
    /// `supdb-heldhandle`'s handle, claimed at its first update; ahead of
    /// the store, so that it goes first.
    own: Option<supdb::Reader>,
    /// The writes since the arm's last commit, where a commit is upkeep alone
    /// (`supdb-heldpartinplace`).
    uncommitted: usize,
    db: Option<supdb::Db>,
    path: PathBuf,
    /// The store's directory is under a key (`Policy::dir_key`).
    dirkey: bool,
    /// The store is under a cipher of the caller's (`Policy::cipher`).
    cipher: bool,
    /// `Policy::cipher_auto`: what the arm pins, which names it.
    cipher_auto: Option<bool>,
    /// `Policy::cipher_cache`.
    cipher_cache: u64,
    /// `Policy::cipher_log`.
    cipher_log: bool,
    /// `Policy::cipher_land_model`.
    cipher_land_model: bool,
    /// `Policy::cipher_merge_apart`.
    cipher_merge_apart: bool,
    /// `Policy::cipher_merge_stream`.
    cipher_merge_stream: bool,
    /// False for the ingest-first arm: a flush stops partitioning what it
    /// sealed and leaves that to the background -- promotion at once, a
    /// merge for the rest (`Options::flush_schedules`). Both arms exist so
    /// the trade is measured in ONE interleaved run rather than compared
    /// across two, which is the whole reason this suite interleaves.
    partition: bool,
    /// Whether `sync` drains -- seals the last memtable and partitions what
    /// it sealed inside the load window -- or only makes the WAL durable and
    /// leaves the tail in memory, as RocksDB's `sync` does. Measured, the
    /// drain was 11% of the load window and the whole of the seal phase, so
    /// both shapes are arms.
    drain: bool,
    /// The block cache: scans over unsealed keys walk cached copies of the
    /// partition blocks they cross instead of merging every source, and a
    /// write is settled into the block it lands in. On in the default arm
    /// because the option is on by default; the arm that turns it off
    /// runs interleaved with it, which is the only way to price it, and
    /// with LMDB, whose in-place tree is what the cache is measured
    /// against on the scan mixes. Off under the held log with no frames,
    /// `supdb-heldnfnocache`: what the upkeep's filing costs the write
    /// mixes beside FASTER, which keeps nothing for a scan; and the same
    /// arm with its upkeep thread backed off as before
    /// `Options::upkeep_alert` (`supdb-heldnoalert`) or with no thread
    /// (`Upkeep::Inline`, `supdb-heldinline`), which say whether the
    /// writer pays for the filing's work or for working beside it.
    block_cache: bool,
    /// A read advice pinned against the engine's own default, or `None` to
    /// take whatever the default is.
    ///
    /// `None` for the canonical arm, deliberately: the numbers this project
    /// quotes should describe what a user gets, so the arm follows the
    /// default rather than pinning a setting beside it. The contrast arm
    /// pins the kernel's plain readahead, and the two run interleaved --
    /// which is the only way to price this, since the three unchanged
    /// comparators in this suite once moved +20% to +43% between
    /// consecutive runs.
    advice: Option<supdb::ReadAdvice>,
    /// The block cache's budget in bytes, 0 for the engine's own, which it
    /// takes from the memory the process may use (`ARMS.md`, *Supdb's
    /// durable arms*). `supdb-cache256` holds it at 256 MB, what a
    /// deployment with other uses for its memory would give it, and
    /// `rocksdb-tuned-cache256` is RocksDB on the same.
    budget: usize,
    /// Whether a commit reaches the device before it returns: the axis the
    /// arm's guarantee row is about, set here rather than inherited. Every
    /// supdb arm took the engine's durable default for as long as none set
    /// it, `supdb-ingest` included, which sat in the buffered row.
    durable: bool,
    /// Whether the sorted unsealed keys are the state's, built once and
    /// carried forward, or each handle's own sorted afresh; `supdb-nosnap`.
    snap: bool,
    /// Whether a commit's maintenance stops after settling; `supdb-settle`.
    settle: bool,
    /// Whether the forms wait for a caller's handle; `supdb-lazyforms`.
    lazyforms: bool,
    /// The writer's scan snapshot carried across a publish rather than
    /// dropped. `supdb-snapcarry`.
    snapcarry: bool,
    /// Every record written with its extent, as before the compact
    /// record. `supdb-fullrec`.
    fullrec: bool,
    /// Who keeps the writer's upkeep, where not the engine's own choice:
    /// the writer itself, as before the thread. `supdb-inline`.
    upkeep: Option<supdb::Upkeep>,
    /// Under the held log, a burst's batches filed by their commits as
    /// under any other policy, where the engine lends them
    /// (`Options::held_bursts_lend` off). `supdb-heldfiles`.
    heldfiles: bool,
    /// Under the held log, a run of ordered ingest writing each commit to
    /// its file as it returns, where the engine keeps them for a whole
    /// write piece (`Options::held_runs_whole` off). `supdb-heldrunout`.
    heldrunout: bool,
    /// The store's open fixes the process's mmap threshold at 128 KB
    /// (`Options::malloc_mmap_threshold`, refuted), so every buffer of
    /// that size or more is mapped and unmapped at its free.
    /// `supdb-ingestmmapthr`, and `supdb-mmapthr` durable.
    mmapthr: bool,
    /// The forms never fitted for want of memory, only by `forms_to_fit` or
    /// a bound budget, where the default fits them while the store is short
    /// (`Options::forms_fit_when_short` off). `supdb-nofitshort`, and
    /// `supdb-nozpagesnofitshort` beside `supdb-nozpages`, durable.
    nofitshort: bool,
    /// The seal and merge threads at the block layer's lowest best-effort
    /// level (`Options::background_io` Low), so that a scheduler that
    /// weighs levels serves the readers' faults before the merges' reads
    /// and writes; under mq-deadline, which queues by class alone, the
    /// default's shape. `supdb-bglow`, durable.
    bglow: bool,
    /// The settle's patch loop asking for the next block form's buffers
    /// alone, its header read cold (`Options::settle_form_ahead` zero):
    /// `supdb-settleformnear`.
    settleformnear: bool,
    /// The settle's raw resolves each a gallop over the heads from the
    /// rank the key before reached, no stride planned ahead
    /// (`Options::settle_seek_ahead` zero): `supdb-settlegallop`.
    settlegallop: bool,
    /// The settle's patch loop asking for every form whole, a copy patched
    /// by its rank among them (`Options::settle_patch_at_cut` off):
    /// `supdb-settlepatchwhole`.
    settlepatchwhole: bool,
    /// A settle's conversion that leaves the fill no walk
    /// (`Options::settle_convert_fills` off): `supdb-settleconvertquiet`,
    /// and `supdb-ingestsettleconvertquiet` on the buffered arm.
    settleconvertquiet: bool,
    /// The settle asking for a written chunk's header alone
    /// (`Options::settle_value_ahead` zero): `supdb-settlevaluenear`.
    settlevaluenear: bool,
    /// The settle asking for none of the block table's own lines ahead
    /// (`Options::settle_table_ahead` zero): `supdb-settletablenear`.
    settletablenear: bool,
    /// The ordered indexes' heads read through their mappings throughout,
    /// no copy of them held in memory out of core
    /// (`Options::heads_owned` off): `supdb-headsmapped`.
    headsmapped: bool,
    /// No table of where the keys read through the memo lie
    /// (`Options::zpages_point_keys` off): `supdb-znopointkeys`.
    znopointkeys: bool,
    /// A point read through a form file asks no filter
    /// (`Options::zpages_point_filter` off): `supdb-nocachezpagesnofilter`.
    znopointfilter: bool,
    /// The filter's block asked for at a point read's start, the fence
    /// searched while it comes in (`Options::zpages_filter_ahead` on):
    /// `supdb-zfilterahead`.
    zfilterahead: bool,
    /// The bulk walk asks for no group's lines ahead of its open
    /// (`Options::zpages_bulk_ahead` off): `supdb-zbulknoahead`.
    zbulknoahead: bool,
    /// The bulk walk asks for the next group of a page as well as the next
    /// page's head (`Options::zpages_bulk_ahead_within`): `supdb-zbulkaheadwithin`.
    zbulkaheadwithin: bool,
    /// The controller builds nothing ahead at a landing, where the default
    /// builds a partition's form file from memory once the raw form passes
    /// a share of the page cache's budget (`Options::zpages_land_pct` at
    /// zero). `supdb-ingestnoland`, and `supdb-noland` durable.
    noland: bool,
    /// Only a merge's landing plans the next, where the default's segment
    /// work loop also plans one when none is in flight and a scan has come
    /// since its last look (`Options::merge_plan_idle` off).
    /// `supdb-ingestnoidleplan`, and `supdb-noidleplan` durable.
    noidleplan: bool,
    /// A seal writes its one-value records a record at a time, its keys
    /// kept by the writer as it goes, as before they were laid a batch at
    /// a time with the keys left in the table's copy
    /// (`Options::seal_lays_runs` off). `supdb-ingestsealputone`, and
    /// `supdb-sealputone` durable.
    sealputone: bool,
    /// The scan phases timed on every scan, as before the clock reads
    /// were gated (`Options::scan_timers`). `supdb-timers`, and
    /// `supdb-ingesttimers` buffered.
    timers: bool,
    /// The block cache's forms counted, built and grown by what their
    /// buffers cost, with the budget kept where they grow, the retired
    /// snapshots and forms swept when an operation ends and the
    /// allocator's free pages given back (`Options::forms_to_fit` and the
    /// three options beside it). `supdb-tofit`, `supdb-ingesttofit`
    /// buffered, and `supdb-cache256tofit` beside the 256 MB budget.
    tofit: bool,
    /// With `tofit`, the trim that gives the allocator's free pages back
    /// off (`Options::forms_trim_bytes` zero): against `tofit` alone it
    /// prices what the trim returns. `supdb-cache256tofitnotrim`.
    notrim: bool,
    /// With `tofit`, the budget not kept after a patch
    /// (`Options::forms_fit_shed` off): against `tofit` alone it prices
    /// what keeping it where the forms grow returns.
    /// `supdb-cache256tofitnoshed`.
    noshed: bool,
    /// With `tofit`, the retired snapshots and forms not swept when an
    /// operation ends (`Options::forms_fit_sweep` off): against `tofit`
    /// alone it prices what the sweep returns.
    /// `supdb-cache256tofitnosweep`.
    nosweep: bool,
    /// Segments written in 256 KB pieces (`SegmentOptions::write_piece`),
    /// a quarter of the default's fresh pages for the piece buffer.
    /// `supdb-piece256`, and `supdb-ingestpiece256` buffered.
    piece256: bool,
    /// A raw partition's settle filing a written key by the ordered index's
    /// samples, its cut left for the build (`Options::settle_lazy_raw` on).
    /// `supdb-settlelazyraw`.
    settlelazyraw: bool,
    /// The rewarm trimming the allocator before it asks for the cold form
    /// files (`Options::zpages_rewarm_trims`). `supdb-rewarmtrim`.
    rewarmtrim: bool,
    /// The rewarm's look at every turn of the segment work's loop
    /// (`Options::zpages_rewarm_every_turn`), `None` for the engine's
    /// default, which looks at the controller's step alone:
    /// `supdb-zrewarmturn` looks at every turn.
    zrewarmturn: Option<bool>,
    /// A flush whose writes were all durable before it answered once its
    /// seal is readable, the seal's fsync and its manifest left to the
    /// segment work's loop (`Options::drain_answers_readable`), `None` for
    /// the engine's default, which answers so: `supdb-drainstrict` waits
    /// for the seal's fsync.
    drainreadable: Option<bool>,
    /// A flush over writes no sync has covered pays the sync it owes
    /// beside its seal and is answered once the seal's files are written
    /// (`Options::drain_syncs_beside`), `None` for the engine's default:
    /// `supdb-ingestsyncbeside` pins it on.
    syncbeside: Option<bool>,
    /// A run of ordered ingest begun in a file made ahead of it
    /// (`Options::run_spare`), `None` for the engine's default:
    /// `supdb-runcreate` and `supdb-ingestruncreate` make the file at the
    /// run's first commit.
    runspare: Option<bool>,
    /// A scan that starts in a block the writer holds a form for counted
    /// as a reuse by the forms-off rule
    /// (`Options::scan_forms_off_counts_built`), `None` for the engine's
    /// default. `supdb-formsoffbuilt`.
    formsoffbuilt: Option<bool>,
    /// The writer's block forms kept out of core whatever its scans meet,
    /// the shape before `Options::scan_forms_off_unreused`.
    /// `supdb-formson`.
    formson: bool,
    /// A syncing commit's batches of a burst lent unpaced, the shape before
    /// `Options::upkeep_pace_syncs_bp`. `supdb-nopacesyncs`.
    nopacesyncs: bool,
    /// The syncing pace at five basis points of the store's keys where
    /// `Options::upkeep_pace_syncs_bp` ships 25. `supdb-pacesyncs5`.
    pacesyncs5: bool,
    /// The mechanisms for a store out of core read it so where the compact
    /// form is installed alone (`Options::out_of_core_installed`).
    /// `supdb-oocz`.
    oocz: bool,
    /// The WAL pre-written whole when it is made, a live file and a spare
    /// at create, the shape `Options::wal_ahead_bytes` replaced (zero).
    /// `supdb-walprefill`.
    walprefill: bool,
    /// The upkeep thread's back-off as it was, climbing from its first
    /// park, the shape before `Options::upkeep_alert`. `supdb-noalert`,
    /// and `supdb-ingestnoalert` buffered.
    noalert: bool,
    /// A flush that does not partition leaves its pieces as they are,
    /// as before `Options::flush_schedules`. `supdb-ingestleave`.
    leave: bool,
    /// The seal cap this arm pins, or none for the engine's own;
    /// `supdb-noseal` pins zero. `Option` and not a number, because the
    /// shipping arm must inherit a default rather than restate it.
    sealcap: Option<usize>,
    /// The merge trigger this arm pins, or none for the engine's own.
    /// `supdb-l0`.
    l0: Option<usize>,
    /// The sweep fences for the pins and the pin does not
    /// (`Options::asym_pins`). `supdb-asympin`.
    asympin: bool,
    /// The segment work driven inline by the writer, as before
    /// `Options::publish_in_background`. `supdb-inlinemaint`.
    inlinemaint: bool,
    /// A store with no partitions partitioned once it is read,
    /// `Options::adaptive_shape`. `supdb-ingestshape`.
    shape: bool,
    idle: bool,
    /// Segments written in 2 MB pieces, `SegmentOptions::write_piece`.
    /// `supdb-pmd`, and `supdb-ingestpmd` buffered.
    pmd: bool,
    /// The upkeep thread's fill converting every dense form it meets
    /// rather than yielding to a newer commit (`Options::forms_convert_yield`
    /// off), the shape before. `supdb-noyield`, and `supdb-ingestnoyield`
    /// buffered.
    noyield: bool,
    /// The hot-raw policy's release asked where the form files and the raw
    /// partitions would stay within the fill line of the budget, the shape
    /// before the ask into the group's unused memory
    /// (`Options::zpages_hot_raw_slack` off): `supdb-zhotline`.
    zhotline: bool,
    /// The hot-raw room's growth share at five percent of the budget
    /// (`Options::zpages_hot_growth_pct` 5): `supdb-zhotgrowth5`.
    zhotgrowth5: bool,
    /// The fill's quiet looks take the growth share too
    /// (`Options::zpages_hot_fill_quiet`): `supdb-zhotfillquiet`.
    zhotfillquiet: bool,
    /// A merge's asks ahead in one window for every input and over its
    /// records alone, the shape before (`Options::merge_ahead_shares`
    /// off): `supdb-cipherautoaheadflat`.
    aheadflat: bool,
    /// A copy asked for over the entries its walk reads
    /// (`Options::copy_prefetch_span`): `supdb-copyspan` and
    /// `supdb-ingestcopyspan`.
    copyspan: bool,
    /// A copy's claim to its entries' ranks is of the file its build read
    /// and lost at every merge of its partition (`Options::identity_by_keys`
    /// off): `supdb-identityblob` and `supdb-ingestidentityblob`.
    identityblob: bool,
    /// Every copy held as its three buffers (`Options::copy_packed`
    /// off): `supdb-copythree` and `supdb-ingestcopythree`.
    copythree: bool,
    /// The frozen tables bounded by their count alone
    /// (`Options::frozen_bytes` at `usize::MAX`): `supdb-frozencount`, and
    /// `supdb-heldpartfrozencount` under the held log.
    frozencount: bool,
    /// The store keeps no room for its tables (`Options::seal_room` off):
    /// no top read from the platform's limit, no reading at a freeze or a
    /// landing, no copy charged and no trim asked for one: `supdb-noroom`,
    /// the arm the room is priced against.
    noroom: bool,
    /// The settle's apply deaf to the ask to give the forms up
    /// (`Options::settle_apply_looks` off): `supdb-applydeaf`, and
    /// `supdb-heldpartapplydeaf` under the held log.
    applydeaf: bool,
    /// The fills' conversion to a copy at the dense count alone, the shape
    /// before light forms converted (`Options::forms_convert_from`):
    /// `supdb-convert16` and `supdb-ingestconvert16`.
    convert16: bool,
    /// An arm: the deltas from which the upkeep thread converts a sparse
    /// form the walks have read `CONVREADS` entries of to a copy
    /// (`Options::forms_convert_from`, `forms_convert_reads`), from
    /// `DENSEFROM` and `CONVREADS` (128 where unset):
    /// `supdb-densefrom` and `supdb-ingestdensefrom`.
    densefrom: usize,
    /// A burst's batch filed in the commit building the forms its settle
    /// filed into (`Options::forms_settle_builds_filed` on):
    /// `supdb-settlebuildsfiled` and `supdb-ingestsettlebuildsfiled`.
    settlebuildsfiled: bool,
    /// A point read of a partition through its ordered index rather than
    /// its hash (`Options::point_via_ord`). `supdb-nocacheordread`, the
    /// nocache policy alone: the form is for a store that does not fit.
    ordread: bool,
    /// Every partition's second form forced on (`Options::zpages` at
    /// `ZPages::Always`), and a point read or a count of a partition read
    /// from it: `supdb-nocachezpages`, the nocache policy alone, the form
    /// being for a store that does not fit.
    zpages: bool,
    /// The build of the second form leaves the raw records it passed in the
    /// page cache (`Options::zpages_drop_behind` off): the pair
    /// `supdb-nocachezpagesnodrop` against `supdb-nocachezpages` prices the
    /// drop, which is a share of the build's elapsed time.
    zpages_nodrop: bool,
    /// The warm of a form file after its attach off
    /// (`Options::zpages_warm` off): the pair `supdb-nocachezpagesnowarm`
    /// against `supdb-nocachezpages` prices the warm, which a restart with
    /// cold form files pays before its first read.
    zpages_nowarm: bool,
    /// The memo of decoded groups off (`Options::zpages_memo` off): the
    /// pair `supdb-nocachezpagesnomemo` against `supdb-nocachezpages`
    /// prices the memo, a decode saved on every read of a page the thread
    /// decoded before.
    zpages_nomemo: bool,
    /// A scan's prefetch of the pages it will cross after its first
    /// (`Options::zpages_scan_prefetch` on): the pair
    /// `supdb-nocachezpagesprefetch` against `supdb-nocachezpages` prices
    /// it, out of core on the scan cells and in core where it is a syscall
    /// for nothing.
    zpages_prefetch: bool,
    /// Every build left to the settle of the form rather than started as
    /// its partition lands (`Options::zpages_eager` off):
    /// `supdb-nocachezpagessettle`, the shape the forced arm's rows were
    /// first taken with.
    zpages_settle: bool,
    /// The second form the controller's to choose (`Options::zpages` at
    /// `ZPages::Auto`), named explicitly where an arm moves something of
    /// the controller's beside it. The controller is the engine's default,
    /// so the pair that prices it is `supdb` against the arm below.
    zpages_auto: bool,
    /// The second form off (`Options::zpages` at `ZPages::Off`): the raw
    /// form alone, the shape the engine shipped before the controller was
    /// its default. `supdb-nozpages`, the pair against `supdb` that prices
    /// the controller in memory, where it must build nothing and the pair
    /// must read level, and out of core, where it must reach the form; in
    /// both rosters.
    zpages_off: bool,
    /// The controller's bounded arm that buys its first form at SUSPECT on
    /// the model's prediction (`Options::zpages_build_eager`):
    /// `supdb-nocacheautozpageseager`, the pair against `supdb-nocache`
    /// under a bound.
    zpages_buildeager: bool,
    /// The record coding with every tail stored raw (`Options::zpages_raw_tails`
    /// and the record coding it implies): `supdb-nocachezpagesrecordraw`, and
    /// `supdb-cache64tofitzpagesrecordraw` against `supdb-cache64tofitzpages`.
    zrawtails: bool,
    /// A partition's raw file and ordered index dropped from the page cache
    /// once its form file serves it (`Options::zpages_drop_raw`):
    /// `supdb-cache64tofitzpagesdrop` against the same without. `None` follows the engine; the
    /// `cache64tofit` arms pin the shape before the drop, since their pairs
    /// were priced against it.
    zdropraw: Option<bool>,
    /// The builds ahead from this percent of the budget, beside the seals
    /// that land (`Options::zpages_land_pct`): the `...dropland<pct>` arms
    /// against `supdb-cache64tofitautozpagesdrop`. `None` follows the
    /// engine; the `cache64tofit` arms pin zero, the shape before.
    zlandpct: Option<u32>,
    /// The writer's reads left out of the controller's census
    /// (`Options::zpages_writer_census` off):
    /// `supdb-cache64tofitautozpagesdropnowritercensus` against
    /// `supdb-cache64tofitautozpagesdrop`.
    znowritercensus: bool,
    /// The residency bar kept past the selector's line
    /// (`Options::zpages_land_cold_past` off):
    /// `supdb-cache64tofitautozpagesdropland50coldskip` against
    /// `...dropland50`.
    zcoldskip: bool,
    /// And the commit's fill building a form for every block its settle
    /// filed into that held none (`Options::forms_settle_builds`), the
    /// engine's where this is `None`:
    /// `supdb-cache64tofitautozpagessettlebuilds` against a base that pins
    /// both off.
    settlebuilds: Option<bool>,
    /// A partition's form file the stride form where the partition
    /// qualifies and the block form where it does not
    /// (`Options::zpages_stride` at `ZStride::Forced`), the engine's where
    /// `None`: `supdb-nocachezstride` against `supdb-nocachezpages`, and
    /// `supdb-cache64tofitzstride` against `supdb-cache64tofitzpages`, the
    /// forced form beside the block cache, whose reads of a stride
    /// partition go through the form file's cursor. An arm that forces the
    /// compact form and pins nothing here is the block form's, and so is
    /// one that starts a re-code (`with_policy`); every other arm that
    /// pins nothing follows the engine. `supdb-zblock` pins `Off`.
    zstride: Option<supdb::ZStride>,
    /// The stride form asked for only where the store in it fits the room
    /// (`Options::zpages_stride_room`), the engine's where `None`:
    /// `supdb-zstrideroom` pins it on over `supdb-zblock`.
    zstride_room: Option<bool>,
    /// A served partition converted between the block and the stride forms
    /// (`Options::zpages_stride_convert`), the engine's where `None`:
    /// `supdb-zstrideconv`, `supdb-zstrideroomconv`.
    zstride_convert: Option<bool>,
    /// A form file its build dropped asked back whole where the build is
    /// taken in past the line (`Options::zpages_ask_dropped`), the engine's
    /// where `None`: `supdb-zaskdropped`, `supdb-zstrideroomconvask`.
    zaskdropped: Option<bool>,
    /// The hot-raw policy beside the stride form
    /// (`Options::zpages_hot_raw_beside_stride`), the engine's where
    /// `None`: `supdb-zstrideroomconvaskhot`.
    zhotbeside: Option<bool>,
    /// The builder's turn at a job's end
    /// (`Options::zpages_drive_at_job_end`), the engine's where `None`:
    /// `supdb-zdriveend`, `supdb-zloadend`, `supdb-zstrideall`.
    zdriveend: Option<bool>,
    /// The crossing's ask for the raw pages of the partitions with no
    /// form file (`Options::zpages_cross_asks_raw`), the engine's where
    /// `None`: `supdb-zcrossraw`, `supdb-zloadend`, `supdb-zstrideall`.
    zcrossraw: Option<bool>,
    /// A served partition's ordered index dropped a second time
    /// (`Options::zpages_drop_again`): `supdb-zdropagain`,
    /// `supdb-zstridealldropagain`; the engine's where `None`.
    zdropagain: Option<bool>,
    /// A conversion's file dropped as it is built and asked back
    /// (`Options::zpages_convert_drops_output`): `supdb-zstrideallcdrop`;
    /// the engine's where `None`.
    zconvdrop: Option<bool>,
    /// The stride form takes keys that are numbers with gaps between them
    /// (`Options::zpages_stride_sparse`): `supdb-zsparse`; the engine's
    /// where `None`.
    zsparse: Option<bool>,
    /// The sparse form's ask waits for a reader
    /// (`Options::zpages_stride_sparse_waits`); `Some(false)` asks at the
    /// build, `supdb-zsparsebuild`; the engine's where `None`.
    zsparsewaits: Option<bool>,
    /// The block path's cursor steps the fence to the next entry
    /// (`Options::zpages_cursor_steps`): `supdb-zcursorsteps`; the engine's
    /// where `None`.
    zcursorsteps: Option<bool>,
    /// A bounds walk places a block boundary by its head
    /// (`Options::bounds_by_heads`): `Some(false)` reads every boundary's
    /// record, `supdb-boundsbyrecord`, and with `landboundsread` off too
    /// `supdb-boundsold`; the engine's where `None`.
    boundsheads: Option<bool>,
    /// A landing leaves its pieces' bounds where no table stands to read
    /// them (`Options::land_bounds_read`): `Some(false)` walks them at
    /// every landing near reads, `supdb-landboundsalways`; the engine's
    /// where `None`.
    landboundsread: Option<bool>,
    /// The partition merges in flight in a stretch of writes nobody reads
    /// (`Options::merge_parallel_quiet`): zero, the shape before,
    /// `supdb-quiet0`; the engine's where `None`.
    mergequiet: Option<usize>,
    /// A sparse stride walk steps its key by the field
    /// (`Options::zpages_stride_step_direct`): `supdb-zsparsebuildstep`;
    /// the engine's where `None`.
    zstridestep: Option<bool>,
    /// The store's segments, their ordered indexes and their form files
    /// kept in one data file (`Options::one_file`): `supdb-onefile`, and
    /// `supdb-ingestonefile` buffered.
    onefile: bool,
    /// A handle's memo of decoded groups in a slab of its own, mapped by
    /// the engine and unmapped with the handle
    /// (`Options::zpages_memo_slab`): `supdb-zmemoslab`,
    /// `supdb-zstrideallslab`.
    zmemoslab: bool,
    /// The log held in the process, with nothing written or synced at a
    /// commit (`SyncPolicy::Explicit`), what FASTER promises between two
    /// checkpoints: `supdb-held`; and the cap its log spills at where the arm
    /// pins one (`Options::wal_hold_bytes`), `supdb-held1m` and
    /// `supdb-held8m`; and with no log at all (`SyncPolicy::Unlogged`),
    /// `supdb-heldnoframes`.
    held: bool,
    holdcap: Option<usize>,
    noframes: bool,
    /// A memtable's hash index left to fault as it is probed, its pages'
    /// first touches loads of the zero page (`Options::index_populated`
    /// off): `supdb-indexzeropage`, and `supdb-heldindexzeropage` under
    /// the held log with no frames.
    indexzeropage: bool,
    /// Every put through the log (`Options::direct_puts` off), so a load of
    /// puts in key order is no run of ordered ingest: `supdb-putlog`.
    put_log: bool,
    /// Each segment's key section verified at a piece's first read and not
    /// at the open (`Options::key_check` at `KeyCheck::AtFirstRead`):
    /// `supdb-keyfirstread`, the pair against `supdb` that prices the
    /// open's check moved to the reads.
    key_firstread: bool,
    /// Each write whole by itself and no batch (`Atomicity::Write`), under
    /// the policy that keeps no log: `supdb-heldpartinplace`, the arm that
    /// stands with FASTER, beside `supdb-heldpart`'s batches kept whole. Its
    /// puts go to a table every handle can write, over the value a key had
    /// where the two are of one length, so each write is seen as it is made:
    /// the writer reads each as it makes it, and a reader on a thread does
    /// too. `supdb-heldinplace` is that with its partitions left to the
    /// background, and its load's clock ends with their merge running.
    inplace: bool,
    /// An arm: the live table written by every thread's handle at once
    /// (`Options::shared_writers`), under the held log with no frames, the
    /// block cache off, the upkeep the writer's and ordered ingest off,
    /// which the option needs: `supdb-heldshared`, beside
    /// `supdb-heldnfinline`, which differs in the sharing and the ordered
    /// ingest. Its writer threads write through their own handles and
    /// take the one writer only to freeze a table they found full.
    shared: bool,
    /// The shared table sized from the store's keys, as FASTER's log is
    /// (`Options::shared_table_bytes`, `faster_sizes`): four times its
    /// records, where the engine's own cap is the seal's share of the
    /// store: `supdb-heldsharedbig`.
    sharedbig: bool,
    /// The big shared table's index sized from its cap and not from the
    /// store's keys (`Options::shared_index_slots` zero):
    /// `supdb-heldsharedbigcapindex`.
    sharedcapindex: bool,
    /// The big shared table's index kept without marks, every read of it a
    /// probe (`Options::shared_marks` off):
    /// `supdb-heldsharedbignomarks`.
    sharednomarks: bool,
    /// An arm: the arm's own updates and reads made through a handle
    /// claimed to write (`Db::writer`), a write at a time with no batch
    /// behind a commit, as FASTER's session makes them:
    /// `supdb-heldhandle`.
    ownhandle: bool,
    /// What the reader handles this store gave its threads answered
    /// through the ordered index, summed as each is dropped
    /// (`OrdTally`); only the arm that reads that way hands out handles
    /// that sum.
    ord_threads: std::sync::Arc<OrdTally>,
}

/// The ordered-index point reads of the reader handles a threaded pass
/// hands its threads. A handle's own count (`supdb::Reader::ord_point_reads`)
/// dies with it, and a pass drops its handles before the store's counters
/// are read, so the threaded cells of a pairing would print nothing of
/// whether they took the path the single-threaded cell did.
#[derive(Default)]
struct OrdTally {
    served: std::sync::atomic::AtomicU64,
    declined: std::sync::atomic::AtomicU64,
}

/// A thread's reader on the arm that reads through the ordered index: the
/// handle, and its counts handed to the store's tally when it is dropped,
/// which is after the thread's clock has stopped and not once per read.
struct TallyReader {
    r: supdb::Reader,
    tally: std::sync::Arc<OrdTally>,
}

impl Drop for TallyReader {
    fn drop(&mut self) {
        let (served, declined) = self.r.ord_point_reads();
        let relaxed = std::sync::atomic::Ordering::Relaxed;
        self.tally.served.fetch_add(served, relaxed);
        self.tally.declined.fetch_add(declined, relaxed);
    }
}

/// What an arm differs from `supdb` by. One struct rather than a row of
/// positional flags, which reached seven and could not take the eighth.
/// Compared whole in the tests that hold an arm to its sibling's policy and
/// one field more.
#[derive(Clone, Debug, PartialEq)]
struct Policy {
    /// The store's directory encrypted by the kernel under a key
    /// (`Encryption::Kernel`): `supdb-dirkey` and `supdb-ingestdirkey`, the
    /// default and the buffered arm with nothing else changed. The store
    /// has to stand on a filesystem that can encrypt
    /// (`scripts/fscrypt.sh`), and so has the arm it is paired with.
    dir_key: bool,
    /// The store under a cipher the caller supplies (`Encryption::Cipher`),
    /// here AES-256-GCM: `supdb-cipher` and `supdb-ingestcipher`. Its
    /// directory holds its files' envelopes and it reads them through a
    /// cache of plaintext of its own. Its pair is `supdb`, or
    /// `supdb-ingest`, itself: it differs by the cipher alone.
    cipher: bool,
    /// The plaintext the store under a cipher may hold, bytes
    /// (`StoreCipher::cache_bytes`), or zero for the engine's own choice,
    /// half of what the process may use: `supdb-cipher64` is the store
    /// under sixty-four mebibytes, which from a million keys up is a
    /// store several times its cache, read by the chunk it decrypts.
    cipher_cache: u64,
    /// The store under a cipher with ordered ingest off
    /// (`Options::direct_ingest`), so an ordered load goes through the log
    /// and a hash table to a seal, as every load under a cipher did before
    /// a run's commits were sealed into the log beside its segment:
    /// `supdb-cipherlog` and `supdb-ingestcipherlog`, what the run is
    /// priced against under the cipher.
    cipher_log: bool,
    /// The compact form's controller under a cipher
    /// (`Options::zpages_under_cipher`), where an arm pins it, and the
    /// engine's otherwise, which is on: off in `supdb-ciphernoauto` and
    /// `supdb-ingestciphernoauto`, the shape before, a store under a
    /// cipher left in the raw form.
    cipher_auto: Option<bool>,
    /// The store under a cipher with the controller on and its builds
    /// ahead at landing started by the controller's budget alone
    /// (`Options::zpages_land_cache_pct` at zero), where the engine starts
    /// them past a share of the store's own cache as well:
    /// `supdb-cipherautolandmodel`, beside `supdb-cipher`, the shape
    /// before.
    cipher_land_model: bool,
    /// The store under a cipher with the controller on and its merges
    /// asking nothing ahead of their walks of their inputs
    /// (`Options::merge_read_ahead_cipher` at zero), where the engine asks
    /// a window ahead, a window whole: `supdb-cipherautomergeapart`, beside
    /// `supdb-cipher`, the shape before.
    cipher_merge_apart: bool,
    /// The store under a cipher with the controller on and its merges
    /// reading their inputs beside the store's cache
    /// (`StoreCipher::merges_beside_cache`): `supdb-cipherautomergestream`,
    /// beside `supdb-cipher`, which reads them through it.
    cipher_merge_stream: bool,
    partition: bool,
    drain: bool,
    advice: Option<supdb::ReadAdvice>,
    block_cache: bool,
    durable: bool,
    budget: usize,
    forms: bool,
    snap: bool,
    /// Maintain at every commit but settle only: no form built for an
    /// overlaid block, nothing published. `supdb-settle`.
    settle: bool,
    /// Whether the forms wait for a caller's handle to have scanned, as
    /// they did before the seal cap. `supdb-lazyforms`.
    lazyforms: bool,
    /// The writer's scan snapshot carried across a publish rather than
    /// dropped. `supdb-snapcarry`.
    snapcarry: bool,
    /// Every record written with its extent, as before the compact
    /// record. `supdb-fullrec`.
    fullrec: bool,
    /// Who keeps the writer's upkeep, where not the engine's own choice:
    /// the writer itself, as before the thread. `supdb-inline`.
    upkeep: Option<supdb::Upkeep>,
    /// Under the held log, a burst's batches filed by their commits as
    /// under any other policy, where the engine lends them
    /// (`Options::held_bursts_lend` off). `supdb-heldfiles`.
    heldfiles: bool,
    /// Under the held log, a run of ordered ingest writing each commit to
    /// its file as it returns, where the engine keeps them for a whole
    /// write piece (`Options::held_runs_whole` off). `supdb-heldrunout`.
    heldrunout: bool,
    /// The store's open fixes the process's mmap threshold at 128 KB
    /// (`Options::malloc_mmap_threshold`, refuted), so every buffer of
    /// that size or more is mapped and unmapped at its free.
    /// `supdb-ingestmmapthr`, and `supdb-mmapthr` durable.
    mmapthr: bool,
    /// The forms never fitted for want of memory, only by `forms_to_fit` or
    /// a bound budget, where the default fits them while the store is short
    /// (`Options::forms_fit_when_short` off). `supdb-nofitshort`, and
    /// `supdb-nozpagesnofitshort` beside `supdb-nozpages`, durable.
    nofitshort: bool,
    /// The seal and merge threads at the block layer's lowest best-effort
    /// level (`Options::background_io` Low), so that a scheduler that
    /// weighs levels serves the readers' faults before the merges' reads
    /// and writes; under mq-deadline, which queues by class alone, the
    /// default's shape. `supdb-bglow`, durable.
    bglow: bool,
    /// The settle's patch loop asking for the next block form's buffers
    /// alone, its header read cold (`Options::settle_form_ahead` zero):
    /// `supdb-settleformnear`.
    settleformnear: bool,
    /// The settle's raw resolves each a gallop over the heads from the
    /// rank the key before reached, no stride planned ahead
    /// (`Options::settle_seek_ahead` zero): `supdb-settlegallop`.
    settlegallop: bool,
    /// The settle's patch loop asking for every form whole, a copy patched
    /// by its rank among them (`Options::settle_patch_at_cut` off):
    /// `supdb-settlepatchwhole`.
    settlepatchwhole: bool,
    /// A settle's conversion that leaves the fill no walk
    /// (`Options::settle_convert_fills` off): `supdb-settleconvertquiet`,
    /// and `supdb-ingestsettleconvertquiet` on the buffered arm.
    settleconvertquiet: bool,
    /// The settle asking for a written chunk's header alone
    /// (`Options::settle_value_ahead` zero): `supdb-settlevaluenear`.
    settlevaluenear: bool,
    /// The settle asking for none of the block table's own lines ahead
    /// (`Options::settle_table_ahead` zero): `supdb-settletablenear`.
    settletablenear: bool,
    /// The ordered indexes' heads read through their mappings throughout,
    /// no copy of them held in memory out of core
    /// (`Options::heads_owned` off): `supdb-headsmapped`.
    headsmapped: bool,
    /// No table of where the keys read through the memo lie
    /// (`Options::zpages_point_keys` off): `supdb-znopointkeys`.
    znopointkeys: bool,
    /// A point read through a form file asks no filter
    /// (`Options::zpages_point_filter` off): `supdb-nocachezpagesnofilter`.
    znopointfilter: bool,
    /// The filter's block asked for at a point read's start, the fence
    /// searched while it comes in (`Options::zpages_filter_ahead` on):
    /// `supdb-zfilterahead`.
    zfilterahead: bool,
    /// The bulk walk asks for no group's lines ahead of its open
    /// (`Options::zpages_bulk_ahead` off): `supdb-zbulknoahead`.
    zbulknoahead: bool,
    /// The bulk walk asks for the next group of a page as well as the next
    /// page's head (`Options::zpages_bulk_ahead_within`): `supdb-zbulkaheadwithin`.
    zbulkaheadwithin: bool,
    /// The controller builds nothing ahead at a landing, where the default
    /// builds a partition's form file from memory once the raw form passes
    /// a share of the page cache's budget (`Options::zpages_land_pct` at
    /// zero). `supdb-ingestnoland`, and `supdb-noland` durable.
    noland: bool,
    /// Only a merge's landing plans the next, where the default's segment
    /// work loop also plans one when none is in flight and a scan has come
    /// since its last look (`Options::merge_plan_idle` off).
    /// `supdb-ingestnoidleplan`, and `supdb-noidleplan` durable.
    noidleplan: bool,
    /// A seal writes its one-value records a record at a time, its keys
    /// kept by the writer as it goes, as before they were laid a batch at
    /// a time with the keys left in the table's copy
    /// (`Options::seal_lays_runs` off). `supdb-ingestsealputone`, and
    /// `supdb-sealputone` durable.
    sealputone: bool,
    /// The scan phases timed on every scan, as before the clock reads
    /// were gated (`Options::scan_timers`). `supdb-timers`, and
    /// `supdb-ingesttimers` buffered.
    timers: bool,
    /// The block cache's forms counted, built and grown by what their
    /// buffers cost, with the budget kept where they grow, the retired
    /// snapshots and forms swept when an operation ends and the
    /// allocator's free pages given back (`Options::forms_to_fit` and the
    /// three options beside it). `supdb-tofit`, `supdb-ingesttofit`
    /// buffered, and `supdb-cache256tofit` beside the 256 MB budget.
    tofit: bool,
    /// With `tofit`, the trim that gives the allocator's free pages back
    /// off (`Options::forms_trim_bytes` zero): against `tofit` alone it
    /// prices what the trim returns. `supdb-cache256tofitnotrim`.
    notrim: bool,
    /// With `tofit`, the budget not kept after a patch
    /// (`Options::forms_fit_shed` off): against `tofit` alone it prices
    /// what keeping it where the forms grow returns.
    /// `supdb-cache256tofitnoshed`.
    noshed: bool,
    /// With `tofit`, the retired snapshots and forms not swept when an
    /// operation ends (`Options::forms_fit_sweep` off): against `tofit`
    /// alone it prices what the sweep returns.
    /// `supdb-cache256tofitnosweep`.
    nosweep: bool,
    /// Segments written in 256 KB pieces (`SegmentOptions::write_piece`),
    /// a quarter of the default's fresh pages for the piece buffer.
    /// `supdb-piece256`, and `supdb-ingestpiece256` buffered.
    piece256: bool,
    /// A raw partition's settle filing a written key by the ordered index's
    /// samples, its cut left for the build (`Options::settle_lazy_raw` on).
    /// `supdb-settlelazyraw`.
    settlelazyraw: bool,
    /// The rewarm trimming the allocator before it asks for the cold form
    /// files (`Options::zpages_rewarm_trims`). `supdb-rewarmtrim`.
    rewarmtrim: bool,
    /// The rewarm's look at every turn of the segment work's loop
    /// (`Options::zpages_rewarm_every_turn`), `None` for the engine's
    /// default, which looks at the controller's step alone:
    /// `supdb-zrewarmturn` looks at every turn.
    zrewarmturn: Option<bool>,
    /// A flush whose writes were all durable before it answered once its
    /// seal is readable, the seal's fsync and its manifest left to the
    /// segment work's loop (`Options::drain_answers_readable`), `None` for
    /// the engine's default, which answers so: `supdb-drainstrict` waits
    /// for the seal's fsync.
    drainreadable: Option<bool>,
    /// A flush over writes no sync has covered pays the sync it owes
    /// beside its seal and is answered once the seal's files are written
    /// (`Options::drain_syncs_beside`), `None` for the engine's default:
    /// `supdb-ingestsyncbeside` pins it on.
    syncbeside: Option<bool>,
    /// A run of ordered ingest begun in a file made ahead of it
    /// (`Options::run_spare`), `None` for the engine's default:
    /// `supdb-runcreate` and `supdb-ingestruncreate` make the file at the
    /// run's first commit.
    runspare: Option<bool>,
    /// A scan that starts in a block the writer holds a form for counted
    /// as a reuse by the forms-off rule
    /// (`Options::scan_forms_off_counts_built`), `None` for the engine's
    /// default. `supdb-formsoffbuilt`.
    formsoffbuilt: Option<bool>,
    /// The writer's block forms kept out of core whatever its scans meet,
    /// the shape before `Options::scan_forms_off_unreused`.
    /// `supdb-formson`.
    formson: bool,
    /// A syncing commit's batches of a burst lent unpaced, the shape before
    /// `Options::upkeep_pace_syncs_bp`. `supdb-nopacesyncs`.
    nopacesyncs: bool,
    /// The syncing pace at five basis points of the store's keys where
    /// `Options::upkeep_pace_syncs_bp` ships 25. `supdb-pacesyncs5`.
    pacesyncs5: bool,
    /// The mechanisms for a store out of core read it so where the compact
    /// form is installed alone (`Options::out_of_core_installed`).
    /// `supdb-oocz`.
    oocz: bool,
    /// The WAL pre-written whole when it is made, a live file and a spare
    /// at create, the shape `Options::wal_ahead_bytes` replaced (zero).
    /// `supdb-walprefill`.
    walprefill: bool,
    /// The upkeep thread's back-off as it was, climbing from its first
    /// park, the shape before `Options::upkeep_alert`. `supdb-noalert`,
    /// and `supdb-ingestnoalert` buffered.
    noalert: bool,
    /// A flush that does not partition leaves its pieces as they are,
    /// as before `Options::flush_schedules`. `supdb-ingestleave`.
    leave: bool,
    /// The seal cap this arm pins, or none for the engine's own.
    /// `supdb-noseal`.
    sealcap: Option<usize>,
    /// The merge trigger this arm pins, or none for the engine's own.
    /// `supdb-l0`.
    l0: Option<usize>,
    /// The sweep fences for the pins and the pin does not
    /// (`Options::asym_pins`). `supdb-asympin`.
    asympin: bool,
    /// The segment work driven inline by the writer, as before
    /// `Options::publish_in_background`. `supdb-inlinemaint`.
    inlinemaint: bool,
    /// A store with no partitions partitioned once it is read,
    /// `Options::adaptive_shape`. `supdb-ingestshape`.
    shape: bool,
    /// A commit under the threshold seals whenever no seal is writing
    /// (`Options::seal_idle`). `supdb-idle`, and `supdb-shapeidle` under
    /// the shape.
    idle: bool,
    /// Segments written in 2 MB pieces at 2 MB offsets, the page cache's
    /// PMD-sized folios, where the engine writes a megabyte:
    /// `SegmentOptions::write_piece`. `supdb-pmd`, and `supdb-ingestpmd`
    /// buffered.
    pmd: bool,
    /// The upkeep thread's fill never yielding its conversions:
    /// `supdb-noyield`, and `supdb-ingestnoyield` buffered.
    noyield: bool,
    /// The release's room by the fill line: `supdb-zhotline`.
    zhotline: bool,
    /// The growth share at five percent: `supdb-zhotgrowth5`.
    zhotgrowth5: bool,
    /// The fill's quiet looks with the growth share in their room:
    /// `supdb-zhotfillquiet`.
    zhotfillquiet: bool,
    /// A merge's asks in one window, records alone:
    /// `supdb-cipherautoaheadflat`.
    aheadflat: bool,
    /// A copy's ask over its walk's entries: `...copyspan`.
    copyspan: bool,
    /// A copy's identity by its file: `...identityblob`.
    identityblob: bool,
    /// Every copy as its three buffers: `...copythree`.
    copythree: bool,
    /// The frozen tables bounded by their count alone: `...frozencount`.
    frozencount: bool,
    /// No room kept for the tables: `supdb-noroom`.
    noroom: bool,
    /// The settle's apply deaf to the ask: `...applydeaf`.
    applydeaf: bool,
    /// The writer's copy line from `DENSEFROM`: `...densefrom`.
    densefrom: usize,
    /// Conversions at the dense count alone: `...convert16`.
    convert16: bool,
    /// A filed burst's builds in the commit: `...settlebuildsfiled`.
    settlebuildsfiled: bool,
    /// A point read of a partition through its ordered index
    /// (`Options::point_via_ord`): `supdb-nocacheordread`.
    ordread: bool,
    /// The second form forced on (`Options::zpages`):
    /// `supdb-nocachezpages`.
    zpages: bool,
    /// The second form off (`Options::zpages` at `Off`): `supdb-nozpages`.
    zpages_off: bool,
    /// Its build keeps the raw records in the page cache
    /// (`Options::zpages_drop_behind` off): `supdb-nocachezpagesnodrop`.
    zpages_nodrop: bool,
    /// Its warm after the attach off (`Options::zpages_warm` off):
    /// `supdb-nocachezpagesnowarm`.
    zpages_nowarm: bool,
    /// Its memo of decoded groups off (`Options::zpages_memo` off):
    /// `supdb-nocachezpagesnomemo`.
    zpages_nomemo: bool,
    /// Its scans asking ahead for their pages
    /// (`Options::zpages_scan_prefetch` on): `supdb-nocachezpagesprefetch`.
    zpages_prefetch: bool,
    /// Its builds left to the settle (`Options::zpages_eager` off):
    /// `supdb-nocachezpagessettle`.
    zpages_settle: bool,
    /// The form the controller's (`Options::zpages` at `ZPages::Auto`):
    /// the arms that move something of the controller's beside it.
    zpages_auto: bool,
    /// The controller's bounded arm with the eager entry
    /// (`Options::zpages_build_eager`): `supdb-nocacheautozpageseager`.
    zpages_buildeager: bool,
    /// The record coding with every tail stored raw (`Options::zpages_raw_tails`):
    /// `supdb-nocachezpagesrecordraw`, `supdb-cache64tofitzpagesrecordraw`.
    zrawtails: bool,
    /// Its raw pages dropped behind the form (`Options::zpages_drop_raw`):
    /// `supdb-cache64tofitzpagesdrop`.
    zdropraw: Option<bool>,
    /// The builds ahead from this percent of the budget
    /// (`Options::zpages_land_pct`).
    zlandpct: Option<u32>,
    /// The writer's reads left out of the controller's census
    /// (`Options::zpages_writer_census` off):
    /// `supdb-cache64tofitautozpagesdropnowritercensus`.
    znowritercensus: bool,
    /// The residency bar kept past the selector's line
    /// (`Options::zpages_land_cold_past` off):
    /// `supdb-cache64tofitautozpagesdropland50coldskip`.
    zcoldskip: bool,
    /// Every commit near reads settles its batch
    /// (`Options::forms_settle_every`), the engine's where `None`.
    settleevery: Option<bool>,
    /// Its settles' blocks built by the fill (`Options::forms_settle_builds`),
    /// the engine's where `None`: `...settlebuilds` on the pinned families.
    settlebuilds: Option<bool>,
    /// The stride form (`Options::zpages_stride`), the engine's where
    /// `None`, but for an arm that forces the compact form or starts a
    /// re-code, which is the block form's unless it says otherwise
    /// (`with_policy`): `supdb-nocachezstride`,
    /// `supdb-cache64tofitzstride`, and `supdb-zblock`, which pins `Off`.
    zstride: Option<supdb::ZStride>,
    /// A build asks for the stride form only where the store in that form
    /// fits the room at the build (`Options::zpages_stride_room`), the
    /// engine's where `None`, and off for an arm that forces the compact
    /// form and pins nothing: `supdb-zstrideroom`, beside `supdb-zstride`,
    /// which asks at every build.
    zstride_room: Option<bool>,
    /// A served partition is converted between the block and the stride
    /// forms where its reads and the room pay for the build
    /// (`Options::zpages_stride_convert`), the engine's where `None`:
    /// `supdb-zstrideconv` under `ZStride::Chosen`, whose load is built in
    /// the block form, and `supdb-zstrideroomconv` beside
    /// `supdb-zstrideroom`.
    zstride_convert: Option<bool>,
    /// A form file whose build dropped it from the page cache as it wrote
    /// it is asked back whole where the build is taken in with the store
    /// past the selector's line (`Options::zpages_ask_dropped`), the
    /// engine's where `None`: `supdb-zaskdropped` beside `supdb-zblock`,
    /// and `supdb-zstrideroomconvask` beside `supdb-zstrideroomconv`.
    zaskdropped: Option<bool>,
    /// The hot-raw policy runs beside the stride form, over the partitions
    /// a block file serves (`Options::zpages_hot_raw_beside_stride`), the
    /// engine's where `None`: `supdb-zstrideroomconvaskhot` beside
    /// `supdb-zstrideroomconvask`.
    zhotbeside: Option<bool>,
    /// The builder takes a finished job in and starts the next at the turn
    /// the job ends in, between the controller's steps
    /// (`Options::zpages_drive_at_job_end`), the engine's where `None`:
    /// `supdb-zdriveend` beside `supdb-zblock`, and in `supdb-zloadend`
    /// and `supdb-zstrideall`.
    zdriveend: Option<bool>,
    /// The crossing asks for the raw pages of the partitions it has no
    /// form file for, ahead of the form files
    /// (`Options::zpages_cross_asks_raw`), the engine's where `None`:
    /// `supdb-zcrossraw` beside `supdb-zblock`, and in `supdb-zloadend`
    /// and `supdb-zstrideall`.
    zcrossraw: Option<bool>,
    /// The drop of a served partition's ordered index from the page cache
    /// made again a second later, for the pages that were dirty at the
    /// first (`Options::zpages_drop_again`): `supdb-zdropagain` beside
    /// `supdb`, and `supdb-zstridealldropagain` beside `supdb-zstrideall`.
    zdropagain: Option<bool>,
    /// A conversion's file written back and dropped as it is built and
    /// asked back where it is taken in, so that its pages carry no buffer
    /// heads (`Options::zpages_convert_drops_output`):
    /// `supdb-zstrideallcdrop` beside `supdb-zstrideall`, and `supdb`
    /// beside `supdb-zstridealldropagain`.
    zconvdrop: Option<bool>,
    /// The stride form's sparse variant, for partitions whose keys are
    /// numbers with gaps between them -- random ids, a sequence with holes
    /// -- which the form declined and the block form served
    /// (`Options::zpages_stride_sparse`): `supdb-zsparse` beside `supdb`.
    zsparse: Option<bool>,
    /// Whether a build made before any reader leaves its ask of the sparse
    /// form for later (`Options::zpages_stride_sparse_waits`):
    /// `supdb-zsparsebuild` asks at the build, beside `supdb-zsparse`.
    zsparsewaits: Option<bool>,
    /// The block path's cursor over a form file steps the fence to the
    /// next entry where its walk ran off the end of one
    /// (`Options::zpages_cursor_steps`): `supdb-zcursorsteps` beside
    /// `supdb`.
    zcursorsteps: Option<bool>,
    /// A bounds walk places a block boundary by its head and reads its
    /// record only on a tie (`Options::bounds_by_heads`), and a landing
    /// leaves its pieces' bounds where no table stands to read them
    /// (`Options::land_bounds_read`), the engine's: `supdb-boundsbyrecord`
    /// and `supdb-landboundsalways` turn each off, `supdb-boundsold` both.
    boundsheads: Option<bool>,
    landboundsread: Option<bool>,
    /// The partition merges in flight in a stretch of writes nobody reads
    /// (`Options::merge_parallel_quiet`): zero, `supdb-quiet0`.
    mergequiet: Option<usize>,
    /// A sparse stride form's walk writes the next key's field where it
    /// lies (`Options::zpages_stride_step_direct`):
    /// `supdb-zsparsebuildstep` beside `supdb-zsparsebuild`.
    zstridestep: Option<bool>,
    /// The store kept in one file (`Options::one_file`): `supdb-onefile`
    /// beside `supdb`, `supdb-ingestonefile` beside `supdb-ingest`.
    onefile: bool,
    /// The handles' memos in slabs of their own
    /// (`Options::zpages_memo_slab`): `supdb-zmemoslab` beside `supdb`, and
    /// `supdb-zstrideallslab` beside `supdb-zstridealldropagain`.
    zmemoslab: bool,
    /// The log held in the process and no commit written
    /// (`SyncPolicy::Explicit`), of an arm that is not durable:
    /// `supdb-held` beside `supdb-ingest`.
    held: bool,
    /// The bytes the held log spills at (`Options::wal_hold_bytes`), the
    /// engine's where the arm pins none: `supdb-held1m`, `supdb-held8m`.
    holdcap: Option<usize>,
    /// No log (`SyncPolicy::Unlogged`): a commit builds no frames, and the
    /// arm's `sync`, its drain, is the store's flush.
    /// `supdb-heldnoframes`.
    noframes: bool,
    /// The hash index left to its zero-page faults
    /// (`Options::index_populated` off): `supdb-indexzeropage`,
    /// `supdb-heldindexzeropage`.
    indexzeropage: bool,
    /// Puts above the greatest key left to the log
    /// (`Options::direct_puts` off): `supdb-putlog`.
    put_log: bool,
    /// The key sections verified at a piece's first read
    /// (`Options::key_check` at `KeyCheck::AtFirstRead`):
    /// `supdb-keyfirstread`.
    key_firstread: bool,
    /// Each write whole by itself (`Atomicity::Write`):
    /// `supdb-heldinplace` and `supdb-heldpartinplace`.
    inplace: bool,
    /// Every thread's handle writing the live table
    /// (`Options::shared_writers`): `supdb-heldshared`.
    shared: bool,
    /// Its table sized as FASTER's log (`Options::shared_table_bytes`):
    /// `supdb-heldsharedbig`.
    sharedbig: bool,
    /// The big shared table's index sized from its cap and not from the
    /// store's keys (`Options::shared_index_slots` zero):
    /// `supdb-heldsharedbigcapindex`.
    sharedcapindex: bool,
    /// The big shared table's index kept without marks, every read of it a
    /// probe (`Options::shared_marks` off):
    /// `supdb-heldsharedbignomarks`.
    sharednomarks: bool,
    /// `supdb-heldhandle`: `supdb-heldnoframes` with its own
    /// updates and reads through a handle claimed to write, a write at a
    /// time and no batch behind a commit, which is FASTER's one level.
    ownhandle: bool,
}

impl Default for Policy {
    /// `supdb`: the shipping configuration.
    fn default() -> Policy {
        Policy {
            dir_key: false,
            cipher: false,
            cipher_auto: None,
            cipher_cache: 0,
            cipher_log: false,
            cipher_land_model: false,
            cipher_merge_apart: false,
            cipher_merge_stream: false,
            partition: true,
            drain: true,
            advice: None,
            block_cache: true,
            durable: true,
            budget: 0,
            forms: false,
            snap: true,
            settle: false,
            sealcap: None,
            l0: None,
            asympin: false,
            inlinemaint: false,
            heldfiles: false,
            heldrunout: false,
            mmapthr: false,
            nofitshort: false,
            bglow: false,
            settleformnear: false,
            settlegallop: false,
            settlepatchwhole: false,
            settleconvertquiet: false,
            settlevaluenear: false,
            settletablenear: false,
            headsmapped: false,
            znopointkeys: false,
            znopointfilter: false,
            zfilterahead: false,
            zbulknoahead: false,
            zbulkaheadwithin: false,
            noland: false,
            noidleplan: false,
            sealputone: false,
            timers: false,
            tofit: false,
            notrim: false,
            noshed: false,
            nosweep: false,
            piece256: false,
            settlelazyraw: false,
            rewarmtrim: false,
            zrewarmturn: None,
            drainreadable: None,
            syncbeside: None,
            runspare: None,
            formsoffbuilt: None,
            formson: false,
            nopacesyncs: false,
            pacesyncs5: false,
            oocz: false,
            walprefill: false,
            noalert: false,
            shape: false,
            idle: false,
            pmd: false,
            noyield: false,
            zhotline: false,
            zhotgrowth5: false,
            zhotfillquiet: false,
            aheadflat: false,
            copyspan: false,
            identityblob: false,
            copythree: false,
            frozencount: false,
            noroom: false,
            applydeaf: false,
            densefrom: 0,
            convert16: false,
            settlebuildsfiled: false,
            ordread: false,
            zpages: false,
            zpages_nodrop: false,
            zpages_nowarm: false,
            zpages_nomemo: false,
            zpages_prefetch: false,
            zpages_settle: false,
            zpages_auto: false,
            zpages_off: false,
            zpages_buildeager: false,
            zlandpct: None,
            znowritercensus: false,
            zcoldskip: false,
            zrawtails: false,
            zdropraw: None,
            settleevery: None,
            settlebuilds: None,
            zstride: None,
            zstride_room: None,
            zstride_convert: None,
            zaskdropped: None,
            zhotbeside: None,
            zdriveend: None,
            zcrossraw: None,
            zdropagain: None,
            zconvdrop: None,
            zsparse: None,
            zsparsewaits: None,
            zcursorsteps: None,
            boundsheads: None,
            landboundsread: None,
            mergequiet: None,
            zstridestep: None,
            onefile: false,
            zmemoslab: false,
            held: false,
            holdcap: None,
            noframes: false,
            indexzeropage: false,
            put_log: false,
            key_firstread: false,
            inplace: false,
            shared: false,
            sharedbig: false,
            sharedcapindex: false,
            sharednomarks: false,
            ownhandle: false,
            lazyforms: false,
            snapcarry: false,
            fullrec: false,
            upkeep: None,
            leave: false,
        }
    }
}

/// The forced form's arms that are another arm's policy and one field more,
/// each written as that arm's policy with the field moved, so that the pair
/// differs in the field the name says and in nothing a later edit of one
/// side leaves behind on the other.
impl Policy {
    /// `supdb-zblock`: the block form alone under the controller, the nine
    /// options the stride form's arms move each pinned off -- no build asks
    /// for the stride form, nothing is converted and no conversion's file
    /// is dropped, the hot-raw policy stands down beside a stride file, the
    /// ordered indexes are dropped once, and at the load's end no dropped
    /// form file is asked back, the builder's turn waits for the
    /// controller's step and the crossing asks for no raw pages. The engine
    /// before any of the nine, which it ships every one of now:
    /// `supdb-zloadend` is this policy with the three about the load's end,
    /// the engine before the stride form, and `supdb` is it with all
    /// nine. The arms priced over that engine are this policy with the
    /// options they name, so each stays the shape it was priced in.
    fn zblock() -> Policy {
        Policy {
            zstride: Some(supdb::ZStride::Off),
            zstride_room: Some(false),
            zstride_convert: Some(false),
            zaskdropped: Some(false),
            zhotbeside: Some(false),
            zdriveend: Some(false),
            zcrossraw: Some(false),
            zdropagain: Some(false),
            zconvdrop: Some(false),
            zsparse: Some(false),
            ..Policy::default()
        }
    }

    /// `supdb-nocachezpages`: the nocache policy with the form forced.
    fn nocache_zpages() -> Policy {
        Policy {
            block_cache: false,
            zpages: true,
            ..Policy::default()
        }
    }

    /// `supdb-nocachezpagesprefetch`: a walk's pages asked for ahead.
    fn nocache_zpages_prefetch() -> Policy {
        Policy {
            zpages_prefetch: true,
            ..Policy::nocache_zpages()
        }
    }

    /// `supdb-nocachezstride`: the stride form forced beside the block form.
    fn nocache_zstride() -> Policy {
        Policy {
            zstride: Some(supdb::ZStride::Forced),
            ..Policy::nocache_zpages()
        }
    }

    /// `supdb-nocachezstrideprefetch`: `supdb-nocachezpagesprefetch` with the
    /// stride form forced, and so `supdb-nocachezstride` with the ask.
    fn nocache_zstride_prefetch() -> Policy {
        Policy {
            zstride: Some(supdb::ZStride::Forced),
            ..Policy::nocache_zpages_prefetch()
        }
    }

    /// `supdb-cache64tofitzpages`: the forced form beside the block cache.
    fn cache64_tofit_zpages() -> Policy {
        Policy {
            budget: 64 << 20,
            tofit: true,
            zpages: true,
            zdropraw: Some(false),
            ..Policy::default()
        }
    }

    /// `supdb-cache64tofitzstride`: the stride form forced beside it.
    fn cache64_tofit_zstride() -> Policy {
        Policy {
            zstride: Some(supdb::ZStride::Forced),
            ..Policy::cache64_tofit_zpages()
        }
    }

    /// `supdb-cache64tofitzstrideprefetch`: and a walk's pages asked ahead.
    fn cache64_tofit_zstride_prefetch() -> Policy {
        Policy {
            zpages_prefetch: true,
            ..Policy::cache64_tofit_zstride()
        }
    }

    /// `supdb-zpages`: the default with the block-coded form forced, and
    /// nothing else moved: its cache, its budget and the drop of the raw
    /// pages stay the engine's.
    fn zpages_forced() -> Policy {
        Policy {
            zpages: true,
            ..Policy::default()
        }
    }

    /// `supdb-zpagesrecordraw`: the same with the record coding.
    fn zpages_record_raw_forced() -> Policy {
        Policy {
            zrawtails: true,
            ..Policy::zpages_forced()
        }
    }

    /// `supdb-zstrideforced`: the same with the stride form.
    fn zstride_forced() -> Policy {
        Policy {
            zstride: Some(supdb::ZStride::Forced),
            ..Policy::zpages_forced()
        }
    }

    /// `supdb-cache64tofitzpagesdrop`: `supdb-cache64tofitzpages` with the
    /// raw pages a form file serves dropped from the page cache.
    fn cache64_tofit_zpages_drop() -> Policy {
        Policy {
            zdropraw: Some(true),
            ..Policy::cache64_tofit_zpages()
        }
    }

    /// `supdb-cache64tofitzstridedrop`: the stride form forced beside it.
    fn cache64_tofit_zstride_drop() -> Policy {
        Policy {
            zstride: Some(supdb::ZStride::Forced),
            ..Policy::cache64_tofit_zpages_drop()
        }
    }
}

/// The shapes before a cipher arm keeps of the cipher's own knobs
/// (`StoreCipher`), each the policy's field of the same name.
#[derive(Clone, Copy, Default)]
struct CipherShape {
    merge_stream: bool,
}

/// The encryption an arm's store is under: the kernel's key for the arm
/// that asks for it, a cipher of the suite's for the cipher arms (with the
/// cache the arm bounds it to), and none for the rest. One way or neither:
/// the engine takes one choice, and no arm is under both. A cipher arm in
/// a suite built without its `cipher` feature, which links the engine as it
/// ships, is refused by name (`CIPHER_REFUSED`), never run in the clear.
fn encryption_of(
    dir_key: bool,
    cipher: bool,
    cipher_cache: u64,
    shape: CipherShape,
) -> Res<supdb::Encryption> {
    Ok(match (dir_key, cipher) {
        (true, _) => supdb::Encryption::Kernel(supdb::DirKey::new([0x5a; 32])),
        #[cfg(feature = "cipher")]
        (false, true) => {
            let c = supdb::StoreCipher::new(Gcm::new(), Gcm::of)
                .merges_beside_cache(shape.merge_stream);
            supdb::Encryption::Cipher(match cipher_cache {
                0 => c,
                bytes => c.cache_bytes(bytes),
            })
        }
        #[cfg(not(feature = "cipher"))]
        (false, true) => {
            let _ = (cipher_cache, shape.merge_stream);
            return Err(CIPHER_REFUSED.to_string());
        }
        (false, false) => supdb::Encryption::None,
    })
}

/// The refusal of a cipher arm by a suite built without its `cipher`
/// feature: the engine it links has no cipher.
pub const CIPHER_REFUSED: &str = "the arm keeps its store under a cipher, and this build of the \
     suite links supdb without its `cipher` feature: build the suite with `--features cipher` to \
     run it";

impl Supdb {
    /// The commit of a batch of `n` puts or deletes. Where each write is seen
    /// as it is made (`supdb-heldpartinplace`) it shows nothing and is the store's
    /// upkeep alone, made once in `UPKEEP_EVERY` of them, however many calls
    /// they came in. `write_batch`, which the count by function runs through
    /// (`scripts/cost.sh`), commits at each call in every arm.
    fn committed(&mut self, n: usize) -> Res<()> {
        if self.inplace {
            self.uncommitted += n;
            if self.uncommitted < UPKEEP_EVERY {
                return Ok(());
            }
            self.uncommitted = 0;
        }
        let db = self.db.as_mut().ok_or("db closed")?;
        db.commit().map_err(|e| e.to_string())
    }

    pub fn create(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(path, Policy::default())
    }
    /// `supdb` with its commits written and not synced, and nothing else
    /// moved: what `lmdb-nosync-writemap` and `rocksdb-tuned-nosync` are to
    /// their durable arms, and the engine's arm of the buffered guarantee.
    pub fn create_nosync(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                durable: false,
                ..Policy::default()
            },
        )
    }

    pub fn create_ingest(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                partition: false,
                durable: false,
                ..Policy::default()
            },
        )
    }

    /// `supdb` with its directory under a key: every file the store writes
    /// encrypted by the kernel (`Encryption::Kernel`). The pair against
    /// `supdb`, both on a filesystem that can encrypt, differs by the key
    /// and prices what the kernel's encryption costs a store: nothing
    /// where a pass reads the page cache, which holds plaintext, and the
    /// cipher where a page is written back or read in.
    pub fn create_dirkey(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                dir_key: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb` under a cipher the caller supplies (`Encryption::Cipher`).
    pub fn create_cipher(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                cipher: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb-cipher` with a cache of sixty-four mebibytes
    /// (`Policy::cipher_cache`).
    pub fn create_cipher64(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                cipher: true,
                cipher_cache: 64 << 20,
                ..Policy::default()
            },
        )
    }

    /// `supdb-cipher` and `supdb-ingestcipher` with an ordered load
    /// through the log (`Policy::cipher_log`).
    pub fn create_cipherlog(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                cipher: true,
                cipher_log: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb-ingestcipher` with ordered ingest off (`Policy::cipher_log`):
    /// what the runs of an ordered load are priced against under a cipher.
    pub fn create_ingest_cipherlog(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                cipher: true,
                cipher_log: true,
                partition: false,
                durable: false,
                ..Policy::default()
            },
        )
    }

    /// `supdb-ingest` with its log held in the process
    /// (`SyncPolicy::Explicit`): no commit is written, and nothing is
    /// promised of one until the arm's `sync`, which is its drain, as
    /// FASTER's is its checkpoint. The frames a seal makes durable are
    /// dropped unwritten, so a pass that ends in `sync` writes its log to
    /// no file; what the log holds past `cap` it writes, unsynced, the
    /// engine's cap where `None` (`Options::wal_hold_bytes`).
    pub fn create_held(path: &Path, cap: Option<usize>) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                partition: false,
                durable: false,
                held: true,
                holdcap: cap,
                ..Policy::default()
            },
        )
    }

    /// `supdb-cipher` and `supdb-ingestcipher` with the compact form's
    /// controller under a cipher left out (`Policy::cipher_auto`), the
    /// shape before it shipped on: the raw form whatever the store
    /// measures.
    pub fn create_ciphernoauto(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                cipher: true,
                cipher_auto: Some(false),
                ..Policy::default()
            },
        )
    }

    /// `supdb-ingestcipher` with the compact form's controller off
    /// (`Policy::cipher_auto`): a store left in the raw form.
    pub fn create_ingest_ciphernoauto(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                cipher: true,
                cipher_auto: Some(false),
                partition: false,
                durable: false,
                ..Policy::default()
            },
        )
    }

    /// `supdb-cipher` with the controller pinned on and its builds ahead at landing started by the
    /// controller's budget alone (`Policy::cipher_land_model`):
    /// `supdb-cipherautolandmodel`.
    pub fn create_cipherauto_landmodel(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                cipher: true,
                cipher_auto: Some(true),
                cipher_land_model: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb-cipher` with the controller pinned on and its merges reading their inputs beside the
    /// store's cache (`Policy::cipher_merge_stream`):
    /// `supdb-cipherautomergestream`.
    pub fn create_cipherauto_mergestream(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                cipher: true,
                cipher_auto: Some(true),
                cipher_merge_stream: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb-cipher` with the controller pinned on and its merges asking ahead in one window for
    /// every input and over their records alone (`Policy::aheadflat`,
    /// `Options::merge_ahead_shares` off): `supdb-cipherautoaheadflat`.
    pub fn create_cipherauto_aheadflat(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                cipher: true,
                cipher_auto: Some(true),
                aheadflat: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb-cipher` with the controller pinned on and its merges asking nothing ahead of their
    /// walks (`Policy::cipher_merge_apart`): `supdb-cipherautomergeapart`.
    pub fn create_cipherauto_mergeapart(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                cipher: true,
                cipher_auto: Some(true),
                cipher_merge_apart: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb-cipher` with the compact form forced in its block coding
    /// (`ZPages::Always`, the stride form off): `supdb-cipherzpages`, every
    /// partition's form file built at its landing and every read of a
    /// covered partition through it, which is the form priced by itself
    /// under a cipher where `supdb-cipher` prices the controller's
    /// choice of it.
    pub fn create_cipher_zpages(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                cipher: true,
                zpages: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb-cipherzpages` with every build asking for the stride form
    /// (`ZStride::Forced`): `supdb-cipherzstride`, a partition's values
    /// alone at their stride, read through the store's cache by the page
    /// each read asks for. The pair against `supdb-cipher` prices the form
    /// against the raw form under a cipher, and against `supdb-cipherzpages`
    /// against the block coding there; read by the stride counts
    /// (`zpage_stride_*`) and the cache's before its rates.
    pub fn create_cipher_zstride(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                cipher: true,
                zpages: true,
                zstride: Some(supdb::ZStride::Forced),
                ..Policy::default()
            },
        )
    }

    /// `supdb-ingest` under a cipher.
    pub fn create_ingest_cipher(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                cipher: true,
                partition: false,
                durable: false,
                ..Policy::default()
            },
        )
    }

    /// `supdb-ingest` with its directory under a key, as `supdb-dirkey` is
    /// `supdb` with one: the buffered arm's pair.
    pub fn create_ingest_dirkey(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                dir_key: true,
                partition: false,
                durable: false,
                ..Policy::default()
            },
        )
    }

    /// `supdb` with its log held in the process, as `supdb-held` holds
    /// `supdb-ingest`'s: the engine's shape in the bounded roster under
    /// FASTER's promise, a flush partitioning what it sealed. The held arm
    /// leaves that to the background, which no bounded row had run: paired
    /// at ten million keys under 1 GiB it read the lag sweep's scans three
    /// to six times slower than `supdb` with several times its faults, and
    /// a bound killed it at the full rewrite in one of two runs
    /// (`bench ab --arms supdb-held,supdb --size 10000000 --bound
    /// 1073741824 --ops-div 10 --reps 1 --passes load,lag`).
    pub fn create_held_part(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                durable: false,
                held: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb-heldnfinline` with its live table written by every thread's
    /// handle (`Options::shared_writers`), in the shape `shape` names
    /// (`SharedShape`).
    pub fn create_held_shared(path: &Path, shape: SharedShape) -> Res<Supdb> {
        let SharedShape {
            big,
            capindex,
            asym,
            nomarks,
        } = shape;
        Supdb::with_policy(
            path,
            Policy {
                partition: false,
                durable: false,
                held: true,
                noframes: true,
                block_cache: false,
                upkeep: Some(supdb::Upkeep::Inline),
                shared: true,
                sharedbig: big,
                sharedcapindex: capindex,
                sharednomarks: nomarks,
                asympin: asym,
                ..Policy::default()
            },
        )
    }

    /// An arm: `supdb-ingest` whose `sync` is the durable write
    /// and nothing more -- the WAL's frames written and synced, the
    /// memtable left where it is -- with the seal and the partitioning
    /// left to the background.
    pub fn create_ingest_sync(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                partition: false,
                drain: false,
                durable: false,
                ..Policy::default()
            },
        )
    }

    /// `supdb-ingest` with its flush leaving the pieces as they are, the
    /// shape before `Options::flush_schedules`, priced against the arm in
    /// one process.
    pub fn create_ingest_leave(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                partition: false,
                durable: false,
                leave: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb-ingest` with the segment work driven inline by the writer,
    /// as before `Options::publish_in_background`.
    pub fn create_ingest_inline(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                partition: false,
                durable: false,
                inlinemaint: true,
                ..Policy::default()
            },
        )
    }

    /// An arm: `supdb-ingestsync` -- `sync` the durable write, with
    /// the tail of a store no partition was made for handed to a seal it
    /// does not wait for -- and the store partitioned by the segment work
    /// once anything reads it (`Options::adaptive_shape`).
    pub fn create_ingest_shape(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                partition: false,
                drain: false,
                durable: false,
                shape: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb` whose segments are written in 2 MB pieces, the shape
    /// before `SegmentOptions::write_piece` was a megabyte.
    pub fn create_pmd(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                pmd: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb-ingest` whose segments are written in 2 MB pieces, as
    /// `supdb-pmd`: the arm whose ordered load writes its segment on the
    /// commit path without a sync between pieces.
    pub fn create_ingest_pmd(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                partition: false,
                durable: false,
                pmd: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb` whose upkeep thread converts every dense form a fill
    /// meets, yielding to no commit: the shape before the yield.
    pub fn create_noyield(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                noyield: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb-ingest` whose fill never yields, as `supdb-noyield`.
    pub fn create_ingest_noyield(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                partition: false,
                durable: false,
                noyield: true,
                ..Policy::default()
            },
        )
    }

    /// DIAGNOSTIC: `supdb` with no trim (`Options::forms_trim_bytes`
    /// zero), so the forms the block cache sheds stay with the allocator and
    /// the builds after them fault no fresh page -- the bound on what the
    /// churn's faults cost, not a shape to ship, since what the allocator
    /// keeps is page cache the store cannot have.
    pub fn create_notrim(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                notrim: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb` whose hot-raw policy asks for a release where the form files
    /// and the raw partitions together would stay within the fill line of
    /// the budget (`Options::zpages_hot_raw_slack` off): the shape before
    /// the ask into the group's unused memory.
    pub fn create_zhotline(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                zhotline: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb` whose hot-raw room leaves five percent of the budget for
    /// the process's growth instead of ten (`Options::zpages_hot_growth_pct`).
    pub fn create_zhotgrowth5(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                zhotgrowth5: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb` whose point reads through a form file ask for the filter's
    /// block at their start and search the fence while it comes in
    /// (`Options::zpages_filter_ahead` on).
    pub fn create_zfilterahead(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                zfilterahead: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb-nocachezpages` with the filter asked ahead of the fence
    /// (`Options::zpages_filter_ahead` on).
    pub fn create_nocache_zpages_filterahead(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                block_cache: false,
                zpages: true,
                zfilterahead: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb` whose point reads through a form file ask no filter
    /// (`Options::zpages_point_filter` off).
    pub fn create_znofilter(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                znopointfilter: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb-zblock` with every build of a form file asking for the stride
    /// form (`Options::zpages_stride` at `Forced`) and nothing else moved:
    /// `supdb-zstride`, the stride form under the controller, which buys,
    /// drops, syncs, asks back and rewarms its files as it does the block
    /// form's. The forced stride arms have none of that lifecycle, so this
    /// is the arm that says what the form reads where the controller owns
    /// it.
    pub fn create_zstride(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                zstride: Some(supdb::ZStride::Forced),
                ..Policy::zblock()
            },
        )
    }

    /// The block form alone under the controller, the stride form's seven
    /// options pinned off (`Policy::zblock`): `supdb-zblock`, the engine
    /// before the three about the load's end that it ships now, and the
    /// arm the stride form's arms are priced over.
    pub fn create_zblock(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(path, Policy::zblock())
    }

    /// `supdb-zblock` whose drop of a served partition's ordered index is
    /// made again a second later (`Options::zpages_drop_again`):
    /// `supdb-zdropagain`, the second drop on the block form's engine,
    /// where it was priced, without the options about the load's end.
    pub fn create_zdropagain(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                zdropagain: Some(true),
                ..Policy::zblock()
            },
        )
    }

    /// `supdb` whose handles keep their memos of decoded groups in slabs
    /// of their own, a cell a group, unmapped as each handle drops
    /// (`Options::zpages_memo_slab`): `supdb-zmemoslab`.
    pub fn create_zmemoslab(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                zmemoslab: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb` kept in one file (`Options::one_file`): its segments, their
    /// ordered indexes and their form files extents of one data file,
    /// which a merge's retired inputs are room in where a store of files
    /// frees them. `supdb-onefile`.
    pub fn create_onefile(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                onefile: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb-cipher` kept in one file (`Options::one_file` beside
    /// `Encryption::Cipher`): its envelopes extents of one data file,
    /// which a merge's retired inputs are room in where a store of files
    /// frees them. `supdb-cipheronefile`.
    pub fn create_cipher_onefile(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                cipher: true,
                onefile: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb-ingestcipher` kept in one file, the controller pinned on:
    /// `supdb-ingestcipherautoonefile`.
    pub fn create_ingest_cipherauto_onefile(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                cipher: true,
                cipher_auto: Some(true),
                onefile: true,
                partition: false,
                durable: false,
                ..Policy::default()
            },
        )
    }

    /// `supdb-ingest` as `supdb-onefile`.
    pub fn create_ingest_onefile(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                partition: false,
                durable: false,
                onefile: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb-zstridealldropagain` with the same
    /// (`Options::zpages_memo_slab`): `supdb-zstrideallslab`, the stride
    /// form's arm with what its readers' handles held given back as they
    /// drop, under a bound where that is the room its files are short of.
    pub fn create_zstride_all_slab(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                zstride: Some(supdb::ZStride::Forced),
                zstride_room: Some(true),
                zstride_convert: Some(true),
                zaskdropped: Some(true),
                zhotbeside: Some(true),
                zdriveend: Some(true),
                zcrossraw: Some(true),
                zdropagain: Some(true),
                zmemoslab: true,
                ..Policy::zblock()
            },
        )
    }

    /// The engine with the stride form's sparse variant
    /// (`Options::zpages_stride_sparse`): `supdb-zsparse`, where a partition
    /// whose keys are numbers with gaps between them is held with its
    /// keys' numbers beside its values and read by a search of them, and
    /// one whose keys are a whole run as `supdb` holds it.
    pub fn create_zsparse(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                zsparse: Some(true),
                ..Policy::default()
            },
        )
    }

    /// `supdb-zsparse` whose builds ask for the sparse form where they are
    /// made, before any reader (`Options::zpages_stride_sparse_waits`
    /// off): `supdb-zsparsebuild`, the ask as the stride form's own is
    /// made, which leaves no conversion to the first readers where the
    /// store whole comes to fit the form and a conversion back for every
    /// partition where it does not.
    pub fn create_zsparse_build(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                zsparse: Some(true),
                zsparsewaits: Some(false),
                ..Policy::default()
            },
        )
    }

    /// `supdb-zsparsebuild` whose walks of a sparse form step a key by
    /// writing the next key's field where it lies
    /// (`Options::zpages_stride_step_direct`): `supdb-zsparsebuildstep`,
    /// the one option more, priced where every partition is in the form.
    pub fn create_zsparse_build_step(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                zsparse: Some(true),
                zsparsewaits: Some(false),
                zstridestep: Some(true),
                ..Policy::default()
            },
        )
    }

    /// The engine whose block-path cursor over a form file steps the fence
    /// to the next entry where its walk ran off the end of one
    /// (`Options::zpages_cursor_steps`): `supdb-zcursorsteps`, beside
    /// `supdb`, whose cursor searches the fence by rank at every page.
    pub fn create_zcursor_steps(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                zcursorsteps: Some(true),
                ..Policy::default()
            },
        )
    }

    /// The engine whose bounds walks read the record at every boundary
    /// whose head is not the whole of its key (`Options::bounds_by_heads`
    /// off): `supdb-boundsbyrecord`, beside `supdb`, whose walks place a
    /// boundary by its head and read the record only on a tie.
    pub fn create_bounds_by_record(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                boundsheads: Some(false),
                ..Policy::default()
            },
        )
    }

    /// The engine whose landings near reads walk their pieces' bounds
    /// whoever stands to read them (`Options::land_bounds_read` off):
    /// `supdb-landboundsalways`, beside `supdb`, whose landings leave them
    /// while the writer keeps no block forms and no handle is live.
    pub fn create_land_bounds_always(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                landboundsread: Some(false),
                ..Policy::default()
            },
        )
    }

    /// The engine with no third merge in a stretch of writes nobody reads
    /// (`Options::merge_parallel_quiet` zero): `supdb-quiet0`, beside
    /// `supdb`.
    pub fn create_quiet0(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                mergequiet: Some(0),
                ..Policy::default()
            },
        )
    }

    /// Both of the bounds' options off (`Options::bounds_by_heads`,
    /// `Options::land_bounds_read`): `supdb-boundsold`, beside `supdb`.
    pub fn create_bounds_old(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                boundsheads: Some(false),
                landboundsread: Some(false),
                ..Policy::default()
            },
        )
    }

    /// `supdb-zstrideall` whose conversions drop their files as they
    /// write them and have them asked back
    /// (`Options::zpages_convert_drops_output`): `supdb-zstrideallcdrop`,
    /// the stride form's arm without the buffer heads its conversions'
    /// files carried under a bound where it converts.
    pub fn create_zstride_all_cdrop(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                zstride: Some(supdb::ZStride::Forced),
                zstride_room: Some(true),
                zstride_convert: Some(true),
                zaskdropped: Some(true),
                zhotbeside: Some(true),
                zdriveend: Some(true),
                zcrossraw: Some(true),
                zconvdrop: Some(true),
                ..Policy::zblock()
            },
        )
    }

    /// `supdb-zstrideall` with the same (`Options::zpages_drop_again`):
    /// `supdb-zstridealldropagain`, the second drop where the load is
    /// built in the stride form and the group is under its limit until
    /// late, which is where the indexes dirty at their first drop stayed.
    pub fn create_zstride_all_dropagain(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                zstride: Some(supdb::ZStride::Forced),
                zstride_room: Some(true),
                zstride_convert: Some(true),
                zaskdropped: Some(true),
                zhotbeside: Some(true),
                zdriveend: Some(true),
                zcrossraw: Some(true),
                zdropagain: Some(true),
                ..Policy::zblock()
            },
        )
    }

    /// `supdb-zstride` whose builds ask for the stride form only where the
    /// store in it fits the room at the build
    /// (`Options::zpages_stride_room`): `supdb-zstrideroom`. A rewriting
    /// burst's pieces and the process's own growth take from the room, so
    /// the outputs built while they stand come out in the block form.
    pub fn create_zstride_room(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                zstride: Some(supdb::ZStride::Forced),
                zstride_room: Some(true),
                ..Policy::zblock()
            },
        )
    }

    /// `supdb-zblock` whose partitions are built in the block form as they
    /// are and converted to the stride form, and back, while they serve
    /// (`Options::zpages_stride` at `Chosen` with
    /// `Options::zpages_stride_convert`): `supdb-zstrideconv`. The moves
    /// are the ones the reads and the room pay for, by the engine's model
    /// of what each form costs.
    pub fn create_zstride_conv(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                zstride: Some(supdb::ZStride::Chosen),
                zstride_convert: Some(true),
                ..Policy::zblock()
            },
        )
    }

    /// `supdb-zstrideroom` with the conversion
    /// (`Options::zpages_stride_convert`): `supdb-zstrideroomconv`. The
    /// builds ask for the stride form where the store in it fits the room,
    /// and a served partition is moved between the forms as the room and
    /// its reads move.
    pub fn create_zstride_room_conv(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                zstride: Some(supdb::ZStride::Forced),
                zstride_room: Some(true),
                zstride_convert: Some(true),
                ..Policy::zblock()
            },
        )
    }

    /// `supdb-zblock` with a form file its build dropped asked back whole
    /// where the build is taken in past the selector's line
    /// (`Options::zpages_ask_dropped`): `supdb-zaskdropped`.
    pub fn create_zaskdropped(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                zaskdropped: Some(true),
                ..Policy::zblock()
            },
        )
    }

    /// `supdb-zstrideroomconv` with a form file its build dropped asked
    /// back whole (`Options::zpages_ask_dropped`):
    /// `supdb-zstrideroomconvask`.
    pub fn create_zstride_room_conv_ask(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                zstride: Some(supdb::ZStride::Forced),
                zstride_room: Some(true),
                zstride_convert: Some(true),
                zaskdropped: Some(true),
                ..Policy::zblock()
            },
        )
    }

    /// `supdb-zstrideroomconvask` with the hot-raw policy beside the
    /// stride form (`Options::zpages_hot_raw_beside_stride`):
    /// `supdb-zstrideroomconvaskhot`.
    pub fn create_zstride_room_conv_ask_hot(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                zstride: Some(supdb::ZStride::Forced),
                zstride_room: Some(true),
                zstride_convert: Some(true),
                zaskdropped: Some(true),
                zhotbeside: Some(true),
                ..Policy::zblock()
            },
        )
    }

    /// `supdb-zblock` with the builder's turn at a job's end
    /// (`Options::zpages_drive_at_job_end`): `supdb-zdriveend`.
    pub fn create_zdriveend(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                zdriveend: Some(true),
                ..Policy::zblock()
            },
        )
    }

    /// `supdb-zblock` with the crossing's ask for the raw pages of the
    /// partitions it has no form file for (`Options::zpages_cross_asks_raw`):
    /// `supdb-zcrossraw`.
    pub fn create_zcrossraw(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                zcrossraw: Some(true),
                ..Policy::zblock()
            },
        )
    }

    /// The engine with a form file its build dropped left to its faults
    /// (`Options::zpages_ask_dropped` off, the two options beside it as
    /// shipped): `supdb-znoaskdropped`, the shape before for that one.
    pub fn create_znoaskdropped(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                zaskdropped: Some(false),
                zdriveend: Some(true),
                zcrossraw: Some(true),
                ..Policy::zblock()
            },
        )
    }

    /// The engine with the builder's turn at the controller's step alone
    /// (`Options::zpages_drive_at_job_end` off): `supdb-znodriveend`.
    pub fn create_znodriveend(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                zaskdropped: Some(true),
                zdriveend: Some(false),
                zcrossraw: Some(true),
                ..Policy::zblock()
            },
        )
    }

    /// The engine whose crossing asks for the form files alone
    /// (`Options::zpages_cross_asks_raw` off): `supdb-znocrossraw`.
    pub fn create_znocrossraw(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                zaskdropped: Some(true),
                zdriveend: Some(true),
                zcrossraw: Some(false),
                ..Policy::zblock()
            },
        )
    }

    /// `supdb-zblock` with the three options that are about the form at
    /// the load's end, none of them the stride form's: a dropped form file
    /// asked back (`Options::zpages_ask_dropped`), the builder's turn at a
    /// job's end (`Options::zpages_drive_at_job_end`) and the crossing's
    /// ask for raw pages (`Options::zpages_cross_asks_raw`):
    /// `supdb-zloadend`.
    pub fn create_zloadend(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                zaskdropped: Some(true),
                zdriveend: Some(true),
                zcrossraw: Some(true),
                ..Policy::zblock()
            },
        )
    }

    /// `supdb-zstrideroomconvaskhot` with the builder's turn at a job's
    /// end and the crossing's ask for raw pages
    /// (`Options::zpages_drive_at_job_end`,
    /// `Options::zpages_cross_asks_raw`): the stride form by the room, its
    /// conversion, the hot-raw policy beside it and `supdb-zloadend`'s
    /// three, `supdb-zstrideall`: every one of the seven pinned on.
    pub fn create_zstride_all(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                zstride: Some(supdb::ZStride::Forced),
                zstride_room: Some(true),
                zstride_convert: Some(true),
                zaskdropped: Some(true),
                zhotbeside: Some(true),
                zdriveend: Some(true),
                zcrossraw: Some(true),
                ..Policy::zblock()
            },
        )
    }

    /// An arm: `supdb` whose commits seal whenever no seal is writing
    /// (`Options::seal_idle`).
    pub fn create_idle(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                idle: true,
                ..Policy::default()
            },
        )
    }

    /// An arm: `supdb-ingestshape` whose commits seal whenever no seal
    /// is writing (`Options::seal_idle`).
    pub fn create_shape_idle(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                partition: false,
                drain: false,
                durable: false,
                shape: true,
                idle: true,
                ..Policy::default()
            },
        )
    }

    /// An arm: `supdb-ingest` with the seal cap off: its memtable
    /// seals at `seal_bytes` whatever the store holds, as it did while the
    /// store stayed one piece and the cap had nothing to take a share of.
    pub fn create_ingest_noseal(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                partition: false,
                durable: false,
                sealcap: Some(0),
                ..Policy::default()
            },
        )
    }

    /// `supdb` in every respect but where the sorted unsealed keys live:
    /// each handle's own, sorted from nothing whenever it goes stale,
    /// which is the shape before they were published in the state. The
    /// pair differs by one option and needs no matching.
    /// `supdb` maintaining at every commit, but settling only: no form
    /// built for an overlaid block and nothing published. Beside `supdb`
    /// it says whether a gain on the threaded scan mix is the settling or
    /// the forms, which the counts say cannot be adoption.
    pub fn create_settle(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                forms: true,
                settle: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb` with the writer's scan snapshot carried across a publish
    /// rather than dropped and sorted again at the next commit due.
    /// Against `supdb` it prices where that work lands: the pass after a
    /// burst, or the burst's own commits.
    pub fn create_snapcarry(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                snapcarry: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb` writing every record with its extent. Against `supdb` it
    /// prices the compact record: sixteen bytes a key of file and what a
    /// scan saves in not reading them. The seal is sized by the data, so
    /// the cadence is not in it.
    pub fn create_fullrec(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                fullrec: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb` with the writer keeping its own upkeep -- the forms and
    /// the snapshot a commit files its writes into -- as before the
    /// thread. Against `supdb` it prices the thread: the lag sweep's pass
    /// after a burst, which the thread files ahead of, and the mixes'
    /// commits and reads, which share the machine with it.
    pub fn create_inline(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                upkeep: Some(supdb::Upkeep::Inline),
                ..Policy::default()
            },
        )
    }

    /// `supdb` whose commits hold for the upkeep thread while reads are
    /// around (`Upkeep::Background(2)`), the default before commits
    /// stopped waiting for it: against `supdb` it prices the hold, the
    /// lag sweep's bursts against the passes after them.
    pub fn create_hold(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                upkeep: Some(supdb::Upkeep::Background(2)),
                ..Policy::default()
            },
        )
    }

    /// `supdb-ingest` whose commits hold for the upkeep, as `supdb-hold`.
    pub fn create_ingest_hold(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                partition: false,
                durable: false,
                upkeep: Some(supdb::Upkeep::Background(2)),
                ..Policy::default()
            },
        )
    }

    /// `supdb` with the forms waiting for a handle the caller made to
    /// have scanned, which is what the engine did before the seal cap made
    /// the fill cheap enough to stop waiting.
    pub fn create_lazyforms(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                lazyforms: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb` with the seal capped only by `seal_bytes`, which is the
    /// shape every arm had before the cap: on a store smaller than the
    /// 32 MiB floor the memtable can hold the whole of it and never seal.
    /// Against `supdb` it prices the cap, and it prices the lag axis and
    /// the load axis together, which is the only way either means
    /// anything. `SEALPCT` pins a different share for a sweep.
    pub fn create_noseal(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                sealcap: Some(
                    std::env::var("SEALPCT")
                        .ok()
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(0),
                ),
                ..Policy::default()
            },
        )
    }

    /// An arm: `supdb` with the merge trigger pinned by `L0TRIG`
    /// (the engine's own when unset): the pieces a range holds before
    /// they are merged into its partition, swept against `supdb`.
    pub fn create_l0(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                l0: Some(
                    std::env::var("L0TRIG")
                        .ok()
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(supdb::Options::default().l0_trigger),
                ),
                ..Policy::default()
            },
        )
    }

    /// `supdb` whose forms are never fitted for want of memory
    /// (`Options::forms_fit_when_short` off): against `supdb` it prices the
    /// fit under a bound, with the in-core shape the same in both.
    pub fn create_nofitshort(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                nofitshort: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb` with its seal and merge threads at the block layer's lowest
    /// best-effort level (`Options::background_io` Low), `supdb-bglow`:
    /// against `supdb` it prices the level on the lag sweep under a bound,
    /// where
    /// the full rewrite's merges read and write gigabytes at the device
    /// inside the pass whose scans fault behind them, and on the loads,
    /// whose seals the class would hold behind the commits' own I/O.
    pub fn create_bglow(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                bglow: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb-nozpages` whose forms are never fitted for want of memory, as
    /// `supdb-nofitshort`: the pair with `supdb-nozpages` prices the fit on
    /// the lag sweep under a bound with no controller in either arm, whose
    /// buy moves a lag pass by more than the fit does.
    pub fn create_nozpages_nofitshort(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                zpages_off: true,
                nofitshort: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb` whose seals write their one-value records a record at a
    /// time, as before: against `supdb` it prices the batched lay on the
    /// durable seals.
    pub fn create_sealputone(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                sealputone: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb-ingest` whose seals write their one-value records a record
    /// at a time, as before: against `supdb-ingest` it prices the batched
    /// lay on the buffered seals.
    pub fn create_ingest_sealputone(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                partition: false,
                durable: false,
                sealputone: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb` timing every scan's phases, as before the clock reads were
    /// gated: against `supdb` it prices the instrument.
    pub fn create_timers(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                timers: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb-ingest` timing every scan's phases, as `supdb-timers`.
    pub fn create_ingest_timers(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                partition: false,
                durable: false,
                timers: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb` whose block cache costs what its forms' buffers allocate
    /// (`Options::forms_to_fit`): against `supdb` it prices the forms
    /// built and grown to fit, and the process's memory they leave.
    pub fn create_tofit(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                tofit: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb-ingest` as `supdb-tofit`.
    pub fn create_ingest_tofit(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                partition: false,
                durable: false,
                tofit: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb-cache256` whose cache is counted and kept to fit
    /// (`Options::forms_to_fit`): against `supdb-cache256` it prices the
    /// budget as a bound on the process, which the arm beside it is not.
    pub fn create_cache256_tofit(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                budget: 256 << 20,
                tofit: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb-cache256tofit` with the cache's bound at 64 MB, the base of
    /// the combined arm below: the Zipfian head's hot blocks are a small
    /// set, and 256 MB of cache beside the compact form did not fit a
    /// 640 MiB bound at five million keys (the cgroup killed the harness
    /// at 650 MB of anonymous memory in the shuffled load).
    pub fn create_cache64_tofit(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                budget: 64 << 20,
                tofit: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb-cache64tofit` with the second form the controller's to
    /// choose: the block cache's merged forms over the hot blocks, kept to
    /// fit 64 MB, beside the compact form for the rest of the store. The
    /// pair against `supdb-nocache` prices the cache under a
    /// bound: what E, A, B and F gain from the merged forms of the Zipfian
    /// head against what the point reads lose to the page cache the cache
    /// displaces; against `supdb-cache64tofit`, what the compact form adds
    /// to the cache arm out of core.
    /// The controller as it was before the drop of the raw pages a form
    /// serves and the builds ahead at landing, both of which the engine
    /// ships on: the `drop` and `dropland` arms are paired against this.
    pub fn create_cache64_tofit_auto_zpages(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                budget: 64 << 20,
                tofit: true,
                zpages_auto: true,
                zdropraw: Some(false),
                zlandpct: Some(0),
                // The settle left to the backlog bound, the shape its
                // `...settlebuilds` pair was priced against.
                settleevery: Some(false),
                settlebuilds: Some(false),
                ..Policy::default()
            },
        )
    }

    /// `supdb-cache64tofitautozpages` with the block cache's budget at 128 MB
    /// (`Options::scan_cache_bytes`), `supdb-cache128tofitautozpages`: the
    /// pair against the default prices the budget on the E mix under the
    /// bound, whose scans build 24,000 forms a pass at 64 MB while the
    /// Zipfian head they start in is about 9 MB of copies.
    pub fn create_cache128_tofit_auto_zpages(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                budget: 128 << 20,
                tofit: true,
                zpages_auto: true,
                zdropraw: Some(false),
                zlandpct: Some(0),
                settleevery: Some(false),
                settlebuilds: Some(false),
                ..Policy::default()
            },
        )
    }

    /// The same with the budget at 256 MB: `supdb-cache256tofitautozpages`.
    pub fn create_cache256_tofit_auto_zpages(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                budget: 256 << 20,
                tofit: true,
                zpages_auto: true,
                zdropraw: Some(false),
                zlandpct: Some(0),
                settleevery: Some(false),
                settlebuilds: Some(false),
                ..Policy::default()
            },
        )
    }

    /// `supdb-cache256tofit` without the trim (`Options::forms_trim_bytes`
    /// zero): against it, the part of the saving that is the allocator's
    /// free pages given back; against `supdb-cache256`, the part that is
    /// the forms' buffers.
    pub fn create_cache256_tofit_notrim(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                budget: 256 << 20,
                tofit: true,
                notrim: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb-cache256tofit` without the budget kept after a patch
    /// (`Options::forms_fit_shed` off): against it, the part of the
    /// saving that is the cache held to its budget through a burst.
    pub fn create_cache256_tofit_noshed(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                budget: 256 << 20,
                tofit: true,
                noshed: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb-cache256tofit` without the sweep at an operation's end
    /// (`Options::forms_fit_sweep` off): against it, the part of the
    /// saving that is the retired snapshots and forms freed when the
    /// operation that retired them ends and not at the next commit.
    pub fn create_cache256_tofit_nosweep(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                budget: 256 << 20,
                tofit: true,
                nosweep: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb` writing its segments in 256 KB pieces
    /// (`SegmentOptions::write_piece`).
    pub fn create_piece256(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                piece256: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb-ingest` as `supdb-piece256`.
    pub fn create_ingest_piece256(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                partition: false,
                durable: false,
                piece256: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb` whose settle files a raw partition's written key by the
    /// ordered index's samples (`Options::settle_lazy_raw` on).
    pub fn create_settlelazyraw(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                settlelazyraw: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb` whose rewarm trims the allocator before it asks for the cold
    /// form files (`Options::zpages_rewarm_trims`).
    pub fn create_rewarmtrim(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                rewarmtrim: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb` with the forms-off rule counting a start in a built form as
    /// a reuse (`Options::scan_forms_off_counts_built`).
    pub fn create_formsoffbuilt(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                formsoffbuilt: Some(true),
                ..Policy::default()
            },
        )
    }

    /// `supdb-ingest` with the drain's sync beside its seal pinned on
    /// (`Options::drain_syncs_beside`, the engine's default): the buffered
    /// drain, whose writes no sync has covered, pays its log's sync beside
    /// its seal and is answered once the seal's files are written, where it waited
    /// for its slot's fdatasync. `supdb-ingestsyncbeside`, the arm it was
    /// priced as; no arm turns the option off.
    pub fn create_ingest_syncbeside(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                partition: false,
                durable: false,
                syncbeside: Some(true),
                ..Policy::default()
            },
        )
    }

    /// `supdb` whose runs of ordered ingest make their file at their
    /// first commit (`Options::run_spare` off), the shape before: the
    /// first fdatasync carries the new inode and the first sync that
    /// acknowledges anything fsyncs the directory for the name.
    /// `supdb-runcreate`.
    pub fn create_runcreate(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                runspare: Some(false),
                ..Policy::default()
            },
        )
    }

    /// `supdb-ingest` as `supdb-runcreate`. `supdb-ingestruncreate`.
    pub fn create_ingest_runcreate(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                partition: false,
                durable: false,
                runspare: Some(false),
                ..Policy::default()
            },
        )
    }

    /// `supdb` whose every flush waits for its seal's fsyncs and slot
    /// (`Options::drain_answers_readable` off), the shape before.
    /// `supdb-drainstrict`.
    pub fn create_drainstrict(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                drainreadable: Some(false),
                ..Policy::default()
            },
        )
    }

    /// `supdb` with the rewarm's look taken at every turn of the segment
    /// work's loop (`Options::zpages_rewarm_every_turn` on): the scans
    /// that end a quiet stretch have their cold form files asked for at
    /// the next turn, not the controller's next step.
    pub fn create_zrewarmturn(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                zrewarmturn: Some(true),
                ..Policy::default()
            },
        )
    }

    /// `supdb` whose writer keeps its block forms out of core whatever its
    /// scans meet (`Options::scan_forms_off_unreused` off).
    pub fn create_formson(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                formson: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb` whose syncing commits' burst batches are lent unpaced
    /// (`Options::upkeep_pace_syncs_bp` at zero).
    pub fn create_nopacesyncs(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                nopacesyncs: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb` whose WAL is pre-written whole when it is made
    /// (`Options::wal_ahead_bytes` zero).
    pub fn create_walprefill(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                walprefill: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb` whose mechanisms for a store out of core read it so where the
    /// compact form is installed (`Options::out_of_core_installed` on).
    pub fn create_oocz(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                oocz: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb` whose syncing pace holds the upkeep thread within five basis
    /// points of the store's keys (`Options::upkeep_pace_syncs_bp` at 5).
    pub fn create_pacesyncs5(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                pacesyncs5: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb` with the upkeep thread's back-off as it was, the shape
    /// before `Options::upkeep_alert`.
    pub fn create_noalert(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                noalert: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb-ingest` as `supdb-noalert`.
    pub fn create_ingest_noalert(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                partition: false,
                durable: false,
                noalert: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb` with the sweep fencing for the pins through `membarrier`
    /// and the pin a plain store (`Options::asym_pins`): against `supdb`
    /// it prices the fence on every read.
    pub fn create_asympin(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                asympin: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb` with the segment work driven inline by the writer, as
    /// before `Options::publish_in_background`: against `supdb` it prices
    /// the thread that lands the seals and merges.
    pub fn create_inlinemaint(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                inlinemaint: true,
                ..Policy::default()
            },
        )
    }

    pub fn create_nosnap(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                snap: false,
                ..Policy::default()
            },
        )
    }
    /// `supdb` in every respect but the read advice, which is pinned to the
    /// kernel's plain readahead. The pair differs by one option and needs no
    /// matching.
    pub fn create_noadvice(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                advice: Some(supdb::ReadAdvice::Normal),
                ..Policy::default()
            },
        )
    }

    /// `supdb` with the read advice pinned to `MADV_RANDOM` for the store's
    /// life (`ReadAdvice::Random`): out of core a scan asks the kernel for
    /// the spans it will walk (`Reader::blocks_willneed`,
    /// `Reader::pieces_willneed`), which the kernel reads whatever the
    /// advice, and the random advice takes away the read-around each fault
    /// adds beside them.
    pub fn create_advicerandom(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                advice: Some(supdb::ReadAdvice::Random),
                ..Policy::default()
            },
        )
    }

    /// `supdb` in every respect but the block cache, off: the merge on
    /// every scan, the shape before the cache, kept as the comparison arm.
    /// The pair differs by one option and needs no matching.
    pub fn create_nocache(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                block_cache: false,
                ..Policy::default()
            },
        )
    }

    /// `supdb-nocache` with a point read of a partition made through its
    /// ordered index rather than its hash (`Options::point_via_ord`):
    /// the pair against `supdb-nocache` differs by that one option and
    /// prices what the hash costs the records' share of the cache out of
    /// core. Chosen by hand, as `ab --arms supdb-nocache,supdb-nocacheordread`.
    pub fn create_nocache_ordread(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                block_cache: false,
                ordread: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb-nocache` with every partition's records also kept in the
    /// second form and a point read or a count of a partition answered
    /// from it (`Options::zpages` forced on): the pair against
    /// `supdb-nocache` differs by that one option and prices what the form
    /// does for a store that does not fit. The form files are built at
    /// `sync`, inside the load window, so this arm's load carries their
    /// build. Chosen by hand, as
    /// `ab --arms supdb-nocache,supdb-nocachezpages`.
    ///
    /// The pair differs by one thing the option does not name: the build
    /// needs the partitions to be final, so this arm's `sync` waits for the
    /// segment work (`Db::zpages_settle` settles before it builds and after),
    /// and `supdb-nocache`'s returns when its flush is answered, with the
    /// manifest slot's fdatasync and the WAL's retirement still to run on the
    /// segment-work thread beside the first reads of its pass. Milliseconds
    /// beside a pass of seconds, and not made equal by making the base arm
    /// wait, which would change an arm the rows are banked on: a pairing is
    /// read with the load's phases beside it (`SUPDB_LOAD_PHASES`), where the
    /// sync is a column of its own.
    pub fn create_nocache_zpages(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(path, Policy::nocache_zpages())
    }

    /// `supdb-nocachezpages` whose build leaves the raw records it read in
    /// the page cache instead of dropping them behind itself
    /// (`Options::zpages_drop_behind` off): the pair against
    /// `supdb-nocachezpages` differs by that one option and prices the drop,
    /// which a build pays in `madvise` and `fadvise` calls a window and which
    /// leaves the raw form cold for the scans that follow it. Chosen by
    /// hand, as `ab --arms supdb-nocachezpages,supdb-nocachezpagesnodrop`,
    /// read by the load's phases, where the build is the closing sync.
    pub fn create_nocache_zpages_nodrop(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                block_cache: false,
                zpages: true,
                zpages_nodrop: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb-nocachezpages` with the warm of a form file after its
    /// attach off (`Options::zpages_warm` off): the pair against
    /// `supdb-nocachezpages` differs by that one option and prices the
    /// warm, a read of each form file once per process that a store
    /// opened on cold form files pays at its settle. Chosen by hand, as
    /// `ab --arms supdb-nocachezpages,supdb-nocachezpagesnowarm`, with a
    /// read pass after the load and the bound set, where the warm is what
    /// stands between the first reads and a cold file.
    pub fn create_nocache_zpages_nowarm(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                block_cache: false,
                zpages: true,
                zpages_nowarm: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb-nocachezpages` with the memo of decoded groups off
    /// (`Options::zpages_memo` off): the pair against `supdb-nocachezpages`
    /// differs by that one option and prices the memo, the decode a read
    /// of a compressed page skips when the thread decoded the page before.
    /// Chosen by hand, as `ab --arms supdb-nocachezpages,supdb-nocachezpagesnomemo`,
    /// on the point-read passes and the C mix, in core and under a bound.
    pub fn create_nocache_zpages_nomemo(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                block_cache: false,
                zpages: true,
                zpages_nomemo: true,
                ..Policy::default()
            },
        )
    }

    /// The forced form with the block cache and its 64 MB budget kept to fit,
    /// `supdb-cache64tofitzpages`: the combined arm's shape with the form
    /// installed from the start whatever the controller would decide, so
    /// that a coding the controller's size model would refuse can be
    /// priced beside it.
    pub fn create_cache64_tofit_zpages(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(path, Policy::cache64_tofit_zpages())
    }

    /// The default with one layout forced on every partition, for the choice
    /// it makes to be read against (`moves`): `supdb-zpages`, and beside it
    /// `supdb-zpagesrecordraw` and `supdb-zstrideforced`. The raw form
    /// alone is `supdb-nozpages`.
    pub fn create_zpages_forced(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(path, Policy::zpages_forced())
    }

    /// `supdb-zpagesrecordraw`: the record coding forced.
    pub fn create_zpages_record_raw_forced(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(path, Policy::zpages_record_raw_forced())
    }

    /// `supdb-zstrideforced`: the stride form forced.
    pub fn create_zstride_forced(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(path, Policy::zstride_forced())
    }

    /// `supdb-cache64tofitzpages` with the stride form forced beside the
    /// block form (`Options::zpages_stride` at `ZStride::Forced`),
    /// `supdb-cache64tofitzstride`: the block cache's reads of a stride
    /// partition, and the merge path's walks over it, go through the form
    /// file's cursor, which stands at a rank there, so the pair against
    /// `supdb-cache64tofitzpages` prices the form under the cache where
    /// `supdb-nocachezstride` prices it under none.
    pub fn create_cache64_tofit_zstride(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(path, Policy::cache64_tofit_zstride())
    }

    /// `supdb-cache64tofitzstride` with a walk's pages asked for ahead
    /// (`Options::zpages_scan_prefetch` on), `supdb-cache64tofitzstrideprefetch`:
    /// the pair against `supdb-cache64tofitzstride`, the ask priced under the
    /// cache as `supdb-nocachezstrideprefetch` prices it under none.
    pub fn create_cache64_tofit_zstride_prefetch(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(path, Policy::cache64_tofit_zstride_prefetch())
    }

    /// `supdb-nocachezpages` under the record coding with every tail stored
    /// raw (`Options::zpages_raw_tails`), `supdb-nocachezpagesrecordraw`: the
    /// form that fits the bound where the stored-whole one does not, a
    /// decode a copy a record.
    pub fn create_nocache_zpages_record_raw(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                block_cache: false,
                zpages: true,
                zrawtails: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb-cache64tofitzpages` under the record coding with every tail
    /// stored raw, `supdb-cache64tofitzpagesrecordraw`.
    pub fn create_cache64_tofit_zpages_record_raw(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                budget: 64 << 20,
                tofit: true,
                zpages: true,
                zrawtails: true,
                zdropraw: Some(false),
                ..Policy::default()
            },
        )
    }

    /// `supdb-cache64tofitzpages` with each partition's raw file and ordered
    /// index dropped from the page cache once its form file serves it
    /// (`Options::zpages_drop_raw`), `supdb-cache64tofitzpagesdrop`: the
    /// room the raw key section and the ordered index held, a fifth of the
    /// files' page cache at five million keys under 640 MiB, given to the
    /// form.
    pub fn create_cache64_tofit_zpages_drop(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(path, Policy::cache64_tofit_zpages_drop())
    }

    /// `supdb-cache64tofitzpagesdrop` with every build of a form file asking
    /// for the stride form (`Options::zpages_stride` at `Forced`),
    /// `supdb-cache64tofitzstridedrop`: the block cache's reads of a stride
    /// partition where the stride files have the room the raw records held.
    /// `supdb-cache64tofitzstride` keeps those records in the page cache, as
    /// its sibling does, and under a bound the stride files fault for the
    /// want of the room.
    pub fn create_cache64_tofit_zstride_drop(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(path, Policy::cache64_tofit_zstride_drop())
    }

    /// `supdb-cache64tofitautozpages` with the raw pages of a partition its
    /// form serves dropped from the page cache (`Options::zpages_drop_raw`),
    /// at the install for the partitions attached while the gate was still
    /// raw, `supdb-cache64tofitautozpagesdrop`: the combined arm with the
    /// forced arm's drop, which the trial and the merges pay for by reading
    /// the pages back.
    pub fn create_cache64_tofit_auto_zpages_drop(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                budget: 64 << 20,
                tofit: true,
                zpages_auto: true,
                zdropraw: Some(true),
                zlandpct: Some(0),
                ..Policy::default()
            },
        )
    }

    /// `supdb-cache64tofitautozpagesdrop` with its form files built ahead,
    /// at the landings, from `pct` percent of the budget
    /// (`Options::zpages_land_pct`), `supdb-cache64tofitautozpagesdropland<pct>`:
    /// the sweep that sets the percent.
    pub fn create_cache64_tofit_auto_zpages_drop_land(path: &Path, pct: u32) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                budget: 64 << 20,
                tofit: true,
                zpages_auto: true,
                zdropraw: Some(true),
                zlandpct: Some(pct),
                ..Policy::default()
            },
        )
    }

    /// `supdb-cache64tofit` with the residency bar kept
    /// past the selector's line (`Options::zpages_land_cold_past` off),
    /// `supdb-cache64tofitautozpagesdropland50coldskip`: a partition found
    /// cold left to the controller's build whatever the store's state.
    pub fn create_cache64_tofit_auto_zpages_drop_land50_cold_skip(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                budget: 64 << 20,
                tofit: true,
                zpages_auto: true,
                zdropraw: Some(true),
                zlandpct: Some(50),
                zcoldskip: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb-cache64tofitautozpagesdrop` with the writer's reads left out of
    /// the controller's census (`Options::zpages_writer_census` off),
    /// `supdb-cache64tofitautozpagesdropnowritercensus`: the census before
    /// it counted the writer's reads, a handle's alone.
    pub fn create_cache64_tofit_auto_zpages_drop_no_writer_census(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                budget: 64 << 20,
                tofit: true,
                zpages_auto: true,
                zdropraw: Some(true),
                znowritercensus: true,
                zlandpct: Some(0),
                ..Policy::default()
            },
        )
    }

    /// `supdb-cache64tofitautozpages` with the same,
    /// `supdb-cache64tofitautozpagessettlebuilds`: the combined arm out of
    /// core, whose block cache runs under a budget, where the fill builds
    /// no form of its own.
    pub fn create_cache64_tofit_auto_zpages_settlebuilds(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                budget: 64 << 20,
                tofit: true,
                zpages_auto: true,
                settleevery: Some(true),
                settlebuilds: Some(true),
                zdropraw: Some(false),
                zlandpct: Some(0),
                ..Policy::default()
            },
        )
    }

    /// `supdb-cache64tofitzpagesrecordraw` with the raw pages dropped behind
    /// the form (`Options::zpages_drop_raw`),
    /// `supdb-cache64tofitzpagesrecordrawdrop`: whether the whole raw-tail
    /// form fits the bound the raw key section and the ordered index no
    /// longer share.
    pub fn create_cache64_tofit_zpages_record_raw_drop(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                budget: 64 << 20,
                tofit: true,
                zpages: true,
                zrawtails: true,
                zdropraw: Some(true),
                ..Policy::default()
            },
        )
    }

    /// `supdb-nocachezpages` with a scan's prefetch of the pages it will
    /// cross (`Options::zpages_scan_prefetch` on): the pair against
    /// `supdb-nocachezpages` differs by that one option and prices the
    /// advice, which out of core brings the walk's pages in behind its
    /// first and in core is a syscall for pages that are there. Chosen by
    /// hand, as `ab --arms supdb-nocachezpages,supdb-nocachezpagesprefetch`,
    /// on the scan passes and the E mix under a bound.
    pub fn create_nocache_zpages_prefetch(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(path, Policy::nocache_zpages_prefetch())
    }

    /// `supdb-nocachezpages` with every form file a build makes the stride
    /// form where the partition qualifies -- its keys one run of numbers at
    /// one width, every record one inline value of one width -- and the
    /// block form in the same call where it does not
    /// (`Options::zpages_stride` at `ZStride::Forced`): the pair against
    /// `supdb-nocachezpages` differs by that one option and prices the
    /// values-only file against the block coding, on C and E at ten million
    /// keys under a bound, read by the stride counts (`zpage_stride_*`)
    /// before its rates. The suite's keys and values are the shape the form
    /// is for, so every partition over the floor is a stride file after the
    /// load, and the pass refuses the arm where none is.
    pub fn create_nocache_zstride(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(path, Policy::nocache_zstride())
    }

    /// `supdb-nocachezstride` with a walk's pages asked for ahead
    /// (`Options::zpages_scan_prefetch` on), `supdb-nocachezstrideprefetch`:
    /// a stride walk asks only behind the block walk's gate, off by default,
    /// so without it a covered scan faults its value pages one at a time.
    /// The pair against `supdb-nocachezstride` prices the ask on the stride
    /// form as `supdb-nocachezpagesprefetch` prices it on the block form.
    pub fn create_nocache_zstride_prefetch(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(path, Policy::nocache_zstride_prefetch())
    }

    /// `supdb-nocachezpages` with no key table
    /// (`Options::zpages_point_keys` off): what the table costs a read of a
    /// key never read before, in core where nothing else moves.
    pub fn create_nocache_zpages_nopointkeys(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                block_cache: false,
                zpages: true,
                znopointkeys: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb-nocachezpages` whose point reads ask no filter
    /// (`Options::zpages_point_filter` off): what the filter's probe costs a
    /// read of a key the partition holds.
    pub fn create_nocache_zpages_nofilter(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                block_cache: false,
                zpages: true,
                znopointfilter: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb-nocachezpages` with every build left to the settle of the
    /// form rather than started as its partition lands
    /// (`Options::zpages_eager` off): the shape the forced arm's first
    /// sittings were taken with, where the builds are the load's closing
    /// sync. The pair against `supdb-nocachezpages` differs by that one
    /// option and priced the start-at-landing in two sittings (the ordered
    /// load 1.2-1.3x, the shuffled load level), which made it the default.
    /// Chosen by hand, as
    /// `ab --arms supdb-nocachezpages,supdb-nocachezpagessettle`, read by
    /// the load's phases.
    pub fn create_nocache_zpages_settle(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                block_cache: false,
                zpages: true,
                zpages_settle: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb` with the second form off (`Options::zpages` at
    /// `ZPages::Off`), and nothing else moved: `supdb-nozpages`, the raw
    /// form alone, the shape the engine shipped before the controller was
    /// its default. The pair against `supdb` prices the controller in
    /// memory, where it must build nothing and the pair must read level,
    /// and out of core, where it must reach the form.
    pub fn create_nozpages(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                zpages_off: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb-nocache` with the eager entry
    /// (`Options::zpages_build_eager`): the controller buys the form at
    /// SUSPECT on the model's prediction once the sampler has priced it
    /// and the partitions have stood for the settle, instead of after the
    /// rent. The pair against `supdb-nocache` differs by that one
    /// option and prices, under a bound, the read passes the rent's wait
    /// leaves raw against what an eager build costs the load. Chosen by
    /// hand, as `ab --arms supdb-nocache,supdb-nocacheautozpageseager
    /// --bound ...`.
    pub fn create_nocache_auto_zpages_eager(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                block_cache: false,
                zpages_auto: true,
                zpages_buildeager: true,
                ..Policy::default()
            },
        )
    }

    /// `supdb` with the block cache bounded at 256 MB, the budget
    /// `rocksdb-tuned-cache256` runs its block cache on. Below the bound
    /// the two arms of the engine are one.
    pub fn create_cache256(path: &Path) -> Res<Supdb> {
        Supdb::with_policy(
            path,
            Policy {
                budget: 256 << 20,
                ..Policy::default()
            },
        )
    }

    fn with_policy(path: &Path, policy: Policy) -> Res<Supdb> {
        // A dry open (`shape_of`): the arm's shape taken below, and
        // nothing made. The tests' alone: a binary the suite times has
        // none of it.
        #[cfg(test)]
        let dry = DRY.with(|d| d.get());
        #[cfg(not(test))]
        let dry = false;
        let Policy {
            dir_key,
            cipher,
            cipher_auto,
            cipher_cache,
            cipher_log,
            cipher_land_model,
            cipher_merge_apart,
            cipher_merge_stream,
            partition,
            drain,
            advice,
            block_cache,
            durable,
            budget,
            forms,
            snap,
            settle,
            sealcap,
            l0,
            asympin,
            inlinemaint,
            heldfiles,
            heldrunout,
            mmapthr,
            nofitshort,
            bglow,
            settleformnear,
            settlegallop,
            settlepatchwhole,
            settleconvertquiet,
            settlevaluenear,
            settletablenear,
            headsmapped,
            znopointkeys,
            znopointfilter,
            zfilterahead,
            zbulknoahead,
            zbulkaheadwithin,
            noland,
            noidleplan,
            sealputone,
            timers,
            tofit,
            notrim,
            noshed,
            nosweep,
            piece256,
            settlelazyraw,
            rewarmtrim,
            zrewarmturn,
            drainreadable,
            syncbeside,
            runspare,
            formsoffbuilt,
            formson,
            nopacesyncs,
            pacesyncs5,
            oocz,
            walprefill,
            noalert,
            shape,
            lazyforms,
            snapcarry,
            fullrec,
            upkeep,
            leave,
            idle,
            pmd,
            noyield,
            zhotline,
            zhotgrowth5,
            zhotfillquiet,
            aheadflat,
            copyspan,
            identityblob,
            copythree,
            frozencount,
            noroom,
            applydeaf,
            densefrom,
            convert16,
            settlebuildsfiled,
            ordread,
            zpages,
            zpages_nodrop,
            zpages_nowarm,
            zpages_nomemo,
            zpages_prefetch,
            zpages_settle,
            zpages_auto,
            zpages_off,
            zpages_buildeager,
            zrawtails,
            zdropraw,
            zlandpct,
            znowritercensus,
            zcoldskip,
            settleevery,
            settlebuilds,
            zstride,
            zstride_room,
            zstride_convert,
            zaskdropped,
            zhotbeside,
            zdriveend,
            zcrossraw,
            zdropagain,
            zconvdrop,
            zsparse,
            zsparsewaits,
            zcursorsteps,
            boundsheads,
            landboundsread,
            mergequiet,
            zstridestep,
            onefile,
            zmemoslab,
            held,
            holdcap,
            noframes,
            indexzeropage,
            put_log,
            key_firstread,
            inplace,
            shared,
            sharedbig,
            sharedcapindex,
            sharednomarks,
            ownhandle,
        } = policy;
        // A store that takes each write by itself, from any handle.
        let by_write = inplace || ownhandle || shared;
        // The table it makes on demand for those writes is sized as the big
        // shared arm's is, from the store's keys, so that it holds the store
        // as FASTER's log does.
        let shares_big = by_write && !shared;
        // What the engine ships, so an arm that pins nothing inherits it
        // rather than restating it and drifting from it.
        let base_seal_max_pct = supdb::Options::default().seal_max_pct;
        if !dry {
            std::fs::create_dir_all(path).map_err(|e| e.to_string())?;
        }
        // Checksums off in the segments, because LMDB has none and the axis
        // can be matched: `check_matched` refuses a group whose arms differ
        // on it.
        let opts = supdb::Options {
            segment: supdb::SegmentOptions {
                checksums: false,
                compact_records: !fullrec,
                write_piece: if pmd {
                    2 << 20
                } else if piece256 {
                    256 << 10
                } else {
                    supdb::SegmentOptions::default().write_piece
                },
                ..Default::default()
            },
            // The engine's own defaults: 32 MB seals over 64 MB partitions,
            // the seal growing with the store past that floor as the
            // engine's default has it, since a fixed seal at thirty million
            // keys left level-0 at 24 pieces a range.
            // Few partitions is not an accident of the benchmark, it is the
            // operating point the design is FOR: measured, the same data read
            // at 1.19x of LMDB in one segment and 0.77x spread over eight,
            // and the seal-size sweep found seal size and partition size had to
            // be set apart -- 32 MB seals ingest 1.129x over 64 MB at the
            // same device bytes once the partitions stay at 64 MB, where
            // coupled they multiplied and cost every read. An 8 MB seal was
            // tried here once to make the level machinery work harder, and
            // all it measured was the engine at a shape it should not be
            // run in.
            seal_bytes: 32 << 20,
            partition_bytes: Some(64 << 20),
            // SUPDB_NO_FLUSH_PARTITION trades the read lead for ingest:
            // the flush stops partitioning what it sealed and leaves that
            // to background compaction. Both arms are measured rather than
            // argued about.
            partition_on_flush: partition,
            // The option and nothing beside it: the budget stays at the
            // engine's default, so the arm's memory over the ladder is the
            // option's own and a row's figure describes what a user gets.
            scan_block_cache: block_cache,
            scan_cache_bytes: budget,
            // The sorted unsealed keys published in the state and carried
            // forward, or each handle's own sorted from nothing: the
            // engine's arm, priced here. A run short of current is carried
            // forward rather than taken as it stands.
            share_snapshot: snap,
            // Zero maintains the forms at every commit whoever is
            // reading; the engine's default waits for a caller's handle.
            // `supdb` inherits what the engine ships; `supdb-lazyforms`
            // pins the one that waited for a caller's handle.
            forms_from_reader_scans: match (forms, lazyforms) {
                (_, true) => 1,
                (true, _) => 0,
                _ => supdb::Options::default().forms_from_reader_scans,
            },
            commit_forms_build: !settle,
            // The forms carried across a seal, or the table started
            // afresh at every publish as it was.
            forms_convert_yield: !noyield,
            // The upkeep where the arm puts it, or where the engine does.
            upkeep: upkeep.unwrap_or(supdb::Options::default().upkeep),
            held_bursts_lend: !heldfiles,
            held_runs_whole: !heldrunout,
            malloc_mmap_threshold: if mmapthr { 128 << 10 } else { 0 },
            forms_fit_when_short: !nofitshort,
            background_io: if bglow {
                supdb::BackgroundIo::Low
            } else {
                supdb::BackgroundIo::Normal
            },
            settle_form_ahead: if settleformnear {
                0
            } else {
                supdb::Options::default().settle_form_ahead
            },
            settle_seek_ahead: if settlegallop {
                0
            } else {
                supdb::Options::default().settle_seek_ahead
            },
            settle_patch_at_cut: !settlepatchwhole,
            settle_convert_fills: !settleconvertquiet,
            settle_value_ahead: if settlevaluenear {
                0
            } else {
                supdb::Options::default().settle_value_ahead
            },
            settle_table_ahead: if settletablenear {
                0
            } else {
                supdb::Options::default().settle_table_ahead
            },
            heads_owned: !headsmapped,
            zpages_point_keys: !znopointkeys,
            zpages_point_filter: !znopointfilter,
            zpages_filter_ahead: zfilterahead,
            zpages_bulk_ahead: !zbulknoahead,
            zpages_bulk_ahead_within: zbulkaheadwithin,
            merge_plan_idle: !noidleplan,
            seal_lays_runs: !sealputone,
            forms_to_fit: tofit,
            forms_trim_bytes: if notrim {
                0
            } else {
                supdb::Options::default().forms_trim_bytes
            },
            forms_fit_shed: !noshed,
            forms_fit_sweep: !nosweep,
            settle_lazy_raw: settlelazyraw,
            zpages_rewarm_trims: rewarmtrim,
            zpages_rewarm_every_turn: zrewarmturn
                .unwrap_or(supdb::Options::default().zpages_rewarm_every_turn),
            drain_answers_readable: drainreadable
                .unwrap_or(supdb::Options::default().drain_answers_readable),
            drain_syncs_beside: syncbeside.unwrap_or(supdb::Options::default().drain_syncs_beside),
            run_spare: runspare.unwrap_or(supdb::Options::default().run_spare),
            scan_forms_off_counts_built: formsoffbuilt
                .unwrap_or(supdb::Options::default().scan_forms_off_counts_built),
            scan_forms_off_unreused: !formson,
            upkeep_pace_syncs_bp: if nopacesyncs {
                0
            } else if pacesyncs5 {
                5
            } else {
                supdb::Options::default().upkeep_pace_syncs_bp
            },
            out_of_core_installed: oocz,
            wal_ahead_bytes: if walprefill { 0 } else { 1 << 20 },
            upkeep_alert: !noalert,
            // The scan phases timed where the arm asks, or where the
            // counters lines will read them: ten clock reads a scan.
            scan_timers: timers
                || std::env::var_os("SUPDB_LAG_COUNTERS").is_some()
                || std::env::var_os("SUPDB_MIX_COUNTERS").is_some(),
            snapshot_carry: snapcarry,
            // The pieces over a range merged into one piece beside the
            // partition merge, or left for it as the engine has it.
            // The builder started by a publish and installed by a commit,
            // or started by a scan as it is.
            // The forms published for a handle, or at every maintained
            // commit as they were.
            flush_schedules: !leave,
            // The unsealed share past which the maintenance stops, so an
            // arm can maintain whoever is reading without paying for it
            // on a store that is nearly all unmerged.
            // The seal capped by a share of the store, so the memtable
            // cannot hold the whole of a store smaller than the floor.
            seal_max_pct: sealcap.unwrap_or(base_seal_max_pct),
            l0_trigger: l0.unwrap_or(supdb::Options::default().l0_trigger),
            asym_pins: asympin,
            point_via_ord: ordread,
            // The second form forced on for the arm that prices it, and
            // whatever the engine ships for every other.
            zpages: if zpages {
                supdb::ZPages::Always
            } else if zpages_auto {
                supdb::ZPages::Auto
            } else if zpages_off {
                supdb::ZPages::Off
            } else {
                supdb::Options::default().zpages
            },
            zpages_drop_behind: if zpages_nodrop {
                false
            } else {
                supdb::Options::default().zpages_drop_behind
            },
            zpages_warm: if zpages_nowarm {
                false
            } else {
                supdb::Options::default().zpages_warm
            },
            zpages_memo: if zpages_nomemo {
                false
            } else {
                supdb::Options::default().zpages_memo
            },
            zpages_build_eager: zpages_buildeager,
            zpages_raw_tails: zrawtails,
            zpages_drop_raw: zdropraw.unwrap_or(supdb::Options::default().zpages_drop_raw),
            zpages_land_pct: if noland {
                0
            } else {
                zlandpct.unwrap_or(supdb::Options::default().zpages_land_pct)
            },
            zpages_writer_census: !znowritercensus,
            zpages_land_cold_past: !zcoldskip,
            forms_settle_every: settleevery.unwrap_or(supdb::Options::default().forms_settle_every),
            forms_settle_builds: settlebuilds
                .unwrap_or(supdb::Options::default().forms_settle_builds),
            zpages_hot_raw_slack: !zhotline,
            zpages_hot_growth_pct: if zhotgrowth5 { 5 } else { 10 },
            zpages_hot_fill_quiet: zhotfillquiet,
            merge_ahead_shares: !aheadflat,
            copy_prefetch_span: copyspan,
            identity_by_keys: !identityblob,
            copy_packed: !copythree,
            frozen_bytes: if frozencount { usize::MAX } else { 0 },
            seal_room: !noroom,
            settle_apply_looks: !applydeaf,
            forms_convert_from: if densefrom > 0 {
                densefrom
            } else if convert16 {
                0
            } else {
                supdb::Options::default().forms_convert_from
            },
            forms_convert_reads: if densefrom > 0 { conv_reads_env() } else { 0 },
            forms_settle_builds_filed: settlebuildsfiled,
            // The stride form follows the engine, but for an arm that
            // forces the compact form, which prices a form by itself -- the
            // block form unless it names the other, and then that form at
            // every build -- keeps its shape whichever way the engine's
            // default stands.
            zpages_stride: zstride.unwrap_or(if zpages {
                supdb::ZStride::Off
            } else {
                supdb::Options::default().zpages_stride
            }),
            zpages_stride_room: zstride_room
                .unwrap_or(!zpages && supdb::Options::default().zpages_stride_room),
            zpages_stride_convert: zstride_convert
                .unwrap_or(supdb::Options::default().zpages_stride_convert),
            zpages_ask_dropped: zaskdropped.unwrap_or(supdb::Options::default().zpages_ask_dropped),
            zpages_hot_raw_beside_stride: zhotbeside
                .unwrap_or(supdb::Options::default().zpages_hot_raw_beside_stride),
            zpages_drive_at_job_end: zdriveend
                .unwrap_or(supdb::Options::default().zpages_drive_at_job_end),
            zpages_cross_asks_raw: zcrossraw
                .unwrap_or(supdb::Options::default().zpages_cross_asks_raw),
            zpages_drop_again: zdropagain.unwrap_or(supdb::Options::default().zpages_drop_again),
            zpages_convert_drops_output: zconvdrop
                .unwrap_or(supdb::Options::default().zpages_convert_drops_output),
            zpages_stride_sparse: zsparse.unwrap_or(supdb::Options::default().zpages_stride_sparse),
            zpages_stride_sparse_waits: zsparsewaits
                .unwrap_or(supdb::Options::default().zpages_stride_sparse_waits),
            zpages_cursor_steps: zcursorsteps
                .unwrap_or(supdb::Options::default().zpages_cursor_steps),
            bounds_by_heads: boundsheads.unwrap_or(supdb::Options::default().bounds_by_heads),
            land_bounds_read: landboundsread.unwrap_or(supdb::Options::default().land_bounds_read),
            merge_parallel_quiet: mergequiet
                .unwrap_or(supdb::Options::default().merge_parallel_quiet),
            zpages_stride_step_direct: zstridestep
                .unwrap_or(supdb::Options::default().zpages_stride_step_direct),
            one_file: onefile,
            zpages_memo_slab: zmemoslab,
            zpages_scan_prefetch: if zpages_prefetch {
                true
            } else {
                supdb::Options::default().zpages_scan_prefetch
            },
            zpages_eager: if zpages_settle {
                false
            } else {
                supdb::Options::default().zpages_eager
            },
            // Unpinned, the writer must be the one publisher, as it was
            // when the pins were priced: the store refuses the pair.
            publish_in_background: !inlinemaint,
            adaptive_shape: shape,
            seal_idle: idle,
            // Below this the builder declines and the writer fills the
            // forms inline on the commit path instead, which is the
            // comparison the threshold was never measured against.
            // The guarantee the arm's row names, not the engine's default:
            // durable per batch, or frames written per commit and fsynced
            // at `sync`, which is how `lmdb-nosync` and `rocksdb-nosync`
            // buffer.
            sync: if durable {
                supdb::SyncPolicy::Always
            } else if held && noframes {
                // Nothing written at a commit: the guarantee is FASTER's
                // and the arm sits in its row (`Guarantee::Memory`).
                supdb::SyncPolicy::Unlogged
            } else if held {
                // The same of a commit that returned, and a log to write.
                supdb::SyncPolicy::Explicit
            } else {
                supdb::SyncPolicy::EveryN(u32::MAX)
            },
            wal_hold_bytes: holdcap.unwrap_or(supdb::Options::default().wal_hold_bytes),
            index_populated: !indexzeropage,
            key_check: if key_firstread {
                supdb::KeyCheck::AtFirstRead
            } else {
                supdb::Options::default().key_check
            },
            atomicity: if by_write {
                supdb::Atomicity::Write
            } else {
                supdb::Atomicity::Batch
            },
            shared_writers: shared,
            // The big table's sizing for the table a store shares on demand
            // too, which holds the store as FASTER's log does: `shares_big`.
            shared_table_bytes: if sharedbig || shares_big {
                shared_table_bytes()
            } else {
                0
            },
            shared_marks: !sharednomarks,
            shared_index_slots: if (sharedbig && !sharedcapindex) || shares_big {
                shared_index_slots()
            } else {
                0
            },
            // A run of ordered ingest is the one writer's table, which the
            // shared mode has none of.
            direct_ingest: !shared,
            direct_puts: !put_log,
            ..Default::default()
        };
        let opts = match advice {
            Some(a) => supdb::Options {
                read_advice: a,
                ..opts
            },
            None => opts,
        };
        // From here each field is set on its own, behind the flags that ask
        // for it.
        let mut opts = opts;
        // The count's pins (scripts/cost.sh), from the environment it runs
        // the probes under: every seed the store draws, its threads kept
        // from sleeping with no deadline, and the memory it is sized by.
        opts.hash_seed = hash_seed_env();
        opts.idle_sleep = idle_sleep_env();
        opts.memory_budget = memory_budget_env().or(opts.memory_budget);
        // The shapes a store under a cipher is priced against itself in:
        // an ordered load through the log with no run, the shape before,
        // and the compact form's controller on, the shape not shipped.
        if cipher {
            if let Some(on) = cipher_auto {
                opts.zpages_under_cipher = on;
            }
            if cipher_land_model {
                opts.zpages_land_cache_pct = 0;
            }
            if cipher_merge_apart {
                opts.merge_read_ahead_cipher = 0;
            }
            if cipher_log {
                opts.direct_ingest = false;
            }
        }
        // The arm's shape, for a dry open: the engine's options as the arm
        // opens the store, and what the suite does beside them by the arm's
        // policy, the encryption's included.
        #[cfg(test)]
        if dry {
            let beside = format!(
                "dir_key {dir_key} cipher {cipher} cache {cipher_cache} stream {cipher_merge_stream} \
                 drain {drain} durable {durable} ordread {ordread} zpages {zpages} \
                 zpages_settle {zpages_settle} shared {shared} ownhandle {ownhandle}"
            );
            DRY_SHAPE.with(|p| *p.borrow_mut() = Some(format!("{opts:?} | {beside}")));
            return Err(DRY_OPEN.to_string());
        }
        opts.encryption = encryption_of(
            dir_key,
            cipher,
            cipher_cache,
            CipherShape {
                merge_stream: cipher_merge_stream,
            },
        )?;
        // PROBE: `SUPDB_PROBE_FROZEN_BYTES` sets the frozen tables' bytes,
        // the frozen list's allowance, so a store in core takes the waits
        // a bound would give it at a larger rung; never set for a row.
        if let Some(b) = std::env::var("SUPDB_PROBE_FROZEN_BYTES")
            .ok()
            .and_then(|v| v.parse().ok())
        {
            opts.frozen_bytes = b;
        }
        let db = if REOPEN.with(|r| r.get()) {
            if let Some(v) = REOPEN_VERIFY.with(|r| r.get()) {
                opts.key_check = v;
            }
            supdb::Db::open(path, opts)
        } else {
            supdb::Db::create(path, opts)
        }
        .map_err(|e| e.to_string())?;
        Ok(Supdb {
            db: Some(db),
            path: path.to_path_buf(),
            dirkey: dir_key,
            cipher,
            cipher_auto,
            cipher_cache,
            cipher_log,
            cipher_land_model,
            cipher_merge_apart,
            cipher_merge_stream,
            partition,
            drain,
            advice,
            block_cache,
            durable,
            budget,
            snap,
            settle,
            sealcap,
            l0,
            asympin,
            inlinemaint,
            heldfiles,
            heldrunout,
            mmapthr,
            nofitshort,
            bglow,
            settleformnear,
            settlegallop,
            settlepatchwhole,
            settleconvertquiet,
            settlevaluenear,
            settletablenear,
            headsmapped,
            znopointkeys,
            znopointfilter,
            zfilterahead,
            zbulknoahead,
            zbulkaheadwithin,
            noland,
            noidleplan,
            sealputone,
            timers,
            tofit,
            notrim,
            noshed,
            nosweep,
            piece256,
            settlelazyraw,
            rewarmtrim,
            zrewarmturn,
            drainreadable,
            syncbeside,
            runspare,
            formsoffbuilt,
            formson,
            nopacesyncs,
            pacesyncs5,
            oocz,
            walprefill,
            noalert,
            shape,
            lazyforms,
            snapcarry,
            fullrec,
            upkeep,
            leave,
            idle,
            pmd,
            noyield,
            zhotline,
            zhotgrowth5,
            zhotfillquiet,
            aheadflat,
            copyspan,
            identityblob,
            copythree,
            frozencount,
            noroom,
            applydeaf,
            densefrom,
            convert16,
            settlebuildsfiled,
            ordread,
            zpages,
            zpages_nodrop,
            zpages_nowarm,
            zpages_nomemo,
            zpages_prefetch,
            zpages_settle,
            zpages_auto,
            zpages_off,
            zpages_buildeager,
            zrawtails,
            zdropraw,
            zlandpct,
            znowritercensus,
            zcoldskip,
            settlebuilds,
            zstride,
            zstride_room,
            zstride_convert,
            zaskdropped,
            zhotbeside,
            zdriveend,
            zcrossraw,
            zdropagain,
            zconvdrop,
            zsparse,
            zsparsewaits,
            zcursorsteps,
            boundsheads,
            landboundsread,
            mergequiet,
            zstridestep,
            onefile,
            zmemoslab,
            held,
            holdcap,
            noframes,
            indexzeropage,
            put_log,
            key_firstread,
            inplace,
            shared,
            sharedbig,
            sharedcapindex,
            sharednomarks,
            ownhandle,
            own: None,
            uncommitted: 0,
            ord_threads: Default::default(),
        })
    }
}

/// The longest value `consume` copies into its fixed buffer; a longer one
/// goes through the thread's `Sink`.
const SINK_FIXED: usize = 256;
const _: () = assert!(crate::run::VALUE_SIZE <= SINK_FIXED);

thread_local! {
    /// Where a read puts the value it consumes: one per thread, so a
    /// threaded pass copies into buffers no other thread writes, and a
    /// fixed array, with nothing to grow, to borrow or to drop.
    static SINK_BUF: std::cell::UnsafeCell<[u8; SINK_FIXED]> =
        const { std::cell::UnsafeCell::new([0u8; SINK_FIXED]) };
    /// The same for a value longer than `SINK_FIXED`: reused across calls,
    /// so no call allocates once the first has grown it.
    static SINK: std::cell::RefCell<crate::sink::Sink> = const { std::cell::RefCell::new(crate::sink::Sink::new()) };
}

/// The puts and deletes between two commits of the arms whose writes are seen
/// one by one, a commit of theirs being the store's upkeep and nothing a caller
/// sees:
/// `kRefreshInterval` of FASTER's shim, which refreshes its epoch as often.
const UPKEEP_EVERY: usize = 64;

/// Consume a value as a caller does: every byte copied out, into this
/// thread's buffer, where `black_box` keeps the copy from being dropped.
/// Every read and scan of every arm goes through it.
///
/// The reads once summed the lengths of the values they were lent and
/// never read a byte of one, which priced finding a value and not using
/// it, and no caller gets a value to leave it unread. It also priced the
/// layouts unevenly: an LMDB leaf keeps a key beside its value, so the
/// first touch of the value lands on lines the lookup already loaded,
/// while supdb keeps its values in blocks apart from the index, where
/// that touch is a miss of its own -- measured outside the suite, a
/// point read that consumed the value at a hundred bytes read 1.6x of
/// LMDB where the row's read said 2x. The copy is the same bytes on every
/// arm, so what it adds to one arm and not another is where they lay.
///
/// A value of the suite's size (`run::VALUE_SIZE`) is copied at that
/// size, a constant the compiler lays out as a few moves, into a fixed
/// array: the copy and nothing around it. It went into a `Vec` behind a
/// `RefCell` before, a borrow flag, the vector's length and capacity and
/// a call into libc's copy with a run-time length on every value, 25
/// instructions of a point read's 539, which FASTER's arm, copying a
/// constant hundred bytes into an array of its own, never paid.
#[inline]
fn consume(v: &[u8]) -> usize {
    const N: usize = crate::run::VALUE_SIZE;
    if v.len() == N {
        SINK_BUF.with(|s| {
            let p = s.get().cast::<u8>();
            // SAFETY: the buffer is this thread's, `N` bytes of it are in
            // bounds by the assertion beside `SINK_FIXED`, and no borrow
            // of it outlives a call of this module; `v` is a slice an
            // engine lent, never this buffer, so the two cannot overlap.
            unsafe {
                std::ptr::copy_nonoverlapping(v.as_ptr(), p, N);
                std::hint::black_box(std::slice::from_raw_parts(p, N));
            }
        });
    } else {
        consume_any(v);
    }
    v.len()
}

/// `consume` for a value that is not the suite's size: at its own length
/// into the fixed buffer where it fits, and into the thread's `Sink` past
/// that. Apart from the suite's case, so that one stays a branch and a few
/// moves where it is inlined.
#[inline(never)]
fn consume_any(v: &[u8]) {
    if v.len() <= SINK_FIXED {
        SINK_BUF.with(|s| {
            let p = s.get().cast::<u8>();
            // SAFETY: as in `consume`, with `v.len()` bytes in bounds by
            // the test above.
            unsafe {
                std::ptr::copy_nonoverlapping(v.as_ptr(), p, v.len());
                std::hint::black_box(std::slice::from_raw_parts(p, v.len()));
            }
        });
    } else {
        SINK.with(|s| {
            let mut s = s.borrow_mut();
            s.take(v);
            std::hint::black_box(s.holds());
        });
    }
}

/// `consume` for an engine a test of another module makes.
#[cfg(test)]
pub(crate) fn consumed(v: &[u8]) -> usize {
    consume(v)
}

/// Whether this thread's buffer holds `v`, as the `consume` of it leaves
/// it.
fn sink_holds(v: &[u8]) -> bool {
    if v.len() <= SINK_FIXED {
        // SAFETY: read on the thread that owns the buffer, with no call
        // of `consume` in flight.
        SINK_BUF.with(|s| unsafe { (&(*s.get()))[..v.len()] == *v })
    } else {
        SINK.with(|s| s.borrow().holds() == v)
    }
}

/// `supdb` with every scan held as a cursor (`Reader::cursor`) where the
/// default arm gives it a callback, on the writer's handle and the
/// threads' alike: `supdb-cursor`, the same store and every other call
/// handed through to it. The pair against `supdb` prices the cursor's
/// making and its copies over the same store; chosen by hand, as `ab
/// --arms supdb,supdb-cursor`. An engine of its own, so that the suite's
/// read path, which the cost job counts through and holds to the same
/// text on both sides of a count (`scripts/cost.sh`), is the default
/// arm's untouched.
pub struct SupdbCursor {
    inner: Supdb,
    /// The scans made through a cursor on the writer's handle.
    scans: u64,
    /// The threads' handles' scans, summed as each is dropped.
    threads: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

impl SupdbCursor {
    pub fn create(path: &Path) -> Res<SupdbCursor> {
        Ok(SupdbCursor {
            inner: Supdb::create(path)?,
            scans: 0,
            threads: Default::default(),
        })
    }
}

impl Engine for SupdbCursor {
    fn name(&self) -> &'static str {
        "supdb-cursor"
    }
    fn range(&mut self, from: &[u8], n: usize) -> Res<usize> {
        let db = self.inner.db.as_ref().ok_or("db closed")?;
        self.scans += 1;
        supdb_range_cursor(db, from, n)
    }
    fn thread_reader(&self) -> Res<ReaderOpener> {
        let db = self.inner.db.as_ref().ok_or("db closed")?;
        let r = db.reader().map_err(|e| e.to_string())?;
        let tally = self.threads.clone();
        Ok(Box::new(move || {
            Ok(Box::new(CursorReader { r, scans: 0, tally }) as Box<dyn ThreadReader>)
        }))
    }
    // The scans made through a cursor: the writer's handle's and the
    // threads', so the arm shows the path was taken.
    fn counters(&self) -> Vec<(&'static str, f64)> {
        let mut c = self.inner.counters();
        c.push(("cursor_scans", self.scans as f64));
        c.push((
            "cursor_scans_threads",
            self.threads.load(std::sync::atomic::Ordering::Relaxed) as f64,
        ));
        c
    }
    fn features(&self) -> Features {
        self.inner.features()
    }
    fn write_batch(&mut self, items: &[(&[u8], &[u8])]) -> Res<()> {
        self.inner.write_batch(items)
    }
    fn appends(&self) -> bool {
        self.inner.appends()
    }
    fn update_batch(&mut self, items: &[(&[u8], &[u8])]) -> Res<()> {
        self.inner.update_batch(items)
    }
    fn stage_batch(&mut self, items: &[(&[u8], &[u8])]) -> Res<()> {
        self.inner.stage_batch(items)
    }
    fn get(&mut self, key: &[u8]) -> Res<usize> {
        self.inner.get(key)
    }
    fn trail(&self) -> Option<u64> {
        self.inner.trail()
    }
    fn replayed(&self) -> Option<Replayed> {
        self.inner.replayed()
    }
    fn zpage_heat(&self) -> String {
        self.inner.zpage_heat()
    }
    fn forms_by_partition(&self) -> Vec<String> {
        self.inner.forms_by_partition()
    }
    fn forms_drop_reasons(&self) -> String {
        self.inner.forms_drop_reasons()
    }
    fn memory_census(&self) -> Vec<(String, u64)> {
        self.inner.memory_census()
    }
    fn zpages_state(&self) -> Option<ZState> {
        self.inner.zpages_state()
    }
    fn hold_snapshot(&mut self) -> Res<Option<SnapshotHold>> {
        self.inner.hold_snapshot()
    }
    fn reusable_bytes(&self) -> Res<u64> {
        self.inner.reusable_bytes()
    }
    fn thread_writers(&mut self, n: usize) -> Res<Vec<WriterOpener<'_>>> {
        self.inner.thread_writers(n)
    }
    fn memtable_entries(&self) -> Option<u64> {
        self.inner.memtable_entries()
    }
    fn rewrites(&self) -> Option<u64> {
        self.inner.rewrites()
    }
    fn background(&self) -> Vec<(&'static str, u64)> {
        self.inner.background()
    }
    fn sync(&mut self) -> Res<()> {
        self.inner.sync()
    }
    fn settle(&mut self) -> Res<()> {
        self.inner.settle()
    }
    fn compact(&mut self) -> Res<()> {
        self.inner.compact()
    }
    fn fold(&mut self) -> Res<()> {
        self.inner.fold()
    }
    fn size_bytes(&self) -> u64 {
        self.inner.size_bytes()
    }
}

/// One read, whichever handle answers it: the writer's own in `Engine`,
/// under its read-your-writes isolation, or a thread's from `Db::reader`.
fn supdb_get(r: &supdb::Reader, key: &[u8]) -> Res<usize> {
    let mut n = 0usize;
    r.read_all(key, |v| n += consume(v))
        .map_err(|e| e.to_string())?;
    Ok(n)
}

fn supdb_range(r: &supdb::Reader, from: &[u8], n: usize) -> Res<usize> {
    let mut bytes = 0usize;
    r.scan(from, n, |_k, v| bytes += consume(v))
        .map_err(|e| e.to_string())?;
    Ok(bytes)
}

/// `supdb_range` with the scan held as a cursor (`Reader::cursor`).
fn supdb_range_cursor(r: &supdb::Reader, from: &[u8], n: usize) -> Res<usize> {
    let mut bytes = 0usize;
    let mut c = r.cursor(from, n);
    while let Some((_k, v)) = c.next_value().map_err(|e| e.to_string())? {
        bytes += consume(v);
    }
    Ok(bytes)
}

/// A thread's reader on the arm that scans through a cursor: the handle,
/// and its count of cursors handed to the store's when it is dropped,
/// after the thread's clock has stopped.
struct CursorReader {
    r: supdb::Reader,
    scans: u64,
    tally: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

impl Drop for CursorReader {
    fn drop(&mut self) {
        self.tally
            .fetch_add(self.scans, std::sync::atomic::Ordering::Relaxed);
    }
}

impl ThreadReader for CursorReader {
    fn get(&mut self, key: &[u8]) -> Res<usize> {
        supdb_get(&self.r, key)
    }
    fn range(&mut self, from: &[u8], n: usize) -> Res<usize> {
        self.scans += 1;
        supdb_range_cursor(&self.r, from, n)
    }
}

impl ThreadReader for supdb::Reader {
    fn get(&mut self, key: &[u8]) -> Res<usize> {
        supdb_get(self, key)
    }
    fn range(&mut self, from: &[u8], n: usize) -> Res<usize> {
        supdb_range(self, from, n)
    }
}

/// A thread handle's own counts of how its point reads were answered
/// (`Reader::point_lean_reads`, `point_placed_reads`).
fn handle_counters(r: &supdb::Reader) -> Vec<(&'static str, u64)> {
    let (lone, layers) = r.point_lean_reads();
    vec![
        ("lone", lone),
        ("layers", layers),
        ("placed", r.point_placed_reads()),
    ]
}

/// A writer thread's supdb: a `Reader` of its own for the reads, and the
/// store's one writer, shared with the other threads, for the batches and
/// the read-modify-writes' puts.
struct SupdbWriter<'a> {
    db: std::sync::Arc<std::sync::Mutex<&'a mut supdb::Db>>,
    r: supdb::Reader,
    /// This thread's read-modify-writes' puts not yet made (`rmw`), made
    /// under the writer's lock a hundred at a time.
    pending: PendingPuts,
    /// The holds of the writer in which any thread wrote (`make_pending`,
    /// `update_batch`), counted under the lock once the hold's commit is
    /// made: a put read under the count that still stands met no other
    /// thread's write between its read and its put.
    writes: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// The keys each of the last holds wrote (`WriteRing`), taken only
    /// inside a hold of the writer.
    wrote: std::sync::Arc<std::sync::Mutex<WriteRing>>,
    /// The key's newest value as this thread's read found it.
    newest: Vec<u8>,
    /// This thread's puts whose key another thread's write had moved since
    /// the thread's read, made over the writer's read instead
    /// (`make_pending`).
    refused: std::cell::Cell<u64>,
    /// Whether the handle reads the writer's staged batch, as it does from
    /// its first read-modify-write (`rmw`).
    dirty: bool,
}

/// A thread's read-modify-writes' puts in the order it asked them, each a
/// key, the value its read found the key's newest to be (none for a key it
/// read no value of) and the value it puts, end to end in one buffer that is kept, so
/// that a put staged costs no allocation of its own.
#[derive(Default)]
struct PendingPuts {
    bytes: Vec<u8>,
    /// Each put's key, expected value and value, as ranges of `bytes`.
    puts: Vec<PendingPut>,
    /// A bit for each key's hash among the puts: a key whose bit is clear
    /// has none, which spares the walk of the list most reads would make.
    filter: [u64; 16],
}

struct PendingPut {
    key: std::ops::Range<usize>,
    expect: Option<std::ops::Range<usize>>,
    value: std::ops::Range<usize>,
    /// The count of writing holds (`SupdbWriter::writes`) before the read
    /// the put was asked over, or `u64::MAX` where it was asked over this
    /// thread's own put of the key, which is made just before it in the
    /// same hold.
    seen: u64,
}

/// The holds of the writer a `WriteRing` keeps the keys of.
const WRITE_RING: usize = 64;

/// For each of the last `WRITE_RING` holds of the writer in which a thread
/// wrote, by the hold's number, a bit for the hash of each key it wrote, in
/// 4,096 bits: a put whose key no hold since its read set the bit of met no
/// other thread's write of the key, and is made as it is
/// (`SupdbWriter::make_pending`). A bit set by another key only checks a
/// put that needed none.
struct WriteRing {
    slots: Vec<[u64; 64]>,
}

impl WriteRing {
    fn new() -> WriteRing {
        WriteRing {
            slots: vec![[0; 64]; WRITE_RING],
        }
    }

    fn bit(key: &[u8]) -> (usize, u64) {
        let i = ((key_hash(key) >> 40) & 4095) as usize;
        (i >> 6, 1u64 << (i & 63))
    }

    /// Hold `hold`'s keys, over what the hold `WRITE_RING` before it left.
    fn record<'k>(&mut self, hold: u64, keys: impl Iterator<Item = &'k [u8]>) {
        let slot = &mut self.slots[(hold % WRITE_RING as u64) as usize];
        *slot = [0; 64];
        for k in keys {
            let (w, b) = WriteRing::bit(k);
            slot[w] |= b;
        }
    }

    /// Whether no hold after `seen` up to `now` wrote `key`: false where
    /// one may have, and for a read older than the ring holds.
    fn untouched(&self, key: &[u8], seen: u64, now: u64) -> bool {
        if now - seen >= WRITE_RING as u64 {
            return false;
        }
        let (w, b) = WriteRing::bit(key);
        (seen + 1..=now).all(|h| self.slots[(h % WRITE_RING as u64) as usize][w] & b == 0)
    }
}

/// A key's hash, for the writer's filters of keys.
fn key_hash(key: &[u8]) -> u64 {
    let mut h = 0x9E37_79B9_7F4A_7C15u64;
    let (words, rest) = key.as_chunks::<8>();
    for w in words {
        h = (h ^ u64::from_le_bytes(*w)).wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    }
    for &b in rest {
        h = (h ^ u64::from(b)).wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    }
    h
}

/// The bit of `PendingPuts::filter` a key takes.
fn pending_bit(key: &[u8]) -> (usize, u64) {
    let i = (key_hash(key) >> 54) as usize; // ten bits: 1,024 of them
    (i >> 6, 1u64 << (i & 63))
}

impl PendingPuts {
    fn len(&self) -> usize {
        self.puts.len()
    }

    fn push(&mut self, key: &[u8], expect: Option<&[u8]>, value: &[u8], seen: u64) {
        let (w, bit) = pending_bit(key);
        self.filter[w] |= bit;
        let mut span = |b: &[u8]| {
            let at = self.bytes.len();
            self.bytes.extend_from_slice(b);
            at..self.bytes.len()
        };
        let key = span(key);
        let expect = expect.map(&mut span);
        let value = span(value);
        self.puts.push(PendingPut {
            key,
            expect,
            value,
            seen,
        });
    }

    /// The value of this thread's last put of `key` not yet made: what its
    /// own reads take as the key's newest.
    fn newest(&self, key: &[u8]) -> Option<&[u8]> {
        let (w, bit) = pending_bit(key);
        if self.filter[w] & bit == 0 {
            return None;
        }
        self.puts
            .iter()
            .rev()
            .find(|p| &self.bytes[p.key.clone()] == key)
            .map(|p| &self.bytes[p.value.clone()])
    }

    fn clear(&mut self) {
        self.bytes.clear();
        self.puts.clear();
        self.filter = [0; 16];
    }
}

impl ThreadWriter for SupdbWriter<'_> {
    fn get(&mut self, key: &[u8]) -> Res<usize> {
        // A put of this thread's not yet made is the newest it reads.
        if let Some(v) = self.pending.newest(key) {
            return Ok(consume(v));
        }
        supdb_get(&self.r, key)
    }
    fn counters(&self) -> Vec<(&'static str, u64)> {
        let mut c = handle_counters(&self.r);
        c.push(("refused", self.refused.get()));
        c
    }
    fn update_batch(&mut self, items: &[(&[u8], &[u8])]) -> Res<()> {
        // After the read-modify-writes asked before it.
        self.make_pending()?;
        let mut db = self.lock()?;
        let now = self.writes.load(std::sync::atomic::Ordering::Relaxed);
        self.wrote
            .lock()
            .map_err(|_| "a writer thread panicked holding the ring".to_string())?
            .record(now + 1, items.iter().map(|&(k, _)| k));
        db.put_batch(items);
        let done = db.commit().map_err(|e| e.to_string());
        self.writes
            .store(now + 1, std::sync::atomic::Ordering::Release);
        done
    }
    /// A read-modify-write: the key read through this thread's handle,
    /// which takes no lock, and its value put by the writer later, with the
    /// thread's other puts, a hundred at a time in one hold of the writer's
    /// lock, committed as `update_batch` commits a batch, and the rest at
    /// `finish`. The reads go on while another thread's commit syncs, as
    /// they did beside a batched put, and no update is lost: a put whose
    /// key another thread wrote since this thread's read is made over the
    /// writer's own read of the key, under the lock (`make_pending`). The
    /// thread's reads of a key it has put take that put's value as the
    /// newest, so a second read-modify-write of it is made over the first;
    /// the handle reads the writer's staged batch (`Isolation::Dirty`), as
    /// a shared table's handles and FASTER's sessions read every write as
    /// it lands.
    fn rmw(&mut self, key: &[u8], value: &[u8]) -> Option<Res<usize>> {
        if !self.dirty {
            self.r.set_isolation(supdb::Isolation::Dirty);
            self.dirty = true;
        }
        Some((|| {
            let n = if let Some(v) = self.pending.newest(key) {
                let n = consume(v);
                self.newest.clear();
                self.newest.extend_from_slice(v);
                let expect = std::mem::take(&mut self.newest);
                self.pending.push(key, Some(&expect), value, u64::MAX);
                self.newest = expect;
                n
            } else {
                // Read before the read: a hold that wrote after it is one
                // the put must be checked against.
                let seen = self.writes.load(std::sync::atomic::Ordering::Acquire);
                let newest = &mut self.newest;
                let (mut n, mut read) = (0usize, false);
                self.r
                    .read_all(key, |v| {
                        n += consume(v);
                        newest.clear();
                        newest.extend_from_slice(v);
                        read = true;
                    })
                    .map_err(|e| e.to_string())?;
                self.pending
                    .push(key, read.then_some(self.newest.as_slice()), value, seen);
                n
            };
            if self.pending.len() >= crate::run::MIX_BATCH {
                self.make_pending()?;
            }
            Ok(n)
        })())
    }
    fn finish(&mut self) -> Res<()> {
        self.make_pending()
    }
}

impl<'a> SupdbWriter<'a> {
    fn lock(&self) -> Res<std::sync::MutexGuard<'_, &'a mut supdb::Db>> {
        self.db
            .lock()
            .map_err(|_| "a writer thread panicked holding the store".to_string())
    }

    /// This thread's read-modify-writes' puts made, in the order asked,
    /// under one hold of the writer's lock, and committed. A put no other
    /// thread's write of its key can have come after the read of -- asked
    /// over this thread's own put of the key, or of a key no writing hold
    /// since its read wrote (`WriteRing`) -- is made as it is, the runs of
    /// such puts one batch each. Any other is made over the writer's read
    /// of the key, under the lock, where no write can come between the read
    /// and the put, and counted refused where that read is not the
    /// thread's. The hold's keys are recorded and its number counted before
    /// the lock is given back.
    fn make_pending(&mut self) -> Res<()> {
        if self.pending.len() == 0 {
            return Ok(());
        }
        let mut db = self
            .db
            .lock()
            .map_err(|_| "a writer thread panicked holding the store".to_string())?;
        let now = self.writes.load(std::sync::atomic::Ordering::Relaxed);
        let mut ring = self
            .wrote
            .lock()
            .map_err(|_| "a writer thread panicked holding the ring".to_string())?;
        let PendingPuts { bytes, puts, .. } = &self.pending;
        let mut run: Vec<(&[u8], &[u8])> = Vec::new();
        for p in puts {
            let (key, value) = (&bytes[p.key.clone()], &bytes[p.value.clone()]);
            if p.seen == u64::MAX || p.seen == now || ring.untouched(key, p.seen, now) {
                run.push((key, value));
                continue;
            }
            if !run.is_empty() {
                db.put_batch(&run);
                run.clear();
            }
            // Read under the lock, where no other thread's write can come
            // between the read and the put, and put over it: a put whose
            // key moved since this thread's read is counted refused, and
            // made over the writer's read.
            let expect = p.expect.clone().map(|r| &bytes[r]);
            let newest = &mut self.newest;
            let mut read = false;
            db.read_all(key, |v| {
                consume(v);
                newest.clear();
                newest.extend_from_slice(v);
                read = true;
            })
            .map_err(|e| e.to_string())?;
            if read.then_some(newest.as_slice()) != expect {
                self.refused.set(self.refused.get() + 1);
            }
            db.put(key, value);
        }
        if !run.is_empty() {
            db.put_batch(&run);
        }
        drop(run);
        ring.record(now + 1, puts.iter().map(|p| &bytes[p.key.clone()]));
        drop(ring);
        let done = db.commit().map_err(|e| e.to_string());
        self.writes
            .store(now + 1, std::sync::atomic::Ordering::Release);
        drop(db);
        self.pending.clear();
        done
    }
}

/// A writer thread's supdb under the shared live table
/// (`Options::shared_writers`): its `Reader` reads and writes, and the
/// store's one writer, behind a mutex, is taken only to freeze a table the
/// handle found full -- the commit that freezes it, after which the write
/// goes to the fresh table. A batch is its puts: what one put of it
/// writes, every handle's next read sees, as a commit of the one writer's
/// shows.
struct SupdbSharedWriter<'a> {
    db: std::sync::Arc<std::sync::Mutex<&'a mut supdb::Db>>,
    r: supdb::Reader,
    /// The tables this thread found full and froze (`freeze`).
    freezes: std::cell::Cell<u64>,
    /// The time those commits took, in microseconds.
    freeze_us: std::cell::Cell<u64>,
}

impl ThreadWriter for SupdbSharedWriter<'_> {
    fn get(&mut self, key: &[u8]) -> Res<usize> {
        supdb_get(&self.r, key)
    }
    fn counters(&self) -> Vec<(&'static str, u64)> {
        let mut c = handle_counters(&self.r);
        let st = self.r.stats();
        c.push(("lean", st.shared_lean_ops));
        c.push(("rmw_below", st.shared_rmw_below));
        c.push(("rmw_again", st.cond_again));
        c.push(("marked_out", st.shared_marked_out));
        c.push(("freezes", self.freezes.get()));
        c.push(("freeze_us", self.freeze_us.get()));
        c
    }
    fn update_batch(&mut self, items: &[(&[u8], &[u8])]) -> Res<()> {
        for (k, v) in items {
            while !self.r.put(k, v).map_err(|e| e.to_string())? {
                self.freeze()?;
            }
        }
        Ok(())
    }
    /// The handle's own read-modify-write (`Reader::rmw`): one probe of
    /// the live table where it holds the key's whole read, as FASTER's
    /// `Rmw` is one operation, and a read and a put on condition that the
    /// key's newest value is still the one read where it does not, both
    /// again where another thread's write of the key came between.
    fn rmw(&mut self, key: &[u8], value: &[u8]) -> Option<Res<usize>> {
        Some((|| loop {
            // Counted afresh at each try: a try that read through the older
            // sources before its put was refused reads them again.
            let mut n = 0usize;
            if self
                .r
                .rmw(key, value, |v| n += consume(v))
                .map_err(|e| e.to_string())?
            {
                return Ok(n);
            }
            self.freeze()?;
        })())
    }
}

impl SupdbSharedWriter<'_> {
    /// The commit that freezes the table this thread's write found full.
    fn freeze(&self) -> Res<()> {
        self.freezes.set(self.freezes.get() + 1);
        let t = std::time::Instant::now();
        let r = self
            .db
            .lock()
            .map_err(|_| "a writer thread panicked holding the store".to_string())?
            .commit()
            .map_err(|e| e.to_string());
        self.freeze_us
            .set(self.freeze_us.get() + t.elapsed().as_micros() as u64);
        r
    }
}

impl ThreadReader for TallyReader {
    fn get(&mut self, key: &[u8]) -> Res<usize> {
        supdb_get(&self.r, key)
    }
    fn range(&mut self, from: &[u8], n: usize) -> Res<usize> {
        supdb_range(&self.r, from, n)
    }
}

impl Engine for Supdb {
    fn name(&self) -> &'static str {
        // A store under a key is the default or the buffered arm with
        // nothing else changed.
        if self.dirkey {
            return if self.durable {
                "supdb-dirkey"
            } else {
                "supdb-ingestdirkey"
            };
        }
        if self.cipher {
            let zstride = self.zstride == Some(supdb::ZStride::Forced);
            return match self.durable {
                false if self.onefile && self.cipher_auto == Some(true) => {
                    "supdb-ingestcipherautoonefile"
                }
                true if self.onefile => "supdb-cipheronefile",
                true if self.zpages && zstride => "supdb-cipherzstride",
                true if self.zpages => "supdb-cipherzpages",
                true if self.cipher_log => "supdb-cipherlog",
                false if self.cipher_log => "supdb-ingestcipherlog",
                true if self.cipher_auto == Some(true) && self.cipher_land_model => {
                    "supdb-cipherautolandmodel"
                }
                true if self.cipher_auto == Some(true) && self.cipher_merge_apart => {
                    "supdb-cipherautomergeapart"
                }
                true if self.cipher_auto == Some(true) && self.cipher_merge_stream => {
                    "supdb-cipherautomergestream"
                }
                true if self.cipher_auto == Some(true) && self.aheadflat => {
                    "supdb-cipherautoaheadflat"
                }
                true if self.cipher_auto == Some(false) => "supdb-ciphernoauto",
                false if self.cipher_auto == Some(false) => "supdb-ingestciphernoauto",
                true if self.cipher_cache != 0 => "supdb-cipher64",
                true => "supdb-cipher",
                false => "supdb-ingestcipher",
            };
        }
        // The pinned shapes alone name an arm; a field that follows the
        // engine names nothing.
        let zdropraw = self.zdropraw == Some(true);
        let zlandpct = self.zlandpct.unwrap_or(0);
        let zstride = self.zstride == Some(supdb::ZStride::Forced);
        // The guarantee first: an arm that holds its log is no shape of
        // `supdb-ingest`, whose name the fields below would give it.
        if self.held {
            if self.settleconvertquiet {
                return if self.partition {
                    "supdb-heldpartsettleconvertquiet"
                } else {
                    "supdb-heldnfsettleconvertquiet"
                };
            }
            if self.noframes {
                return if self.heldfiles {
                    "supdb-heldfiles"
                } else if self.heldrunout {
                    "supdb-heldrunout"
                } else if self.ownhandle {
                    "supdb-heldhandle"
                } else if self.shared && self.sharedbig && self.sharedcapindex {
                    "supdb-heldsharedbigcapindex"
                } else if self.shared && self.sharedbig && self.asympin {
                    "supdb-heldsharedbigasym"
                } else if self.shared && self.sharedbig && self.sharednomarks {
                    "supdb-heldsharedbignomarks"
                } else if self.shared && self.sharedbig {
                    "supdb-heldsharedbig"
                } else if self.shared {
                    "supdb-heldshared"
                } else if self.inplace && self.partition {
                    "supdb-heldpartinplace"
                } else if self.inplace {
                    "supdb-heldinplace"
                } else if !self.block_cache && self.upkeep == Some(supdb::Upkeep::Inline) {
                    "supdb-heldnfinline"
                } else if !self.block_cache {
                    "supdb-heldnfnocache"
                } else if self.indexzeropage {
                    "supdb-heldindexzeropage"
                } else if self.noalert {
                    "supdb-heldnoalert"
                } else if self.upkeep == Some(supdb::Upkeep::Inline) {
                    "supdb-heldinline"
                } else {
                    "supdb-heldnoframes"
                };
            }
            if self.partition {
                return if self.frozencount {
                    "supdb-heldpartfrozencount"
                } else if self.applydeaf {
                    "supdb-heldpartapplydeaf"
                } else {
                    "supdb-heldpart"
                };
            }
            return match self.holdcap {
                None => "supdb-held",
                Some(c) if c <= 1 << 20 => "supdb-held1m",
                Some(_) => "supdb-held8m",
            };
        }
        if self.indexzeropage {
            return "supdb-indexzeropage";
        }
        if self.put_log {
            return "supdb-putlog";
        }
        if self.key_firstread {
            return "supdb-keyfirstread";
        }
        // Before the budget branch, which would name the policy the cache
        // arm whatever else it carries.
        if self.budget > 0 && self.tofit && self.zpages_auto {
            if self.budget == 128 << 20 {
                return "supdb-cache128tofitautozpages";
            }
            if self.budget == 256 << 20 {
                return "supdb-cache256tofitautozpages";
            }
            return if self.settlebuilds == Some(true) {
                "supdb-cache64tofitautozpagessettlebuilds"
            } else if zdropraw && self.znowritercensus {
                "supdb-cache64tofitautozpagesdropnowritercensus"
            } else if zdropraw && zlandpct == 50 && self.zcoldskip {
                "supdb-cache64tofitautozpagesdropland50coldskip"
            } else if zdropraw && zlandpct > 0 {
                match zlandpct {
                    25 => "supdb-cache64tofitautozpagesdropland25",
                    75 => "supdb-cache64tofitautozpagesdropland75",
                    100 => "supdb-cache64tofitautozpagesdropland100",
                    _ => "supdb-cache64tofitautozpagesdropland",
                }
            } else if zdropraw {
                "supdb-cache64tofitautozpagesdrop"
            } else {
                "supdb-cache64tofitautozpages"
            };
        }
        // The stride form's before every other forced shape, since each of
        // them would also match a store that forces the stride form.
        if self.budget == 64 << 20 && self.tofit && self.zpages && zstride {
            return if zdropraw {
                "supdb-cache64tofitzstridedrop"
            } else if self.zpages_prefetch {
                "supdb-cache64tofitzstrideprefetch"
            } else {
                "supdb-cache64tofitzstride"
            };
        }
        if self.budget == 64 << 20 && self.tofit && self.zpages {
            return if self.zrawtails && zdropraw {
                "supdb-cache64tofitzpagesrecordrawdrop"
            } else if zdropraw {
                "supdb-cache64tofitzpagesdrop"
            } else if self.zrawtails {
                "supdb-cache64tofitzpagesrecordraw"
            } else {
                "supdb-cache64tofitzpages"
            };
        }
        if self.budget == 64 << 20 && self.tofit {
            return "supdb-cache64tofit";
        }
        if self.budget > 0 {
            return if self.tofit && self.notrim {
                "supdb-cache256tofitnotrim"
            } else if self.tofit && self.noshed {
                "supdb-cache256tofitnoshed"
            } else if self.tofit && self.nosweep {
                "supdb-cache256tofitnosweep"
            } else if self.tofit {
                "supdb-cache256tofit"
            } else {
                "supdb-cache256"
            };
        }
        if self.idle {
            return if self.shape {
                "supdb-shapeidle"
            } else {
                "supdb-idle"
            };
        }
        if self.pmd {
            return if self.partition {
                "supdb-pmd"
            } else {
                "supdb-ingestpmd"
            };
        }
        if self.noyield {
            return if self.partition {
                "supdb-noyield"
            } else {
                "supdb-ingestnoyield"
            };
        }
        if self.notrim {
            return "supdb-notrim";
        }
        if self.zhotline {
            return "supdb-zhotline";
        }
        if self.zhotgrowth5 {
            return "supdb-zhotgrowth5";
        }
        if self.zhotfillquiet {
            return "supdb-zhotfillquiet";
        }
        if self.zcursorsteps == Some(true) {
            return "supdb-zcursorsteps";
        }
        match (
            self.boundsheads == Some(false),
            self.landboundsread == Some(false),
        ) {
            (true, true) => return "supdb-boundsold",
            (true, false) => return "supdb-boundsbyrecord",
            (false, true) => return "supdb-landboundsalways",
            (false, false) => {}
        }
        if self.mergequiet == Some(0) {
            return "supdb-quiet0";
        }
        if self.zsparse == Some(true) {
            return match (
                self.zsparsewaits == Some(false),
                self.zstridestep == Some(true),
            ) {
                (true, true) => "supdb-zsparsebuildstep",
                (true, false) => "supdb-zsparsebuild",
                (false, _) => "supdb-zsparse",
            };
        }
        if self.zconvdrop == Some(true) {
            return "supdb-zstrideallcdrop";
        }
        if self.zmemoslab {
            return if self.zstride == Some(supdb::ZStride::Forced) {
                "supdb-zstrideallslab"
            } else {
                "supdb-zmemoslab"
            };
        }
        if self.onefile {
            return if self.partition {
                "supdb-onefile"
            } else {
                "supdb-ingestonefile"
            };
        }
        if self.zdropagain == Some(true) {
            return if self.zstride == Some(supdb::ZStride::Forced) {
                "supdb-zstridealldropagain"
            } else {
                "supdb-zdropagain"
            };
        }
        // The engine before the stride form's default and the arms priced
        // over it, each pinning what it names (`Policy::zblock`).
        let on = |o: Option<bool>| o == Some(true);
        if self.zstride == Some(supdb::ZStride::Off) && !self.zpages {
            match (on(self.zaskdropped), on(self.zdriveend), on(self.zcrossraw)) {
                (true, true, true) => return "supdb-zloadend",
                (true, false, false) => return "supdb-zaskdropped",
                (false, true, false) => return "supdb-zdriveend",
                (false, false, true) => return "supdb-zcrossraw",
                (false, false, false) => return "supdb-zblock",
                // The engine with one of the three it ships taken back.
                (false, true, true) => return "supdb-znoaskdropped",
                (true, false, true) => return "supdb-znodriveend",
                (true, true, false) => return "supdb-znocrossraw",
            }
        }
        // The stride form under the controller: the forced shapes that also
        // ask for it are named above and below by what they force.
        if self.zstride == Some(supdb::ZStride::Chosen) && on(self.zstride_convert) && !self.zpages
        {
            return "supdb-zstrideconv";
        }
        if zstride && !self.zpages {
            return match (on(self.zstride_room), on(self.zstride_convert)) {
                (true, true)
                    if on(self.zaskdropped)
                        && on(self.zhotbeside)
                        && on(self.zdriveend)
                        && on(self.zcrossraw) =>
                {
                    "supdb-zstrideall"
                }
                (true, true) if on(self.zaskdropped) && on(self.zhotbeside) => {
                    "supdb-zstrideroomconvaskhot"
                }
                (true, true) if on(self.zaskdropped) => "supdb-zstrideroomconvask",
                (true, true) => "supdb-zstrideroomconv",
                (true, false) => "supdb-zstrideroom",
                (false, _) => "supdb-zstride",
            };
        }
        if self.settle {
            return "supdb-settle";
        }
        if self.snapcarry {
            return "supdb-snapcarry";
        }
        if self.fullrec {
            return "supdb-fullrec";
        }
        match self.upkeep {
            Some(supdb::Upkeep::Background(2)) => {
                return if self.partition {
                    "supdb-hold"
                } else {
                    "supdb-ingesthold"
                };
            }
            Some(_) => return "supdb-inline",
            None => {}
        }
        if self.leave {
            return "supdb-ingestleave";
        }
        if self.lazyforms {
            return "supdb-lazyforms";
        }
        if self.l0.is_some() {
            return "supdb-l0";
        }
        if self.asympin {
            return "supdb-asympin";
        }
        if self.convert16 {
            return if self.partition {
                "supdb-convert16"
            } else {
                "supdb-ingestconvert16"
            };
        }
        if self.densefrom > 0 {
            return if self.partition {
                "supdb-densefrom"
            } else {
                "supdb-ingestdensefrom"
            };
        }
        if self.copyspan {
            return if self.partition {
                "supdb-copyspan"
            } else {
                "supdb-ingestcopyspan"
            };
        }
        if self.frozencount {
            return "supdb-frozencount";
        }
        if self.noroom {
            return "supdb-noroom";
        }
        if self.applydeaf {
            return "supdb-applydeaf";
        }
        if self.copythree {
            return if self.partition {
                "supdb-copythree"
            } else {
                "supdb-ingestcopythree"
            };
        }
        if self.identityblob {
            return if self.partition {
                "supdb-identityblob"
            } else {
                "supdb-ingestidentityblob"
            };
        }
        if self.settlebuildsfiled {
            return if self.partition {
                "supdb-settlebuildsfiled"
            } else {
                "supdb-ingestsettlebuildsfiled"
            };
        }
        if self.mmapthr {
            return if self.partition {
                "supdb-mmapthr"
            } else {
                "supdb-ingestmmapthr"
            };
        }
        if self.bglow {
            return "supdb-bglow";
        }
        if self.nofitshort {
            return if self.zpages_off {
                "supdb-nozpagesnofitshort"
            } else {
                "supdb-nofitshort"
            };
        }
        if self.settleconvertquiet {
            return if self.partition {
                "supdb-settleconvertquiet"
            } else {
                "supdb-ingestsettleconvertquiet"
            };
        }
        if self.settleformnear
            && self.settlegallop
            && self.settlepatchwhole
            && self.settlevaluenear
            && self.settletablenear
        {
            return "supdb-settlenoahead";
        }
        if self.settleformnear {
            return "supdb-settleformnear";
        }
        if self.settlegallop {
            return "supdb-settlegallop";
        }
        if self.settlepatchwhole {
            return "supdb-settlepatchwhole";
        }
        if self.settlevaluenear {
            return "supdb-settlevaluenear";
        }
        if self.settletablenear {
            return "supdb-settletablenear";
        }
        if self.headsmapped {
            return "supdb-headsmapped";
        }
        if self.zpages && !self.block_cache && self.znopointkeys {
            return "supdb-nocachezpagesnopointkeys";
        }
        if self.zpages && !self.block_cache && self.znopointfilter {
            return "supdb-nocachezpagesnofilter";
        }
        if self.zpages && !self.block_cache && self.zfilterahead {
            return "supdb-nocachezpagesfilterahead";
        }
        if self.znopointfilter {
            return "supdb-znofilter";
        }
        if self.zfilterahead {
            return "supdb-zfilterahead";
        }
        if self.znopointkeys {
            return "supdb-znopointkeys";
        }
        if self.zbulknoahead {
            return "supdb-zbulknoahead";
        }
        if self.zbulkaheadwithin {
            return "supdb-zbulkaheadwithin";
        }
        if self.noland {
            return if self.partition {
                "supdb-noland"
            } else {
                "supdb-ingestnoland"
            };
        }
        if self.noidleplan {
            return if self.partition {
                "supdb-noidleplan"
            } else {
                "supdb-ingestnoidleplan"
            };
        }
        if self.sealputone {
            return if self.partition {
                "supdb-sealputone"
            } else {
                "supdb-ingestsealputone"
            };
        }
        if self.timers {
            return if self.partition {
                "supdb-timers"
            } else {
                "supdb-ingesttimers"
            };
        }
        if self.tofit {
            return if self.partition {
                "supdb-tofit"
            } else {
                "supdb-ingesttofit"
            };
        }
        if self.piece256 {
            return if self.partition {
                "supdb-piece256"
            } else {
                "supdb-ingestpiece256"
            };
        }
        if self.settlelazyraw {
            return "supdb-settlelazyraw";
        }
        if self.rewarmtrim {
            return "supdb-rewarmtrim";
        }
        if self.zrewarmturn == Some(true) {
            return "supdb-zrewarmturn";
        }
        if self.drainreadable == Some(false) {
            return "supdb-drainstrict";
        }
        if self.syncbeside == Some(true) {
            return "supdb-ingestsyncbeside";
        }
        if self.runspare == Some(false) {
            return if self.partition {
                "supdb-runcreate"
            } else {
                "supdb-ingestruncreate"
            };
        }
        if self.formsoffbuilt == Some(true) {
            return "supdb-formsoffbuilt";
        }
        if self.formson {
            return "supdb-formson";
        }
        if self.nopacesyncs {
            return "supdb-nopacesyncs";
        }
        if self.pacesyncs5 {
            return "supdb-pacesyncs5";
        }
        if self.walprefill {
            return "supdb-walprefill";
        }
        if self.oocz {
            return "supdb-oocz";
        }
        if self.noalert {
            return if self.partition {
                "supdb-noalert"
            } else {
                "supdb-ingestnoalert"
            };
        }
        if self.shape {
            return "supdb-ingestshape";
        }
        if self.inlinemaint {
            return if self.partition {
                "supdb-inlinemaint"
            } else {
                "supdb-ingestinline"
            };
        }
        if self.sealcap.is_some() && !self.partition {
            return "supdb-ingestnoseal";
        }
        if self.sealcap.is_some() {
            return "supdb-noseal";
        }
        if !self.snap {
            return "supdb-nosnap";
        }
        if !self.partition && !self.drain {
            return "supdb-ingestsync";
        }
        // Before the match below, which would name the nocache policy
        // `supdb-nocache` whatever else it carries.
        if self.ordread {
            return "supdb-nocacheordread";
        }
        if self.zpages_off {
            return "supdb-nozpages";
        }
        if self.zpages_auto && self.zpages_buildeager {
            return "supdb-nocacheautozpageseager";
        }
        if self.zpages && self.block_cache {
            return if zstride {
                "supdb-zstrideforced"
            } else if self.zrawtails {
                "supdb-zpagesrecordraw"
            } else {
                "supdb-zpages"
            };
        }
        if self.zpages && zstride {
            return if self.zpages_prefetch {
                "supdb-nocachezstrideprefetch"
            } else {
                "supdb-nocachezstride"
            };
        }
        if self.zpages {
            return if self.zpages_nodrop {
                "supdb-nocachezpagesnodrop"
            } else if self.zpages_nowarm {
                "supdb-nocachezpagesnowarm"
            } else if self.zpages_nomemo {
                "supdb-nocachezpagesnomemo"
            } else if self.zpages_prefetch {
                "supdb-nocachezpagesprefetch"
            } else if self.zpages_settle {
                "supdb-nocachezpagessettle"
            } else if self.zrawtails {
                "supdb-nocachezpagesrecordraw"
            } else {
                "supdb-nocachezpages"
            };
        }
        match (
            self.partition,
            self.drain,
            self.advice.is_some(),
            self.block_cache,
        ) {
            (true, true, false, false) => "supdb-nocache",
            (true, true, true, _) if self.advice == Some(supdb::ReadAdvice::Random) => {
                "supdb-advicerandom"
            }
            (true, true, true, _) => "supdb-noadvice",
            (true, true, false, true) if !self.durable => "supdb-nosync",
            (true, true, false, true) => "supdb",
            (false, _, _, _) => "supdb-ingest",
            (true, false, _, _) => unreachable!("no arm partitions and does not drain"),
        }
    }
    fn features(&self) -> Features {
        Features {
            durable_commit: self.durable,
            // A batch is the WAL frames behind one commit frame and replay
            // applies it whole or not at all; `Txn` stages, commits as one
            // batch, and aborts by dropping; and the engine is single-writer
            // with reads that borrow it, so nothing observes a batch
            // half-applied.
            // But for the arms whose every write is seen as it is made,
            // over the value it replaces, through a handle or into a shared
            // table: FASTER's one level.
            transactions: !(self.inplace || self.ownhandle || self.shared),
            // Equalized off, matching lmdb -- see create().
            checksums: false,
            reopen_for_write: true,
            read_your_writes: true,
            ordered_scan: true,
            write_calls: true,
        }
    }
    fn write_batch(&mut self, items: &[(&[u8], &[u8])]) -> Res<()> {
        let db = self.db.as_mut().ok_or("db closed")?;
        db.append_batch(items);
        db.commit().map_err(|e| e.to_string())
    }
    fn appends(&self) -> bool {
        true
    }
    fn update_batch(&mut self, items: &[(&[u8], &[u8])]) -> Res<()> {
        let db = self.db.as_mut().ok_or("db closed")?;
        if self.ownhandle {
            // A write at a time through the handle, claimed at the first
            // of them; a refused write commits and is made again, which
            // freezes a table that is full.
            let own = match &self.own {
                Some(o) => o,
                None => self.own.insert(db.writer().map_err(|e| e.to_string())?),
            };
            for (k, v) in items {
                while !own.put(k, v).map_err(|e| e.to_string())? {
                    db.commit().map_err(|e| e.to_string())?;
                }
            }
            return Ok(());
        }
        // One call for the batch, as `write_batch` makes of a load's: the
        // store pins once for all of it (`Db::put_batch`).
        db.put_batch(items);
        self.committed(items.len())
    }
    fn stage_batch(&mut self, items: &[(&[u8], &[u8])]) -> Res<()> {
        let db = self.db.as_mut().ok_or("db closed")?;
        db.append_batch(items);
        Ok(())
    }
    fn get(&mut self, key: &[u8]) -> Res<usize> {
        if let Some(own) = &self.own {
            return supdb_get(own, key);
        }
        let db = self.db.as_ref().ok_or("db closed")?;
        supdb_get(db, key)
    }
    fn range(&mut self, from: &[u8], n: usize) -> Res<usize> {
        let db = self.db.as_ref().ok_or("db closed")?;
        supdb_range(db, from, n)
    }
    fn trail(&self) -> Option<u64> {
        self.db.as_ref().map(|db| db.stats().upkeep_behind_writes)
    }
    fn replayed(&self) -> Option<Replayed> {
        let db = self.db.as_ref()?;
        let st = db.stats();
        let (log_bytes, table_bytes) = (st.open_replayed_log_bytes, st.open_replayed_table_bytes);
        Some(Replayed {
            log_bytes,
            table_bytes,
            seal_threshold: db.seal_threshold() as u64,
        })
    }
    fn counters(&self) -> Vec<(&'static str, f64)> {
        let Some(db) = self.db.as_ref() else {
            return Vec::new();
        };
        // `canonical_forms` answers for the state standing now, which a
        // publish resets: its held count and bytes are what the store
        // carries at the end of the pass, which is the question for
        // memory, but its takes would say what happened since the last
        // seal and be read as the pass's. The pass's takes come from the
        // store's own life instead.
        let (forms, form_bytes, _, _) = db.canonical_forms();
        // The cache a store under a cipher reads its files through, and
        // zeroes for a store under none: a cell out of that cache is read
        // beside what was decrypted and given back in it, and beside what
        // its reads waited for a crowded cache.
        let cc = db.cipher_counts().unwrap_or_default();
        let pc = cc.cache;
        // The table of a store kept in one file, zeroes for a store of
        // files: the files moved for outgrowing their room, each a copy of
        // what was written of it, the growths in place, the data file's
        // syncs and its room used again.
        let st = db.stats();
        let oc = st.one;
        let one = |f: fn(&supdb::OneCounts) -> u64| oc.as_ref().map_or(0, f) as f64;
        let ev = db.forms_events();
        let sd = db.settle_density();
        let bk = db.build_kinds();
        let wk = db.forms_walks();
        let cs = db.copy_starts();
        let ph = db.scan_phases();
        let uk = db.upkeep_counts();
        let ord = db.ord_point_reads();
        let z = db.zpage_counts();
        // The stride form's declines by reason, in the slots
        // `ZCounts::stride_declines` documents. Bound by a pattern of its
        // length, so a reason the engine adds is a build that fails here
        // and not a slot this list leaves unnamed or names as another.
        let [not_shaped, holes, not_one_value, width, tomb, block_backed, small, self_check, deferred] =
            z.stride_declines;
        vec![
            // What a log held in the process holds, has dropped unwritten
            // behind a durable seal and has written at a spill
            // (`SyncPolicy::Explicit`); zeros for every other arm.
            ("wal_held", db.wal_held().held as f64),
            ("wal_dropped", db.wal_held().dropped as f64),
            ("wal_spilled", db.wal_held().spilled as f64),
            ("wal_spills", db.wal_held().spills as f64),
            // The page headers the log laid: the count that says the
            // paged log's mechanism fired in an arm.
            ("wal_pages", db.wal_held().pages as f64),
            ("snapshot_builds", db.snapshot_builds() as f64),
            ("snapshots_stood", db.snapshots_stood() as f64),
            ("snapshot_extends", db.snapshot_extends() as f64),
            ("snapshot_refreshes", db.snapshot_refreshes() as f64),
            ("form_takes", db.form_takes() as f64),
            ("blk_by_reader", db.blocks_built().0 as f64),
            ("blk_by_engine", db.blocks_built().1 as f64),
            ("rd_scans", db.reader_scans().0 as f64),
            ("rd_blockpath", db.reader_scans().1 as f64),
            ("canon_tried", db.canonical_tries().0 as f64),
            ("canon_hit", db.canonical_tries().1 as f64),
            ("forms_held_at_end", forms as f64),
            ("form_bytes_at_end", form_bytes as f64),
            // What the writer's own block tables count themselves holding
            // (contents, not capacity), beside the published forms' bytes
            // above: the pair a memory decomposition holds against the
            // process's resident bytes (`lagmem`).
            ("cache_bytes_at_end", db.block_cache_bytes() as f64),
            ("cipher_held_at_end", pc.held as f64),
            ("cipher_peak", pc.peak as f64),
            ("cipher_fills", pc.fills as f64),
            ("cipher_evicted_units", pc.evicted_units as f64),
            ("cipher_rescues", pc.rescues as f64),
            ("cipher_waits", pc.waits as f64),
            ("cipher_breaths", pc.breaths as f64),
            ("cipher_evictor_waited_us", pc.waited_us as f64),
            ("cipher_evictor_longest_wait_us", pc.longest_wait_us as f64),
            ("cipher_asked_together", pc.together as f64),
            ("cipher_budget_at_end", pc.budget as f64),
            ("cipher_room_readings", pc.rooms as f64),
            ("cipher_gave_way", pc.gave_way as f64),
            ("cipher_spared_at_end", pc.spared as f64),
            // What the cache took whole from a file's writer at its
            // envelope, and what it left to be read from the envelope, by
            // file, and the plaintext the envelopes were written from.
            ("cipher_adopted", cc.adopted as f64),
            ("cipher_left", cc.left as f64),
            ("cipher_persisted_bytes", cc.persisted_bytes as f64),
            ("cipher_evictor_passes", pc.passes as f64),
            ("cipher_dropped_units", pc.dropped_units as f64),
            ("cipher_dropped_bytes", pc.dropped_bytes as f64),
            ("one_moves", one(|c| c.moves)),
            ("one_grown", one(|c| c.grown)),
            ("one_growths", one(|c| c.growths)),
            ("one_syncs", one(|c| c.syncs)),
            ("one_reused", one(|c| c.reused)),
            ("one_end_at_end", one(|c| c.end)),
            ("one_free_at_end", one(|c| c.free)),
            ("seals", db.seal_waits().joins as f64),
            ("publishes", db.seal_waits().publishes as f64),
            ("seals_idle", db.seal_waits().idle_seals as f64),
            // Seals the room's top made due under the threshold
            // (`Options::room_top`).
            ("seals_room", db.seal_waits().room_seals as f64),
            // Flushes answered once their seal's files are written
            // (`Options::drain_answers_readable`).
            ("drains_early", db.seal_waits().drains_early as f64),
            // Of them, the drains that paid the sync they owed beside their
            // seal (`Options::drain_syncs_beside`).
            ("drains_beside", db.seal_waits().drains_beside as f64),
            // Drains that did not partition and found a merge in flight,
            // which they did not join, and the landings that scheduled what
            // such a drain left (`SealWaits::drains_owed`).
            ("drains_owed", db.seal_waits().drains_owed as f64),
            ("flush_owed_paid", db.seal_waits().flush_owed_paid as f64),
            // The merges in flight now and their inputs' megabytes: read at
            // a load's sync, what the cell leaves the background to merge
            // (`Db::merge_in_flight_bytes`).
            ("merges_in_flight", st.merges_in_flight as f64),
            (
                "merge_in_flight_mb",
                st.merge_in_flight_bytes as f64 / (1u64 << 20) as f64,
            ),
            ("wal_rotations", db.seal_waits().wal_rotations as f64),
            ("freeze_ms", db.seal_waits().freeze_ns as f64 / 1e6),
            ("join_wait_ms", db.seal_waits().join_wait_ns as f64 / 1e6),
            // Freezes by the tables frozen ahead of them, and the waits for
            // room the frozen tables' bytes made (`Options::frozen_bytes`).
            ("frozen_ahead0", db.seal_waits().frozen_ahead[0] as f64),
            ("frozen_ahead1", db.seal_waits().frozen_ahead[1] as f64),
            ("frozen_ahead2", db.seal_waits().frozen_ahead[2] as f64),
            (
                "frozen_byte_waits",
                db.seal_waits().frozen_byte_waits as f64,
            ),
            (
                "frozen_byte_wait_ms",
                db.seal_waits().frozen_byte_wait_ns as f64 / 1e6,
            ),
            // The manifest publishes' time on the segment work's thread:
            // the slot's write and fdatasync, a device round trip each.
            ("publish_ms", db.seal_waits().publish_ns as f64 / 1e6),
            // Who sorted the frozen tables: the seals that found no order
            // on their table, and readers that sorted one alone.
            ("seal_sorts", db.seal_waits().seal_sorts as f64),
            // The pieces the seals laid a batch of records at a time.
            ("seal_laid", db.seal_waits().seal_laid as f64),
            ("seal_sort_ms", db.seal_waits().seal_sort_ns as f64 / 1e6),
            ("seal_snap_ms", db.seal_waits().seal_snap_ns as f64 / 1e6),
            ("frozen_sorts", db.frozen_sorts() as f64),
            // The copies for scans the seals set on their tables.
            ("seal_table_copies", st.seal_table_snapshots as f64),
            // What the upkeep thread spent, and the passes it spent it in.
            ("upkeep_ms", db.upkeep_counts()[6] as f64 / 1e3),
            // The writer's holds for the thread and their time
            // (`Db::hold_within`, `hold_for_upkeep`): a burst slower than
            // its commits is read against them before anything else.
            ("upkeep_holds", db.upkeep_counts()[4] as f64),
            ("upkeep_hold_us", db.upkeep_counts()[5] as f64),
            ("upkeep_passes", db.upkeep_counts()[0] as f64),
            ("upkeep_skipped", db.upkeep_counts()[7] as f64),
            // The times the upkeep thread gave its forms up, and of those
            // the ones its own pin decided.
            ("upkeep_abandons", st.upkeep_abandons as f64),
            ("upkeep_abandons_pinned", st.upkeep_abandons_pinned as f64),
            (
                "upkeep_abandons_unscanned",
                st.upkeep_abandons_unscanned as f64,
            ),
            ("settle_apply_abandons", st.settle_apply_abandons as f64),
            // The times the cache's own budget bound
            // (`Options::scan_cache_auto`).
            ("cache_bindings", st.reader.cache_bindings as f64),
            ("cache_growths", st.reader.cache_growths as f64),
            ("cache_cuts", st.reader.cache_cuts as f64),
            ("cache_cuts_returned", st.reader.cache_cuts_returned as f64),
            ("cache_copies_grants", st.reader.cache_copies_grants as f64),
            (
                "cache_copies_revokes",
                st.reader.cache_copies_revokes as f64,
            ),
            ("merge_syncs", st.reader.merge_syncs as f64),
            // The store's shape as it stands: what a read has to consult.
            ("segments", db.segments() as f64),
            ("partitions", db.levels().0 as f64),
            ("pieces", db.levels().1 as f64),
            ("merge_head_inputs", db.merge_key_sources().0 as f64),
            ("merge_record_inputs", db.merge_key_sources().1 as f64),
            ("merge_ahead_asks", db.merge_ahead().0 as f64),
            ("merge_ahead_mb", db.merge_ahead().1 as f64 / 1048576.0),
            ("unsealed_keys", db.unsealed_keys() as f64),
            // The states a publish replaced and a reader still holds.
            ("retired_states", db.retired_states() as f64),
            // The writer's point reads by the path that answered them: the
            // partition and the live table alone, and the layered read of
            // every source (`Reader::point_lean_reads`); the rest took the
            // general read or a form's.
            ("pool_bytes", db.block_pool_counts().0 as f64),
            ("pool_takes", db.block_pool_counts().1 as f64),
            ("pool_gives", db.block_pool_counts().2 as f64),
            ("reads_lone", db.point_lean_reads().0 as f64),
            ("reads_layers", db.point_lean_reads().1 as f64),
            ("reads_placed", db.point_placed_reads() as f64),
            ("reads_live_ended", db.point_live_ended_reads() as f64),
            ("merges_landed", db.seal_waits().merges as f64),
            ("merge_plans", db.seal_waits().plans as f64),
            ("merges_beside", db.seal_waits().merges_beside as f64),
            ("merges_quiet", db.seal_waits().merges_quiet as f64),
            ("keyseqs_kept", db.seal_waits().keyseqs_kept as f64),
            ("pieces_aligned", db.pieces_aligned() as u8 as f64),
            // The shared tables installed for handles' writes and left
            // again, at a commit and at a seal (`Db::share_counts`).
            ("share_installs", db.share_counts()[0] as f64),
            (
                "share_leaves",
                (db.share_counts()[1] + db.share_counts()[2]) as f64,
            ),
            // The bytes of those tables made whole at their install.
            ("share_populated", db.share_populated() as f64),
            // The live tables scans closed with no handle writing, and
            // settled, the store's cache back with no commit
            // (`ReaderStats::share_closed`).
            ("share_closed", st.reader.share_closed as f64),
            ("share_settled", st.reader.share_settled as f64),
            // What the forms' upkeep did: see `Db::forms_events`.
            ("blk_by_upkeep", ev[0] as f64),
            ("table_drops", ev[1] as f64),
            ("ahead_starts", ev[2] as f64),
            ("ahead_stops", ev[3] as f64),
            ("ahead_installed", ev[4] as f64),
            ("settle_notable", ev[5] as f64),
            ("fill_dense", ev[6] as f64),
            ("fill_fresh", ev[7] as f64),
            ("ahead_skip_held", ev[8] as f64),
            ("ahead_skip_overlay", ev[9] as f64),
            ("ahead_built", ev[10] as f64),
            ("install_gen_drop", ev[11] as f64),
            ("install_slot_skip", ev[12] as f64),
            ("fill_from_form", ev[13] as f64),
            // The forms the writer's walks met: see `Db::forms_walks`.
            ("walk_copy", wk[0] as f64),
            ("start_at_rank", cs[0] as f64),
            ("start_search", cs[1] as f64),
            ("patch_at_rank", db.copy_patches()[0] as f64),
            ("patch_search", db.copy_patches()[1] as f64),
            ("copies_packed", db.copy_packs()[0] as f64),
            ("copies_unpacked", db.copy_packs()[1] as f64),
            // The sweeps answered from the remembered pin without a walk
            // of the reader table (`Readers::pins_for`).
            ("sweep_shortcuts", db.sweep_shortcuts() as f64),
            // The groups the walks decoded into their cursors' own buffers
            // (a first touch the memo did not admit), over every form file.
            ("zpage_walk_owned", z.walk_owned as f64),
            // Of those, the groups decoded only as far as their walks read,
            // the bytes decoded of them and
            // the bytes they hold.
            ("zpage_walk_parts", z.walk_parts as f64),
            ("zpage_walk_part_bytes", z.walk_part_bytes as f64),
            ("zpage_walk_part_of", z.walk_part_of as f64),
            // The writer's builds by kind, the covered blocks copied on
            // their second touch and the budget's sheds: see
            // `Db::build_kinds`.
            ("builds_copy", bk.0[0] as f64),
            ("builds_sparse", bk.0[1] as f64),
            ("builds_wide", bk.0[2] as f64),
            ("builds_clean", bk.0[3] as f64),
            ("recopies", bk.1 as f64),
            ("wide_walks", db.wide_walks() as f64),
            // The log's pre-writes and the writer's time on them.
            ("wal_ahead_writes", db.wal_ahead_counts().0 as f64),
            ("wal_ahead_wait_us", db.wal_ahead_counts().1 as f64 / 1e3),
            ("sheds", bk.2 as f64),
            ("lazy_cuts_filed", db.lazy_cuts()[0] as f64),
            ("lazy_cuts_resolved", db.lazy_cuts()[1] as f64),
            ("seeks_planned", db.seeks_planned() as f64),
            ("patch_asks", db.patch_asks() as f64),
            ("heads_owned", db.heads_owned_counts().0 as f64),
            ("heads_disowned", db.heads_owned_counts().1 as f64),
            ("heads_owned_mb", (db.heads_owned_counts().2 >> 20) as f64),
            ("heads_beside_copies", st.heads_beside_copies as f64),
            ("heads_past_fill", st.heads_past_fill as f64),
            ("form_heads_ahead", db.settle_ahead_asks()[0] as f64),
            ("table_lines_ahead", db.settle_ahead_asks()[1] as f64),
            // The writer's settles: see `Db::settle_density`.
            ("settle_runs", sd[0] as f64),
            ("settle_off", db.settle_refusals()[0] as f64),
            ("settle_far", db.settle_refusals()[1] as f64),
            ("settle_noroom", db.settle_refusals()[2] as f64),
            ("settle_notdue", db.settle_refusals()[3] as f64),
            ("settle_keys", sd[1] as f64),
            ("settle_blocks", sd[2] as f64),
            ("settle_built", db.settle_built() as f64),
            ("settle_shed", db.settle_shed() as f64),
            ("settle_sheds_declined", st.settle_sheds_declined as f64),
            ("walk_sparse", wk[1] as f64),
            ("walk_other", wk[2] as f64),
            // Seeks that hinted their stride window's directory: see
            // `Db::dir_prefetches`.
            ("dir_prefetches", db.dir_prefetches() as f64),
            // Puts that overwrote a value where it lay, in a store that takes
            // each write by itself: nothing under any other arm.
            ("puts_in_place", db.puts_in_place() as f64),
            // Where the writer's scans spent their time before walking,
            // in microseconds: see `Db::scan_phases`.
            ("scan_take_us", ph[0] as f64 / 1e3),
            ("scan_sync_us", ph[1] as f64 / 1e3),
            ("scan_settle_us", ph[2] as f64 / 1e3),
            ("scan_snap_us", ph[3] as f64 / 1e3),
            ("scan_ahead_us", ph[4] as f64 / 1e3),
            ("scan_install_us", ph[5] as f64 / 1e3),
            ("upkeep_wait_us", uk[3] as f64),
            ("upkeep_cpu_us", uk[9] as f64),
            ("maint_cpu_us", st.maint_cpu_us as f64),
            ("convert_build_us", db.convert_us().0 as f64),
            ("convert_total_us", db.convert_us().1 as f64),
            // The maintenance pass's steps: see `Stats::pass_us`.
            ("pass_settle_us", st.pass_us[0] as f64),
            ("pass_snap_us", st.pass_us[1] as f64),
            ("pass_fillwalk_us", st.pass_us[2] as f64),
            ("pass_fillbuild_us", st.pass_us[3] as f64),
            ("fill_walked", st.fill_walked as f64),
            ("fill_passes", st.fill_passes as f64),
            ("fill_cuts", st.fill_cuts as f64),
            ("fill_deferred", st.fill_deferred as f64),
            ("fill_owed_due", st.fill_owed_due as f64),
            ("ahead_skip_cold", st.ahead_cold as f64),
            ("forms_cloned", db.forms_cloned() as f64),
            ("settle_placed", st.settle_placed as f64),
            ("settle_converted", st.settle_converted as f64),
            ("forms_trims", st.reader.forms_trims as f64),
            ("forms_trim_looks", st.reader.forms_trim_looks as f64),
            ("forms_trim_us", st.reader.forms_trim_us as f64),
            ("forms_rebased", st.forms_rebased as f64),
            ("forms_recut", st.forms_recut as f64),
            ("deltas_recut", st.deltas_recut as f64),
            ("pin_barriers", uk[10] as f64),
            // Point reads of a partition answered through its ordered
            // index, and the ones that left it for the hash: the writer's
            // own handle's (`Db::ord_point_reads`), so the arm that reads
            // through the index shows the path was taken and the arm that
            // does not shows none. The reader handles of the threaded
            // passes count apart, summed as each is dropped.
            ("ord_point_reads", ord.0 as f64),
            ("ord_point_declined", ord.1 as f64),
            (
                "ord_point_reads_threads",
                self.ord_threads
                    .served
                    .load(std::sync::atomic::Ordering::Relaxed) as f64,
            ),
            (
                "ord_point_declined_threads",
                self.ord_threads
                    .declined
                    .load(std::sync::atomic::Ordering::Relaxed) as f64,
            ),
            // The second form (`Options::zpages`): what answered the reads
            // and counts of a partition, what was built and what was
            // declined or refused, and what the store holds at the end.
            // Read from the reader table's slots and the live segments, so
            // the handles of a threaded pass are in the sum after they are
            // dropped. Zero throughout on every arm that does not force it.
            (
                "zpage_forced",
                (db.options().zpages == supdb::ZPages::Always) as u8 as f64,
            ),
            (
                "zpage_auto",
                (db.options().zpages == supdb::ZPages::Auto) as u8 as f64,
            ),
            ("zpage_reads", z.reads as f64),
            // The stride form's (`Options::zpages_stride`): whether the
            // store forces it, as its options say; of `zpage_reads`, the
            // point reads a stride file answered; the value pages checked
            // against a stride file's row at their first touch; the values
            // the form file cursor's stride position handed over, the
            // block cache's and the merge path's walks among them; the
            // stride files built, and the builds that asked for the form
            // and found the partition does not qualify, a quantity a
            // reason, each named for its `zfile::StrideNo`. Summed over the
            // reader table's slots as `zpage_reads` is.
            (
                "zpage_stride_forced",
                (db.options().zpages_stride == supdb::ZStride::Forced) as u8 as f64,
            ),
            ("zpage_stride_reads", z.stride_reads as f64),
            ("zpage_stride_page_checks", z.stride_page_checks as f64),
            ("zpage_stride_cursor_reads", z.stride_cursor_reads as f64),
            ("zpage_stride_direct_steps", z.stride_direct_steps as f64),
            ("zpage_stride_builds", z.stride_builds as f64),
            ("zpage_stride_sparse_builds", z.stride_sparse_builds as f64),
            ("zpage_stride_no_not_shaped", not_shaped as f64),
            ("zpage_stride_no_holes", holes as f64),
            ("zpage_stride_no_not_one_value", not_one_value as f64),
            ("zpage_stride_no_width", width as f64),
            ("zpage_stride_no_tomb", tomb as f64),
            ("zpage_stride_no_block_backed", block_backed as f64),
            ("zpage_stride_no_small", small as f64),
            ("zpage_stride_no_self_check", self_check as f64),
            ("zpage_stride_no_deferred", deferred as f64),
            ("zpage_counts", z.counts as f64),
            ("zpage_decodes", z.decodes as f64),
            ("zpage_inplace_groups", z.inplace_groups as f64),
            ("zpage_rawserves", z.rawserves as f64),
            ("zpage_fallbacks", z.fallbacks as f64),
            ("cut_asks", z.cuts as f64),
            ("cut_record_reads", z.cut_records as f64),
            ("piece_willneeds", z.piece_willneeds as f64),
            ("block_willneeds", z.block_willneeds as f64),
            ("willneed_asks", z.willneed_asks as f64),
            ("head_asks", z.head_asks as f64),
            ("head_submitted", z.head_submitted as f64),
            ("dir_willneeds", z.dir_willneeds as f64),
            ("dir_asks", z.dir_asks as f64),
            ("bounds_head_asks", z.bounds_head_asks as f64),
            ("bounds_head_submitted", z.bounds_head_submitted as f64),
            ("zpage_nopage_reads", z.nopage_reads as f64),
            ("zpage_scans", z.scans as f64),
            ("zpage_scan_groups", z.scan_groups as f64),
            ("zpage_nopage_scans", z.nopage_scans as f64),
            ("zpage_raw_scans", z.raw_scans as f64),
            ("zpage_builds", z.builds as f64),
            ("zpage_build_pages", z.build_pages as f64),
            ("zpage_build_bytes", z.build_bytes as f64),
            ("zpage_build_stored", z.build_stored as f64),
            ("zpage_build_failed", z.build_failed as f64),
            ("zpage_build_orphaned", z.build_orphaned as f64),
            ("zpage_build_retries", z.build_retries as f64),
            ("zpage_rebuilds", z.rebuilds as f64),
            ("zpage_declined_damage", z.declined_damage as f64),
            ("zpage_build_starts", z.build_starts as f64),
            ("zpage_build_cancelled", z.build_cancelled as f64),
            ("zpage_prebuilt", z.prebuilt as f64),
            ("zpage_finish_builds", z.finish_builds as f64),
            ("zpage_finish_failed", z.finish_failed as f64),
            ("zpage_finish_waits", z.finish_waits as f64),
            ("zpage_sample_refreshed", z.sample_refreshed as f64),
            ("zpage_sample_from_files", z.sample_from_files as f64),
            ("zpage_ahead_paired", z.ahead_paired as f64),
            ("zpage_ahead_cold", z.ahead_cold as f64),
            ("zpage_ahead_recoded", z.ahead_recoded as f64),
            ("zpage_build_io_class", z.build_io_class as f64),
            ("zpage_build_ahead_bytes", z.build_ahead_bytes as f64),
            ("zpage_build_nopage", z.build_nopage as f64),
            ("zpage_warms", z.warms as f64),
            ("zpage_warm_bytes", z.warm_bytes as f64),
            ("zpage_warm_skipped", z.warm_skipped as f64),
            ("zpage_warms_unfit", z.warms_unfit as f64),
            ("zpage_warm_us", z.warm_us as f64),
            ("zpage_memo_hits", z.memo_hits as f64),
            ("zpage_memo_misses", z.memo_misses as f64),
            ("zpage_point_parts", z.point_parts as f64),
            ("zpage_point_part_bytes", z.point_part_bytes as f64),
            ("zpage_point_part_of", z.point_part_of as f64),
            ("zpage_point_admits", z.point_admits as f64),
            ("zpage_point_key_hits", z.point_key_hits as f64),
            ("zpage_prefetches", z.prefetches as f64),
            ("zpage_scan_views", z.scan_views as f64),
            ("zpage_cursor_steps", z.cursor_steps as f64),
            ("bounds_by_head", z.bounds_by_head as f64),
            ("bounds_records", z.bounds_records as f64),
            ("land_bound_walks", z.land_bound_walks as f64),
            ("land_bounds_left", z.land_bounds_left as f64),
            ("bounds_walks", z.bounds_walks as f64),
            ("zpage_group_aheads", z.group_aheads as f64),
            ("zpage_declined_small", z.declined_small as f64),
            ("zpage_declined_small_bytes", z.declined_small_bytes as f64),
            (
                "zpage_declined_block_backed",
                z.declined_block_backed as f64,
            ),
            ("zpage_declined_oversize", z.declined_oversize as f64),
            (
                "zpage_declined_incompressible",
                z.declined_incompressible as f64,
            ),
            ("zpage_declined_unplaceable", z.declined_unplaceable as f64),
            ("zpage_attached", z.attached as f64),
            ("zpage_rejected_damage", z.rejected_damage as f64),
            ("zpage_rejected_identity", z.rejected_identity as f64),
            ("zpage_swept", z.swept as f64),
            ("zpage_gate_at_end", z.gate as f64),
            ("zpage_phase_at_end", z.phase as f64),
            ("zpage_auto_inert", z.auto_inert as f64),
            ("zpage_sel_steps", z.sel_steps as f64),
            ("zpage_sel_s1", z.sel_s1 as f64),
            ("zpage_sel_switches", z.sel_switches as f64),
            ("zpage_sel_trials", z.sel_trials as f64),
            ("zpage_sel_trials_back", z.sel_trials_back as f64),
            ("zpage_sel_threads", z.sel_threads as f64),
            ("zpage_sel_mixed", z.sel_mixed as f64),
            ("zpage_sel_t_f_ns", z.sel_t_f_ns as f64),
            ("zpage_sel_t_hit_ns", z.sel_t_hit_ns as f64),
            ("zpage_sel_t_hit_scan_ns", z.sel_t_hit_scan_ns as f64),
            ("zpage_sel_t_z_ns", z.sel_t_z_ns as f64),
            ("zpage_sel_t_z_scan_ns", z.sel_t_z_scan_ns as f64),
            ("zpage_census_windows", z.census_windows as f64),
            (
                "zpage_census_commit_windows",
                z.census_commit_windows as f64,
            ),
            ("zpage_census_mixed", z.census_mixed as f64),
            ("zpage_census_moved", z.census_moved as f64),
            ("zpage_census_reads", z.census_reads as f64),
            ("zpage_census_read_faults", z.census_read_faults as f64),
            ("zpage_census_scans", z.census_scans as f64),
            ("zpage_census_scan_faults", z.census_scan_faults as f64),
            ("zpage_census_scan_keys", z.census_scan_keys as f64),
            ("zpage_census_t_f_ns", z.census_t_f_ns as f64),
            ("zpage_census_t_hit_ns", z.census_t_hit_ns as f64),
            ("zpage_census_t_hit_scan_ns", z.census_t_hit_scan_ns as f64),
            ("zpage_census_t_z_ns", z.census_t_z_ns as f64),
            ("zpage_census_t_z_scan_ns", z.census_t_z_scan_ns as f64),
            ("zpage_samples", z.samples as f64),
            ("zpage_sampled", z.sampled as f64),
            ("zpage_sample_declined", z.sample_declined as f64),
            ("zpage_sample_us", z.sample_us as f64),
            ("zpage_sample_w_z_bytes", z.sample_w_z_bytes as f64),
            ("zpage_sample_w_z_raw_bytes", z.sample_w_z_raw_bytes as f64),
            ("zpage_coding_picks_block", z.coding_picks_block as f64),
            ("zpage_coding_picks_raw", z.coding_picks_raw as f64),
            ("zpage_coding_repicks", z.coding_repicks as f64),
            ("zpage_finish_refused", z.finish_refused as f64),
            ("zpage_coding_unread", z.coding_unread as f64),
            ("zpage_stride_no_room", z.stride_no_room as f64),
            ("zpage_stride_converts", z.stride_converts as f64),
            ("zpage_stride_converts_back", z.stride_converts_back as f64),
            ("zpage_stride_convert_looks", z.stride_convert_looks as f64),
            ("zpage_dropped_asks", z.dropped_asks as f64),
            ("zpage_job_end_drives", z.job_end_drives as f64),
            ("zpage_cross_raw_asks", z.cross_raw_asks as f64),
            ("zpage_buy_crosses", z.buy_crosses as f64),
            ("zpage_raw_redrops", z.raw_redrops as f64),
            (
                "zpage_raw_redrop_before_kb",
                (z.raw_redrop_before >> 10) as f64,
            ),
            (
                "zpage_raw_redrop_after_kb",
                (z.raw_redrop_after >> 10) as f64,
            ),
            ("zpage_dropped_ask_mb", (z.dropped_ask_bytes >> 20) as f64),
            ("zpage_builds_raw_tails", z.builds_raw_tails as f64),
            ("zpage_raw_dropped", z.raw_dropped as f64),
            (
                "zpage_raw_dropped_at_install",
                z.raw_dropped_at_install as f64,
            ),
            ("zpage_build_wall_ms", z.build_wall_us as f64 / 1e3),
            ("zpage_build_cpu_ms", z.build_cpu_us as f64 / 1e3),
            ("zpage_build_majflt", z.build_majflt as f64),
            ("zpage_recode_failed", z.recode_failed as f64),
            ("zpage_hot_raw", z.hot_raw as f64),
            ("zpage_hot_back", z.hot_back as f64),
            ("zpage_hot_looks", z.hot_looks as f64),
            ("zpage_hot_raw_now", z.hot_raw_now as f64),
            ("zpage_hot_asks", z.hot_asks as f64),
            ("zpage_hot_dropped", z.hot_dropped as f64),
            ("zpage_hot_back_asks", z.hot_back_asks as f64),
            ("zpage_rewarms", z.rewarms as f64),
            ("zpage_rewarm_files", z.rewarm_files as f64),
            ("zpage_rewarms_unfit", z.rewarms_unfit as f64),
            ("zpage_ask_joins", z.ask_joins as f64),
            ("zpage_ask_join_reasks", z.ask_join_reasks as f64),
            ("zpage_ask_join_ms", z.ask_join_ms as f64),
            ("zpage_rewarm_trims", z.rewarm_trims as f64),
            ("zpage_rewarm_trim_bytes", z.rewarm_trim_bytes as f64),
            ("fills", z.fills as f64),
            ("fill_ends", z.fill_ends as f64),
            ("quiets", z.quiets as f64),
            ("zpage_raw_rewarms", z.raw_rewarms as f64),
            ("zpage_refills", z.refills as f64),
            ("zpage_raw_rewarm_files", z.raw_rewarm_files as f64),
            ("zpage_raw_rewarm_bytes", z.raw_rewarm_bytes as f64),
            ("zpage_raw_rewarm_short", z.raw_rewarm_short as f64),
            ("zpage_raw_settles", z.raw_settles as f64),
            ("zpage_raw_settle_ms", z.raw_settle_ms as f64),
            ("zpage_raw_maps", z.raw_maps as f64),
            ("zpage_raw_map_ms", z.raw_map_ms as f64),
            ("forms_off_entries", db.forms_off_counts()[0] as f64),
            ("forms_off_exits", db.forms_off_counts()[1] as f64),
            ("forms_off_scans", db.forms_off_counts()[2] as f64),
            ("forms_off_stale", db.forms_off_stale_exits() as f64),
            ("zpage_sel_samples", z.sel_samples as f64),
            ("zpage_sel_builds", z.sel_builds as f64),
            ("zpage_sel_installs", z.sel_installs as f64),
            ("zpage_sel_cancelled", z.sel_cancelled as f64),
            ("zpage_sel_suspended", z.sel_suspended as f64),
            ("zpage_sel_exit_e1", z.sel_exit_e1 as f64),
            ("zpage_sel_exit_e2", z.sel_exit_e2 as f64),
            ("zpage_sel_exit_e3", z.sel_exit_e3 as f64),
            ("zpage_sel_retired", z.sel_retired as f64),
            ("zpage_sel_excess_ns", z.sel_excess_ns as f64),
            ("zpage_sel_c_build_ns", z.sel_c_build_ns as f64),
            ("zpage_footprint_pages", z.footprint_pages as f64),
            ("zpage_footprint_bytes", z.footprint_bytes as f64),
            ("zpage_retired", z.retired as f64),
            ("zpage_partitions_at_end", z.partitions as f64),
            ("zpage_form_files_at_end", z.form_files as f64),
            ("zpage_stride_files_at_end", z.stride_files as f64),
            ("zpage_small_partitions_at_end", z.small_partitions as f64),
            ("zpage_damaged_at_end", z.damaged as f64),
            ("zpage_pages_at_end", z.pages as f64),
            ("zpage_verified_pages_at_end", z.verified_pages as f64),
            ("zpage_bad_pages_at_end", z.bad_pages as f64),
            ("zpage_resident_bytes_at_end", z.resident_bytes as f64),
            ("zpage_file_bytes_at_end", z.file_bytes as f64),
            ("zpage_group_bytes_at_end", z.group_bytes as f64),
        ]
    }
    fn zpage_heat(&self) -> String {
        let Some(db) = self.db.as_ref() else {
            return String::new();
        };
        db.zpage_heat()
            .iter()
            .map(|h| {
                let lo = String::from_utf8_lossy(&h.lo[..h.lo.len().min(16)]).into_owned();
                format!("{lo}:{}:{}MB:{}", h.keys, h.file_bytes >> 20, h.decodes)
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn forms_by_partition(&self) -> Vec<String> {
        self.db
            .as_ref()
            .map_or(Vec::new(), |db| db.forms_by_partition())
    }

    fn forms_drop_reasons(&self) -> String {
        self.db.as_ref().map_or(String::new(), |db| {
            let st = db.stats();
            let (drops, refusals) = (st.forms_drops, st.rebase_refusals);
            let f = |a: &[u64; 16]| {
                a.iter()
                    .enumerate()
                    .filter(|(_, n)| **n > 0)
                    .map(|(i, n)| format!("{i}:{n}"))
                    .collect::<Vec<_>>()
                    .join(",")
            };
            format!("drops {} refusals {}", f(&drops), f(&refusals))
        })
    }

    fn memory_census(&self) -> Vec<(String, u64)> {
        let Some(db) = self.db.as_ref() else {
            return Vec::new();
        };
        let mut c = db.memory_census();
        // Where the tables `State::replaced` keeps are kept from: the live
        // tables over the store's life, the writer's upkeep's last look
        // among them, and how many the state holds for it -- a table held
        // past the look is the trim's to make at the next publish, which a
        // store that is only read may never make.
        let st = db.stats();
        let (kept, lives, look) = (st.replaced_kept, st.table_lives, st.upkeep_look_lives);
        c.push(("look_lives_n".into(), lives));
        c.push(("look_at_n".into(), if look == u64::MAX { 0 } else { look }));
        c.push(("replaced_kept_n".into(), kept as u64));
        c
    }
    fn zpages_state(&self) -> Option<ZState> {
        let db = self.db.as_ref()?;
        let c = db.zpage_counts();
        let (mut files, mut stray) = (0, 0);
        for e in std::fs::read_dir(&self.path)
            .into_iter()
            .flatten()
            .flatten()
        {
            let name = e.file_name().to_string_lossy().into_owned();
            // Under a cipher a form file is an envelope under its
            // segment's token (`x-<token>.z`), written first under that
            // name and `.tmp`, which is the stray one.
            if self.cipher {
                if name.starts_with("x-") && name.ends_with(".z") {
                    files += 1;
                } else if name.starts_with("x-") && name.ends_with(".z.tmp") {
                    stray += 1;
                }
                continue;
            }
            if name.starts_with("zpg-") {
                if name.ends_with(".zpg") {
                    files += 1;
                } else {
                    stray += 1;
                }
            }
        }
        Some(ZState {
            forced: db.options().zpages == supdb::ZPages::Always,
            auto: db.options().zpages == supdb::ZPages::Auto,
            reads: c.reads,
            raw: c.rawserves + c.fallbacks,
            partitions: c.partitions,
            form_files: c.form_files,
            small: c.small_partitions,
            damaged: c.damaged,
            files,
            stray,
            stride: db.options().zpages_stride == supdb::ZStride::Forced,
            stride_files: c.stride_files,
        })
    }
    fn thread_reader(&self) -> Res<ReaderOpener> {
        let db = self.db.as_ref().ok_or("db closed")?;
        // Claimed now, on this thread: the handle's slot in the reader
        // table. `Latest`, the handle's default, sees every commit before
        // a read, and the load's last is behind `sync`.
        let r = db.reader().map_err(|e| e.to_string())?;
        // Beside the arm that stands with FASTER a reader sees each write as
        // it is made, as FASTER's sessions do, and no batch whole.
        if self.inplace {
            r.set_isolation(supdb::Isolation::Dirty);
        }
        if self.ordread {
            let tally = self.ord_threads.clone();
            return Ok(Box::new(move || {
                Ok(Box::new(TallyReader { r, tally }) as Box<dyn ThreadReader>)
            }));
        }
        Ok(Box::new(move || Ok(Box::new(r) as Box<dyn ThreadReader>)))
    }
    fn hold_snapshot(&mut self) -> Res<Option<SnapshotHold>> {
        let db = self.db.as_ref().ok_or("db closed")?;
        // A handle of its own, claimed here, whose snapshot is the store as
        // the last commit left it.
        let r = db.reader().map_err(|e| e.to_string())?;
        SnapshotHold::on_thread(move |holding| {
            r.snapshot();
            holding.until_dropped();
            drop(r);
            Ok(())
        })
        .map(Some)
    }
    fn thread_writers(&mut self, n: usize) -> Res<Vec<WriterOpener<'_>>> {
        let db = self.db.as_mut().ok_or("db closed")?;
        // The readers claimed here, as `thread_reader` claims them, and
        // the one writer lent to the threads behind a mutex: supdb takes
        // writes from one handle, so a thread's batch is the handle held
        // for the batch's puts and its commit. The reads take no lock:
        // a `Reader` under `Latest` sees every commit before a read.
        // A store that shares on demand takes a thread's writes through
        // its handle as a shared one does, and its handles are claimed as
        // handles that write (`Db::writer`): the first claim installs the
        // shared table (`Atomicity::Write`), here, where the
        // threads are given their handles, outside the clock, as FASTER's
        // log is allocated whole at its store's open (`Sizing::log_whole`).
        // A refused write still commits and writes again
        // (`SupdbSharedWriter::freeze`): a table that fills is frozen so.
        let shared = self.shared || db.shares();
        let mut readers = Vec::with_capacity(n);
        for _ in 0..n {
            readers.push(if db.shares() {
                db.writer().map_err(|e| e.to_string())?
            } else {
                db.reader().map_err(|e| e.to_string())?
            });
        }
        let db = std::sync::Arc::new(std::sync::Mutex::new(db));
        let writes = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let wrote = std::sync::Arc::new(std::sync::Mutex::new(WriteRing::new()));
        Ok(readers
            .into_iter()
            .map(|r| {
                let (db, writes, wrote) = (db.clone(), writes.clone(), wrote.clone());
                Box::new(move || {
                    Ok(if shared {
                        Box::new(SupdbSharedWriter {
                            db,
                            r,
                            freezes: std::cell::Cell::new(0),
                            freeze_us: std::cell::Cell::new(0),
                        }) as Box<dyn ThreadWriter + '_>
                    } else {
                        Box::new(SupdbWriter {
                            db,
                            r,
                            pending: PendingPuts::default(),
                            writes,
                            wrote,
                            newest: Vec::new(),
                            refused: std::cell::Cell::new(0),
                            dirty: false,
                        }) as Box<dyn ThreadWriter + '_>
                    })
                }) as WriterOpener<'_>
            })
            .collect())
    }
    fn memtable_entries(&self) -> Option<u64> {
        self.db.as_ref().map(|db| db.unsealed_keys() as u64)
    }
    fn rewrites(&self) -> Option<u64> {
        self.db.as_ref().map(|db| {
            let w = db.seal_waits();
            w.joins + w.merges
        })
    }
    /// `formless_reads` and `formless_scans` are what the gate sent to the
    /// form files and a partition had none for. What the gate serves raw the
    /// engine counts nowhere: it is the operations less the forms' own.
    ///
    /// The stall is the writer's: its waits on a seal, those the frozen
    /// tables' bytes made it wait among them (`SealWaits::frozen_byte_wait_ns`
    /// is a part of `join_wait_ns`), and its commits' holds for the upkeep
    /// thread. The waits to take the upkeep back are in neither, since a
    /// scan makes them too and they are counted together.
    fn marks(&self) -> Vec<(&'static str, u64)> {
        let Some(db) = self.db.as_ref() else {
            return Vec::new();
        };
        let w = db.seal_waits();
        let z = db.zpage_counts();
        vec![
            ("flushes", w.joins),
            ("merges", w.merges),
            ("stall_us", w.join_wait_ns / 1000 + db.upkeep_counts()[5]),
            ("to_second_form", z.sel_installs),
            ("converted", z.stride_converts + z.stride_converts_back),
            ("to_raw", z.sel_exit_e1 + z.sel_exit_e2 + z.sel_exit_e3),
            ("form_reads", z.reads),
            ("formless_reads", z.rawserves + z.fallbacks),
            ("stride_reads", z.stride_reads),
            ("form_scans", z.scans),
            ("formless_scans", z.raw_scans),
        ]
    }
    fn standing(&self) -> Vec<(&'static str, u64)> {
        let Some(db) = self.db.as_ref() else {
            return Vec::new();
        };
        let z = db.zpage_counts();
        vec![
            ("unsealed_keys", db.unsealed_keys() as u64),
            ("pieces", db.levels().1 as u64),
            ("partitions", z.partitions),
            ("form_files", z.form_files),
            ("stride_files", z.stride_files),
            ("phase", u64::from(z.phase)),
        ]
    }
    fn delete_batch(&mut self, keys: &[&[u8]]) -> Res<()> {
        let db = self.db.as_mut().ok_or("db closed")?;
        for k in keys {
            db.delete(k);
        }
        self.committed(keys.len())
    }
    fn background(&self) -> Vec<(&'static str, u64)> {
        self.db.as_ref().map_or_else(Vec::new, |db| {
            let (seal, merge) = db.in_flight();
            vec![
                ("seal_in_flight", u64::from(seal)),
                ("merge_in_flight", u64::from(merge)),
            ]
        })
    }
    fn sync(&mut self) -> Res<()> {
        if let Some(db) = self.db.as_mut() {
            // The default drains: commit AND seal AND partition, so the seal
            // cost lands in the load window and the read phase answers from
            // routed segments, as `Rocks::sync` flushes its memtables and
            // waits out its compactions.
            // PROBE: with `SUPDB_SYNC_CENSUS` set, the census by owner and
            // the allocator's totals before the flush, after it, after a
            // settle and after the form files (`synccensus`); never set
            // for a row.
            let census = std::env::var_os("SUPDB_SYNC_CENSUS").is_some();
            let line = |db: &supdb::Db, at: &str| {
                if !census {
                    return;
                }
                #[cfg(all(target_os = "linux", target_env = "gnu"))]
                // SAFETY: mallinfo2 reads the allocator's own totals.
                let mi = unsafe { libc::mallinfo2() };
                #[cfg(all(target_os = "linux", target_env = "gnu"))]
                let (inuse, free) = (mi.uordblks as u64 >> 20, mi.fordblks as u64 >> 20);
                #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
                let (inuse, free) = (0u64, 0u64);
                let fields: Vec<String> = db
                    .memory_census()
                    .iter()
                    .filter(|(_, v)| *v > 0)
                    .map(|(k, v)| {
                        if k.ends_with("_n") {
                            format!("{k} {v}")
                        } else {
                            format!("{k} {:.1}", *v as f64 / (1u64 << 20) as f64)
                        }
                    })
                    .collect();
                eprintln!(
                    "synccensus {at} inuse_mb {inuse} free_mb {free} mapped_mb {} | {}",
                    supdb::Db::mapped_bytes() >> 20,
                    fields.join(" ")
                );
                #[cfg(feature = "alloc-census")]
                crate::alloc_census::report("syncthreads", "supdb", at);
            };
            line(db, "before");
            if census {
                crate::run::lag_arenas("syncarenas", "supdb", "before");
            }
            // PROBE: with `SUPDB_SYNC_TRIM` set, the allocator's free bytes
            // handed back before the flush starts the closing merge, and
            // the process's anonymous bytes either side (`synctrim`);
            // never set for a row.
            #[cfg(all(target_os = "linux", target_env = "gnu"))]
            if std::env::var_os("SUPDB_SYNC_TRIM").is_some() {
                let a0 = crate::run::anon_resident_bytes().unwrap_or(0);
                // SAFETY: malloc_trim takes the allocator's own locks.
                unsafe {
                    libc::malloc_trim(0);
                }
                let a1 = crate::run::anon_resident_bytes().unwrap_or(0);
                eprintln!("synctrim anon_mb {} after_mb {}", a0 >> 20, a1 >> 20);
                if census {
                    crate::run::lag_arenas("syncarenas", "supdb", "trimmed");
                }
            }
            if self.drain {
                db.flush().map_err(|e| e.to_string())?;
            } else {
                db.sync().map_err(|e| e.to_string())?;
            }
            line(db, "flushed");
            if census {
                db.settle().map_err(|e| e.to_string())?;
                line(db, "settled");
            }
            // The second form, forced: a flush is answered before the
            // segment work's later steps, and the arm would read the raw
            // form of every partition without the form files this waits for.
            // Their build is in the load window, and so is the arm's.
            if self.zpages {
                db.zpages_settle().map_err(|e| e.to_string())?;
                line(db, "zsettled");
            }
        }
        Ok(())
    }
    /// The seals and merges in flight joined (`Db::settle`): a drain is
    /// answered before the merge of the pieces it leaves, which ran on
    /// into the lag sweep's points beside the bursts, and the buffered
    /// arm's one-percent burst read one rep in six at a third of its rate
    /// for it. The pieces the
    /// background leaves below its trigger still stand after this, and
    /// the `lagcounters` line counts them.
    fn settle(&mut self) -> Res<()> {
        if let Some(db) = self.db.as_mut() {
            db.settle().map_err(|e| e.to_string())?;
        }
        Ok(())
    }
    /// The counts say what is going and what was begun: a build's job, a
    /// warm, a sample, a merge's own builds, a seal, a merge. The controller
    /// is at rest once none is going and none of them has moved for
    /// `RESTS_AFTER`. A layout held from the start has no controller, and its
    /// form files are made by `sync`.
    fn rest(&mut self) -> Res<Duration> {
        let Some(db) = self.db.as_ref() else {
            return Ok(Duration::ZERO);
        };
        if db.options().zpages != supdb::ZPages::Auto || db.zpage_counts().auto_inert != 0 {
            return Ok(Duration::ZERO);
        }
        let mut seen = None;
        let mut since = Instant::now();
        loop {
            let (z, w, going) = (db.zpage_counts(), db.seal_waits(), db.in_flight());
            let begun = [z.build_starts, z.warm_starts, z.samples, z.finish_starts];
            let taken = [z.build_collected, z.warm_collected, z.samples_collected];
            let forms = [u64::from(z.phase), z.partitions, z.form_files];
            let at = (begun, taken, forms, z.finish_live, w.joins, w.merges, going);
            if seen != Some(at) {
                seen = Some(at);
                since = Instant::now();
            }
            let ended = begun[..3] == taken && z.finish_live == 0 && going == (false, false);
            let still = since.elapsed();
            if ended && still >= RESTS_AFTER {
                return Ok(still);
            }
            if still >= STUCK_AFTER {
                return Err(format!(
                    "the store's own work has stood still for {} s: {at:?}",
                    still.as_secs()
                ));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    fn compact(&mut self) -> Res<()> {
        if let Some(db) = self.db.as_mut() {
            db.flush().map_err(|e| e.to_string())?;
            db.settle().map_err(|e| e.to_string())?;
        }
        Ok(())
    }
    fn fold(&mut self) -> Res<()> {
        if let Some(db) = self.db.as_mut() {
            db.flush().map_err(|e| e.to_string())?;
            db.settle().map_err(|e| e.to_string())?;
            // Under the controller the partitions a merge rewrote are built
            // again by the segment work in its own time: waited for here, a
            // two-minute cap on the wait.
            if db.options().zpages != supdb::db::ZPages::Off {
                let t = std::time::Instant::now();
                loop {
                    let c = db.zpage_counts();
                    if c.form_files >= c.partitions || t.elapsed().as_secs() >= 120 {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
            }
        }
        Ok(())
    }
    fn size_bytes(&self) -> u64 {
        dir_size(&self.path)
    }
}

/// How long a store's own work stands still before it is at rest
/// (`Supdb::rest`): past the two looks, a second apart, that the controller
/// takes before it leaves the raw form in memory
/// (`zselect::FITS_TO_SUSPECT_TICKS`), the most it waits for between two of
/// its steps toward a build with no reads coming.
const RESTS_AFTER: Duration = Duration::from_secs(3);

/// How long one job of a store's stands before a run is refused for it: a
/// form file is seconds of a builder's time.
const STUCK_AFTER: Duration = Duration::from_secs(300);

// ---------------------------------------------------------------- rocksdb --

/// RocksDB: the LSM a user who wants writes would otherwise pick, opened
/// with one stated configuration (`create_tuned`) in both guarantees; the
/// configuration it ships with is kept as `rocksdb-nosync`, for the rows
/// that carry it.
#[cfg(feature = "rocksdb")]
pub struct Rocks {
    /// Shared with the reader threads: the handle is `Sync`, and a thread
    /// reads through this one with read options of its own.
    db: std::sync::Arc<rocksdb::DB>,
    path: PathBuf,
    sync: bool,
    tuned: bool,
    /// Whether the SSTs are LZ4-compressed (`rocksdb-tuned-lz4`): the tuned
    /// arm with the one compression a deployment would turn on, for the
    /// bounded roster, where what the device holds is what a read costs.
    /// Off, every block is stored uncompressed, as every arm's was.
    lz4: bool,
    /// Whether `sync` flushes the memtable and compacts everything, so the
    /// load window carries the same drain the engine's default does
    /// and the reads run against a fully compacted tree.
    drain: bool,
    /// Whether the store's files are encrypted (`rocksdb-tuned-enc`,
    /// feature `enc`): the tuned arm on RocksDB's encrypted Env under
    /// AES-256-CTR (`enc.rs`, `shim/rocks_enc.cc`), the WAL and the
    /// manifest with the tables. Its pair is `rocksdb-tuned`, which it
    /// differs from in the Env alone.
    enc: bool,
    /// Whether the store's tables are RocksDB's PlainTable (`rocksdb-plain`).
    plain: bool,
    /// The setting this arm moves of the tuned one's, for an arm kept to
    /// price it (`ROCKS_PRICED`).
    moved: Option<Moved>,
    read: rocksdb::ReadOptions,
    /// The bytes of the fixed prefix the store was opened to seek by
    /// (`Sizing::prefix`), zero for none.
    prefix: usize,
}

/// Whether `arm`'s keys of several values are kept in its engine's own form
/// for them (`Engine::multimap`) rather than under composite keys read by
/// an ordered scan: the form that read faster for the engine in `multi`'s
/// shape (`bench/EVIDENCE.md`). LMDB's duplicates did, at every quick rung
/// or level; RocksDB's prefix seek read slower from ten to a hundred
/// thousand keys, and RocksDB keeps the composite keys, but on PlainTable
/// files, which have no other order to read them in.
pub fn multimap_form(arm: &str) -> bool {
    arm.starts_with("lmdb") || arm == "rocksdb-plain"
}

/// The commits a RocksDB write buffer holds at least: the count at which
/// RocksDB's own stall time read zero at every quick rung, both loads and
/// both guarantees, with the buffers merged alone (`bench/EVIDENCE.md`).
const ROCKS_WB_COMMITS: u64 = 4;

/// The buffers RocksDB is given where a buffer is small: enough that a
/// load at the suite's rate never has a buffer to wait for while the ones
/// before it flush (`bench/EVIDENCE.md`, the stall count).
const ROCKS_BUFFERS: u64 = 32;

/// The files level 0 holds before RocksDB compacts it, where its default is
/// four, in the arm of the small write buffers: paired beside them at three
/// million keys, both loads of both arms read faster or level at eight in
/// two sittings (`bench/EVIDENCE.md`).
const ROCKS_L0_TRIGGER: i32 = 8;

/// The files level 0 takes past its compaction trigger before RocksDB slows
/// its writers, and before it stops them: RocksDB's own distances, its
/// defaults of 20 and 36 over its trigger of 4, kept as it ships them
/// beside the trigger the suite moved, so the trigger narrows no headroom.
/// At eight and RocksDB's 20, its buffered shuffled load met level 0's
/// slowdown at three million keys.
const ROCKS_L0_SLOWDOWN_AFTER: i32 = 16;
const ROCKS_L0_STOP_AFTER: i32 = 32;

/// The bytes RocksDB's buffers hold together at most in core: the four
/// buffers of 128 MiB the base gave every store, which the full rows ran.
const ROCKS_BUFFERS_TOTAL: u64 = 4 * (128 << 20);

/// The write side of `rocksdb-tuned-smallbuffers` for a store of `bytes` of
/// records, committed `batch_bytes` at a time, under a bound of `bound`
/// bytes (zero: none):
/// the write buffer's bytes and the count of buffers. The buffer is a
/// thirty-second of the store, between `ROCKS_WB_COMMITS` commits (and
/// 64 KiB) and 128 MiB, so a load flushes about thirty-two of them
/// whatever the rung. The count is `ROCKS_BUFFERS` while their total
/// stays within `ROCKS_BUFFERS_TOTAL`, and falls as the buffer rises:
/// never under four, which is what a buffer at its cap gets, so the
/// buffers together never hold more than the base's four of 128 MiB.
/// Under a bound they hold a third of it at most (`bound / (3 n)` a
/// buffer), beside the block cache's third (`rocks_block_cache`), as
/// "Setup Options and Basic Tuning" budgets a block cache at "about 1/3 of
/// your total memory budget". `None` where the pass said no size.
fn rocks_write_side(bytes: u64, bound: u64, batch_bytes: u64) -> Option<(u64, u64)> {
    if bytes == 0 {
        return None;
    }
    let cap = 128 << 20;
    let least = (ROCKS_WB_COMMITS * batch_bytes).clamp(64 << 10, cap);
    let wb = (bytes / 32).clamp(least, cap);
    let n = (ROCKS_BUFFERS_TOTAL / wb).clamp(4, ROCKS_BUFFERS);
    let wb = if bound == 0 {
        wb
    } else {
        wb.min(bound / (3 * n)).max(64 << 10)
    };
    Some((wb, n))
}

/// That every open of a RocksDB store at `dir` ran under one write buffer:
/// each open leaves an `OPTIONS-*` file naming the options it ran under,
/// and RocksDB keeps the newest two. A store a crashed child wrote and its
/// parent reopened (`run::recover_store`) holds both opens, so two files
/// are required of an arm of RocksDB's, and a store of no other engine's
/// is not read.
pub fn opened_alike(arm: &str, dir: &Path) -> Res<()> {
    // An arm on the encrypted Env writes its options files as ciphertext,
    // which no read of the directory can name a write buffer from; it
    // opens through the same `Rocks::with` and sizing as its twin in the
    // clear, whose recovery this checks.
    if !arm.starts_with("rocksdb") || arm.ends_with("-enc") {
        return Ok(());
    }
    let sizes = options_write_buffers(dir)?;
    if sizes.len() < 2 {
        return Err(format!(
            "{arm} at {}: {} options files, where a crashed store and its reopen leave two",
            dir.display(),
            sizes.len()
        ));
    }
    if sizes.windows(2).any(|w| w[0].1 != w[1].1) {
        return Err(format!(
            "{arm} at {}: its opens ran under different write buffers: {sizes:?}",
            dir.display()
        ));
    }
    Ok(())
}

/// The write buffer each `OPTIONS-*` file in a RocksDB store's `dir`
/// names, by file, oldest first: RocksDB writes one at each open and keeps
/// the newest two.
fn options_write_buffers(dir: &Path) -> Res<Vec<(String, String)>> {
    let mut sizes = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))? {
        let path = entry.map_err(|e| e.to_string())?.path();
        let named = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if !named.starts_with("OPTIONS-") || named.ends_with(".dbtmp") {
            continue;
        }
        let text =
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let said: Vec<&str> = text
            .lines()
            .filter_map(|l| l.trim().strip_prefix("write_buffer_size="))
            .collect();
        match said[..] {
            [one] => sizes.push((named.to_string(), one.to_string())),
            _ => {
                return Err(format!(
                    "{named}: {} write buffer sizes, not one",
                    said.len()
                ))
            }
        }
    }
    // By the file's number, which RocksDB takes from the manifest's
    // counter: zero-padded to six places, longer past them.
    sizes.sort_by_key(|(n, _)| {
        let num: u64 = n.trim_start_matches("OPTIONS-").parse().unwrap_or(0);
        num
    });
    Ok(sizes)
}

#[cfg(test)]
thread_local! {
    /// Bytes a second RocksDB's background writes are held to in a test
    /// that sets it (`Rocks::with`), none by default.
    static ROCKS_TEST_RATE: std::cell::Cell<Option<i64>> = const { std::cell::Cell::new(None) };
}

/// RocksDB's block cache under a bound of `bound` bytes: a third of it,
/// what RocksDB's "Setup Options and Basic Tuning" recommends a block
/// cache be of the memory budget, where supdb sizes its own from the group
/// it runs in. In core, and with no bound said, a third of the machine's
/// memory.
fn rocks_block_cache(bound: u64) -> Res<u64> {
    match bound {
        0 => Ok(crate::env::memory_bytes()? / 3),
        b => Ok(b / 3),
    }
}

/// One setting of `rocksdb-tuned` moved, each an arm of its own
/// (`ROCKS_PRICED`): what the tuned arm's settings were chosen by, and what
/// anyone who doubts one can pair again (`bench/ARMS.md`, *RocksDB's
/// settings*). The rosters hold what shows the other side of a choice no
/// one setting serves, `SmallBuffers`, `Memtable` in core, and `Block4k` with
/// LZ4 under a bound, and `--arms` opens the rest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Moved {
    /// Write buffers sized to the store (`rocks_write_side`) with level 0
    /// compacted at eight files, where RocksDB ships two buffers of 64 MiB
    /// and four files: the write side its loads are faster under and its
    /// scans and its reads beside writes slower, in the rosters beside the
    /// default as the arm that shows the other side.
    SmallBuffers,
    /// Level 0 compacted at eight files alone.
    L0Eight,
    /// Blocks of the 4 KiB RocksDB ships.
    Block4k,
    /// Table files left to the kernel's writeback until their sync, as
    /// RocksDB ships them.
    NoBytesPerSync,
    /// The LRU block cache RocksDB opens with, which takes a lock at every
    /// hit, in the lock-free one's place.
    LruCache,
    /// A block cache of 256 MB in core, which holds the whole store up to
    /// about 2.3 million of the suite's records.
    Cache256,
    /// A hash index in each data block beside its binary search ("Data
    /// Block Hash Index").
    DataHash,
    /// What RocksDB's `OptimizeForPointLookup` sets that the tuned arm has
    /// not: that hash index, and a Bloom filter over the memtable's whole
    /// keys in a fiftieth of its buffer.
    PointLookup,
    /// Table files read through a mapping, as supdb and LMDB read theirs,
    /// and not into the block cache (`allow_mmap_reads`).
    MmapReads,
    /// Blocks written with no checksum (`kNoChecksum`), so that a compaction
    /// computes none and checks none of what it reads.
    NoChecksum,
    /// Every log a new file, as RocksDB ships it, whose syncs then each
    /// move the file's size with the blocks.
    NoRecycleLog,
    /// One retired log kept to be written over, where the arm keeps none,
    /// and four where it keeps one.
    RecycleOne,
    RecycleFour,
    /// Level 0's index and filter blocks not pinned in the block cache.
    NoPin,
    /// The compactions its load queued left running at its `sync`, which
    /// flushes the memtables alone, as supdb's leaves a merge in flight.
    NoCompactionWait,
    /// The memtable left as the load leaves it: a `sync` that syncs the log
    /// and flushes nothing, so that a store no larger than a write buffer
    /// is read from memory and a crashed one is replayed from its log.
    Memtable,
    /// That, and the memtable flushed by RocksDB for the scans that step
    /// over versions in it that they do not return: fifty in one step, or
    /// fifty in all at two a step or more (`memtable_op_scan_flush_trigger`,
    /// `memtable_avg_op_scan_flush_trigger`).
    ScanFlush,
}

#[cfg(feature = "rocksdb")]
impl Moved {
    /// Whether the arm's `sync` leaves its memtable be.
    fn keeps_memtable(self) -> bool {
        matches!(self, Moved::Memtable | Moved::ScanFlush)
    }
}

/// The tuned arm a priced one is, but for the setting it moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tuned {
    /// `rocksdb-tuned`.
    Durable,
    /// `rocksdb-tuned-nosync`.
    Buffered,
    /// `rocksdb-tuned-lz4`.
    Lz4,
}

/// The arms that price one setting of the tuned RocksDB: the arm, the one
/// it differs from, and the setting it moves. The rosters hold
/// `-smallbuffers` everywhere, `-memtable` in core and
/// `rocksdb-tuned-lz4-block4k` under a bound.
const ROCKS_PRICED: [(&str, Tuned, Moved); 34] = [
    (
        "rocksdb-tuned-smallbuffers",
        Tuned::Durable,
        Moved::SmallBuffers,
    ),
    (
        "rocksdb-tuned-nosync-smallbuffers",
        Tuned::Buffered,
        Moved::SmallBuffers,
    ),
    ("rocksdb-tuned-l0eight", Tuned::Durable, Moved::L0Eight),
    (
        "rocksdb-tuned-nosync-l0eight",
        Tuned::Buffered,
        Moved::L0Eight,
    ),
    ("rocksdb-tuned-block4k", Tuned::Durable, Moved::Block4k),
    (
        "rocksdb-tuned-nosync-block4k",
        Tuned::Buffered,
        Moved::Block4k,
    ),
    (
        "rocksdb-tuned-nobytespersync",
        Tuned::Durable,
        Moved::NoBytesPerSync,
    ),
    (
        "rocksdb-tuned-nosync-nobytespersync",
        Tuned::Buffered,
        Moved::NoBytesPerSync,
    ),
    ("rocksdb-tuned-lrucache", Tuned::Durable, Moved::LruCache),
    (
        "rocksdb-tuned-nosync-lrucache",
        Tuned::Buffered,
        Moved::LruCache,
    ),
    ("rocksdb-tuned-cache256", Tuned::Durable, Moved::Cache256),
    (
        "rocksdb-tuned-nosync-cache256",
        Tuned::Buffered,
        Moved::Cache256,
    ),
    ("rocksdb-tuned-datahash", Tuned::Durable, Moved::DataHash),
    (
        "rocksdb-tuned-nosync-datahash",
        Tuned::Buffered,
        Moved::DataHash,
    ),
    (
        "rocksdb-tuned-pointlookup",
        Tuned::Durable,
        Moved::PointLookup,
    ),
    (
        "rocksdb-tuned-nosync-pointlookup",
        Tuned::Buffered,
        Moved::PointLookup,
    ),
    ("rocksdb-tuned-mmapreads", Tuned::Durable, Moved::MmapReads),
    (
        "rocksdb-tuned-nochecksum",
        Tuned::Durable,
        Moved::NoChecksum,
    ),
    (
        "rocksdb-tuned-nosync-nochecksum",
        Tuned::Buffered,
        Moved::NoChecksum,
    ),
    (
        "rocksdb-tuned-nosync-mmapreads",
        Tuned::Buffered,
        Moved::MmapReads,
    ),
    ("rocksdb-tuned-nopin", Tuned::Durable, Moved::NoPin),
    ("rocksdb-tuned-nosync-nopin", Tuned::Buffered, Moved::NoPin),
    (
        "rocksdb-tuned-nowait",
        Tuned::Durable,
        Moved::NoCompactionWait,
    ),
    (
        "rocksdb-tuned-nosync-nowait",
        Tuned::Buffered,
        Moved::NoCompactionWait,
    ),
    ("rocksdb-tuned-memtable", Tuned::Durable, Moved::Memtable),
    (
        "rocksdb-tuned-nosync-memtable",
        Tuned::Buffered,
        Moved::Memtable,
    ),
    ("rocksdb-tuned-scanflush", Tuned::Durable, Moved::ScanFlush),
    (
        "rocksdb-tuned-nosync-scanflush",
        Tuned::Buffered,
        Moved::ScanFlush,
    ),
    (
        "rocksdb-tuned-norecyclelog",
        Tuned::Durable,
        Moved::NoRecycleLog,
    ),
    ("rocksdb-tuned-recycle4", Tuned::Durable, Moved::RecycleFour),
    (
        "rocksdb-tuned-nosync-recycle1",
        Tuned::Buffered,
        Moved::RecycleOne,
    ),
    ("rocksdb-tuned-lz4-block4k", Tuned::Lz4, Moved::Block4k),
    ("rocksdb-tuned-lz4-memtable", Tuned::Lz4, Moved::Memtable),
    (
        "rocksdb-tuned-lz4-norecyclelog",
        Tuned::Lz4,
        Moved::NoRecycleLog,
    ),
];

/// `arm`'s row of `ROCKS_PRICED`.
fn rocks_priced(arm: &str) -> Option<(&'static str, Tuned, Moved)> {
    ROCKS_PRICED.into_iter().find(|(name, ..)| *name == arm)
}

/// The settings the tuned RocksDB is opened with that are not RocksDB's own
/// defaults, each on its reason in `bench/ARMS.md`: what `Rocks::with` sets
/// and what `db_bench_flags` hands RocksDB's own tool, so the two run one
/// configuration. `None` is RocksDB's default, left alone.
#[derive(Clone, Copy, Debug, PartialEq)]
struct RocksSettings {
    /// The block cache's bytes, and whether it is RocksDB's lock-free one.
    cache: u64,
    hyper: bool,
    /// Bloom filter bits a key.
    bloom: f64,
    jobs: i32,
    /// A write buffer's bytes and the count of buffers.
    buffers: Option<(u64, u64)>,
    /// Level 0's files at a compaction, at a slowdown and at a stop.
    l0: Option<(i32, i32, i32)>,
    block: Option<usize>,
    bytes_per_sync: Option<u64>,
    data_hash: bool,
    /// The share of a write buffer its filter over whole keys takes.
    memtable_bloom: Option<f64>,
    mmap_reads: bool,
    no_checksum: bool,
    pin_l0: bool,
    recycle: Option<usize>,
    /// The versions of the memtable's a scan steps over before RocksDB
    /// flushes it: in one step, and a step on average.
    scan_flush: Option<(u32, u32)>,
}

/// The tuned RocksDB's settings for the store and the bound `s` says, its
/// commits synced or not, with `moved` moved.
fn rocks_settings(s: &Sizing, sync: bool, moved: Option<Moved>) -> Res<RocksSettings> {
    let bound = s.bound.unwrap_or(0);
    let key = if s.key == 0 {
        crate::run::KEY_SIZE as u64
    } else {
        s.key
    };
    let record = key + s.value;
    let is = |m| moved == Some(m);
    Ok(RocksSettings {
        cache: match moved {
            Some(Moved::Cache256) if bound == 0 => 256 << 20,
            _ => rocks_block_cache(bound)?,
        },
        // RocksDB's "production-ready alternative to LRUCache" (its
        // HISTORY.md), sized by itself: faster in core by a pairing and
        // no faster under a bound (`ARMS.md`), where the default stands.
        hyper: bound == 0 && !is(Moved::LruCache),
        // "Setup Options and Basic Tuning": "a good value is `10`".
        bloom: 10.0,
        // The same page, Other General Options: `opts.max_background_jobs =
        // 6;`. RocksDB widens its thread pools to the jobs at its open.
        jobs: 6,
        buffers: is(Moved::SmallBuffers).then(|| {
            rocks_write_side(s.keys * record, bound, s.batch * record).unwrap_or((128 << 20, 4))
        }),
        l0: (is(Moved::SmallBuffers) || is(Moved::L0Eight)).then_some((
            ROCKS_L0_TRIGGER,
            ROCKS_L0_TRIGGER + ROCKS_L0_SLOWDOWN_AFTER,
            ROCKS_L0_TRIGGER + ROCKS_L0_STOP_AFTER,
        )),
        // The same options: `table_options.block_size = 16 * 1024;` and
        // `options.bytes_per_sync = 1048576;`.
        block: (!is(Moved::Block4k)).then_some(16 << 10),
        bytes_per_sync: (!is(Moved::NoBytesPerSync)).then_some(1 << 20),
        data_hash: is(Moved::DataHash) || is(Moved::PointLookup),
        memtable_bloom: is(Moved::PointLookup).then_some(0.02),
        mmap_reads: is(Moved::MmapReads),
        no_checksum: is(Moved::NoChecksum),
        pin_l0: !is(Moved::NoPin),
        // Not on the page: RocksDB's own `options.h` has it "more efficient
        // because the blocks are already allocated and fdatasync does not
        // need to update the inode after each write". So of a store that
        // syncs each commit, in core and under a bound: without a sync a
        // log kept is one more the kernel writes to the device,
        // where a new one is deleted before its writeback.
        recycle: match moved {
            Some(Moved::NoRecycleLog) => None,
            Some(Moved::RecycleOne) => Some(1),
            Some(Moved::RecycleFour) => Some(4),
            _ => sync.then_some(1),
        },
        // Off in RocksDB, which names no value to begin from: these are of
        // the range its own stress test draws from (`tools/db_crashtest.py`).
        scan_flush: is(Moved::ScanFlush).then_some((50, 2)),
    })
}

/// The flags that run db_bench, RocksDB's own tool, as `arm`'s store of
/// `keys` of the suite's records is opened in core (`bench db-bench-flags`,
/// `scripts/comparators.sh`). Where db_bench opens a store with a default
/// of its own and not RocksDB's, RocksDB's is said: the two tools' options
/// files then differ in no option but `DB_BENCH_ALONE`'s (`db_bench_apart`).
pub fn db_bench_flags(arm: &str, keys: u64) -> Res<String> {
    let moved = match (arm, rocks_priced(arm)) {
        ("rocksdb-tuned", _) => None,
        (_, Some((_, Tuned::Durable, moved))) => Some(moved),
        _ => return Err(format!("db_bench runs no arm named {arm}")),
    };
    let set = rocks_settings(
        &Sizing {
            keys,
            value: crate::run::VALUE_SIZE as u64,
            batch: crate::run::BATCH as u64,
            ..Sizing::default()
        },
        true,
        moved,
    )?;
    let mut flags = vec![
        "--compression_type=none".to_string(),
        "--level_compaction_dynamic_level_bytes=1".to_string(),
        "--enable_pipelined_write=0".to_string(),
        "--delayed_write_rate=16777216".to_string(),
        "--cache_high_pri_pool_ratio=0.5".to_string(),
        "--index_shortening_mode=1".to_string(),
        "--table_cache_numshardbits=6".to_string(),
        "--pin_top_level_index_and_filter=1".to_string(),
        "--hard_pending_compaction_bytes_limit=274877906944".to_string(),
        "--dump_malloc_stats=0".to_string(),
        "--auto_readahead_size=1".to_string(),
        format!("--cache_size={}", set.cache),
        format!("--bloom_bits={}", set.bloom),
        "--cache_index_and_filter_blocks=1".to_string(),
        format!(
            "--pin_l0_filter_and_index_blocks_in_cache={}",
            u8::from(set.pin_l0)
        ),
        format!("--max_background_jobs={}", set.jobs),
    ];
    if set.hyper {
        flags.push("--cache_type=auto_hyper_clock_cache".to_string());
    }
    if let Some((bytes, n)) = set.buffers {
        flags.push(format!("--write_buffer_size={bytes}"));
        flags.push(format!("--max_write_buffer_number={n}"));
    }
    if let Some((files, slow, stop)) = set.l0 {
        flags.push(format!("--level0_file_num_compaction_trigger={files}"));
        flags.push(format!("--level0_slowdown_writes_trigger={slow}"));
        flags.push(format!("--level0_stop_writes_trigger={stop}"));
    }
    if let Some(b) = set.block {
        flags.push(format!("--block_size={b}"));
    }
    if let Some(b) = set.bytes_per_sync {
        flags.push(format!("--bytes_per_sync={b}"));
    }
    if set.data_hash {
        flags.push("--use_data_block_hash_index=1".to_string());
    }
    if set.no_checksum {
        flags.push("--checksum_type=0".to_string());
    }
    if set.mmap_reads {
        flags.push("--mmap_read=true".to_string());
    }
    if let Some(share) = set.memtable_bloom {
        flags.push(format!("--memtable_bloom_size_ratio={share}"));
        flags.push("--memtable_whole_key_filtering=true".to_string());
    }
    if let Some((one, _)) = set.scan_flush {
        flags.push(format!("--memtable_op_scan_flush_trigger={one}"));
    }
    Ok(flags.join(" "))
}

/// The options the store db_bench opens under `db_bench_flags` may differ
/// from the arm's in: the log files kept to be written over, for which it
/// has no flag and which its store does without; the versions a scan may
/// step over on average, for which it has none either; the name it gives the
/// same filter; and what no read, load or scan of its reaches. Without the log
/// file kept, the suite's ordered load, a thousand records a sync as its own
/// is, runs at 0.98x twice, 0.93x and 0.82x, 1.02x and 0.98x, and 0.97x and
/// 0.98x at ten, thirty, a hundred and three hundred thousand keys, slower in
/// six rounds of six in one sitting of the first and in five in one of the
/// second (`bench/scripts/pair.sh rocksdb-tuned rocksdb-tuned-norecyclelog SIZE
/// --passes load --reps 6`, at `d3bb704e7`).
#[cfg(feature = "rocksdb")]
const DB_BENCH_ALONE: [&str; 6] = [
    "recycle_log_file_num",
    "memtable_avg_op_scan_flush_trigger",
    "filter_policy",
    "listeners",
    "create_missing_column_families",
    "compaction_options_fifo",
];

/// The options in which the RocksDB store at `dir`, db_bench's, differs from
/// `arm`'s of `keys` keys, by the options files the two wrote, past the ones
/// it may (`DB_BENCH_ALONE`): none, where the two run one configuration.
pub fn db_bench_apart(arm: &str, keys: u64, dir: &Path) -> Res<Vec<String>> {
    #[cfg(not(feature = "rocksdb"))]
    return Err(format!("{arm} {keys} {}: no RocksDB", dir.display()));
    #[cfg(feature = "rocksdb")]
    {
        let sizing = Sizing {
            keys,
            value: crate::run::VALUE_SIZE as u64,
            batch: crate::run::BATCH as u64,
            ..Sizing::map(1)
        };
        let ours = std::env::temp_dir().join(format!("supdb-bench-apart-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&ours);
        let opened = open_sized(arm, &ours, &sizing).map(drop);
        let set = opened.and_then(|()| rocks_options(&ours));
        let _ = std::fs::remove_dir_all(&ours);
        let (set, theirs) = (set?, rocks_options(dir)?);
        let names: std::collections::BTreeSet<&String> = set.keys().chain(theirs.keys()).collect();
        Ok(names
            .into_iter()
            .filter(|n| !DB_BENCH_ALONE.contains(&n.as_str()) && set.get(*n) != theirs.get(*n))
            .map(|n| {
                let of = |m: &std::collections::BTreeMap<String, String>| {
                    m.get(n).cloned().unwrap_or_else(|| "absent".into())
                };
                format!("{n}: {arm} {}, db_bench {}", of(&set), of(&theirs))
            })
            .collect())
    }
}

/// Whether `arm` prices one setting of the tuned RocksDB (`ROCKS_PRICED`):
/// a comparator's code, whatever it moves.
pub fn prices_rocksdb(arm: &str) -> bool {
    rocks_priced(arm).is_some()
}

/// The version of LMDB this build's `lmdb` arms run, by LMDB's own word.
pub fn lmdb_version() -> Option<String> {
    #[cfg(not(feature = "lmdb"))]
    return None;
    #[cfg(feature = "lmdb")]
    {
        let v = heed::lmdb_version();
        Some(format!("{}.{}.{}", v.major, v.minor, v.patch))
    }
}

/// What a RocksDB arm is opened as.
#[cfg(feature = "rocksdb")]
#[derive(Clone, Copy, Default)]
struct RocksShape {
    sync: bool,
    tuned: bool,
    drain: bool,
    lz4: bool,
    enc: bool,
    plain: bool,
    moved: Option<Moved>,
}

#[cfg(feature = "rocksdb")]
impl RocksShape {
    /// `rocksdb-tuned`: what the other tuned arms differ from by one field.
    const TUNED: RocksShape = RocksShape {
        sync: true,
        tuned: true,
        drain: false,
        lz4: false,
        enc: false,
        plain: false,
        moved: None,
    };
}

#[cfg(feature = "rocksdb")]
impl Rocks {
    pub fn create(path: &Path, sync: bool) -> Res<Rocks> {
        Rocks::with(
            path,
            RocksShape {
                sync,
                ..RocksShape::default()
            },
        )
    }

    /// The deployed shape rather than the shipped one, stated in full so the
    /// claim can name it: a block cache of a third of the machine's memory, so every block a read wants is in memory
    /// after the first touch, as it is for the mapped engines, and under a
    /// bound one of a third of the bound (`rocks_block_cache`), a 10-bit
    /// Bloom filter per SST with index and filter blocks cached and level
    /// 0's pinned, blocks of 16 KiB, tables handed to the device a mebibyte
    /// at a time, and six background jobs, each as "Setup Options and Basic
    /// Tuning" sets it. In core the cache is RocksDB's lock-free one, and
    /// one retired log is kept to be written over, each by a pairing
    /// (`EVIDENCE.md`). The write side is RocksDB's own, its memtables
    /// flushed and its compactions waited out at `sync` (see `with`). Not a
    /// tuning contest: one stated configuration a reader can recognise as a
    /// deployment.
    pub fn create_tuned(path: &Path) -> Res<Rocks> {
        Rocks::with(path, RocksShape::TUNED)
    }

    /// The tuned configuration with commits that do not reach the device:
    /// the buffered group's RocksDB, in the durable group's configuration.
    /// It differs from `rocksdb-tuned` in the sync and in what a sync
    /// decides, the logs recycled.
    pub fn create_tuned_nosync(path: &Path) -> Res<Rocks> {
        Rocks::with(
            path,
            RocksShape {
                sync: false,
                ..RocksShape::TUNED
            },
        )
    }

    /// The tuned configuration with its SSTs LZ4-compressed, the one
    /// compression a deployment would turn on, `rocksdb-tuned-lz4`: for
    /// the bounded roster, where a comparison against an uncompressed
    /// RocksDB measured a shape no deployment past memory would run. The
    /// suite's own values are a hundred bytes of the payload generator's,
    /// so what LZ4 makes of them is the row's `bytes_on_disk_per_byte`.
    pub fn create_tuned_lz4(path: &Path) -> Res<Rocks> {
        Rocks::with(
            path,
            RocksShape {
                lz4: true,
                ..RocksShape::TUNED
            },
        )
    }

    /// Tuned, and drained at `sync`: memtable flushed, every level
    /// compacted into one, inside the window -- the engine's default
    /// shape, charged to RocksDB.
    pub fn create_tuned_drain(path: &Path) -> Res<Rocks> {
        Rocks::with(
            path,
            RocksShape {
                drain: true,
                ..RocksShape::TUNED
            },
        )
    }

    /// The tuned configuration on the encrypted Env, durable
    /// (`rocksdb-tuned-enc`) or buffered (`rocksdb-tuned-nosync-enc`).
    #[cfg(feature = "enc")]
    pub fn create_tuned_enc(path: &Path, sync: bool) -> Res<Rocks> {
        Rocks::with(
            path,
            RocksShape {
                sync,
                enc: true,
                ..RocksShape::TUNED
            },
        )
    }

    /// RocksDB's own point-read specialist, `rocksdb-plain`: the tuned
    /// write side over PlainTable files, which a read reaches through a
    /// mapping and a hash of the key with no block and no block cache
    /// between, as its "PlainTable Format" page has the prefix extractor for
    /// the hash and its Tuning Guide `allow_mmap_reads`. The prefix is the
    /// whole key, so a hash slot is a key's and not a run's. In that mode
    /// the format keeps no order across prefixes ("Non-prefix-based `Seek()`
    /// is not supported"), so the arm has no ordered scan, and a file of it
    /// is in memory or read a page fault at a time.
    pub fn create_plain(path: &Path) -> Res<Rocks> {
        Rocks::with(
            path,
            RocksShape {
                plain: true,
                ..RocksShape::TUNED
            },
        )
    }

    /// The tuned configuration with one setting moved (`ROCKS_PRICED`).
    fn create_moved(path: &Path, of: Tuned, moved: Moved) -> Res<Rocks> {
        Rocks::with(
            path,
            RocksShape {
                sync: of != Tuned::Buffered,
                lz4: of == Tuned::Lz4,
                moved: Some(moved),
                ..RocksShape::TUNED
            },
        )
    }

    fn with(path: &Path, shape: RocksShape) -> Res<Rocks> {
        let RocksShape {
            sync,
            tuned,
            drain,
            lz4,
            enc,
            plain,
            moved,
        } = shape;
        std::fs::create_dir_all(path).map_err(|e| e.to_string())?;
        let mut o = rocksdb::Options::default();
        o.create_if_missing(true);
        // The options keep the Env alive for the store they open.
        #[cfg(feature = "enc")]
        if enc {
            o.set_env(&enc::rocks_env());
        }
        #[cfg(not(feature = "enc"))]
        if enc {
            return Err(NO_ENC.to_string());
        }
        o.set_compression_type(if lz4 {
            rocksdb::DBCompressionType::Lz4
        } else {
            rocksdb::DBCompressionType::None
        });
        // A store of keys of several values in RocksDB's own form for them
        // (`Sizing::prefix`), as its "Prefix Seek" page configures one: a
        // fixed prefix extractor, the key before its round
        // (`NewFixedPrefixTransform(prefix_len)`); the tables' Bloom
        // filters of prefixes alone (`whole_key_filtering = false`, "If you
        // also need Get() to use whole key filters, leave it to true", and
        // the store's reads are by prefix); and a prefix Bloom filter over
        // the memtable (`memtable_prefix_bloom_size_ratio = 0.1`).
        let prefix = if tuned { sizing().prefix as usize } else { 0 };
        let mut scan_flush = None;
        if tuned {
            let set = rocks_settings(&sizing(), sync, moved)?;
            scan_flush = set.scan_flush;
            let mut bbo = rocksdb::BlockBasedOptions::default();
            let cache = if set.hyper {
                // The charge zero: RocksDB sizes its table as it runs.
                rocksdb::Cache::new_hyper_clock_cache(set.cache as usize, 0)
            } else {
                rocksdb::Cache::new_lru_cache(set.cache as usize)
            };
            bbo.set_block_cache(&cache);
            bbo.set_bloom_filter(set.bloom, false);
            if prefix > 0 {
                bbo.set_whole_key_filtering(false);
            }
            // "Setup Options and Basic Tuning", Other General Options:
            // `table_options.cache_index_and_filter_blocks = true;` and
            // `table_options.pin_l0_filter_and_index_blocks_in_cache = true;`.
            bbo.set_cache_index_and_filter_blocks(true);
            bbo.set_pin_l0_filter_and_index_blocks_in_cache(set.pin_l0);
            if set.no_checksum {
                bbo.set_checksum_type(rocksdb::ChecksumType::NoChecksum);
            }
            if let Some(b) = set.block {
                bbo.set_block_size(b);
            }
            if set.data_hash {
                bbo.set_data_block_index_type(rocksdb::DataBlockIndexType::BinaryAndHash);
            }
            o.set_block_based_table_factory(&bbo);
            o.set_allow_mmap_reads(set.mmap_reads);
            if let Some(share) = set.memtable_bloom {
                o.set_memtable_prefix_bloom_ratio(share);
                o.set_memtable_whole_key_filtering(true);
            }
            o.set_max_background_jobs(set.jobs);
            if let Some((bytes, n)) = set.buffers {
                o.set_write_buffer_size(bytes as usize);
                o.set_max_write_buffer_number(n as i32);
            }
            if let Some((files, slow, stop)) = set.l0 {
                o.set_level_zero_file_num_compaction_trigger(files);
                o.set_level_zero_slowdown_writes_trigger(slow);
                o.set_level_zero_stop_writes_trigger(stop);
            }
            if let Some(b) = set.bytes_per_sync {
                o.set_bytes_per_sync(b);
            }
            if let Some(n) = set.recycle {
                o.set_recycle_log_file_num(n);
            }
            // A test's seam: the flushes and compactions written slowly, so
            // that they run past the writes and the sync is what ends them.
            #[cfg(test)]
            if let Some(rate) = ROCKS_TEST_RATE.with(|r| r.get()) {
                o.set_ratelimiter(rate, 10_000, 10);
            }
        }
        if prefix > 0 {
            o.set_prefix_extractor(rocksdb::SliceTransform::create_fixed_prefix(prefix));
            o.set_memtable_prefix_bloom_ratio(0.1);
        }
        if plain {
            // The format's defaults but the key's length, which every key
            // of a pass shares.
            let key = match sizing().key {
                0 => crate::run::KEY_SIZE,
                n => n as usize,
            };
            o.set_plain_table_factory(&rocksdb::PlainTableFactoryOptions {
                user_key_length: key as u32,
                bloom_bits_per_key: 10,
                hash_table_ratio: 0.75,
                index_sparseness: 16,
                huge_page_tlb_size: 0,
                encoding_type: rocksdb::KeyEncodingType::Plain,
                full_scan_mode: false,
                store_index_in_file: false,
            });
            o.set_allow_mmap_reads(true);
            // Under keys of several values the hash is of the key before its
            // round, and the values are a run behind one slot.
            if prefix == 0 {
                o.set_prefix_extractor(rocksdb::SliceTransform::create_fixed_prefix(key));
            }
        }
        let db = rocksdb::DB::open(&o, path).map_err(|e| e.to_string())?;
        // The binding has no setter for these two, which RocksDB takes while
        // a store is open as well.
        if let Some((one, mean)) = scan_flush {
            db.set_options(&[
                ("memtable_op_scan_flush_trigger", &one.to_string()),
                ("memtable_avg_op_scan_flush_trigger", &mean.to_string()),
            ])
            .map_err(|e| e.to_string())?;
        }
        let read = rocks_read();
        Ok(Rocks {
            prefix,
            db: std::sync::Arc::new(db),
            path: path.to_path_buf(),
            sync,
            tuned,
            lz4,
            drain,
            enc,
            plain,
            moved,
            read,
        })
    }
}

#[cfg(feature = "rocksdb")]
impl Rocks {
    /// The bytes of the logs in the store's directory that hold none of its
    /// records: a log numbered below the least RocksDB says it is to keep,
    /// whole, and of any other what stands past its last record, which in a
    /// retired file being written over is what it held before.
    fn retired_logs_bytes(&self) -> u64 {
        let least = rocksdb::properties::MIN_LOG_NUMBER_TO_KEEP;
        let least = self.db.property_int_value(least).ok().flatten();
        let past = |f: std::fs::DirEntry| {
            let name = f.file_name();
            let number: u64 = name.to_str()?.strip_suffix(".log")?.parse().ok()?;
            let held = held_bytes(&f.metadata().ok()?);
            if number < least.unwrap_or(0) {
                return Some(held);
            }
            let written = rocks_log_written(&f.path(), number).ok()??;
            Some(held.saturating_sub(written.next_multiple_of(4096)))
        };
        std::fs::read_dir(&self.path)
            .into_iter()
            .flat_map(|files| files.flatten())
            .filter_map(past)
            .sum()
    }
}

/// The bytes of RocksDB's log `path`, numbered `number`, up to its last
/// record, where RocksDB writes its logs over: each record then names the
/// log it is of (`db/log_format.h`), and the first that names another is
/// what the file held before. None of a log whose records name none.
#[cfg(feature = "rocksdb")]
fn rocks_log_written(path: &Path, number: u64) -> std::io::Result<Option<u64>> {
    use std::io::Read;
    /// The log's blocks, a record's header, and that of one naming its log.
    const BLOCK: usize = 32 << 10;
    const HEADER: usize = 7;
    const NAMING: usize = HEADER + 4;
    let mut file = std::fs::File::open(path)?;
    let mut block = Vec::with_capacity(BLOCK);
    let mut before = 0;
    loop {
        block.clear();
        file.by_ref().take(BLOCK as u64).read_to_end(&mut block)?;
        let mut at = 0;
        // What is left of a block too short for a header is padding.
        while at + NAMING <= block.len() {
            let h = &block[at..at + NAMING];
            let len = usize::from(u16::from_le_bytes([h[4], h[5]]));
            // The whole, first, middle and last pieces that name no log.
            if (1..=4).contains(&h[6]) {
                return Ok(None);
            }
            let of = u32::from_le_bytes([h[7], h[8], h[9], h[10]]);
            // Zero is a file's preallocated tail, and no kind of record.
            if h[6] == 0 || of != number as u32 || at + NAMING + len > block.len() {
                return Ok(Some(before + at as u64));
            }
            at += NAMING + len;
        }
        before += at as u64;
        if block.len() < BLOCK {
            return Ok(Some(before));
        }
        before += (BLOCK - at) as u64;
    }
}

/// The newest options file of the RocksDB store at `dir`, as its lines of
/// `name=value`.
#[cfg(feature = "rocksdb")]
fn rocks_options(dir: &Path) -> Res<std::collections::BTreeMap<String, String>> {
    let newest = std::fs::read_dir(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .flatten()
        .map(|d| d.path())
        .filter(|p| p.to_string_lossy().contains("/OPTIONS-"))
        .max()
        .ok_or("RocksDB names its options in no file")?;
    Ok(std::fs::read_to_string(newest)
        .map_err(|e| e.to_string())?
        .lines()
        .filter_map(|l| l.trim().split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect())
}

/// What `arm` opens RocksDB with that RocksDB would not, as one string: the
/// options its options file names apart from a stock store's, in order, and
/// the block cache, which no options file names. Of a store of 300,000 of
/// the suite's records under `bound`, so that it says the same of an arm at
/// every rung, and the cache by its share of the memory, so that it says
/// the same on every machine.
#[cfg(feature = "rocksdb")]
fn rocks_said(arm: &str, bound: Option<u64>) -> Res<String> {
    let sizing = Sizing {
        keys: 300_000,
        value: crate::run::VALUE_SIZE as u64,
        batch: crate::run::BATCH as u64,
        bound,
        ..Sizing::map(1)
    };
    static OPENED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = OPENED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!("supdb-bench-said-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let said = (|| {
        let (stock, ours) = (root.join("stock"), root.join("arm"));
        drop(Rocks::create(&stock, true)?);
        let e = open_sized(arm, &ours, &sizing)?;
        let cache = e.block_cache_bytes().unwrap_or(0);
        drop(e);
        let stock = rocks_options(&stock)?;
        let mut said: Vec<String> = rocks_options(&ours)?
            .into_iter()
            .filter(|(k, v)| stock.get(k) != Some(v))
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        let third = rocks_block_cache(bound.unwrap_or(0))?;
        let of = if cache == third {
            "a third of the memory".to_string()
        } else {
            cache.to_string()
        };
        let moved = rocks_priced(arm).map(|(.., m)| m);
        let hyper = arm.starts_with("rocksdb-tuned") && rocks_settings(&sizing, true, moved)?.hyper;
        said.push(format!(
            "block cache {}{of}",
            if hyper { "HyperClock " } else { "" }
        ));
        Ok(said.join("; "))
    })();
    let _ = std::fs::remove_dir_all(&root);
    said
}

/// What each arm of `arms` was opened with that its store does not ship:
/// `rocks_said` of a RocksDB arm, or why it could not be read, and of a
/// FASTER arm the pages it asks for and how its keys are hashed. What the row
/// records (`Row::opened`), an arm with nothing to say left out.
pub fn opened_with(arms: &[String], bound: Option<u64>) -> Vec<(String, String)> {
    let mut said = rocksdb_settings(arms, bound);
    said.extend(
        arms.iter()
            .filter(|a| a.starts_with("faster"))
            .map(|a| (a.clone(), faster_said(a))),
    );
    said
}

/// What FASTER's `arm` is opened with that FASTER would not choose alone.
fn faster_said(arm: &str) -> String {
    let hashed = "keys hashed two bytes at a time";
    if arm == "faster-smallpages" {
        return hashed.to_string();
    }
    format!("asked for pages of 2 MiB; {hashed}")
}

/// `rocks_said` of each RocksDB arm of `arms`, each read once a process.
fn rocksdb_settings(arms: &[String], bound: Option<u64>) -> Vec<(String, String)> {
    #[cfg(not(feature = "rocksdb"))]
    {
        let _ = (arms, bound);
        Vec::new()
    }
    #[cfg(feature = "rocksdb")]
    {
        type Said = std::collections::HashMap<(String, Option<u64>), String>;
        static SAID: std::sync::Mutex<Option<Said>> = std::sync::Mutex::new(None);
        let mut held = SAID.lock().unwrap_or_else(|e| e.into_inner());
        let held = held.get_or_insert_with(Said::new);
        arms.iter()
            .filter(|a| a.starts_with("rocksdb"))
            .map(|a| {
                let said = held.entry((a.clone(), bound)).or_insert_with(|| {
                    rocks_said(a, bound).unwrap_or_else(|e| format!("not read: {e}"))
                });
                (a.clone(), said.clone())
            })
            .collect()
    }
}

/// The read options of every RocksDB read the suite makes: its defaults
/// with `verify_checksums` off. The checksum axis is matched downward, as
/// LMDB has no checksum to turn on (`Features::checksums`), and off is
/// RocksDB's setting for it: a block a read fetches from a table file goes
/// unchecked, where a block in the block cache is checked by no read and
/// the memtable carries nothing to check. What it still checks, and what
/// the option reaches in the suite's shape, is in `bench/ARMS.md`, *What
/// each engine verifies*.
#[cfg(feature = "rocksdb")]
fn rocks_read() -> rocksdb::ReadOptions {
    let mut read = rocksdb::ReadOptions::default();
    read.set_verify_checksums(false);
    read
}

/// One read through whichever handle: the arm's own or a thread's.
#[cfg(feature = "rocksdb")]
fn rocks_get(db: &rocksdb::DB, read: &rocksdb::ReadOptions, key: &[u8]) -> Res<usize> {
    // Pinned: the value is lent from the block cache rather than copied
    // into an allocation of RocksDB's making, the same lend the other
    // engines give; the caller's copy is `consume`, as theirs is.
    Ok(db
        .get_pinned_opt(key, read)
        .map_err(|e| e.to_string())?
        .map(|v| consume(&v))
        .unwrap_or(0))
}

#[cfg(feature = "rocksdb")]
fn rocks_range(db: &rocksdb::DB, from: &[u8], n: usize) -> Res<usize> {
    // By value, and `ReadOptions` does not clone: one per scan, which is
    // one small allocation against a walk of `n` entries.
    let mut it = db.raw_iterator_opt(rocks_read());
    it.seek(from);
    let mut bytes = 0usize;
    let mut seen = 0usize;
    while it.valid() && seen < n {
        bytes += it.value().map(consume).unwrap_or(0);
        seen += 1;
        if seen < n {
            it.next();
        }
    }
    it.status().map_err(|e| e.to_string())?;
    Ok(bytes)
}

/// A reader thread's RocksDB: the shared handle, and read options of the
/// thread's own.
#[cfg(feature = "rocksdb")]
struct RocksReader {
    db: std::sync::Arc<rocksdb::DB>,
    read: rocksdb::ReadOptions,
}

#[cfg(feature = "rocksdb")]
impl ThreadReader for RocksReader {
    fn get(&mut self, key: &[u8]) -> Res<usize> {
        rocks_get(&self.db, &self.read, key)
    }
    fn range(&mut self, from: &[u8], n: usize) -> Res<usize> {
        rocks_range(&self.db, from, n)
    }
}

/// A writer thread's RocksDB: the shared handle, read options of the
/// thread's own, and the arm's write options.
#[cfg(feature = "rocksdb")]
struct RocksWriter {
    db: std::sync::Arc<rocksdb::DB>,
    read: rocksdb::ReadOptions,
    sync: bool,
}

#[cfg(feature = "rocksdb")]
impl ThreadWriter for RocksWriter {
    fn get(&mut self, key: &[u8]) -> Res<usize> {
        rocks_get(&self.db, &self.read, key)
    }
    fn update_batch(&mut self, items: &[(&[u8], &[u8])]) -> Res<()> {
        let mut b = rocksdb::WriteBatch::default();
        for &(k, v) in items {
            b.put(k, v);
        }
        let mut wo = rocksdb::WriteOptions::default();
        wo.set_sync(self.sync);
        self.db.write_opt(b, &wo).map_err(|e| e.to_string())
    }
}

#[cfg(feature = "rocksdb")]
impl Engine for Rocks {
    fn name(&self) -> &'static str {
        if let Some(moved) = self.moved {
            let of = match (self.sync, self.lz4) {
                (_, true) => Tuned::Lz4,
                (true, _) => Tuned::Durable,
                (false, _) => Tuned::Buffered,
            };
            return ROCKS_PRICED
                .into_iter()
                .find(|(_, o, m)| (*o, *m) == (of, moved))
                .map_or("rocksdb-unnamed", |(name, ..)| name);
        }
        if self.lz4 {
            return "rocksdb-tuned-lz4";
        }
        if self.plain {
            return "rocksdb-plain";
        }
        if self.enc {
            return match self.sync {
                true => "rocksdb-tuned-enc",
                false => "rocksdb-tuned-nosync-enc",
            };
        }
        match (self.sync, self.tuned, self.drain) {
            (_, true, true) => "rocksdb-tuned-drain",
            (true, true, false) => "rocksdb-tuned",
            (false, true, false) => "rocksdb-tuned-nosync",
            (true, false, _) => "rocksdb",
            (false, false, _) => "rocksdb-nosync",
        }
    }
    fn features(&self) -> Features {
        Features {
            durable_commit: self.sync,
            // A WriteBatch is applied whole or not at all and is readable by
            // this handle the moment `write` returns: the same atomic-batch,
            // read-your-writes contract the engine's `Txn` and LMDB's
            // write transaction give the suite. Reader isolation beyond that
            // is RocksDB's snapshot, which no workload here needs.
            transactions: true,
            checksums: false,
            reopen_for_write: true,
            read_your_writes: true,
            ordered_scan: !self.plain,
            write_calls: true,
        }
    }
    fn write_batch(&mut self, items: &[(&[u8], &[u8])]) -> Res<()> {
        let mut b = rocksdb::WriteBatch::default();
        for &(k, v) in items {
            b.put(k, v);
        }
        let mut wo = rocksdb::WriteOptions::default();
        wo.set_sync(self.sync);
        self.db.write_opt(b, &wo).map_err(|e| e.to_string())
    }
    fn get(&mut self, key: &[u8]) -> Res<usize> {
        rocks_get(&self.db, &self.read, key)
    }
    fn range(&mut self, from: &[u8], n: usize) -> Res<usize> {
        rocks_range(&self.db, from, n)
    }
    fn multimap(&mut self, _longest: usize) -> Res<bool> {
        Ok(self.prefix > 0)
    }
    fn multimap_rounds(&self) -> bool {
        true
    }
    fn read_all(&mut self, key: &[u8]) -> Res<usize> {
        // RocksDB's Prefix Seek: an iterator bounded to the seek key's
        // prefix (`prefix_same_as_start`), its seek answered through the
        // prefix Bloom filters of the memtable and the tables.
        let mut read = rocks_read();
        read.set_prefix_same_as_start(true);
        let mut it = self.db.raw_iterator_opt(read);
        it.seek(key);
        let mut bytes = 0usize;
        while it.valid() {
            bytes += it.value().map(consume).unwrap_or(0);
            it.next();
        }
        it.status().map_err(|e| e.to_string())?;
        Ok(bytes)
    }
    fn thread_reader(&self) -> Res<ReaderOpener> {
        // The handle is shared; what a thread gets of its own is read
        // options, made where they are used.
        let db = self.db.clone();
        Ok(Box::new(move || {
            let read = rocks_read();
            Ok(Box::new(RocksReader { db, read }) as Box<dyn ThreadReader>)
        }))
    }
    fn hold_snapshot(&mut self) -> Res<Option<SnapshotHold>> {
        let db = self.db.clone();
        SnapshotHold::on_thread(move |holding| {
            let snap = db.snapshot();
            holding.until_dropped();
            drop(snap);
            Ok(())
        })
        .map(Some)
    }
    /// The memtable flushed and every level compacted: RocksDB's old
    /// versions are dropped by a compaction unless a snapshot holds them.
    fn compact(&mut self) -> Res<()> {
        self.db.flush().map_err(|e| e.to_string())?;
        self.db.compact_range::<&[u8], &[u8]>(None, None);
        Ok(())
    }
    fn thread_writers(&mut self, n: usize) -> Res<Vec<WriterOpener<'_>>> {
        // The handle is shared for writes as for reads: RocksDB queues the
        // threads' batches and writes them as a group.
        let sync = self.sync;
        Ok((0..n)
            .map(|_| {
                let db = self.db.clone();
                Box::new(move || {
                    let read = rocks_read();
                    Ok(Box::new(RocksWriter { db, read, sync }) as Box<dyn ThreadWriter>)
                }) as WriterOpener<'_>
            })
            .collect())
    }
    fn sync(&mut self) -> Res<()> {
        // Everything written reaches the device. A tuned store's
        // memtables are flushed and its compactions waited out, as the
        // engine's default `sync` seals its own live table and lands it
        // (`Supdb::sync`): the reads after a load are of files and not of
        // memory tables, and the row's `memtable_entries` says so. The arms
        // that keep the memtable (`Moved::keeps_memtable`) flush nothing here, and
        // their reads are of it. The flush is the load's, in
        // its window, as the engine's seal is, and syncs the tables it
        // writes, so the log that held the same records is not synced as
        // well: of a store that does not sync its commits that would write
        // the load to the device twice. A store left as RocksDB ships
        // keeps its memtable, and syncs its log.
        if self.drain {
            self.db.flush().map_err(|e| e.to_string())?;
            self.db.compact_range::<&[u8], &[u8]>(None, None);
            return Ok(());
        }
        if self.moved == Some(Moved::NoCompactionWait) {
            return self.db.flush().map_err(|e| e.to_string());
        }
        if self.moved.is_some_and(Moved::keeps_memtable) {
            self.db.flush_wal(true).map_err(|e| e.to_string())?;
            return self.settle();
        }
        if self.tuned {
            let mut w = rocksdb::WaitForCompactOptions::default();
            w.set_flush(true);
            return self.db.wait_for_compact(&w).map_err(|e| e.to_string());
        }
        self.db.flush_wal(true).map_err(|e| e.to_string())
    }
    /// The flushes and compactions in flight or queued waited out, and none
    /// started: the memtable stands.
    fn settle(&mut self) -> Res<()> {
        let w = rocksdb::WaitForCompactOptions::default();
        self.db.wait_for_compact(&w).map_err(|e| e.to_string())
    }
    /// The store's files less what the logs RocksDB keeps to write over
    /// (`recycle_log_file_num`) hold of none of the store's.
    fn size_bytes(&self) -> u64 {
        dir_size(&self.path).saturating_sub(self.retired_logs_bytes())
    }
    fn sst_levels(&self) -> Option<(u64, u64)> {
        // A file below level 0 is a compaction's: a flush writes level 0.
        // RocksDB's dynamic level sizes (its default) fill the bottom
        // level first, so a compacted store is level 0 and the last, or
        // more.
        let mut levels = 0;
        let mut below = 0;
        for n in 0..7 {
            let files = self
                .db
                .property_int_value(format!("rocksdb.num-files-at-level{n}").as_str())
                .ok()
                .flatten()
                .unwrap_or(0);
            if files > 0 {
                levels += 1;
            }
            if n > 0 {
                below += files;
            }
        }
        Some((levels, below))
    }
    fn block_cache_bytes(&self) -> Option<u64> {
        self.db
            .property_int_value("rocksdb.block-cache-capacity")
            .ok()
            .flatten()
    }
    fn write_stall_us(&self) -> Option<u64> {
        // The DB's own count of the time `DelayWrite` held a writer
        // (`kIntStatsWriteStallMicros`), kept with no statistics object,
        // printed in the DB stats as hours, minutes and seconds to the
        // millisecond: the one place the C API hands it out.
        let text = self.db.property_value("rocksdb.dbstats").ok().flatten()?;
        rocks_cumulative_stall_us(&text)
    }
    fn write_buffer_bytes(&self) -> Option<u64> {
        options_write_buffers(&self.path)
            .ok()?
            .last()
            .and_then(|(_, b)| b.parse().ok())
    }
    fn background(&self) -> Vec<(&'static str, u64)> {
        let int = |p: &str| self.db.property_int_value(p).ok().flatten().unwrap_or(0);
        vec![
            (
                "running_compactions",
                int("rocksdb.num-running-compactions"),
            ),
            ("running_flushes", int("rocksdb.num-running-flushes")),
            (
                "pending_compaction_bytes",
                int("rocksdb.estimate-pending-compaction-bytes"),
            ),
        ]
    }
    fn stall_counts(&self) -> Vec<(&'static str, u64)> {
        let text = self
            .db
            .property_value("rocksdb.cf-write-stall-stats")
            .ok()
            .flatten()
            .unwrap_or_default();
        rocks_stall_counts(&text)
    }
    fn marks(&self) -> Vec<(&'static str, u64)> {
        let text = self
            .db
            .property_value("rocksdb.cfstats-no-file-histogram")
            .ok()
            .flatten()
            .unwrap_or_default();
        // A flush runs at the high priority, which has a thread of its own,
        // and no compaction does. Level 0's row counts the compactions
        // within level 0 beside them.
        let all = rocks_comp_count(&text).unwrap_or(0);
        let flushes = rocks_comp_count_of(&text, "High").unwrap_or(0);
        vec![
            ("flushes", flushes),
            ("merges", all.saturating_sub(flushes)),
            ("stall_us", self.write_stall_us().unwrap_or(0)),
        ]
    }
    fn standing(&self) -> Vec<(&'static str, u64)> {
        let int = |p: &str| self.db.property_int_value(p).ok().flatten().unwrap_or(0);
        vec![
            ("unsealed_keys", self.memtable_entries().unwrap_or(0)),
            ("l0_files", int("rocksdb.num-files-at-level0")),
            (
                "pending_bytes",
                int("rocksdb.estimate-pending-compaction-bytes"),
            ),
        ]
    }
    fn delete_batch(&mut self, keys: &[&[u8]]) -> Res<()> {
        let mut b = rocksdb::WriteBatch::default();
        for k in keys {
            b.delete(k);
        }
        let mut wo = rocksdb::WriteOptions::default();
        wo.set_sync(self.sync);
        self.db.write_opt(b, &wo).map_err(|e| e.to_string())
    }
    fn rewrites(&self) -> Option<u64> {
        let text = self
            .db
            .property_value("rocksdb.cfstats-no-file-histogram")
            .ok()
            .flatten()?;
        rocks_comp_count(&text)
    }
    fn memtable_entries(&self) -> Option<u64> {
        let int = |p: &str| self.db.property_int_value(p).ok().flatten();
        Some(
            int("rocksdb.num-entries-active-mem-table")?
                + int("rocksdb.num-entries-imm-mem-tables")?,
        )
    }
}

/// The conditions RocksDB counts a stall under, as its stats name them,
/// and as the row names them.
#[cfg(feature = "rocksdb")]
const ROCKS_STALLS: [(&str, &str); 6] = [
    ("memtable-limit-delays", "memtable_delays"),
    ("memtable-limit-stops", "memtable_stops"),
    ("l0-file-count-limit-delays", "l0_delays"),
    ("l0-file-count-limit-stops", "l0_stops"),
    ("pending-compaction-bytes-delays", "pending_bytes_delays"),
    ("pending-compaction-bytes-stops", "pending_bytes_stops"),
];

/// Each condition of `ROCKS_STALLS` with its count in RocksDB's
/// `Write Stall (count): name: n, ...` line, zero for one it does not name.
#[cfg(feature = "rocksdb")]
fn rocks_stall_counts(text: &str) -> Vec<(&'static str, u64)> {
    let said: Vec<(&str, u64)> = text
        .split_once(':')
        .map_or("", |(_, rest)| rest)
        .split(',')
        .filter_map(|kv| {
            let (k, v) = kv.split_once(':')?;
            Some((k.trim(), v.trim().parse().ok()?))
        })
        .collect();
    ROCKS_STALLS
        .iter()
        .map(|(theirs, ours)| {
            let n = said
                .iter()
                .find(|(k, _)| k == theirs)
                .map_or(0, |(_, n)| *n);
            (*ours, n)
        })
        .collect()
}

/// The `Comp(cnt)` of the first `Sum` row of RocksDB's compaction stats:
/// the sixth field from the row's end (`PrintLevelStats`: `Comp(cnt)`,
/// then the average, the keys in and dropped and the blob reads and
/// writes, none with a space in it), or none where there is no such row.
#[cfg(feature = "rocksdb")]
fn rocks_comp_count(text: &str) -> Option<u64> {
    rocks_comp_count_of(text, "Sum")
}

/// The same field of the first row named `of`: `High`, the priority the
/// flushes run at, in the table by priority after the levels', or `Sum`.
#[cfg(feature = "rocksdb")]
fn rocks_comp_count_of(text: &str, of: &str) -> Option<u64> {
    let row = text
        .lines()
        .find(|l| l.split_whitespace().next() == Some(of))?;
    let f: Vec<&str> = row.split_whitespace().collect();
    f.len().checked_sub(6).and_then(|i| f[i].parse().ok())
}

/// The microseconds of the `Cumulative stall:` line of RocksDB's DB stats,
/// `H:M:S` with the seconds to the millisecond (`AppendHumanMicros`, fixed
/// format), or none where the text holds no such line.
#[cfg(feature = "rocksdb")]
fn rocks_cumulative_stall_us(text: &str) -> Option<u64> {
    let line = text
        .lines()
        .find_map(|l| l.trim().strip_prefix("Cumulative stall: "))?;
    let hms = line.split_whitespace().next()?;
    let mut parts = hms.split(':');
    let (h, m, sec) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    let (h, m): (u64, u64) = (h.parse().ok()?, m.parse().ok()?);
    let (whole, frac) = sec.split_once('.')?;
    let (whole, frac): (u64, u64) = (whole.parse().ok()?, frac.parse().ok()?);
    if frac >= 1000 || sec.split_once('.')?.1.len() != 3 {
        return None;
    }
    Some(((h * 60 + m) * 60 + whole) * 1_000_000 + frac * 1_000)
}

// ------------------------------------------------------------------- lmdb --

#[cfg(feature = "lmdb")]
/// LMDB through heed.
///
/// The engine the design document names as the one Supdb had to beat for the
/// design to mean anything: mmap, single writer, many readers, no daemon. The
/// same architecture, with the two mechanisms Supdb did not adopt -- a
/// never-shrink-under-readers invariant and process-lock reader liveness.
pub struct Lmdb {
    env: heed::Env,
    db: heed::Database<heed::types::Bytes, heed::types::Bytes>,
    path: PathBuf,
    /// A read transaction held across operations, dropped when a write makes
    /// it stale.
    /// One for each `get` or `range` would be a cost LMDB pays and Supdb
    /// does not, whose adapter keeps its `Reader` across calls and makes it
    /// again only when dirty.
    txn: Option<heed::RoTxn<'static>>,
    /// MDB_NOSYNC: commit stops reaching the device.
    ///
    /// The buffered group's LMDB, beside `supdb-ingest`: commits that do not
    /// reach the device, where `lmdb` and `supdb` sync each one.
    nosync: bool,
    /// MDB_NORDAHEAD: the map opened with the kernel's readahead off, so a
    /// point read past the page cache faults one page and not the
    /// readahead window around it. Out of core, where every miss is a
    /// device read, the window is what a random read pays for a
    /// sequential one's benefit; this is the LMDB a user would configure
    /// for that regime, beside the default a user gets. Durable as the
    /// default is: the flag touches the read path alone.
    nordahead: bool,
    /// MDB_WRITEMAP: a transaction writes the map's own pages and a commit
    /// is an `msync` of them, with no copy of a dirty page made and written.
    /// Durable as the default is, and the setting LMDB's documentation
    /// names as the faster one where the store fits in memory; its price is
    /// that a stray write of the process's reaches the store.
    writemap: bool,
    /// Inside the ordered load (`Engine::ordered_load`): each key goes in
    /// with `MDB_APPEND`, which a user loading keys in order sets, so LMDB
    /// writes it at the tree's end with no search. LMDB compares the key
    /// with the tree's last itself and answers `MDB_KEYEXIST` for one at or
    /// below it before it changes anything (`_mdb_cursor_put`), and that
    /// key is put as any other: the adapter keeps no key of its own and
    /// compares nothing.
    ordered: bool,
    /// Records LMDB took by `MDB_APPEND` in the ordered loads, by its own
    /// answer to each: the count that says the verb fired, read where the
    /// load ends (`Engine::appended`).
    appended: u64,
    /// The last snapshot held (`Engine::hold_snapshot`): the transaction it
    /// is of, and whether its hold still stands.
    held: Option<(u64, std::sync::Weak<()>)>,
}

#[cfg(feature = "lmdb")]
impl Lmdb {
    pub fn create(path: &Path, map_gb: usize) -> Res<Lmdb> {
        Lmdb::with_flags(path, map_gb, true, heed::EnvFlags::empty())
    }

    /// The durable arm with commits that do not reach the device, and
    /// nothing else moved: what `lmdb-nosync-writemap` is paired against.
    pub fn create_nosync(path: &Path, map_gb: usize) -> Res<Lmdb> {
        Lmdb::with_flags(path, map_gb, false, heed::EnvFlags::empty())
    }

    /// The buffered group's LMDB: `lmdb-nosync` writing through its map, as LMDB's own report of
    /// stores in memory runs it: a commit clears the pages' marks and
    /// copies none to the file. After a power failure the file may be
    /// neither the store before a commit nor after it, as without a sync it
    /// may be in either form.
    pub fn create_nosync_writemap(path: &Path, map_gb: usize) -> Res<Lmdb> {
        Lmdb::with_flags(path, map_gb, false, heed::EnvFlags::WRITE_MAP)
    }

    /// The durable arm with readahead off (`nordahead`).
    pub fn create_nordahead(path: &Path, map_gb: usize) -> Res<Lmdb> {
        Lmdb::with_flags(path, map_gb, true, heed::EnvFlags::NO_READ_AHEAD)
    }

    /// The durable arm writing through its map (`writemap`).
    pub fn create_writemap(path: &Path, map_gb: usize) -> Res<Lmdb> {
        Lmdb::with_flags(path, map_gb, true, heed::EnvFlags::WRITE_MAP)
    }

    /// The durable arm with a map of `bytes`, for a test that holds a map
    /// to a store smaller than the gigabytes an arm is given.
    #[cfg(test)]
    pub(crate) fn create_bytes(path: &Path, bytes: usize) -> Res<Lmdb> {
        Lmdb::with_map(path, bytes, true, heed::EnvFlags::empty())
    }

    fn with_flags(path: &Path, map_gb: usize, sync: bool, flags: heed::EnvFlags) -> Res<Lmdb> {
        Lmdb::with_map(path, map_gb << 30, sync, flags)
    }

    fn with_map(path: &Path, map_bytes: usize, sync: bool, mut flags: heed::EnvFlags) -> Res<Lmdb> {
        std::fs::create_dir_all(path).map_err(|e| e.to_string())?;
        let env = unsafe {
            let mut o = heed::EnvOpenOptions::new();
            o.map_size(map_bytes).max_dbs(4);
            if !sync {
                flags |= heed::EnvFlags::NO_SYNC;
            }
            if !flags.is_empty() {
                o.flags(flags);
            }
            o.open(path)
        }
        .map_err(|e| e.to_string())?;
        let mut w = env.write_txn().map_err(|e| e.to_string())?;
        let db = env
            .create_database(&mut w, None)
            .map_err(|e| e.to_string())?;
        w.commit().map_err(|e| e.to_string())?;
        Ok(Lmdb {
            env,
            db,
            path: path.to_path_buf(),
            txn: None,
            nosync: !sync,
            nordahead: flags.contains(heed::EnvFlags::NO_READ_AHEAD),
            writemap: flags.contains(heed::EnvFlags::WRITE_MAP),
            ordered: false,
            appended: 0,
            held: None,
        })
    }

    /// The flags the environment was opened with, as LMDB reports them;
    /// the test that holds the readahead arm to one flag reads them.
    #[cfg(test)]
    fn env_flags(&self) -> heed::EnvFlags {
        self.env
            .flags()
            .ok()
            .flatten()
            .unwrap_or(heed::EnvFlags::empty())
    }

    /// The held read transaction, opened if there is not one.
    fn snapshot(&mut self) -> Res<&heed::RoTxn<'static>> {
        if self.txn.is_none() {
            self.txn = Some(
                self.env
                    .clone()
                    .static_read_txn()
                    .map_err(|e| e.to_string())?,
            );
        }
        Ok(self.txn.as_ref().expect("just filled"))
    }
}

#[cfg(feature = "lmdb")]
/// heed keeps every environment it opens in a registry of its own, and an
/// environment closes only once `prepare_for_closing` has taken the
/// registry's handle and every other handle is gone. Dropping the arm alone
/// closed nothing: every store a run opened stayed mapped until the process
/// exited, holding its disk after its directory was removed, and the second
/// store a pass opens at the first one's path was handed the first one back.
impl Drop for Lmdb {
    fn drop(&mut self) {
        // The held transaction owns a handle; the last one, in `env`, drops
        // after this and closes the environment.
        self.txn = None;
        let _ = self.env.clone().prepare_for_closing();
    }
}

#[cfg(feature = "lmdb")]
type LmdbDb = heed::Database<heed::types::Bytes, heed::types::Bytes>;

#[cfg(feature = "lmdb")]
/// One read under whichever transaction: the arm's held one or a thread's.
fn lmdb_get(db: LmdbDb, r: &heed::RoTxn<'_>, key: &[u8]) -> Res<usize> {
    // Lent from the mapping; the caller's copy is `consume`.
    Ok(db
        .get(r, key)
        .map_err(|e| e.to_string())?
        .map(consume)
        .unwrap_or(0))
}

#[cfg(feature = "lmdb")]
fn lmdb_range(db: LmdbDb, r: &heed::RoTxn<'_>, from: &[u8], n: usize) -> Res<usize> {
    let mut bytes = 0usize;
    let range = (std::ops::Bound::Included(from), std::ops::Bound::Unbounded);
    for row in db.range(r, &range).map_err(|e| e.to_string())?.take(n) {
        let (_, v) = row.map_err(|e| e.to_string())?;
        bytes += consume(v);
    }
    Ok(bytes)
}

#[cfg(feature = "lmdb")]
/// A reader thread's LMDB: a read transaction begun on the thread, over
/// the shared environment it holds a handle to.
struct LmdbReader {
    env: heed::Env,
    db: LmdbDb,
    txn: Option<heed::RoTxn<'static>>,
}

#[cfg(feature = "lmdb")]
impl LmdbReader {
    fn txn(&self) -> Res<&heed::RoTxn<'static>> {
        self.txn
            .as_ref()
            .ok_or_else(|| "lmdb reader: no read transaction".to_string())
    }
}

#[cfg(feature = "lmdb")]
impl ThreadReader for LmdbReader {
    fn get(&mut self, key: &[u8]) -> Res<usize> {
        lmdb_get(self.db, self.txn()?, key)
    }
    fn range(&mut self, from: &[u8], n: usize) -> Res<usize> {
        lmdb_range(self.db, self.txn()?, from, n)
    }
    fn fresh(&mut self) -> Res<()> {
        // The old transaction ends before the new one begins: a thread
        // holds one read slot.
        self.txn = None;
        self.txn = Some(
            self.env
                .clone()
                .static_read_txn()
                .map_err(|e| e.to_string())?,
        );
        Ok(())
    }
}

/// A writer thread's LMDB, as the arm itself runs on its one thread: a read
/// transaction held across the thread's reads and dropped at its next
/// write, which is a write transaction of the thread's own. LMDB admits
/// one write transaction at a time, so a thread's batch waits for the
/// others'.
#[cfg(feature = "lmdb")]
struct LmdbWriter {
    env: heed::Env,
    db: LmdbDb,
    txn: Option<heed::RoTxn<'static>>,
}

#[cfg(feature = "lmdb")]
impl ThreadWriter for LmdbWriter {
    fn get(&mut self, key: &[u8]) -> Res<usize> {
        if self.txn.is_none() {
            self.txn = Some(
                self.env
                    .clone()
                    .static_read_txn()
                    .map_err(|e| e.to_string())?,
            );
        }
        lmdb_get(self.db, self.txn.as_ref().expect("just filled"), key)
    }
    fn update_batch(&mut self, items: &[(&[u8], &[u8])]) -> Res<()> {
        self.txn = None;
        let mut w = self.env.write_txn().map_err(|e| e.to_string())?;
        for &(k, v) in items {
            self.db.put(&mut w, k, v).map_err(|e| e.to_string())?;
        }
        w.commit().map_err(|e| e.to_string())
    }
}

#[cfg(feature = "lmdb")]
impl Engine for Lmdb {
    fn name(&self) -> &'static str {
        match (self.nosync, self.nordahead) {
            (true, _) if self.writemap => "lmdb-nosync-writemap",
            (true, _) => "lmdb-nosync",
            (false, true) => "lmdb-nordahead",
            (false, false) if self.writemap => "lmdb-writemap",
            (false, false) => "lmdb",
        }
    }
    fn features(&self) -> Features {
        Features {
            durable_commit: !self.nosync,
            transactions: true,
            checksums: false,
            reopen_for_write: true,
            read_your_writes: true,
            ordered_scan: true,
            // Written through the map, a page reaches the file by no call.
            write_calls: !self.writemap,
        }
    }
    fn write_batch(&mut self, items: &[(&[u8], &[u8])]) -> Res<()> {
        // A held read transaction pins the version it was opened at, so it has
        // to go before a write, exactly as Supdb's adapter drops its Reader.
        self.txn = None;
        let mut w = self.env.write_txn().map_err(|e| e.to_string())?;
        if !self.ordered {
            for &(k, v) in items {
                self.db.put(&mut w, k, v).map_err(|e| e.to_string())?;
            }
            return w.commit().map_err(|e| e.to_string());
        }
        let mut appended = 0;
        for &(k, v) in items {
            match self.db.put_with_flags(&mut w, heed::PutFlags::APPEND, k, v) {
                Ok(()) => appended += 1,
                Err(heed::Error::Mdb(heed::MdbError::KeyExist)) => {
                    self.db.put(&mut w, k, v).map_err(|e| e.to_string())?
                }
                Err(e) => return Err(e.to_string()),
            }
        }
        w.commit().map_err(|e| e.to_string())?;
        self.appended += appended;
        Ok(())
    }
    fn delete_batch(&mut self, keys: &[&[u8]]) -> Res<()> {
        self.txn = None;
        let mut w = self.env.write_txn().map_err(|e| e.to_string())?;
        for k in keys {
            self.db.delete(&mut w, k).map_err(|e| e.to_string())?;
        }
        w.commit().map_err(|e| e.to_string())
    }
    fn ordered_load(&mut self, on: bool) -> Res<()> {
        self.ordered = on;
        Ok(())
    }
    fn appended(&self) -> Option<u64> {
        Some(self.appended)
    }
    fn get(&mut self, key: &[u8]) -> Res<usize> {
        let db = self.db;
        let r = self.snapshot()?;
        lmdb_get(db, r, key)
    }
    fn multimap(&mut self, longest: usize) -> Res<bool> {
        // A duplicate is held as a key is, so no longer than LMDB's key
        // size (511 bytes as built): a store of longer values keeps them
        // under composite keys.
        if longest > self.env.max_key_size() {
            return Ok(false);
        }
        // A database of its own in the environment, its keys' values
        // sorted duplicates, and every write and read of the arm goes to it
        // from here: the store is fresh, so nothing stands in the other.
        self.txn = None;
        let mut w = self.env.write_txn().map_err(|e| e.to_string())?;
        let dup: LmdbDb = self
            .env
            .database_options()
            .types::<heed::types::Bytes, heed::types::Bytes>()
            .name("multi")
            .flags(heed::DatabaseFlags::DUP_SORT)
            .create(&mut w)
            .map_err(|e| e.to_string())?;
        w.commit().map_err(|e| e.to_string())?;
        self.db = dup;
        Ok(true)
    }
    fn read_all(&mut self, key: &[u8]) -> Res<usize> {
        // `MDB_SET` and `MDB_NEXT_DUP` (heed's `get_duplicates`), each
        // value lent from the mapping and copied out as `get`'s is.
        let db = self.db;
        let r = self.snapshot()?;
        let mut bytes = 0usize;
        if let Some(dups) = db.get_duplicates(r, key).map_err(|e| e.to_string())? {
            for row in dups {
                let (_, v) = row.map_err(|e| e.to_string())?;
                bytes += consume(v);
            }
        }
        Ok(bytes)
    }
    fn range(&mut self, from: &[u8], n: usize) -> Res<usize> {
        let db = self.db;
        let r = self.snapshot()?;
        lmdb_range(db, r, from, n)
    }
    fn thread_reader(&self) -> Res<ReaderOpener> {
        // The environment is shared and the transaction is the thread's:
        // begun on it, since without `MDB_NOTLS` a read transaction lives
        // in the slot of the thread that began it, and dropped on it with
        // the reader. Begun after the load's last commit, so it reads the
        // store as loaded, as the arm's own held transaction does.
        let env = self.env.clone();
        let db = self.db;
        Ok(Box::new(move || {
            let txn = env.clone().static_read_txn().map_err(|e| e.to_string())?;
            Ok(Box::new(LmdbReader {
                env,
                db,
                txn: Some(txn),
            }) as Box<dyn ThreadReader>)
        }))
    }
    fn hold_snapshot(&mut self) -> Res<Option<SnapshotHold>> {
        // Begun on the hold's thread, as a thread reader's is, since the
        // arm's own thread may hold a read transaction of its own.
        let env = self.env.clone();
        let standing = std::sync::Arc::new(());
        self.held = Some((
            env.info().last_txn_id as u64,
            std::sync::Arc::downgrade(&standing),
        ));
        SnapshotHold::on_thread(move |holding| {
            let txn = env.static_read_txn().map_err(|e| e.to_string())?;
            holding.until_dropped();
            drop(txn);
            drop(standing);
            Ok(())
        })
        .map(Some)
    }
    fn reusable_bytes(&self) -> Res<u64> {
        let list = crate::lmdb_free::FreeList::read(&self.path).map_err(|e| e.to_string())?;
        let held = self.held.as_ref();
        let oldest = held.and_then(|(txn, standing)| standing.upgrade().map(|_| *txn));
        Ok(list.reusable(oldest.unwrap_or(list.last_txn)))
    }
    fn thread_writers(&mut self, n: usize) -> Res<Vec<WriterOpener<'_>>> {
        // The arm's own held read transaction goes first: it would pin the
        // pages of the store as it stood for as long as the threads write.
        self.txn = None;
        Ok((0..n)
            .map(|_| {
                let env = self.env.clone();
                let db = self.db;
                Box::new(move || {
                    Ok(Box::new(LmdbWriter { env, db, txn: None }) as Box<dyn ThreadWriter>)
                }) as WriterOpener<'_>
            })
            .collect())
    }
    fn sync(&mut self) -> Res<()> {
        self.txn = None;
        self.env.force_sync().map_err(|e| e.to_string())
    }
    fn size_bytes(&self) -> u64 {
        dir_size(&self.path)
    }
}

// ----------------------------------------------------------------- faster --

/// What a store is opened to hold, handed to `open_sized` and `reopen_sized` by the pass
/// that opens it: the LMDB map in gigabytes, the keys (zero: not said), the
/// memory bound (none in core) and each value's bytes (zero with the keys
/// unsaid). An engine that sizes itself up front reads it at its open:
/// FASTER's hash index and log, RocksDB's write side (`rocks_write_side`)
/// and block cache, the shared table's slots. It is the open's own value,
/// so every open of a store, a crashed child's and the parent's that reopens
/// it among them, runs under the sizing its pass handed it, and two opens
/// on two threads do not size each other's stores.
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Sizing {
    pub map_gb: usize,
    pub keys: u64,
    pub bound: Option<u64>,
    pub value: u64,
    /// The records a commit of the pass carries (zero: not said).
    pub batch: u64,
    /// The bytes of a key the pass writes (zero: the suite's sixteen).
    pub key: u64,
    /// The prefix a store of keys of several values is to seek by, the key
    /// before its round (zero: none), where the engine's own multimap form
    /// is chosen for it (`multimap_form`): RocksDB opens with a fixed
    /// prefix extractor of that length and prefix Bloom filters.
    pub prefix: u64,
    /// Whether FASTER's log is to stand whole in memory from the open, every
    /// page allocated and zeroed there (its own `pre_allocate_log`): said of
    /// the `threads` store, whose load is not timed, so that no pass over it
    /// pays for a page's first touch, as supdb's shared table is populated
    /// outside its clock (`Engine::thread_writers`). A store whose load is
    /// timed takes its pages as the log grows, inside the load's clock.
    pub log_whole: bool,
}

impl Sizing {
    /// A store whose size nobody said: the map alone, every engine at its
    /// own fallbacks. For a test or a probe of no pass.
    pub fn map(map_gb: usize) -> Sizing {
        Sizing {
            map_gb,
            ..Sizing::default()
        }
    }
}

thread_local! {
    /// The sizing of the open in progress on this thread (`open_sized`), which an
    /// arm's constructor, a `fn(&Path)`, reads at its open (`sizing`).
    static SIZING: std::cell::Cell<Sizing> = std::cell::Cell::new(Sizing::default());
}

#[cfg(test)]
thread_local! {
    /// Every sizing `open_sized` was handed on this thread.
    pub(crate) static OPENED_AT: std::cell::RefCell<Vec<Sizing>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// The sizing of the open in progress, as `open_sized` set it.
fn sizing() -> Sizing {
    SIZING.with(|s| s.get())
}

/// `f` with `s` the sizing an arm's constructor reads, the one before put
/// back after.
fn sized<T>(s: &Sizing, f: impl FnOnce() -> T) -> T {
    struct Put(Sizing);
    impl Drop for Put {
        fn drop(&mut self) {
            SIZING.with(|c| c.set(self.0));
        }
    }
    let _put = Put(SIZING.with(|c| c.replace(*s)));
    f()
}

/// A shared arm's shape beside `supdb-heldshared`'s
/// (`Supdb::create_held_shared`): its table sized as FASTER's log,
/// `supdb-heldsharedbig`, and that with its index sized from its cap,
/// `supdb-heldsharedbigcapindex`; and the big arm with its pins plain
/// stores the sweep fences for (`Options::asym_pins`),
/// `supdb-heldsharedbigasym`, or its table's index kept without marks,
/// `supdb-heldsharedbignomarks`.
#[derive(Clone, Copy, Default)]
pub struct SharedShape {
    pub big: bool,
    pub capindex: bool,
    pub asym: bool,
    pub nomarks: bool,
}

/// The slots `supdb-heldsharedbig`'s shared index takes
/// (`Options::shared_index_slots`): three for each key of the store, which
/// rounds up to a power of two at most a third loaded once every key is
/// in, where two a key would put a store of a power of two keys at the
/// half its table is full at. At three hundred thousand keys it is a
/// million slots, 8 MiB, half of FASTER's index for the same store.
fn shared_index_slots() -> usize {
    let keys = match sizing().keys {
        0 => 1 << 20,
        n => n,
    };
    3 * keys as usize
}

/// The bytes of values `supdb-heldsharedbig`'s shared live table takes
/// (`Options::shared_table_bytes`): twice the store's records as FASTER's
/// log counts them (`faster_sizes`), so that a table whose puts reuse what
/// they replace holds every key of the store, as FASTER's mutable region
/// does, with room for the ranges its writers have replaced and not yet
/// reused. Twice and not FASTER's four times, since the table's index is
/// sized from its cap, a slot of eight bytes for each thirty-two bytes of
/// values: at twice the records it is twice the bytes of FASTER's index for
/// the same store (32 MiB against 16 at three hundred thousand keys), and
/// at four times it would be four. A store whose size the pass did not say
/// takes the default of a million keys, as FASTER's arm does, and one whose
/// records come to more takes the most the option may be.
fn shared_table_bytes() -> usize {
    let keys = match sizing().keys {
        0 => 1 << 20,
        n => n,
    };
    let record = (8 + 16 + 8 + FASTER_VALUE as u64).div_ceil(8) * 8;
    (keys * record * 2).min(u32::MAX as u64 - 1) as usize
}

/// The buckets of FASTER's index under a bound: one to two keys, down to a
/// power of two.
fn faster_table(keys: u64) -> u64 {
    let half = (keys / 2).max(1024);
    if half.is_power_of_two() {
        half
    } else {
        half.next_power_of_two() / 2
    }
}

/// The bytes of FASTER's index for `keys` under a bound, and the least `arm`
/// takes whatever its index: its two overflow pages and its smallest log,
/// and as much as that log again for a read cache, whose arm takes its index
/// and a page of its overflow a second time as it syncs (`faster_copy`).
pub fn faster_least(arm: &str, keys: u64) -> (u64, u64) {
    let index = faster_table(keys) * FASTER_BUCKET;
    let log = (FASTER_HEAD_PAGES + 2) * FASTER_PAGE;
    if arm == FASTER_CACHED {
        return (2 * index, FASTER_OVERFLOW + 2 * log + FASTER_OVERFLOW / 2);
    }
    (index, FASTER_OVERFLOW + log)
}

/// What a checkpoint of a store with a read cache holds while it writes: a
/// copy of the index's `table` buckets, and one of each page of overflow
/// buckets in use, the first of its two at an index of a bucket to two or three
/// keys. FASTER takes the cache's addresses out of the copies
/// (`InternalHashTable::Checkpoint`, `MallocFixedPageSize::Checkpoint`); with
/// no cache it writes the index from where it stands.
fn faster_copy(table: u64) -> u64 {
    table * FASTER_BUCKET + FASTER_OVERFLOW / 2
}

/// FASTER's sizes for a store of `keys` keys: its hash index's buckets, the
/// bytes of its log held in memory, and the fraction of those pages it
/// updates in place, the rest read-only and copied to the tail on update.
///
/// In core, its own benchmark's index (`cc/benchmark-dir/benchmark.cc`):
/// half as many 64-byte buckets as keys, rounded up to the power of two the
/// index requires; and a log four times the records' bytes, more than its
/// benchmark's 2.9, so the whole
/// store is in memory, and in its mutable region until a checkpoint makes
/// what is there read-only, at the default fraction of 0.9 -- which needs
/// four read-only pages of 32 MiB beside the mutable ones, so a log of at
/// least 1 GiB.
///
/// Under a bound, a division of it, since FASTER fixes
/// both sizes at open and its log fills to its size, reads its log's files
/// with `O_DIRECT` and so has no page cache to lean on, and is killed past
/// the bound: the index at the same ratio rounded down instead, so it never
/// takes the half of a bound a rounding up gives it at ten million keys
/// (512 MiB); the two pages of overflow buckets the index allocates and
/// zeroes at open, 2^20 of them at 64 bytes each (`MallocFixedPageSize`,
/// whose first allocation adds the page after it), 128 MiB whatever the
/// keys; a sixteenth of the bound left for the process around it, in which
/// every pass of a row runs (`ARMS.md`); and the rest to the log, in whole
/// pages, at the default fraction or less, to keep the four read-only pages
/// the log needs. A bound too small for that is refused rather than sized into
/// a store that cannot hold its own minimum.
pub fn faster_sizes(keys: u64, bound: Option<u64>) -> Res<(u64, u64, f64)> {
    const PAGE: u64 = FASTER_PAGE;
    const HEAD_PAGES: u64 = FASTER_HEAD_PAGES;
    const FRACTION: f64 = 0.9;
    let Some(bound) = bound else {
        let table = (keys / 2).max(1024).next_power_of_two();
        // A record is an 8-byte header, the key, the generation word and the
        // value, rounded to eight: 136 bytes.
        let record = (8 + 16 + 8 + FASTER_VALUE as u64).div_ceil(8) * 8;
        let gib = 1u64 << 30;
        let log = (keys * record * 4).div_ceil(gib).max(1) * gib;
        return Ok((table, log, FRACTION));
    };
    let table = faster_table(keys);
    let left = bound
        .checked_sub(table * FASTER_BUCKET + FASTER_OVERFLOW + bound / 16)
        .ok_or_else(|| format!("a bound of {bound} bytes leaves FASTER no log beside its index"))?;
    let pages = left / PAGE;
    // At least two mutable pages beside the read-only ones.
    if pages < HEAD_PAGES + 2 {
        return Err(format!(
            "a bound of {bound} bytes leaves FASTER {pages} log pages beside its index of \
             {table} buckets, short of the {} it needs",
            HEAD_PAGES + 2
        ));
    }
    // FASTER takes the mutable pages as the fraction times the pages,
    // truncated: half a page over leaves exactly the four read-only ones.
    let mutable = FRACTION.min((pages - HEAD_PAGES) as f64 / pages as f64 + 0.5 / pages as f64);
    Ok((table, pages * PAGE, mutable))
}

/// `faster_sizes`' store with the copy a checkpoint takes (`faster_copy`) left
/// free, and a third of the log's pages then given to the read cache, or the
/// six it takes at the least: the sizes with the log less them, and the
/// cache's bytes. Refused where the log would be left short of its own six.
#[cfg_attr(not(faster), allow(dead_code))]
fn faster_cache_sizes((table, log, _): (u64, u64, f64)) -> Res<((u64, u64, f64), u64)> {
    let least = FASTER_HEAD_PAGES + 2;
    let copy = faster_copy(table);
    let pages = log.saturating_sub(copy) / FASTER_PAGE;
    let cache = (pages / 3).max(least);
    let left = pages.saturating_sub(cache);
    if left < least {
        return Err(format!(
            "FASTER's {pages} log pages, the {} MiB its checkpoint copies left free, leave none \
             for a read cache of {cache}",
            copy >> 20
        ));
    }
    let mutable = 0.9f64.min(((left - FASTER_HEAD_PAGES) as f64 + 0.5) / left as f64);
    Ok(((table, left * FASTER_PAGE, mutable), cache * FASTER_PAGE))
}

/// A page of FASTER's log, and the read-only ones it needs, which stand beside
/// two mutable ones at the least; a bucket of its index, and the two pages of
/// overflow buckets the index opens with.
const FASTER_PAGE: u64 = 32 << 20;
const FASTER_HEAD_PAGES: u64 = 4;
const FASTER_BUCKET: u64 = 64;
const FASTER_OVERFLOW: u64 = 2 * (1 << 20) * FASTER_BUCKET;

#[cfg(faster)]
mod faster_ffi {
    use std::os::raw::{c_char, c_int, c_void};
    extern "C" {
        pub fn fkv_open(
            dir: *const c_char,
            table_size: u64,
            log_bytes: u64,
            mutable_fraction: f64,
            pre_allocate: c_int,
            cache_bytes: u64,
            huge: c_int,
            other_pages: *mut c_int,
        ) -> *mut c_void;
        pub fn fkv_close(h: *mut c_void);
        pub fn fkv_start_session(h: *mut c_void);
        pub fn fkv_stop_session(h: *mut c_void);
        pub fn fkv_upsert(h: *mut c_void, key: *const u8, value: *const u8) -> c_int;
        pub fn fkv_read(h: *mut c_void, key: *const u8, out: *mut u8) -> c_int;
        pub fn fkv_rmw(h: *mut c_void, key: *const u8, value: *const u8, out: *mut u8) -> c_int;
        pub fn fkv_checkpoint(h: *mut c_void) -> c_int;
        pub fn fkv_checkpoint_index(h: *mut c_void) -> c_int;
        #[cfg(test)]
        pub fn fkv_fail_pending();
        #[cfg(test)]
        pub fn fkv_tokens(h: *mut c_void, index: *mut c_char, log: *mut c_char);
        #[cfg(test)]
        pub fn fkv_recover(h: *mut c_void, index: *const c_char, log: *const c_char) -> c_int;
    }
}

/// FASTER's key-value store (Microsoft's, its C++ store; the sources are
/// fetched to `vendor/faster/src` at a pinned commit by `scripts/faster.sh`
/// and called through the shim `vendor/faster/shim.cc`), the store the
/// conventional advice names for unordered point gets and puts at the
/// most throughput the cores give: a hash index over a hybrid log that
/// updates in place while a record is in its mutable region.
///
/// Its guarantee is its own, `Guarantee::Memory`: a write is in the
/// process's memory when it returns and FASTER has no setting that makes
/// it more, so it sits in neither the durable group nor the buffered one,
/// whose every commit is in the kernel. Its durability point is a
/// checkpoint, as CPR runs it: the index checkpointed once on the store as
/// opened, outside every timed window, the hybrid log at the first `sync`
/// (waited for), and both at a later one, since a recovery takes the two of
/// one version. That is where the buffered arms reach the device too.
/// The log goes to the device by FASTER's own direct, asynchronous writes,
/// in whole pages of 32 MiB, so a load's window, which ends at `sync`,
/// carries one such write at the least. It has no ordered scan, so it runs
/// every workload made of point operations and the harness leaves its scan
/// workloads out (`Features::ordered_scan`); the arm does not recover a
/// store, so it runs no recovery workload (`Features::reopen_for_write`);
/// and it has no atomic batch: `write_batch` is its records upserted one
/// by one.
///
/// Sized with FASTER's own benchmark in view: its hash index, half the
/// store's keys in buckets, rounded up to a power of two, and the hybrid
/// log's memory at four times the store's records, so every rung the
/// in-memory scales run stays in memory. A `sync` is a fold-over checkpoint,
/// which makes every record then in the log read-only: the first update of
/// a key after it is a copy to the tail, and the later ones are in place.
/// Both are on pages of 2 MiB, which FASTER does not ask for and a pairing
/// reads it faster on (`ARMS.md`).
#[cfg(faster)]
pub struct Faster {
    h: FasterHandle,
    path: PathBuf,
    shape: FasterShape,
}

/// The one setting a FASTER arm is opened with away from `faster`'s.
#[cfg(faster)]
#[derive(Clone, Copy, PartialEq)]
enum FasterShape {
    /// None: `faster`.
    Roster,
    /// Its read cache, `faster-readcache`.
    ReadCache,
    /// The pages its allocator gives it, `faster-smallpages`.
    SmallPages,
    /// No checkpoint at a `sync`, `faster-nocheckpoint`.
    NoCheckpoint,
}

/// Why FASTER opened no store at `path`.
#[cfg(faster)]
fn faster_unopened(path: &Path, other_pages: bool) -> String {
    let at = path.display();
    if other_pages {
        return format!("no FASTER store at {at}: one stands open on pages of the other size");
    }
    format!("FASTER would not open a store at {at}")
}

/// The store's handle, which every session's thread uses: FASTER's store is
/// thread-safe, and each thread runs a session of its own on it.
#[cfg(faster)]
#[derive(Clone, Copy)]
struct FasterHandle(*mut std::os::raw::c_void);
#[cfg(faster)]
unsafe impl Send for FasterHandle {}
#[cfg(faster)]
unsafe impl Sync for FasterHandle {}

const FASTER_VALUE: usize = 100;

/// FASTER's arm with a read cache.
pub const FASTER_CACHED: &str = "faster-readcache";

const NO_FASTER: &str =
    "FASTER's C++ store is built on Linux x86-64 alone, under the feature faster";

/// Why this build has no `arm`, one of FASTER's, or none where it has it.
pub fn not_built(arm: &str) -> Option<&'static str> {
    (arm.starts_with("faster") && !cfg!(faster)).then_some(NO_FASTER)
}

/// Whether `arm` takes records of `key` and `value` bytes: every arm but
/// FASTER's, whose binding is built for the suite's 16-byte keys and
/// 100-byte values alone (`faster_get`). A pass of other records leaves
/// FASTER out (`multi`), a row of other keys or values leaves it out of the
/// default roster, and a run that names it with them is refused before
/// anything is measured (`bench run --keys`, `--value-size`); the row and
/// the run's header say which arm went and why (`left_out`). A cell an arm
/// cannot have is no sample.
pub fn takes_record(arm: &str, key: usize, value: usize) -> bool {
    !arm.starts_with("faster") || (key == crate::run::KEY_SIZE && value == FASTER_VALUE)
}

#[cfg(faster)]
thread_local! {
    /// Where a read's value lands: FASTER copies a value out under its
    /// epoch and cannot lend it, so that copy is the caller's copy the
    /// other engines make with `consume`, and no second one is made.
    static FASTER_OUT: std::cell::RefCell<[u8; FASTER_VALUE]> =
        const { std::cell::RefCell::new([0u8; FASTER_VALUE]) };
}

#[cfg(faster)]
impl Faster {
    pub fn create(path: &Path) -> Res<Faster> {
        Faster::with(path, FasterShape::Roster)
    }

    /// `faster` with its read cache, which it ships off: under a bound a
    /// third of the memory its log would have holds the records last read
    /// from the device (`faster_cache_sizes`). In core no read is of the
    /// device, and the arm is `faster`.
    pub fn create_readcache(path: &Path) -> Res<Faster> {
        Faster::with(path, FasterShape::ReadCache)
    }

    /// `faster` with its index and its log on the pages the allocator gives
    /// them, 4 KiB under the kernel's `madvise` policy, as FASTER ships.
    pub fn create_smallpages(path: &Path) -> Res<Faster> {
        Faster::with(path, FasterShape::SmallPages)
    }

    /// `faster` whose `sync` does nothing, so a load is on no device: what a
    /// checkpoint costs is this arm beside `faster`.
    pub fn create_nocheckpoint(path: &Path) -> Res<Faster> {
        Faster::with(path, FasterShape::NoCheckpoint)
    }

    fn with(path: &Path, shape: FasterShape) -> Res<Faster> {
        std::fs::create_dir_all(path).map_err(|e| e.to_string())?;
        let keys = match sizing().keys {
            0 => 1 << 20,
            n => n,
        };
        let mut sizes = faster_sizes(keys, sizing().bound)?;
        let mut cache = 0;
        if shape == FasterShape::ReadCache && sizing().bound.is_some() {
            (sizes, cache) = faster_cache_sizes(sizes)?;
        }
        let (table, log, mutable) = sizes;
        let dir =
            std::ffi::CString::new(path.to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
        let whole = sizing().log_whole as std::os::raw::c_int;
        let huge = (shape != FasterShape::SmallPages).into();
        let mut other_pages = 0;
        let h = unsafe {
            faster_ffi::fkv_open(
                dir.as_ptr(),
                table,
                log,
                mutable,
                whole,
                cache,
                huge,
                &mut other_pages,
            )
        };
        if h.is_null() {
            return Err(faster_unopened(path, other_pages != 0));
        }
        unsafe { faster_ffi::fkv_start_session(h) };
        let f = Faster {
            h: FasterHandle(h),
            path: path.to_path_buf(),
            shape,
        };
        if unsafe { faster_ffi::fkv_checkpoint_index(h) } != 0 {
            return Err("FASTER's index checkpoint failed".to_string());
        }
        Ok(f)
    }
}

#[cfg(faster)]
fn faster_get(h: FasterHandle, key: &[u8]) -> Res<usize> {
    if key.len() != 16 {
        return Err(format!(
            "FASTER's arm takes 16-byte keys, not {}",
            key.len()
        ));
    }
    FASTER_OUT.with(|o| {
        let mut o = o.borrow_mut();
        match unsafe { faster_ffi::fkv_read(h.0, key.as_ptr(), o.as_mut_ptr()) } {
            1 => {
                std::hint::black_box(o.as_slice());
                Ok(FASTER_VALUE)
            }
            0 => Ok(0),
            _ => Err("FASTER failed a read".to_string()),
        }
    })
}

#[cfg(faster)]
impl Drop for Faster {
    fn drop(&mut self) {
        unsafe {
            faster_ffi::fkv_stop_session(self.h.0);
            faster_ffi::fkv_close(self.h.0);
        }
    }
}

/// A reader thread's FASTER: a session begun on the thread over the shared
/// store, stopped when the reader goes.
#[cfg(faster)]
struct FasterReader {
    h: FasterHandle,
}

#[cfg(faster)]
impl ThreadReader for FasterReader {
    fn get(&mut self, key: &[u8]) -> Res<usize> {
        faster_get(self.h, key)
    }
    fn range(&mut self, _from: &[u8], _n: usize) -> Res<usize> {
        Err("FASTER has no ordered scan".to_string())
    }
}

#[cfg(faster)]
impl Drop for FasterReader {
    fn drop(&mut self) {
        unsafe { faster_ffi::fkv_stop_session(self.h.0) };
    }
}

/// One batch as FASTER takes it: its records upserted one by one.
#[cfg(faster)]
fn faster_upserts(h: FasterHandle, items: &[(&[u8], &[u8])]) -> Res<()> {
    for &(k, v) in items {
        if k.len() != 16 || v.len() != FASTER_VALUE {
            return Err(format!(
                "FASTER's arm takes 16-byte keys and {FASTER_VALUE}-byte values, not {} and {}",
                k.len(),
                v.len()
            ));
        }
        if unsafe { faster_ffi::fkv_upsert(h.0, k.as_ptr(), v.as_ptr()) } != 0 {
            return Err("FASTER refused a write".to_string());
        }
    }
    Ok(())
}

/// A writer thread's FASTER: a session begun on the thread over the shared
/// store, stopped when the writer goes. Reads, upserts and FASTER's own
/// read-modify-write, each as the store takes it from any thread.
#[cfg(faster)]
struct FasterWriter {
    h: FasterHandle,
}

#[cfg(faster)]
impl ThreadWriter for FasterWriter {
    fn get(&mut self, key: &[u8]) -> Res<usize> {
        faster_get(self.h, key)
    }
    fn update_batch(&mut self, items: &[(&[u8], &[u8])]) -> Res<()> {
        faster_upserts(self.h, items)
    }
    fn rmw(&mut self, key: &[u8], value: &[u8]) -> Option<Res<usize>> {
        if key.len() != 16 || value.len() != FASTER_VALUE {
            return Some(Err(format!(
                "FASTER's arm takes 16-byte keys and {FASTER_VALUE}-byte values, not {} and {}",
                key.len(),
                value.len()
            )));
        }
        Some(FASTER_OUT.with(|o| {
            let mut o = o.borrow_mut();
            match unsafe {
                faster_ffi::fkv_rmw(self.h.0, key.as_ptr(), value.as_ptr(), o.as_mut_ptr())
            } {
                1 => {
                    std::hint::black_box(o.as_slice());
                    Ok(FASTER_VALUE)
                }
                0 => Ok(0),
                _ => Err("FASTER failed a read-modify-write".to_string()),
            }
        }))
    }
}

#[cfg(faster)]
impl Drop for FasterWriter {
    fn drop(&mut self) {
        unsafe { faster_ffi::fkv_stop_session(self.h.0) };
    }
}

#[cfg(faster)]
impl Engine for Faster {
    fn name(&self) -> &'static str {
        match self.shape {
            FasterShape::Roster => "faster",
            FasterShape::ReadCache => "faster-readcache",
            FasterShape::SmallPages => "faster-smallpages",
            FasterShape::NoCheckpoint => "faster-nocheckpoint",
        }
    }
    fn features(&self) -> Features {
        Features {
            durable_commit: false,
            transactions: false,
            checksums: false,
            reopen_for_write: false,
            read_your_writes: true,
            ordered_scan: false,
            // Its log and index go to their files by libaio (`io_submit`),
            // which a process's write count (`wchar`) does not see: the
            // load's device bytes are judged whole for it, with no split.
            write_calls: false,
        }
    }
    fn write_batch(&mut self, items: &[(&[u8], &[u8])]) -> Res<()> {
        faster_upserts(self.h, items)
    }
    fn get(&mut self, key: &[u8]) -> Res<usize> {
        faster_get(self.h, key)
    }
    fn holds(&mut self, key: &[u8], value: &[u8]) -> Res<bool> {
        // `faster_get` copies the value to its own array, not `consume`'s.
        Ok(self.get(key)? == value.len() && FASTER_OUT.with(|o| o.borrow().as_slice() == value))
    }
    fn range(&mut self, _from: &[u8], _n: usize) -> Res<usize> {
        Err("FASTER has no ordered scan".to_string())
    }
    fn thread_reader(&self) -> Res<ReaderOpener> {
        let h = self.h;
        Ok(Box::new(move || {
            unsafe { faster_ffi::fkv_start_session(h.0) };
            Ok(Box::new(FasterReader { h }) as Box<dyn ThreadReader>)
        }))
    }
    fn thread_writers(&mut self, n: usize) -> Res<Vec<WriterOpener<'_>>> {
        let h = self.h;
        Ok((0..n)
            .map(|_| {
                Box::new(move || {
                    unsafe { faster_ffi::fkv_start_session(h.0) };
                    Ok(Box::new(FasterWriter { h }) as Box<dyn ThreadWriter>)
                }) as WriterOpener<'_>
            })
            .collect())
    }
    fn sync(&mut self) -> Res<()> {
        if self.shape == FasterShape::NoCheckpoint {
            return Ok(());
        }
        match unsafe { faster_ffi::fkv_checkpoint(self.h.0) } {
            0 => Ok(()),
            _ => Err("FASTER's checkpoint failed".to_string()),
        }
    }
    fn size_bytes(&self) -> u64 {
        dir_size(&self.path)
    }
}

// ---------------------------------------------------------------------------
// A write-once segment, plain and through an envelope.

/// AES-256-GCM for the envelope arms: `ring`'s, behind the hook
/// `supdb::crypt` takes its cipher through. The engine ships no cipher, so
/// this is what a caller writes, as `examples/crypt.rs` has it.
struct Gcm(ring::aead::LessSafeKey);

impl Gcm {
    fn new() -> Gcm {
        Gcm::of(&[0x5a; 32])
    }

    /// The cipher under `key`: what a store under a cipher makes one of for
    /// each key it draws (`supdb::StoreCipher`).
    fn of(key: &[u8; 32]) -> Gcm {
        let key =
            ring::aead::UnboundKey::new(&ring::aead::AES_256_GCM, key).expect("a 32-byte key");
        Gcm(ring::aead::LessSafeKey::new(key))
    }
}

impl supdb::crypt::Aead for Gcm {
    fn encrypt(&self, nonce: &[u8; 12], aad: &[u8], buf: &mut [u8]) -> [u8; 16] {
        let nonce = ring::aead::Nonce::assume_unique_for_key(*nonce);
        let tag = self
            .0
            .seal_in_place_separate_tag(nonce, ring::aead::Aad::from(aad), buf)
            .expect("a chunk is far under the cipher's limit");
        tag.as_ref().try_into().expect("a sixteen-byte tag")
    }
    fn decrypt(&self, nonce: &[u8; 12], aad: &[u8], buf: &mut [u8], tag: &[u8; 16]) -> bool {
        let nonce = ring::aead::Nonce::assume_unique_for_key(*nonce);
        self.0
            .open_in_place_separate_tag(nonce, ring::aead::Aad::from(aad), (*tag).into(), buf, 0..)
            .is_ok()
    }
}

/// How a segment arm publishes its file and reads it back.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Envelope {
    /// The segment as it is written, read through a mapping.
    None,
    /// Encrypted at the load's `sync`, read through a reader that keeps
    /// what it decrypts: `supdb::crypt`'s default.
    Kept,
    /// The same envelope through a reader that keeps nothing and decrypts
    /// at each read (`ReadOptions::keep_bytes` of zero).
    Bounded,
}

/// A finished segment behind one of its readers. Boxed alike, so that a
/// read through either reaches its reader by the same steps: the reader
/// that keeps what it decrypts is three times the plain one's size, and one
/// boxed beside one not is a load the other arm does not make.
enum SegBlob {
    Plain(Box<supdb::Blob<supdb::MmapBytes>>),
    Enc(Box<supdb::Blob<supdb::crypt::Encrypted<supdb::MmapBytes, Gcm>>>),
}

fn blob_get<B: supdb::Bytes>(b: &supdb::Blob<B>, key: &[u8]) -> Res<usize> {
    let mut n = 0usize;
    b.read_all(key, |v| n += consume(v))
        .map_err(|e| e.to_string())?;
    Ok(n)
}

fn blob_range<B: supdb::Bytes>(b: &supdb::Blob<B>, from: &[u8], n: usize) -> Res<usize> {
    let mut bytes = 0usize;
    b.scan(from, n, |_k, v| bytes += consume(v))
        .map_err(|e| e.to_string())?;
    Ok(bytes)
}

impl SegBlob {
    fn get(&self, key: &[u8]) -> Res<usize> {
        match self {
            SegBlob::Plain(b) => blob_get(b, key),
            SegBlob::Enc(b) => blob_get(b, key),
        }
    }
    fn range(&self, from: &[u8], n: usize) -> Res<usize> {
        match self {
            SegBlob::Plain(b) => blob_range(b, from, n),
            SegBlob::Enc(b) => blob_range(b, from, n),
        }
    }
}

/// A write-once segment: the load's keys through `SegmentWriter` as they
/// arrive, the file finished at `sync` and read by `Blob` from then on.
///
/// The other producer of the format, and the one a published index is made
/// by: sorted input in, one immutable file out. It takes the ordered load
/// and nothing after it that writes -- a shuffled load, an update and a mix
/// with writes are refused by name -- so its passes are `load`, `read` and
/// `scan`, threaded or not, and it is an arm for a pairing, never the
/// roster's. What it is here for is the envelope: the same file published
/// encrypted (`supdb::crypt`) and read through each of the two readers,
/// beside itself read plain, in one process.
///
/// `sync` is where the file is finished and, for an envelope, encrypted,
/// the plain file removed and the envelope synced, so the load's rate has
/// the encryption in it; the readers are opened there too, outside every
/// read pass, as a store's are. An envelope arm writes its plain file to
/// memory (`/dev/shm`, where there is one) and only the envelope to the
/// store's directory: a plain file written beside the envelope is the
/// segment written to the device twice, half the load's rate in the first
/// pairing of these arms, and it is the plaintext on the device, which is
/// what the envelope was for. `blocks` writes every value into a block
/// where the engine's own shape keeps a hundred bytes inline in the index
/// record: inline, a read touches the index alone, which any reader holds
/// after its open, and the envelope's cost at a read shows only where the
/// read reaches a block.
pub struct Segment {
    dir: PathBuf,
    /// Where the writer writes: the store's directory, or memory for a
    /// segment that is published as an envelope.
    plain: PathBuf,
    envelope: Envelope,
    blocks: bool,
    writer: Option<supdb::SegmentWriter>,
    blob: Option<std::sync::Arc<SegBlob>>,
}

/// Plain files in memory, one a segment, named apart.
static SEGMENT_TEMPS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl Segment {
    fn create(dir: &Path, envelope: Envelope, blocks: bool) -> Res<Segment> {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let shm = Path::new("/dev/shm");
        let plain = if envelope != Envelope::None && shm.is_dir() {
            let n = SEGMENT_TEMPS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            shm.join(format!(
                "supdb-bench-segment-{}-{n}.sup",
                std::process::id()
            ))
        } else {
            dir.join("segment.sup")
        };
        let mut writer =
            supdb::SegmentWriter::create(&plain, &Default::default()).map_err(|e| e.to_string())?;
        // The engine's own bound on an inline run, or none.
        let inline = supdb::Options::default().inline_bytes;
        writer.set_inline_max(if blocks { 0 } else { inline });
        Ok(Segment {
            dir: dir.to_path_buf(),
            plain,
            envelope,
            blocks,
            writer: Some(writer),
            blob: None,
        })
    }

    fn reader(&self) -> Res<&std::sync::Arc<SegBlob>> {
        self.blob
            .as_ref()
            .ok_or_else(|| "a write-once segment is read after its sync".to_string())
    }
}

struct SegmentReader(std::sync::Arc<SegBlob>);

impl ThreadReader for SegmentReader {
    fn get(&mut self, key: &[u8]) -> Res<usize> {
        self.0.get(key)
    }
    fn range(&mut self, from: &[u8], n: usize) -> Res<usize> {
        self.0.range(from, n)
    }
}

impl Engine for Segment {
    fn name(&self) -> &'static str {
        match (self.blocks, self.envelope) {
            (false, Envelope::None) => "supdb-segment",
            (false, Envelope::Kept) => "supdb-segment-enc",
            (false, Envelope::Bounded) => "supdb-segment-encbounded",
            (true, Envelope::None) => "supdb-segmentblocks",
            (true, Envelope::Kept) => "supdb-segmentblocks-enc",
            (true, Envelope::Bounded) => "supdb-segmentblocks-encbounded",
        }
    }
    fn features(&self) -> Features {
        Features {
            // Nothing is durable, or readable, before the one `sync`.
            durable_commit: false,
            transactions: false,
            checksums: true,
            reopen_for_write: false,
            read_your_writes: false,
            ordered_scan: true,
            write_calls: true,
        }
    }
    fn write_batch(&mut self, items: &[(&[u8], &[u8])]) -> Res<()> {
        let w = self
            .writer
            .as_mut()
            .ok_or("a write-once segment takes no write after its sync")?;
        for &(k, v) in items {
            // The writer refuses a key out of order, which is what a
            // shuffled load hands it.
            w.begin(k).map_err(|e| e.to_string())?;
            w.value(v);
            w.end().map_err(|e| e.to_string())?;
        }
        Ok(())
    }
    fn update_batch(&mut self, _items: &[(&[u8], &[u8])]) -> Res<()> {
        Err("a write-once segment takes no update".into())
    }
    fn get(&mut self, key: &[u8]) -> Res<usize> {
        self.reader()?.get(key)
    }
    fn range(&mut self, from: &[u8], n: usize) -> Res<usize> {
        self.reader()?.range(from, n)
    }
    fn thread_reader(&self) -> Res<ReaderOpener> {
        // One reader, shared: a `Blob` is, and a kept chunk is every
        // thread's once any of them has decrypted it.
        let blob = self.reader()?.clone();
        Ok(Box::new(move || {
            Ok(Box::new(SegmentReader(blob)) as Box<dyn ThreadReader>)
        }))
    }
    fn sync(&mut self) -> Res<()> {
        let Some(w) = self.writer.take() else {
            return Ok(());
        };
        fn e(e: impl std::fmt::Display) -> String {
            e.to_string()
        }
        let plain = self.plain.clone();
        w.finish(1).map_err(e)?;
        if self.envelope == Envelope::None {
            let src = unsafe { supdb::MmapBytes::open(&plain) }.map_err(e)?;
            let blob = Box::new(supdb::Blob::open(src).map_err(e)?);
            self.blob = Some(SegBlob::Plain(blob).into());
            return Ok(());
        }
        let stored = self.dir.join("segment.sup.enc");
        {
            let src = unsafe { supdb::MmapBytes::open(&plain) }.map_err(e)?;
            let mut out = std::fs::File::create(&stored).map_err(e)?;
            supdb::crypt::encrypt(&src, &mut out, &Gcm::new(), &Default::default()).map_err(e)?;
            out.sync_all().map_err(e)?;
        }
        std::fs::remove_file(&plain).map_err(e)?;
        let mut opts = supdb::crypt::ReadOptions::default();
        if self.envelope == Envelope::Bounded {
            opts.keep_bytes = 0;
        }
        let src = unsafe { supdb::MmapBytes::open(&stored) }.map_err(e)?;
        let src = supdb::crypt::Encrypted::open_with(src, Gcm::new(), &opts).map_err(e)?;
        let blob = Box::new(supdb::Blob::open(src).map_err(e)?);
        self.blob = Some(SegBlob::Enc(blob).into());
        Ok(())
    }
    fn size_bytes(&self) -> u64 {
        dir_size(&self.dir)
    }
}

impl Drop for Segment {
    fn drop(&mut self) {
        // A segment dropped before its sync leaves its plain file, and one
        // in memory is under nobody's directory to be removed with it.
        if self.writer.take().is_some() {
            let _ = std::fs::remove_file(&self.plain);
        }
    }
}

// ---------------------------------------------------------------------------
// The arms.
use crate::row::Guarantee;

/// Every arm a run measures, in the order they are interleaved. Each is a
/// shipping supdb configuration or the comparator a user would otherwise
/// pick. Comparisons are made within a guarantee, never across one.
///
/// RocksDB stands in the durable group three times: as a deployment
/// configures it, with write buffers sized to the store, and on PlainTable
/// files, the form its own documentation names for a store that fits in
/// memory, which is in no bounded roster, where the store does not fit.
/// LMDB's flag for one is the buffered arm's, where a pairing reads it
/// faster, and `lmdb-writemap`, its durable form, is opened by name
/// (`ARMS.md`).
///
/// `faster` is last, and in the roster where it is built (`cfg(faster)`,
/// Linux x86-64): the store a user would otherwise pick for point gets and
/// puts alone. Its guarantee is its own (`Guarantee::Memory`): a write is
/// in the process until a checkpoint, and seen by itself as it is made, in
/// no batch. `supdb-heldpartinplace` is ahead of it, the one supdb arm of
/// that guarantee here (`SyncPolicy::Unlogged`, `Atomicity::Write`), and in
/// the roster where `faster` is and nowhere else, since the pair is what it
/// is measured for. It is `supdb` in all but the promise: a flush joins the
/// merges behind it, so what a load leaves to do is done inside its clock,
/// as FASTER's is. The two differ on the scan FASTER has not and the reopen
/// its arm does not do, which the matching check is told by name
/// (`ALLOWED_GAPS`).
///
/// `supdb-nosync` is the default with its commits not synced and nothing
/// else moved, and stands for the engine where commits are buffered
/// (`cells::OWN`). `supdb-ingest`, beside it, says what leaving the
/// partitioning to the background buys.
macro_rules! roster {
    ($($also:literal),*) => {
        [
            "supdb",
            "supdb-nozpages",
            "supdb-settle",
            "supdb-nosnap",
            "supdb-noadvice",
            "supdb-nocache",
            "supdb-cache256",
            "lmdb",
            "rocksdb-tuned",
            "rocksdb-tuned-memtable",
            "rocksdb-tuned-smallbuffers",
            "rocksdb-plain",
            "supdb-nosync",
            "supdb-ingest",
            "lmdb-nosync-writemap",
            "rocksdb-tuned-nosync",
            "rocksdb-tuned-nosync-memtable",
            "rocksdb-tuned-nosync-smallbuffers",
            $($also),*
        ]
    };
}
#[cfg(faster)]
pub const ARMS: [&str; 20] = ARMS_EVERYWHERE;
#[cfg(not(faster))]
pub const ARMS: [&str; 18] = roster!();
/// `ARMS` as a host that builds FASTER has it, named on every host: the
/// order the figures draw a row's curves in (`drawn_order`), since a row is
/// drawn wherever it is read and not only where it was measured.
pub const ARMS_EVERYWHERE: [&str; 20] = roster!("supdb-heldpartinplace", "faster");

/// The arms a bounded run (`Scale::Ooc`) measures by default: the default
/// and the three shipping options whose difference is what a read past
/// the page cache costs -- no block cache, the cache bounded at
/// 256 MB and held to it by capacity (`supdb-cache256tofit`), and no read
/// advice -- the raw form alone (`supdb-nozpages`, `Options::zpages` at
/// `Off`), the shape the engine shipped before the controller was its
/// default, so that the roster carries what the controller, which reads
/// its own faults to decide, buys past memory -- against the durable
/// comparators, LMDB with its readahead off,
/// which LMDB's documentation says may help a store larger than memory, and
/// RocksDB tuned, with its guide's blocks, which its scans
/// want, with write buffers sized to the store, which its shuffled load
/// wants, with its guide's blocks under LZ4, and under LZ4 with the 4 KiB ones it ships,
/// which its point reads want. The cache arm whose budget counts contents
/// (`supdb-cache256`) ran here until a bound killed it: its budget is kept
/// only where a scan builds a block, so the lag sweep's full rewrite
/// builds the whole store's forms and the first scan sheds them into the
/// allocator's free lists, two gigabytes of anonymous memory for a cache
/// of 256 MB at ten million keys, where the capacity-counted arm ends the
/// same point under one. LMDB as it opens by default ran beside it for a
/// while, a second comparison that read the same question against a
/// weaker configuration. The buffered group is not here: a bounded row is
/// about reads from the device, and a buffered load reads nothing a
/// durable one does not. FASTER's group is, where FASTER is built, with
/// `supdb-heldpartinplace` beside it as in core: a store larger than memory
/// is what FASTER's log is made for, its tail in memory and the rest read from the device past
/// the page cache, so its reads past the bound are a different engine's
/// answer to the same question, with its index and the in-memory part of
/// its log divided from the bound (`faster_sizes`), and beside it with a
/// third of that log's memory in its read cache, which reads skewed keys
/// faster and the newest ones slower. `--arms` overrides it as it does `ARMS`.
macro_rules! ooc_roster {
    ($($also:literal),*) => {
        [
            "supdb",
            "supdb-nocache",
            "supdb-cache256tofit",
            "supdb-noadvice",
            "supdb-nozpages",
            "lmdb-nordahead",
            "rocksdb-tuned",
            "rocksdb-tuned-smallbuffers",
            "rocksdb-tuned-lz4",
            "rocksdb-tuned-lz4-block4k",
            $($also),*
        ]
    };
}
#[cfg(faster)]
pub const OOC_ARMS: [&str; 13] = OOC_ARMS_EVERYWHERE;
#[cfg(not(faster))]
pub const OOC_ARMS: [&str; 10] = ooc_roster!();
/// `OOC_ARMS` as a host that builds FASTER has it, as `ARMS_EVERYWHERE` is
/// `ARMS`.
pub const OOC_ARMS_EVERYWHERE: [&str; 13] =
    ooc_roster!("supdb-heldpartinplace", "faster", "faster-readcache");

/// The stores encrypted at rest, each beside the plain store it is the
/// encryption of: the engine under a cipher of the caller's
/// (`supdb-cipher`), and the two comparators under theirs (`enc.rs`) --
/// LMDB's 1.0 line behind its page hook and RocksDB on its encrypted Env.
/// Never the roster's: they are a build of their own (feature `enc`), and
/// what they are for is one question, whether the engine under a cipher
/// reads and writes ahead of what a user who needs a store encrypted would
/// otherwise pick. `bench run --arms` with this list, in that build, is the
/// row that answers it; the buffered group is `ENC_BUFFERED_ARMS`.
pub const ENC_ARMS: [&str; 6] = [
    "supdb",
    "supdb-cipher",
    "lmdb3",
    "lmdb3-enc",
    "rocksdb-tuned",
    "rocksdb-tuned-enc",
];

/// `ENC_ARMS`' buffered group.
pub const ENC_BUFFERED_ARMS: [&str; 6] = [
    "supdb-ingest",
    "supdb-ingestcipher",
    "lmdb3-nosync",
    "lmdb3-nosync-enc",
    "rocksdb-tuned-nosync",
    "rocksdb-tuned-nosync-enc",
];

/// What an encrypted comparator's name answers in a build without them.
#[cfg(not(feature = "enc"))]
const NO_ENC: &str = "the encrypted comparators are a build of their own: \
    cargo build --release --no-default-features --features enc,cipher --bin bench";

/// What an `lmdb` arm's name answers in the build of the encrypted
/// comparators, where LMDB's 1.0 line stands in the 0.9 line's place.
#[cfg(not(feature = "lmdb"))]
const NO_LMDB: &str = "this build holds LMDB's 1.0 line in the 0.9 line's place \
    (feature enc): lmdb3, lmdb3-nosync, lmdb3-enc, lmdb3-nosync-enc";

/// Whether the arm writes one file, once, from keys in order: the segment
/// arms. Such an arm has the ordered load and the reads over it and
/// nothing else, so the runner makes it no second store for a shuffled
/// load (`run::one_pass`).
pub fn write_once(arm: &str) -> bool {
    arm.starts_with("supdb-segment")
}

/// What the environment of a process that runs `arm` has over this one's:
/// under a memory limit, one allocator heap for an arm of RocksDB's. glibc
/// gives each of a process's threads a heap of its own and gives back little
/// of what is freed in one, so blocks RocksDB reads on one thread and drops
/// on another stay the process's, past the budget of its block cache, and the
/// page cache goes without the room (`ARMS.md`). The pass counts the heaps it
/// ends with (`run::malloc_heaps`).
pub fn heaps(arm: &str, limited: bool) -> Option<(&'static str, &'static str)> {
    (limited && arm.starts_with("rocksdb")).then_some(("MALLOC_ARENA_MAX", "1"))
}

pub fn guarantee(arm: &str) -> Option<Guarantee> {
    if let Some((_, sync, _)) = rocks_priced(arm) {
        return Some(match sync {
            Tuned::Durable | Tuned::Lz4 => Guarantee::Durable,
            Tuned::Buffered => Guarantee::Buffered,
        });
    }
    Some(match arm {
        // The first engine, checkpointed at every batch (`v0`).
        "supdb-v0" => Guarantee::Durable,
        // The first engine checkpointed at `sync` and where a read asks:
        // its commit is in the process until then, FASTER's promise. It has
        // no arm of the buffered group's, whose promise it cannot keep
        // (`v0`).
        "supdb-v0held" => Guarantee::Memory,
        "supdb"
        | "supdb-settle"
        | "supdb-noseal"
        | "supdb-lazyforms"
        | "supdb-snapcarry"
        | "supdb-fullrec"
        | "supdb-inline"
        | "supdb-nosnap"
        | "supdb-noadvice"
        | "supdb-advicerandom"
        | "supdb-indexzeropage"
        | "supdb-keyfirstread"
        | "supdb-putlog"
        | "supdb-nocache"
        | "supdb-dirkey"
        | "supdb-cipher"
        | "supdb-cipher64"
        | "supdb-cipherlog"
        | "supdb-ciphernoauto"
        | "supdb-cipheronefile"
        | "supdb-cipherautolandmodel"
        | "supdb-cipherautomergeapart"
        | "supdb-cipherautomergestream"
        | "supdb-cipherautoaheadflat"
        | "supdb-cipherzpages"
        | "supdb-cipherzstride"
        | "supdb-nocacheordread"
        | "supdb-cursor"
        | "supdb-nocachezpages"
        | "supdb-zpages"
        | "supdb-zpagesrecordraw"
        | "supdb-zstrideforced"
        | "supdb-nocachezpagesnodrop"
        | "supdb-nocachezpagesnowarm"
        | "supdb-nocachezpagesnomemo"
        | "supdb-nocachezpagesrecordraw"
        | "supdb-cache64tofitzpages"
        | "supdb-cache64tofitzpagesrecordraw"
        | "supdb-cache64tofitzpagesdrop"
        | "supdb-cache64tofitzpagesrecordrawdrop"
        | "supdb-nocachezpagesprefetch"
        | "supdb-nocachezstride"
        | "supdb-nocachezstrideprefetch"
        | "supdb-cache64tofitzstride"
        | "supdb-cache64tofitzstrideprefetch"
        | "supdb-cache64tofitzstridedrop"
        | "supdb-nocachezpagesnopointkeys"
        | "supdb-nocachezpagesnofilter"
        | "supdb-znofilter"
        | "supdb-zfilterahead"
        | "supdb-nocachezpagesfilterahead"
        | "supdb-nocachezpagessettle"
        | "supdb-nozpages"
        | "supdb-cache64tofit"
        | "supdb-cache64tofitautozpages"
        | "supdb-cache128tofitautozpages"
        | "supdb-cache256tofitautozpages"
        | "supdb-cache64tofitautozpagesdrop"
        | "supdb-cache64tofitautozpagesdropland25"
        | "supdb-cache64tofitautozpagesdropland75"
        | "supdb-cache64tofitautozpagesdropland100"
        | "supdb-cache64tofitautozpagesdropland50coldskip"
        | "supdb-cache64tofitautozpagesdropnowritercensus"
        | "supdb-cache64tofitautozpagessettlebuilds"
        | "supdb-nocacheautozpageseager"
        | "supdb-cache256"
        | "supdb-l0"
        | "supdb-asympin"
        | "supdb-mmapthr"
        | "supdb-nofitshort"
        | "supdb-bglow"
        | "supdb-nozpagesnofitshort"
        | "supdb-settleformnear"
        | "supdb-settlegallop"
        | "supdb-settlepatchwhole"
        | "supdb-settleconvertquiet"
        | "supdb-settlevaluenear"
        | "supdb-settlenoahead"
        | "supdb-settletablenear"
        | "supdb-headsmapped"
        | "supdb-znopointkeys"
        | "supdb-zbulknoahead"
        | "supdb-zbulkaheadwithin"
        | "supdb-noland"
        | "supdb-noidleplan"
        | "supdb-sealputone"
        | "supdb-timers"
        | "supdb-tofit"
        | "supdb-cache256tofit"
        | "supdb-cache256tofitnotrim"
        | "supdb-cache256tofitnoshed"
        | "supdb-cache256tofitnosweep"
        | "supdb-piece256"
        | "supdb-settlelazyraw"
        | "supdb-rewarmtrim"
        | "supdb-zrewarmturn"
        | "supdb-formsoffbuilt"
        | "supdb-formson"
        | "supdb-nopacesyncs"
        | "supdb-pacesyncs5"
        | "supdb-oocz"
        | "supdb-walprefill"
        | "supdb-noalert"
        | "supdb-inlinemaint"
        | "supdb-idle"
        | "supdb-pmd"
        | "supdb-hold"
        | "supdb-noyield"
        | "supdb-notrim"
        | "supdb-zhotline"
        | "supdb-zhotgrowth5"
        | "supdb-zhotfillquiet"
        | "supdb-copyspan"
        | "supdb-ingestcopyspan"
        | "supdb-identityblob"
        | "supdb-ingestidentityblob"
        | "supdb-copythree"
        | "supdb-ingestcopythree"
        | "supdb-frozencount"
        | "supdb-noroom"
        | "supdb-applydeaf"
        | "supdb-densefrom"
        | "supdb-ingestdensefrom"
        | "supdb-convert16"
        | "supdb-ingestconvert16"
        | "supdb-settlebuildsfiled"
        | "supdb-ingestsettlebuildsfiled"
        | "supdb-zstride"
        | "supdb-zstrideroom"
        | "supdb-zstrideconv"
        | "supdb-zstrideroomconv"
        | "supdb-zstrideroomconvask"
        | "supdb-zstrideroomconvaskhot"
        | "supdb-zstrideall"
        | "supdb-zblock"
        | "supdb-zdropagain"
        | "supdb-zstridealldropagain"
        | "supdb-zstrideallcdrop"
        | "supdb-zsparse"
        | "supdb-zsparsebuild"
        | "supdb-zsparsebuildstep"
        | "supdb-zcursorsteps"
        | "supdb-boundsbyrecord"
        | "supdb-landboundsalways"
        | "supdb-boundsold"
        | "supdb-quiet0"
        | "supdb-zmemoslab"
        | "supdb-zstrideallslab"
        | "supdb-onefile"
        | "supdb-ingestonefile"
        | "supdb-drainstrict"
        | "supdb-runcreate"
        | "supdb-zdriveend"
        | "supdb-zcrossraw"
        | "supdb-zloadend"
        | "supdb-znoaskdropped"
        | "supdb-znodriveend"
        | "supdb-znocrossraw"
        | "supdb-zaskdropped"
        | "lmdb"
        | "lmdb-nordahead"
        | "lmdb3"
        | "lmdb3-enc"
        | "rocksdb-tuned-lz4"
        | "rocksdb-plain"
        | "lmdb-writemap"
        | "rocksdb-tuned-enc"
        | "rocksdb-tuned" => Guarantee::Durable,
        "supdb-ingest"
        | "supdb-nosync"
        | "supdb-ingestleave"
        | "supdb-ingestnoseal"
        | "supdb-ingestsync"
        | "supdb-ingestinline"
        | "supdb-ingestshape"
        | "supdb-shapeidle"
        | "supdb-ingestpmd"
        | "supdb-ingestnoyield"
        | "supdb-ingestsettleconvertquiet"
        | "supdb-ingestmmapthr"
        | "supdb-ingestnoland"
        | "supdb-ingestnoidleplan"
        | "supdb-ingestsealputone"
        | "supdb-ingesttimers"
        | "supdb-ingestsyncbeside"
        | "supdb-ingestruncreate"
        | "supdb-ingesttofit"
        | "supdb-ingestpiece256"
        | "supdb-ingestnoalert"
        | "supdb-ingesthold"
        | "lmdb-nosync"
        | "lmdb-nosync-writemap"
        | "lmdb3-nosync"
        | "lmdb3-nosync-enc"
        | "rocksdb-nosync"
        | "rocksdb-tuned-nosync"
        | "rocksdb-tuned-nosync-enc"
        | "supdb-ingestdirkey"
        | "supdb-ingestcipher"
        | "supdb-ingestcipherlog"
        | "supdb-ingestciphernoauto"
        | "supdb-ingestcipherautoonefile"
        // A write-once segment makes nothing durable before its one sync.
        | "supdb-segment"
        | "supdb-segment-enc"
        | "supdb-segment-encbounded"
        | "supdb-segmentblocks"
        | "supdb-segmentblocks-enc"
        | "supdb-segmentblocks-encbounded" => Guarantee::Buffered,
        // FASTER's promise and no stronger one: a commit is in the process
        // when the call returns and on the device at the next `sync`.
        "supdb-held"
        | "supdb-held1m"
        | "supdb-held8m"
        | "supdb-heldpart"
        | "supdb-heldpartfrozencount"
        | "supdb-heldpartapplydeaf"
        | "supdb-heldpartsettleconvertquiet"
        | "supdb-heldnfsettleconvertquiet"
        | "supdb-heldnoframes"
        | "supdb-heldnfnocache"
        | "supdb-heldnoalert"
        | "supdb-heldinline"
        | "supdb-heldindexzeropage"
        | "supdb-heldinplace"
        | "supdb-heldnfinline"
        | "supdb-heldshared"
        | "supdb-heldsharedbig"
        | "supdb-heldsharedbigcapindex"
        | "supdb-heldsharedbigasym"
        | "supdb-heldsharedbignomarks"
        | "supdb-heldhandle"
        | "supdb-heldpartinplace"
        | "supdb-heldfiles"
        | "supdb-heldrunout"
        | "proto-shared"
        | "faster"
        | "faster-readcache"
        | "faster-smallpages"
        | "faster-nocheckpoint" => Guarantee::Memory,
        _ => return None,
    })
}

/// The seed every store of the process is keyed by, pinned, from
/// `SUPDB_HASH_SEED=A,B` (`Options::hash_seed`): for a count that must walk
/// the same index in two builds (scripts/cost.sh). `None` where unset, and
/// each store draws its own.
pub fn hash_seed_env() -> Option<[u64; 2]> {
    let v = std::env::var("SUPDB_HASH_SEED").ok()?;
    let (a, b) = v.split_once(',')?;
    Some([a.trim().parse().ok()?, b.trim().parse().ok()?])
}

/// Whether a store's threads may sleep with no deadline: not under
/// `SUPDB_IDLE_SLEEP=off` (`Options::idle_sleep`, scripts/cost.sh).
pub fn idle_sleep_env() -> bool {
    std::env::var_os("SUPDB_IDLE_SLEEP").is_none_or(|v| v != "off")
}

/// The memory every store of the process is sized by, stated in bytes, from
/// `SUPDB_MEMORY_BUDGET` (`Options::memory_budget`, scripts/cost.sh). `None`
/// where unset, and each store reads the platform's.
pub fn memory_budget_env() -> Option<u64> {
    let v = std::env::var("SUPDB_MEMORY_BUDGET").ok()?;
    Some(v.parse().expect("SUPDB_MEMORY_BUDGET is a count of bytes"))
}

/// The reads a light form takes before its conversion for
/// `supdb-densefrom`, from `CONVREADS`: 128 where unset, the value the
/// experiment measured (`Options::forms_convert_reads`), so that unset
/// the pair is a shape of its own and not the engine's default.
fn conv_reads_env() -> u32 {
    std::env::var("CONVREADS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(128)
}

/// The writer's copy line for `supdb-densefrom`, from `DENSEFROM` (four
/// where unset), at least one.
fn dense_from_env() -> usize {
    std::env::var("DENSEFROM")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(4)
        .max(1)
}

/// A supdb arm opened by its constructor, outside `open_arm`: a `Supdb` is a
/// few kilobytes, and the match built every arm's in a slot of its own in
/// `open_arm`'s frame, two megabytes at three hundred arms -- the default
/// stack of a test's thread, which the first arm past it overflowed.
#[inline(never)]
fn supdb_arm(make: fn(&Path) -> Res<Supdb>, dir: &Path) -> Res<Box<dyn Engine>> {
    Ok(Box::new(make(dir)?))
}

thread_local! {
    /// Set while `reopen_sized` opens an arm: the supdb arms' one constructor
    /// (`Supdb::with_policy`) opens the store at its path where this is
    /// set and creates one where it is not. A flag and not an argument
    /// because every arm's constructor is a `fn(&Path)` that ends there.
    static REOPEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Set by `reopen_with` beside `REOPEN`: the open's check of the key
    /// sections, where the reopen names one.
    static REOPEN_VERIFY: std::cell::Cell<Option<supdb::KeyCheck>> = const { std::cell::Cell::new(None) };
    /// Set by `shape_of`: the supdb arms' one constructor records the
    /// arm's shape in `DRY_SHAPE` and makes nothing.
    #[cfg(test)]
    static DRY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    #[cfg(test)]
    static DRY_SHAPE: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// The error a dry open answers (`shape_of`).
#[cfg(test)]
const DRY_OPEN: &str = "a dry open: the arm's policy taken, nothing made";

/// What a supdb arm is opened with, read without opening it: the engine's
/// options, written out, and the policy the suite acts on beside them.
/// `None` for an arm that is no supdb arm, or whose constructor does not end
/// in `Supdb::with_policy`.
#[cfg(test)]
fn shape_of(arm: &str) -> Option<String> {
    DRY.with(|d| d.set(true));
    DRY_SHAPE.with(|p| *p.borrow_mut() = None);
    let r = open(arm, Path::new("/nonexistent/supdb-dry-open"), 1);
    DRY.with(|d| d.set(false));
    match r {
        Err(e) if e == DRY_OPEN => DRY_SHAPE.with(|p| p.borrow_mut().take()),
        _ => None,
    }
}

/// Open the store an arm left at `dir`, under the arm's own options: what
/// the recovery workload times after a crash (`run::recover_store`). A
/// supdb arm opens with `Db::open`, which replays what the crash left;
/// LMDB and RocksDB open what is there by the call that made it. An arm
/// with no store at `dir` is an error for supdb and a fresh store for the
/// comparators, so a caller checks what it reads back.
pub fn reopen_sized(arm: &str, dir: &Path, sizing: &Sizing) -> Res<Box<dyn Engine>> {
    reopen_sized_with(arm, dir, sizing, None)
}

/// `reopen` with a supdb arm's check of its key sections
/// (`Options::key_check`) set to `verify` where it is given, the
/// arm's other options as they are: the cold opens' pair (`run::cold_open`).
/// A comparator has no such check, and is handed none.
pub fn reopen_with(
    arm: &str,
    dir: &Path,
    map_gb: usize,
    verify: Option<supdb::KeyCheck>,
) -> Res<Box<dyn Engine>> {
    reopen_sized_with(arm, dir, &Sizing::map(map_gb), verify)
}

/// `reopen_with` under a pass's whole sizing (`reopen_sized`).
pub fn reopen_sized_with(
    arm: &str,
    dir: &Path,
    sizing: &Sizing,
    verify: Option<supdb::KeyCheck>,
) -> Res<Box<dyn Engine>> {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            REOPEN.with(|r| r.set(false));
            REOPEN_VERIFY.with(|r| r.set(None));
        }
    }
    REOPEN.with(|r| r.set(true));
    REOPEN_VERIFY.with(|r| r.set(verify));
    let _reset = Reset;
    open_sized(arm, dir, sizing)
}

/// The roster's arms a row of keys of `key` bytes and values of `value`
/// runs without, each with why (`takes_record`): what a row of such
/// records and the run's header say, so that a reader of either sees why
/// a column is missing.
pub fn left_out(key: usize, value: usize) -> Vec<(String, String)> {
    ARMS.iter()
        .filter(|a| !takes_record(a, key, value))
        .map(|a| (a.to_string(), why_not(key, value)))
        .collect()
}

/// Why `arm` has no store of one of `rungs` keys under a bound of so many
/// bytes, or none where it has each. FASTER's arms are the ones given their
/// memory before they open (`faster_sizes`), the index sized to the keys, and
/// of the log's a read cache takes its part (`faster_cache_sizes`).
pub fn no_room(arm: &str, rungs: &[u64], bound: Option<u64>) -> Option<String> {
    if !arm.starts_with("faster") {
        return None;
    }
    let cached = arm == FASTER_CACHED && bound.is_some();
    let why = |keys: &u64| {
        let sizes = faster_sizes(*keys, bound);
        let e = match sizes {
            Ok(of) if cached => faster_cache_sizes(of).err()?,
            of => of.err()?,
        };
        Some(format!("at {keys} keys {e}"))
    };
    rungs.iter().find_map(why)
}

/// Why FASTER's arm, the one `takes_record` leaves out, cannot take a
/// record of `key` and `value` bytes.
pub fn why_not(key: usize, value: usize) -> String {
    format!(
        "its binding takes {}-byte keys and {FASTER_VALUE}-byte values, and these are {key} and {value}",
        crate::run::KEY_SIZE
    )
}

/// Open `arm`'s store at `dir` with an LMDB map of `map_gb` and no other
/// sizing (`Sizing::map`): the call the probes make, kept as it was before
/// a pass handed its sizing over, since `scripts/cost.sh` builds the head's
/// probes against the base's suite and a probe compiles against both.
pub fn open(arm: &str, dir: &Path, map_gb: usize) -> Res<Box<dyn Engine>> {
    open_sized(arm, dir, &Sizing::map(map_gb))
}

/// `reopen_sized` with an LMDB map of `map_gb` and no other sizing, for
/// the reason `open` is kept.
pub fn reopen(arm: &str, dir: &Path, map_gb: usize) -> Res<Box<dyn Engine>> {
    reopen_sized(arm, dir, &Sizing::map(map_gb))
}

/// Open `arm`'s store at `dir` under `sizing`, its pass's.
pub fn open_sized(arm: &str, dir: &Path, sizing: &Sizing) -> Res<Box<dyn Engine>> {
    #[cfg(test)]
    OPENED_AT.with(|o| o.borrow_mut().push(*sizing));
    let map_gb = sizing.map_gb;
    sized(sizing, || open_arm(arm, dir, map_gb))
}

fn open_arm(arm: &str, dir: &Path, map_gb: usize) -> Res<Box<dyn Engine>> {
    #[cfg(not(feature = "lmdb"))]
    let _ = map_gb;
    Ok(match arm {
        "supdb-v0" => Box::new(crate::v0::V0::create(dir, "supdb-v0", true)?),
        "supdb-v0held" => Box::new(crate::v0::V0::create(dir, "supdb-v0held", false)?),
        "supdb" => supdb_arm(Supdb::create, dir)?,
        "supdb-settle" => supdb_arm(Supdb::create_settle, dir)?,
        "supdb-snapcarry" => supdb_arm(Supdb::create_snapcarry, dir)?,
        "supdb-fullrec" => supdb_arm(Supdb::create_fullrec, dir)?,
        "supdb-inline" => supdb_arm(Supdb::create_inline, dir)?,
        "supdb-hold" => supdb_arm(Supdb::create_hold, dir)?,
        "supdb-ingesthold" => supdb_arm(Supdb::create_ingest_hold, dir)?,
        "supdb-lazyforms" => supdb_arm(Supdb::create_lazyforms, dir)?,
        "supdb-noseal" => supdb_arm(Supdb::create_noseal, dir)?,
        "supdb-nosnap" => supdb_arm(Supdb::create_nosnap, dir)?,
        "supdb-noadvice" => supdb_arm(Supdb::create_noadvice, dir)?,
        "supdb-advicerandom" => supdb_arm(Supdb::create_advicerandom, dir)?,
        "supdb-nocache" => supdb_arm(Supdb::create_nocache, dir)?,
        "supdb-dirkey" => supdb_arm(Supdb::create_dirkey, dir)?,
        "supdb-ingestdirkey" => supdb_arm(Supdb::create_ingest_dirkey, dir)?,
        "supdb-cipher" => supdb_arm(Supdb::create_cipher, dir)?,
        "supdb-cipher64" => supdb_arm(Supdb::create_cipher64, dir)?,
        "supdb-cipherlog" => supdb_arm(Supdb::create_cipherlog, dir)?,
        "supdb-ingestcipherlog" => supdb_arm(Supdb::create_ingest_cipherlog, dir)?,
        "supdb-ciphernoauto" => supdb_arm(Supdb::create_ciphernoauto, dir)?,
        "supdb-cipheronefile" => supdb_arm(Supdb::create_cipher_onefile, dir)?,
        "supdb-ingestcipherautoonefile" => supdb_arm(Supdb::create_ingest_cipherauto_onefile, dir)?,
        "supdb-cipherautolandmodel" => supdb_arm(Supdb::create_cipherauto_landmodel, dir)?,
        "supdb-cipherautomergeapart" => supdb_arm(Supdb::create_cipherauto_mergeapart, dir)?,
        "supdb-cipherautomergestream" => supdb_arm(Supdb::create_cipherauto_mergestream, dir)?,
        "supdb-cipherautoaheadflat" => supdb_arm(Supdb::create_cipherauto_aheadflat, dir)?,
        "supdb-cipherzpages" => supdb_arm(Supdb::create_cipher_zpages, dir)?,
        "supdb-cipherzstride" => supdb_arm(Supdb::create_cipher_zstride, dir)?,
        "supdb-ingestcipher" => supdb_arm(Supdb::create_ingest_cipher, dir)?,
        "supdb-ingestciphernoauto" => supdb_arm(Supdb::create_ingest_ciphernoauto, dir)?,
        "supdb-nocacheordread" => supdb_arm(Supdb::create_nocache_ordread, dir)?,
        "supdb-cursor" => Box::new(SupdbCursor::create(dir)?),
        "supdb-nocachezpages" => supdb_arm(Supdb::create_nocache_zpages, dir)?,
        "supdb-zpages" => supdb_arm(Supdb::create_zpages_forced, dir)?,
        "supdb-zpagesrecordraw" => supdb_arm(Supdb::create_zpages_record_raw_forced, dir)?,
        "supdb-zstrideforced" => supdb_arm(Supdb::create_zstride_forced, dir)?,
        "supdb-nocachezpagesnodrop" => supdb_arm(Supdb::create_nocache_zpages_nodrop, dir)?,
        "supdb-nocachezpagesnowarm" => supdb_arm(Supdb::create_nocache_zpages_nowarm, dir)?,
        "supdb-nocachezpagesnomemo" => supdb_arm(Supdb::create_nocache_zpages_nomemo, dir)?,
        "supdb-nocachezpagesrecordraw" => supdb_arm(Supdb::create_nocache_zpages_record_raw, dir)?,
        "supdb-cache64tofitzpagesrecordraw" => {
            supdb_arm(Supdb::create_cache64_tofit_zpages_record_raw, dir)?
        }
        "supdb-cache64tofitzpagesdrop" => supdb_arm(Supdb::create_cache64_tofit_zpages_drop, dir)?,
        "supdb-cache64tofitzpagesrecordrawdrop" => {
            supdb_arm(Supdb::create_cache64_tofit_zpages_record_raw_drop, dir)?
        }
        "supdb-cache64tofitzpages" => supdb_arm(Supdb::create_cache64_tofit_zpages, dir)?,
        "supdb-cache64tofitzstride" => supdb_arm(Supdb::create_cache64_tofit_zstride, dir)?,
        "supdb-cache64tofitzstrideprefetch" => {
            supdb_arm(Supdb::create_cache64_tofit_zstride_prefetch, dir)?
        }
        "supdb-cache64tofitzstridedrop" => {
            supdb_arm(Supdb::create_cache64_tofit_zstride_drop, dir)?
        }
        "supdb-nocachezpagesprefetch" => supdb_arm(Supdb::create_nocache_zpages_prefetch, dir)?,
        "supdb-nocachezstride" => supdb_arm(Supdb::create_nocache_zstride, dir)?,
        "supdb-nocachezstrideprefetch" => supdb_arm(Supdb::create_nocache_zstride_prefetch, dir)?,
        "supdb-nocachezpagesnopointkeys" => {
            supdb_arm(Supdb::create_nocache_zpages_nopointkeys, dir)?
        }
        "supdb-nocachezpagesnofilter" => supdb_arm(Supdb::create_nocache_zpages_nofilter, dir)?,
        "supdb-znofilter" => supdb_arm(Supdb::create_znofilter, dir)?,
        "supdb-zfilterahead" => supdb_arm(Supdb::create_zfilterahead, dir)?,
        "supdb-nocachezpagesfilterahead" => {
            supdb_arm(Supdb::create_nocache_zpages_filterahead, dir)?
        }
        "supdb-nocachezpagessettle" => supdb_arm(Supdb::create_nocache_zpages_settle, dir)?,
        "supdb-nozpages" => supdb_arm(Supdb::create_nozpages, dir)?,
        "supdb-cache64tofit" => supdb_arm(Supdb::create_cache64_tofit, dir)?,
        "supdb-cache64tofitautozpages" => supdb_arm(Supdb::create_cache64_tofit_auto_zpages, dir)?,
        "supdb-cache128tofitautozpages" => {
            supdb_arm(Supdb::create_cache128_tofit_auto_zpages, dir)?
        }
        "supdb-cache256tofitautozpages" => {
            supdb_arm(Supdb::create_cache256_tofit_auto_zpages, dir)?
        }
        "supdb-cache64tofitautozpagessettlebuilds" => {
            supdb_arm(Supdb::create_cache64_tofit_auto_zpages_settlebuilds, dir)?
        }
        "supdb-cache64tofitautozpagesdrop" => {
            supdb_arm(Supdb::create_cache64_tofit_auto_zpages_drop, dir)?
        }
        "supdb-cache64tofitautozpagesdropland25" => supdb_arm(
            |d| Supdb::create_cache64_tofit_auto_zpages_drop_land(d, 25),
            dir,
        )?,
        "supdb-cache64tofitautozpagesdropland75" => supdb_arm(
            |d| Supdb::create_cache64_tofit_auto_zpages_drop_land(d, 75),
            dir,
        )?,
        "supdb-cache64tofitautozpagesdropland100" => supdb_arm(
            |d| Supdb::create_cache64_tofit_auto_zpages_drop_land(d, 100),
            dir,
        )?,
        "supdb-cache64tofitautozpagesdropland50coldskip" => supdb_arm(
            Supdb::create_cache64_tofit_auto_zpages_drop_land50_cold_skip,
            dir,
        )?,
        "supdb-cache64tofitautozpagesdropnowritercensus" => supdb_arm(
            Supdb::create_cache64_tofit_auto_zpages_drop_no_writer_census,
            dir,
        )?,
        "supdb-nocacheautozpageseager" => supdb_arm(Supdb::create_nocache_auto_zpages_eager, dir)?,
        "supdb-cache256" => supdb_arm(Supdb::create_cache256, dir)?,
        "supdb-ingest" => supdb_arm(Supdb::create_ingest, dir)?,
        "supdb-nosync" => supdb_arm(Supdb::create_nosync, dir)?,
        "supdb-held" => supdb_arm(|d| Supdb::create_held(d, None), dir)?,
        "supdb-heldpart" => supdb_arm(Supdb::create_held_part, dir)?,
        "supdb-held1m" => supdb_arm(|d| Supdb::create_held(d, Some(1 << 20)), dir)?,
        "supdb-held8m" => supdb_arm(|d| Supdb::create_held(d, Some(8 << 20)), dir)?,
        "supdb-heldnoframes" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        partition: false,
                        durable: false,
                        held: true,
                        noframes: true,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-heldindexzeropage" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        partition: false,
                        durable: false,
                        held: true,
                        noframes: true,
                        indexzeropage: true,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-indexzeropage" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        indexzeropage: true,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-putlog" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        put_log: true,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-keyfirstread" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        key_firstread: true,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-heldinline" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        partition: false,
                        durable: false,
                        held: true,
                        noframes: true,
                        upkeep: Some(supdb::Upkeep::Inline),
                        noalert: false,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-heldnoalert" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        partition: false,
                        durable: false,
                        held: true,
                        noframes: true,
                        upkeep: None,
                        noalert: true,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-heldinplace" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        partition: false,
                        durable: false,
                        held: true,
                        noframes: true,
                        inplace: true,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-heldpartinplace" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        durable: false,
                        held: true,
                        noframes: true,
                        inplace: true,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-heldnfinline" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        partition: false,
                        durable: false,
                        held: true,
                        noframes: true,
                        block_cache: false,
                        upkeep: Some(supdb::Upkeep::Inline),
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-heldshared" => supdb_arm(
            |d| Supdb::create_held_shared(d, SharedShape::default()),
            dir,
        )?,
        "supdb-heldhandle" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        partition: false,
                        durable: false,
                        held: true,
                        noframes: true,
                        ownhandle: true,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        // The roster's arm with a burst's batches filed by their commits,
        // as under any policy that is not the held log
        // (`Options::held_bursts_lend` off).
        "supdb-heldfiles" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        partition: false,
                        durable: false,
                        held: true,
                        noframes: true,
                        heldfiles: true,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        // The roster's arm with each commit of a run of ordered ingest
        // written to the run's file as it returns, as under any policy that
        // is not the held log (`Options::held_runs_whole` off).
        "supdb-heldrunout" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        partition: false,
                        durable: false,
                        held: true,
                        noframes: true,
                        heldrunout: true,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-heldsharedbig" => supdb_arm(
            |d| {
                Supdb::create_held_shared(
                    d,
                    SharedShape {
                        big: true,
                        ..SharedShape::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-heldsharedbigasym" => supdb_arm(
            |d| {
                Supdb::create_held_shared(
                    d,
                    SharedShape {
                        big: true,
                        asym: true,
                        ..SharedShape::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-heldsharedbignomarks" => supdb_arm(
            |d| {
                Supdb::create_held_shared(
                    d,
                    SharedShape {
                        big: true,
                        nomarks: true,
                        ..SharedShape::default()
                    },
                )
            },
            dir,
        )?,

        "supdb-heldsharedbigcapindex" => supdb_arm(
            |d| {
                Supdb::create_held_shared(
                    d,
                    SharedShape {
                        big: true,
                        capindex: true,
                        ..SharedShape::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-heldnfnocache" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        partition: false,
                        durable: false,
                        held: true,
                        noframes: true,
                        block_cache: false,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-ingestleave" => supdb_arm(Supdb::create_ingest_leave, dir)?,
        "supdb-l0" => supdb_arm(Supdb::create_l0, dir)?,
        "supdb-asympin" => supdb_arm(Supdb::create_asympin, dir)?,
        "supdb-inlinemaint" => supdb_arm(Supdb::create_inlinemaint, dir)?,
        "supdb-ingestinline" => supdb_arm(Supdb::create_ingest_inline, dir)?,
        "supdb-ingestsync" => supdb_arm(Supdb::create_ingest_sync, dir)?,
        "supdb-ingestshape" => supdb_arm(Supdb::create_ingest_shape, dir)?,
        "supdb-pmd" => supdb_arm(Supdb::create_pmd, dir)?,
        "supdb-ingestpmd" => supdb_arm(Supdb::create_ingest_pmd, dir)?,
        "supdb-noyield" => supdb_arm(Supdb::create_noyield, dir)?,
        "supdb-notrim" => supdb_arm(Supdb::create_notrim, dir)?,
        "supdb-zhotline" => supdb_arm(Supdb::create_zhotline, dir)?,
        "supdb-zhotgrowth5" => supdb_arm(Supdb::create_zhotgrowth5, dir)?,
        "supdb-settlebuildsfiled" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        settlebuildsfiled: true,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-ingestsettlebuildsfiled" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        partition: false,
                        durable: false,
                        settlebuildsfiled: true,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-copyspan" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        copyspan: true,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-ingestcopyspan" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        partition: false,
                        durable: false,
                        copyspan: true,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-copythree" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        copythree: true,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-frozencount" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        frozencount: true,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-noroom" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        noroom: true,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-heldpartfrozencount" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        durable: false,
                        held: true,
                        frozencount: true,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-applydeaf" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        applydeaf: true,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-heldpartapplydeaf" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        durable: false,
                        held: true,
                        applydeaf: true,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-ingestcopythree" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        partition: false,
                        durable: false,
                        copythree: true,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-identityblob" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        identityblob: true,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-ingestidentityblob" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        partition: false,
                        durable: false,
                        identityblob: true,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-convert16" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        convert16: true,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-ingestconvert16" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        partition: false,
                        durable: false,
                        convert16: true,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-densefrom" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        densefrom: dense_from_env(),
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-ingestdensefrom" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        partition: false,
                        durable: false,
                        densefrom: dense_from_env(),
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-zhotfillquiet" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        zhotfillquiet: true,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-zstride" => supdb_arm(Supdb::create_zstride, dir)?,
        "supdb-zstrideroom" => supdb_arm(Supdb::create_zstride_room, dir)?,
        "supdb-zstrideconv" => supdb_arm(Supdb::create_zstride_conv, dir)?,
        "supdb-zstrideroomconv" => supdb_arm(Supdb::create_zstride_room_conv, dir)?,
        "supdb-zstrideroomconvask" => supdb_arm(Supdb::create_zstride_room_conv_ask, dir)?,
        "supdb-zstrideroomconvaskhot" => supdb_arm(Supdb::create_zstride_room_conv_ask_hot, dir)?,
        "supdb-zstrideall" => supdb_arm(Supdb::create_zstride_all, dir)?,
        "supdb-zblock" => supdb_arm(Supdb::create_zblock, dir)?,
        "supdb-zdropagain" => supdb_arm(Supdb::create_zdropagain, dir)?,
        "supdb-zstridealldropagain" => supdb_arm(Supdb::create_zstride_all_dropagain, dir)?,
        "supdb-zsparse" => supdb_arm(Supdb::create_zsparse, dir)?,
        "supdb-zsparsebuild" => supdb_arm(Supdb::create_zsparse_build, dir)?,
        "supdb-zsparsebuildstep" => supdb_arm(Supdb::create_zsparse_build_step, dir)?,
        "supdb-zcursorsteps" => supdb_arm(Supdb::create_zcursor_steps, dir)?,
        "supdb-boundsbyrecord" => supdb_arm(Supdb::create_bounds_by_record, dir)?,
        "supdb-landboundsalways" => supdb_arm(Supdb::create_land_bounds_always, dir)?,
        "supdb-boundsold" => supdb_arm(Supdb::create_bounds_old, dir)?,
        "supdb-quiet0" => supdb_arm(Supdb::create_quiet0, dir)?,
        "supdb-zstrideallcdrop" => supdb_arm(Supdb::create_zstride_all_cdrop, dir)?,
        "supdb-zmemoslab" => supdb_arm(Supdb::create_zmemoslab, dir)?,
        "supdb-zstrideallslab" => supdb_arm(Supdb::create_zstride_all_slab, dir)?,
        "supdb-onefile" => supdb_arm(Supdb::create_onefile, dir)?,
        "supdb-ingestonefile" => supdb_arm(Supdb::create_ingest_onefile, dir)?,
        "supdb-drainstrict" => supdb_arm(Supdb::create_drainstrict, dir)?,
        "supdb-ingestsyncbeside" => supdb_arm(Supdb::create_ingest_syncbeside, dir)?,
        "supdb-runcreate" => supdb_arm(Supdb::create_runcreate, dir)?,
        "supdb-ingestruncreate" => supdb_arm(Supdb::create_ingest_runcreate, dir)?,
        "supdb-zdriveend" => supdb_arm(Supdb::create_zdriveend, dir)?,
        "supdb-zcrossraw" => supdb_arm(Supdb::create_zcrossraw, dir)?,
        "supdb-znoaskdropped" => supdb_arm(Supdb::create_znoaskdropped, dir)?,
        "supdb-znodriveend" => supdb_arm(Supdb::create_znodriveend, dir)?,
        "supdb-znocrossraw" => supdb_arm(Supdb::create_znocrossraw, dir)?,
        "supdb-zloadend" => supdb_arm(Supdb::create_zloadend, dir)?,
        "supdb-zaskdropped" => supdb_arm(Supdb::create_zaskdropped, dir)?,
        "supdb-mmapthr" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        mmapthr: true,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-ingestmmapthr" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        partition: false,
                        durable: false,
                        mmapthr: true,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-nofitshort" => supdb_arm(Supdb::create_nofitshort, dir)?,
        "supdb-bglow" => supdb_arm(Supdb::create_bglow, dir)?,
        "supdb-nozpagesnofitshort" => supdb_arm(Supdb::create_nozpages_nofitshort, dir)?,
        "supdb-settleformnear" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        settleformnear: true,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-settlegallop" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        settlegallop: true,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-heldpartsettleconvertquiet" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        durable: false,
                        held: true,
                        settleconvertquiet: true,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-heldnfsettleconvertquiet" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        partition: false,
                        durable: false,
                        held: true,
                        noframes: true,
                        settleconvertquiet: true,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-settleconvertquiet" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        settleconvertquiet: true,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-ingestsettleconvertquiet" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        partition: false,
                        durable: false,
                        settleconvertquiet: true,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-settlepatchwhole" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        settlepatchwhole: true,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-settlevaluenear" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        settlevaluenear: true,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-settletablenear" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        settletablenear: true,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-headsmapped" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        headsmapped: true,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-znopointkeys" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        znopointkeys: true,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-zbulknoahead" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        zbulknoahead: true,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-zbulkaheadwithin" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        zbulkaheadwithin: true,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        // All five at once, the settle's loops as they stood before any of
        // their asks ahead: the form's header, the seek's stride, the
        // patch's lines by its cut, the value's and the table's own.
        "supdb-settlenoahead" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        settleformnear: true,
                        settlegallop: true,
                        settlepatchwhole: true,
                        settlevaluenear: true,
                        settletablenear: true,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-noland" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        noland: true,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-ingestnoland" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        partition: false,
                        durable: false,
                        noland: true,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-noidleplan" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        noidleplan: true,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-ingestnoidleplan" => supdb_arm(
            |d| {
                Supdb::with_policy(
                    d,
                    Policy {
                        partition: false,
                        durable: false,
                        noidleplan: true,
                        ..Policy::default()
                    },
                )
            },
            dir,
        )?,
        "supdb-sealputone" => supdb_arm(Supdb::create_sealputone, dir)?,
        "supdb-ingestsealputone" => supdb_arm(Supdb::create_ingest_sealputone, dir)?,
        "supdb-timers" => supdb_arm(Supdb::create_timers, dir)?,
        "supdb-ingesttimers" => supdb_arm(Supdb::create_ingest_timers, dir)?,
        "supdb-tofit" => supdb_arm(Supdb::create_tofit, dir)?,
        "supdb-ingesttofit" => supdb_arm(Supdb::create_ingest_tofit, dir)?,
        "supdb-cache256tofit" => supdb_arm(Supdb::create_cache256_tofit, dir)?,
        "supdb-cache256tofitnotrim" => supdb_arm(Supdb::create_cache256_tofit_notrim, dir)?,
        "supdb-cache256tofitnoshed" => supdb_arm(Supdb::create_cache256_tofit_noshed, dir)?,
        "supdb-cache256tofitnosweep" => supdb_arm(Supdb::create_cache256_tofit_nosweep, dir)?,
        "supdb-piece256" => supdb_arm(Supdb::create_piece256, dir)?,
        "supdb-ingestpiece256" => supdb_arm(Supdb::create_ingest_piece256, dir)?,
        "supdb-settlelazyraw" => supdb_arm(Supdb::create_settlelazyraw, dir)?,
        "supdb-rewarmtrim" => supdb_arm(Supdb::create_rewarmtrim, dir)?,
        "supdb-zrewarmturn" => supdb_arm(Supdb::create_zrewarmturn, dir)?,
        "supdb-formsoffbuilt" => supdb_arm(Supdb::create_formsoffbuilt, dir)?,
        "supdb-formson" => supdb_arm(Supdb::create_formson, dir)?,
        "supdb-nopacesyncs" => supdb_arm(Supdb::create_nopacesyncs, dir)?,
        "supdb-pacesyncs5" => supdb_arm(Supdb::create_pacesyncs5, dir)?,
        "supdb-oocz" => supdb_arm(Supdb::create_oocz, dir)?,
        "supdb-walprefill" => supdb_arm(Supdb::create_walprefill, dir)?,
        "supdb-noalert" => supdb_arm(Supdb::create_noalert, dir)?,
        "supdb-ingestnoalert" => supdb_arm(Supdb::create_ingest_noalert, dir)?,
        "supdb-ingestnoyield" => supdb_arm(Supdb::create_ingest_noyield, dir)?,
        "supdb-idle" => supdb_arm(Supdb::create_idle, dir)?,
        "supdb-shapeidle" => supdb_arm(Supdb::create_shape_idle, dir)?,
        "supdb-ingestnoseal" => supdb_arm(Supdb::create_ingest_noseal, dir)?,
        "supdb-segment" => Box::new(Segment::create(dir, Envelope::None, false)?),
        "supdb-segment-enc" => Box::new(Segment::create(dir, Envelope::Kept, false)?),
        "supdb-segment-encbounded" => Box::new(Segment::create(dir, Envelope::Bounded, false)?),
        "supdb-segmentblocks" => Box::new(Segment::create(dir, Envelope::None, true)?),
        "supdb-segmentblocks-enc" => Box::new(Segment::create(dir, Envelope::Kept, true)?),
        "supdb-segmentblocks-encbounded" => {
            Box::new(Segment::create(dir, Envelope::Bounded, true)?)
        }
        #[cfg(feature = "lmdb")]
        "lmdb" => Box::new(Lmdb::create(dir, map_gb)?),
        #[cfg(feature = "lmdb")]
        "lmdb-nordahead" => Box::new(Lmdb::create_nordahead(dir, map_gb)?),
        #[cfg(feature = "lmdb")]
        "lmdb-writemap" => Box::new(Lmdb::create_writemap(dir, map_gb)?),
        #[cfg(feature = "lmdb")]
        "lmdb-nosync" => Box::new(Lmdb::create_nosync(dir, map_gb)?),
        #[cfg(feature = "lmdb")]
        "lmdb-nosync-writemap" => Box::new(Lmdb::create_nosync_writemap(dir, map_gb)?),
        #[cfg(not(feature = "lmdb"))]
        "lmdb" | "lmdb-nordahead" | "lmdb-writemap" | "lmdb-nosync" | "lmdb-nosync-writemap" => {
            return Err(NO_LMDB.to_string())
        }
        #[cfg(feature = "enc")]
        "lmdb3" => Box::new(enc::Lmdb3::create(dir, map_gb, true, false)?),
        #[cfg(feature = "enc")]
        "lmdb3-nosync" => Box::new(enc::Lmdb3::create(dir, map_gb, false, false)?),
        #[cfg(feature = "enc")]
        "lmdb3-enc" => Box::new(enc::Lmdb3::create(dir, map_gb, true, true)?),
        #[cfg(feature = "enc")]
        "lmdb3-nosync-enc" => Box::new(enc::Lmdb3::create(dir, map_gb, false, true)?),
        #[cfg(feature = "enc")]
        "rocksdb-tuned-enc" => Box::new(Rocks::create_tuned_enc(dir, true)?),
        #[cfg(feature = "enc")]
        "rocksdb-tuned-nosync-enc" => Box::new(Rocks::create_tuned_enc(dir, false)?),
        #[cfg(not(feature = "enc"))]
        "lmdb3"
        | "lmdb3-nosync"
        | "lmdb3-enc"
        | "lmdb3-nosync-enc"
        | "rocksdb-tuned-enc"
        | "rocksdb-tuned-nosync-enc" => return Err(NO_ENC.to_string()),
        #[cfg(feature = "rocksdb")]
        "rocksdb-tuned" => Box::new(Rocks::create_tuned(dir)?),
        #[cfg(feature = "rocksdb")]
        "rocksdb-tuned-lz4" => Box::new(Rocks::create_tuned_lz4(dir)?),
        #[cfg(feature = "rocksdb")]
        "rocksdb-plain" => Box::new(Rocks::create_plain(dir)?),
        #[cfg(feature = "rocksdb")]
        "rocksdb-nosync" => Box::new(Rocks::create(dir, false)?),
        #[cfg(feature = "rocksdb")]
        "rocksdb-tuned-nosync" => Box::new(Rocks::create_tuned_nosync(dir)?),
        #[cfg(feature = "rocksdb")]
        priced if prices_rocksdb(priced) => {
            let (_, of, moved) = rocks_priced(priced).expect("just found");
            Box::new(Rocks::create_moved(dir, of, moved)?)
        }
        #[cfg(not(feature = "rocksdb"))]
        "rocksdb-tuned"
        | "rocksdb-tuned-lz4"
        | "rocksdb-plain"
        | "rocksdb-nosync"
        | "rocksdb-tuned-nosync" => {
            return Err("this build is without RocksDB (feature rocksdb)".to_string())
        }
        #[cfg(faster)]
        "faster" => Box::new(Faster::create(dir)?),
        #[cfg(faster)]
        "faster-readcache" => Box::new(Faster::create_readcache(dir)?),
        #[cfg(faster)]
        "faster-smallpages" => Box::new(Faster::create_smallpages(dir)?),
        #[cfg(faster)]
        "faster-nocheckpoint" => Box::new(Faster::create_nocheckpoint(dir)?),
        // The probe's live table shared by every writer thread, over a
        // read-only base (`proto::Shared`): what a shared live table
        // costs the threaded writers' mixes, beside FASTER's.
        "proto-shared" => Box::new(crate::proto::Shared::create(match sizing().keys {
            0 => 1 << 20,
            n => n,
        })),
        #[cfg(not(faster))]
        "faster" | "faster-readcache" | "faster-smallpages" | "faster-nocheckpoint" => {
            return Err(format!("{arm}: {NO_FASTER}"))
        }
        other => return Err(format!("no such arm: {other}")),
    })
}

/// The differences `check_matched` lets a guarantee's arms hold: for the
/// arm named, the axes it has no setting for, so that no arm of its group
/// could be made to match it there and the arms beside it are not asked
/// to. An entry excuses a difference on one of its axes only where the
/// arm named is the one without the feature; the other way round, and on
/// every axis and for every arm not written here, a difference in a group
/// is refused as it always was.
///
/// FASTER has no ordered scan, and its arm does not reopen a store. When
/// the arm was first added the check was made to skip those two axes for
/// every arm, which let it sit in the buffered group, whose promise it
/// does not keep; the axes are skipped for nobody
/// now, and excused for the one arm that cannot have them, in the group
/// whose promise is its own.
///
/// RocksDB's PlainTable under a hash of the whole key keeps no order a scan
/// could walk (`Rocks::create_plain`).
///
/// The first engine (`v0`) cannot reopen a store for writing: its
/// `Store::create` truncates, and it has no open of a store that stands.
const ALLOWED_GAPS: &[(&str, &[&str])] = &[
    ("rocksdb-plain", &["ordered_scan"]),
    ("faster", &["ordered_scan", "reopen_for_write"]),
    ("faster-readcache", &["ordered_scan", "reopen_for_write"]),
    ("faster-smallpages", &["ordered_scan", "reopen_for_write"]),
    ("faster-nocheckpoint", &["ordered_scan", "reopen_for_write"]),
    ("supdb-v0", &["reopen_for_write"]),
    ("supdb-v0held", &["reopen_for_write"]),
];

/// The axes two arms of one guarantee differ on that `ALLOWED_GAPS` does
/// not excuse.
fn unexcused(a: (&str, &Features), b: (&str, &Features)) -> Vec<&'static str> {
    let lacks = |(arm, f): (&str, &Features), axis: &str| {
        !f.has(axis)
            && ALLOWED_GAPS
                .iter()
                .any(|(who, axes)| *who == arm && axes.contains(&axis))
    };
    a.1.unmatched(b.1)
        .into_iter()
        .filter(|axis| !lacks(a, axis) && !lacks(b, axis))
        .collect()
}

/// The first two arms of `list`, one guarantee's, that differ on an axis
/// nothing excuses, and the axes: every pair is asked, since with a
/// difference excused for one arm two arms may each match it and not each
/// other.
fn first_mismatch(list: &[(String, Features)]) -> Option<(&str, &str, Vec<&'static str>)> {
    for (i, a) in list.iter().enumerate() {
        for b in &list[i + 1..] {
            let gap = unexcused((&a.0, &a.1), (&b.0, &b.1));
            if !gap.is_empty() {
                return Some((&a.0, &b.0, gap));
            }
        }
    }
    None
}

/// Every arm in a guarantee must promise the same things, or the comparison
/// is not one. Checked once at the start of a run and fatal if it fails:
/// a mismatched pair is a bug in this file, not a measurement. The one
/// kind of difference let through is written down by arm and axis
/// (`ALLOWED_GAPS`).
pub fn check_matched(arms: &[String], dir: &Path) -> Res<()> {
    let mut by_g: std::collections::HashMap<Guarantee, Vec<(String, Features)>> =
        Default::default();
    for a in arms {
        let g = guarantee(a).ok_or_else(|| format!("no such arm: {a}"))?;
        let d = dir.join(format!("probe-{a}"));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).map_err(|e| e.to_string())?;
        let f = open(a, &d, 1)?.features();
        let _ = std::fs::remove_dir_all(&d);
        by_g.entry(g).or_default().push((a.clone(), f));
    }
    for (g, list) in by_g {
        if let Some((a, b, gap)) = first_mismatch(&list) {
            return Err(format!(
                "{a} and {b} are both {g:?} but differ on {}",
                gap.join(", ")
            ));
        }
    }
    Ok(())
}

/// Every arm either roster runs, each once, `ARMS` first and in its
/// order: what a test over "every arm" walks, so an arm only the bounded
/// roster names is not an arm nothing tests, and the order the figures
/// draw curves in, so an arm only that roster names is not a curve
/// nothing draws.
pub fn every_arm() -> Vec<&'static str> {
    let mut v: Vec<&'static str> = ARMS.to_vec();
    for a in OOC_ARMS {
        if !v.contains(&a) {
            v.push(a);
        }
    }
    v
}

/// The rosters' arms in the order the figures draw curves in, each once:
/// `every_arm` as a host that builds FASTER has it, on every host. The
/// arms of FASTER's guarantee are in this build's rosters only where
/// FASTER is built (`cfg(faster)`, Linux on x86-64), and a figure is
/// drawn from a row wherever the row is read: ordered by this build's
/// rosters, a row that carried `supdb-heldpartinplace` drew it by its place in
/// the roster on the host that measured it and by its name on ARM and
/// macOS, and the committed figures failed their check on both.
pub fn drawn_order() -> Vec<&'static str> {
    let mut v: Vec<&'static str> = ARMS_EVERYWHERE.to_vec();
    for a in OOC_ARMS_EVERYWHERE {
        if !v.contains(&a) {
            v.push(a);
        }
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The supdb arms `open` names, read off this file: every name a match
    /// arm of `open_arm` gives.
    fn supdb_arm_names() -> Vec<String> {
        let src = include_str!("engines.rs");
        let start = src.find("\nfn open_arm(").expect("open_arm is here");
        let end = start + src[start..].find("\n}\n").expect("open_arm ends");
        let mut out = Vec::new();
        for line in src[start..end].lines() {
            let t = line.trim();
            if !t.starts_with("\"supdb") {
                continue;
            }
            let names = t.split("=>").next().unwrap_or("");
            for n in names.split('|') {
                let n = n.trim().trim_matches('"');
                if n.starts_with("supdb") && !out.iter().any(|o| o == n) {
                    out.push(n.to_string());
                }
            }
        }
        out
    }

    /// The arms that open the store as another arm does and stay, each
    /// with why: a pin of the default no other arm prices, or a sweep
    /// whose point is the default where its variable is unset.
    const SAME_SHAPE_KEPT: [(&str, &str); 3] = [
        (
            "supdb-cursor",
            "the same store as supdb on purpose: the arm prices the read through Reader::cursor against the callback, its scans counted (cursor_scans)",
        ),
        (
            "supdb-l0",
            "a sweep of L0TRIG: unset it is the engine's trigger by design, set it is the sweep's point",
        ),
        (
            "supdb-ingestsyncbeside",
            "no arm turns Options::drain_syncs_beside off; the pin names the option the buffered drain pays",
        ),
    ];

    /// The two counts the probes wait for a landing by
    /// (`examples/read_only.rs`, `examples/lag0_probe.rs`, which read a name
    /// that is not there as none) are among the engine's counters.
    #[test]
    fn the_counts_the_probes_wait_by_are_the_engines() {
        let d = std::env::temp_dir().join(format!("supdb-next-landed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let e = open("supdb", &d, 1).unwrap();
        let counts = e.counters();
        for name in ["unsealed_keys", "retired_states"] {
            assert!(counts.iter().any(|c| c.0 == name), "no counter {name}");
        }
        drop(e);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// No two arms are one shape: an arm the suite prices is a policy no
    /// other arm has, so that a pairing of two arms is a pairing of two
    /// shapes and never of one with itself. Every supdb arm `open` names
    /// is read dry (`shape_of`), and every pair compared.
    #[test]
    fn no_two_arms_are_the_same() {
        for (arm, _) in SAME_SHAPE_KEPT {
            assert!(
                supdb_arm_names().iter().any(|n| n == arm),
                "{arm}: an exemption names an arm that is not there"
            );
        }
        let names = supdb_arm_names();
        assert!(names.len() > 100, "the arms read off open_sized: {names:?}");
        let mut seen: Vec<(String, String)> = Vec::new();
        let mut bad = Vec::new();
        for n in &names {
            // The segment arms, and the first engine's (`v0`), which is
            // another engine and no policy of this one's.
            if n.starts_with("supdb-segment") || n.starts_with("supdb-v0") {
                continue;
            }
            if let Some((_, why)) = SAME_SHAPE_KEPT.iter().find(|(a, _)| a == n) {
                assert!(!why.is_empty(), "{n}: an exemption says why");
                continue;
            }
            let Some(p) = shape_of(n) else {
                bad.push(format!(
                    "{n}: no shape read dry (its constructor does not end in Supdb::with_policy)"
                ));
                continue;
            };
            if let Some((other, _)) = seen.iter().find(|(_, q)| *q == p) {
                bad.push(format!("{n} is {other}: one shape"));
            }
            seen.push((n.clone(), p));
        }
        assert!(
            bad.is_empty(),
            "arms that are no shape of their own:\n{}",
            bad.join("\n")
        );
    }

    /// Every arm a comment of this file names is one the suite opens: the
    /// comments are where a reader learns what is compared with what.
    #[test]
    fn a_comment_names_no_arm_that_is_not_there() {
        let mut bad = Vec::new();
        for (n, line) in include_str!("engines.rs").lines().enumerate() {
            let Some((_, said)) = line.split_once("//") else {
                continue;
            };
            for name in said.split('`').skip(1).step_by(2) {
                let arm = ["supdb-", "lmdb-", "lmdb3-", "rocksdb-"]
                    .iter()
                    .any(|p| name.starts_with(p))
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
                if arm && !name.ends_with('-') && guarantee(name).is_none() {
                    bad.push(format!("{}: {name}", n + 1));
                }
            }
        }
        assert!(bad.is_empty(), "no arm of that name:\n{}", bad.join("\n"));
    }

    /// One allocator heap is asked for an arm of RocksDB's under a memory
    /// limit, and for no other arm, and for none in memory.
    #[test]
    fn a_limited_rocksdb_is_given_one_heap() {
        for arm in [&ARMS_EVERYWHERE[..], &OOC_ARMS_EVERYWHERE].concat() {
            let one = ("MALLOC_ARENA_MAX", "1");
            let limited = arm.starts_with("rocksdb").then_some(one);
            assert_eq!((heaps(arm, true), heaps(arm, false)), (limited, None));
        }
    }

    /// `ARMS.md`'s table of the rosters has a line for each of their arms
    /// and for no other.
    #[test]
    fn the_rosters_table_holds_every_arm_of_them() {
        let said = include_str!("../ARMS.md");
        let table = said.split("## The rosters").nth(1).unwrap();
        let table = table.split("\n## ").next().unwrap();
        let mut lines: Vec<&str> = table
            .lines()
            .filter_map(|l| l.strip_prefix("| `")?.split('`').next())
            .collect();
        let mut arms: Vec<&str> = ARMS_EVERYWHERE.to_vec();
        arms.extend(OOC_ARMS_EVERYWHERE);
        lines.sort_unstable();
        arms.sort_unstable();
        arms.dedup();
        assert_eq!(lines, arms);
    }

    /// The engine's buffered arm is the default with its sync moved and
    /// nothing else.
    #[test]
    fn the_buffered_arm_differs_from_the_default_in_the_sync() {
        let root =
            std::env::temp_dir().join(format!("supdb-bench-buffered-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let of = |name: &str, open: fn(&Path) -> Res<Supdb>| {
            let e = open(&root.join(name)).unwrap();
            assert_eq!(e.name(), name);
            e.db.as_ref().unwrap().options().clone()
        };
        let durable = of("supdb", Supdb::create);
        let mut buffered = of("supdb-nosync", Supdb::create_nosync);
        assert!(matches!(buffered.sync, supdb::SyncPolicy::EveryN(u32::MAX)));
        buffered.sync = durable.sync;
        assert_eq!(format!("{buffered:?}"), format!("{durable:?}"));
        assert_eq!(guarantee("supdb-nosync"), Some(Guarantee::Buffered));
        assert_eq!(guarantee_own(Guarantee::Buffered), "supdb-nosync");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The first of `cells::OWN` the roster has in a guarantee.
    fn guarantee_own(g: Guarantee) -> &'static str {
        crate::cells::OWN
            .into_iter()
            .find(|a| ARMS_EVERYWHERE.contains(a) && guarantee(a) == Some(g))
            .unwrap()
    }

    /// The check fails where two arms are one: `supdb` read twice.
    #[test]
    fn two_arms_of_one_policy_are_found() {
        let a = shape_of("supdb").expect("supdb's shape");
        let b = shape_of("supdb").expect("supdb's shape again");
        assert_eq!(a, b, "one arm read twice is one shape");
        assert_ne!(
            a,
            shape_of("supdb-ingest").expect("supdb-ingest's shape"),
            "two arms of two shapes"
        );
    }

    /// A consumed value is in the thread's buffer afterwards, every byte of
    /// it, at the suite's length, at the lengths either side of it and of
    /// the fixed buffer's end, and past that through the `Sink`; and a
    /// second value of the same length replaces the first, so the check is
    /// of this call's copy and not of what the last one left. A `consume`
    /// that copied nothing would post a rate like any other, which is what
    /// the reads did before there was one.
    #[test]
    fn a_consumed_value_is_copied_into_the_threads_buffer() {
        let n = crate::run::VALUE_SIZE;
        for len in [
            0,
            1,
            n - 1,
            n,
            n + 1,
            SINK_FIXED - 1,
            SINK_FIXED,
            SINK_FIXED + 1,
            4096,
        ] {
            for salt in [3usize, 11] {
                let v: Vec<u8> = (0..len).map(|i| (i * 7 + salt * 31 + len) as u8).collect();
                assert_eq!(consume(&v), len);
                assert!(
                    sink_holds(&v),
                    "a value of {len} bytes was not copied whole"
                );
            }
        }
        // A shorter value after a longer one: its own bytes, at its length.
        let (long, short) = (vec![0xA5u8; n], vec![0x5Au8; n / 2]);
        consume(&long);
        consume(&short);
        assert!(sink_holds(&short));
        assert!(!sink_holds(&long[..n / 2]));
    }

    /// A long value's buffer starts where the pass's place says, on every
    /// thread, whatever the thread allocated before and however the buffer
    /// grows, and moves with the place: in the suite's buffer and in the first
    /// engine's library's own.
    #[test]
    fn a_long_value_is_copied_to_the_place_the_pass_has() {
        // A process of its own: the place is the process's.
        const CHILD: &str = "SUPDB_TEST_SINK_PLACE";
        if std::env::var_os(CHILD).is_none() {
            let name = "engines::tests::a_long_value_is_copied_to_the_place_the_pass_has";
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name, "--nocapture"])
                .env(CHILD, "1")
                .output()
                .unwrap();
            let said = String::from_utf8_lossy(&out.stdout);
            assert!(
                out.status.success() && said.contains("every place"),
                "{said}\n{}",
                String::from_utf8_lossy(&out.stderr)
            );
            return;
        }
        let root = std::env::temp_dir().join(format!("supdb-bench-sink-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut v0 = crate::v0::V0::create(&root, "supdb-v0held", false).unwrap();
        let lens = [SINK_FIXED + 1, 1024, 5000, 300, 200_000];
        let value = |len: usize| vec![len as u8; len];
        for len in lens {
            v0.write_batch(&[(&len.to_be_bytes()[..], &value(len)[..])])
                .unwrap();
        }
        v0.sync().unwrap();
        let ours = move |place: usize| {
            for len in lens {
                consume(&value(len));
                assert!(sink_holds(&value(len)));
                let at = SINK.with(|s| s.borrow().holds().as_ptr() as usize);
                assert_eq!(at % 4096, place, "{len} bytes");
            }
        };
        for place in [0, 16, 1024, 3376, 4080] {
            crate::sink::start_at(place);
            ours(place);
            for before in [16, 1000, 5008] {
                std::thread::spawn(move || {
                    let _first = std::hint::black_box(vec![0u8; before]);
                    ours(place);
                })
                .join()
                .unwrap();
            }
            crate::v0::place_sink().unwrap();
            for len in lens {
                assert_eq!(v0.get(&len.to_be_bytes()).unwrap(), len);
                assert!(crate::v0::sink_holds(&value(len)).unwrap());
                assert_eq!(crate::v0::sink_at().unwrap() % 4096, place, "{len} bytes");
            }
        }
        drop(v0);
        let _ = std::fs::remove_dir_all(&root);
        println!("\nevery place");
    }

    /// `supdb-held` is `supdb-ingest` with its log held in the process
    /// (`SyncPolicy::Explicit`) and nothing else moved, and the row it sits
    /// in is FASTER's. A batch it takes is read back and is in no file;
    /// its `sync`, a drain as its sibling's is, leaves every commit in a
    /// segment with the frames it covered dropped and never written, so
    /// the log's files hold their headers alone. The arms that pin the
    /// log's cap pin that and are the same arm otherwise.
    #[test]
    fn the_held_arm_writes_no_commit_and_sits_in_fasters_row() {
        let root = std::env::temp_dir().join(format!("supdb-bench-held-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let frames = |d: &Path| -> u64 {
            std::fs::read_dir(d)
                .unwrap()
                .map(|e| e.unwrap())
                .filter(|e| e.file_name().to_string_lossy().starts_with("wal-"))
                .map(|e| {
                    // The log's header: its own eight bytes, and page 0's
                    // sixteen behind them where its kind says it is laid in
                    // pages.
                    let b = std::fs::read(e.path()).unwrap();
                    let head = if b.get(7).is_some_and(|k| k & 0x10 != 0) {
                        24
                    } else {
                        8
                    };
                    (b.len() as u64).saturating_sub(head)
                })
                .sum()
        };
        let count = |e: &Supdb, name: &str| -> f64 {
            let c = e.counters();
            c.iter().find(|(n, _)| *n == name).unwrap().1
        };
        let keys: Vec<Vec<u8>> = (0..2_000u64)
            .rev()
            .map(|i| format!("{i:016}").into_bytes())
            .collect();
        let value = vec![7u8; crate::run::VALUE_SIZE];
        let pairs: Vec<(&[u8], &[u8])> = keys
            .iter()
            .map(|k| (k.as_slice(), value.as_slice()))
            .collect();

        let mut base = Supdb::create_ingest(&root.join("ingest")).unwrap();
        let b = base.db.as_ref().unwrap().options().clone();
        assert!(matches!(b.sync, supdb::SyncPolicy::EveryN(u32::MAX)));
        assert_eq!(guarantee("supdb-ingest"), Some(Guarantee::Buffered));
        base.update_batch(&pairs).unwrap();
        assert!(
            frames(&root.join("ingest")) > 0,
            "the buffered arm's batch is on its log: the control"
        );
        assert_eq!(count(&base, "wal_held"), 0.0);

        for (arm, cap) in [
            ("supdb-held", None),
            ("supdb-held1m", Some(1usize << 20)),
            ("supdb-held8m", Some(8 << 20)),
        ] {
            assert_eq!(guarantee(arm), Some(Guarantee::Memory), "{arm}");
            let dir = root.join(arm);
            let mut z = Supdb::create_held(&dir, cap).unwrap();
            assert_eq!(z.name(), arm);
            assert_eq!(
                open(arm, &root.join(format!("{arm}-by-name")), 1)
                    .unwrap()
                    .name(),
                arm
            );
            assert_eq!(z.features(), base.features(), "{arm}");
            let o = z.db.as_ref().unwrap().options().clone();
            assert!(matches!(o.sync, supdb::SyncPolicy::Explicit), "{arm}");
            assert_eq!(o.wal_hold_bytes, cap.unwrap_or(b.wal_hold_bytes), "{arm}");
            // The sibling's shape otherwise, on the options a commit's and
            // a drain's paths turn on.
            assert_eq!(
                (
                    o.seal_bytes,
                    o.flush_schedules,
                    o.adaptive_shape,
                    o.scan_block_cache
                ),
                (
                    b.seal_bytes,
                    b.flush_schedules,
                    b.adaptive_shape,
                    b.scan_block_cache
                ),
                "{arm}"
            );
            z.update_batch(&pairs).unwrap();
            assert_eq!(frames(&dir), 0, "{arm}: a commit reached the log's file");
            assert!(count(&z, "wal_held") > 200_000.0, "{arm}: nothing is held");
            for k in &keys {
                assert_eq!(
                    z.get(k).unwrap(),
                    value.len(),
                    "{arm}: a held batch is read"
                );
            }
            z.sync().unwrap();
            // The counts are as the writer last looked; its next commit
            // is the look.
            z.update_batch(&pairs[..1]).unwrap();
            assert!(
                count(&z, "wal_dropped") > 200_000.0,
                "{arm}: the drain covered nothing"
            );
            assert_eq!(count(&z, "wal_spilled"), 0.0, "{arm}");
            assert_eq!(frames(&dir), 0, "{arm}: the drain wrote the log it covered");
            for k in &keys {
                assert_eq!(z.get(k).unwrap(), value.len(), "{arm}: after its sync");
            }
        }
        // The bounded roster's held arm: `supdb`'s flush, partitioning what
        // it sealed, under the held log -- `supdb-held` and that one field.
        let z = open("supdb-heldpart", &root.join("heldpart"), 1).unwrap();
        assert_eq!(z.name(), "supdb-heldpart");
        assert_eq!(guarantee("supdb-heldpart"), Some(Guarantee::Memory));
        assert_eq!(z.features(), base.features());
        let full = Supdb::create(&root.join("full")).unwrap();
        let (p, f, h) = (
            Supdb::create_held_part(&root.join("heldpart-again")).unwrap(),
            full.db.as_ref().unwrap().options().clone(),
            Supdb::create_held(&root.join("held-part-sibling"), None).unwrap(),
        );
        let po = p.db.as_ref().unwrap().options().clone();
        let ho = h.db.as_ref().unwrap().options().clone();
        assert!(matches!(po.sync, supdb::SyncPolicy::Explicit));
        assert!(po.partition_on_flush && f.partition_on_flush && !ho.partition_on_flush);
        assert_eq!(
            (po.wal_hold_bytes, po.seal_bytes),
            (ho.wal_hold_bytes, ho.seal_bytes)
        );
        #[cfg(faster)]
        {
            assert!(OOC_ARMS.contains(&"supdb-heldpartinplace") && OOC_ARMS.contains(&"faster"));
            assert!(!OOC_ARMS.contains(&"supdb-heldpart"));
            let pair = |own: &str| [own.to_string(), "faster".to_string()];
            let at = root.join("matched");
            assert_eq!(check_matched(&pair("supdb-heldpartinplace"), &at), Ok(()));
            // An arm that commits a batch whole promises more than FASTER.
            let whole = check_matched(&pair("supdb-heldpart"), &at).unwrap_err();
            assert!(whole.ends_with("differ on transactions"), "{whole}");
        }
        let held = Supdb::create_held(&root.join("held-again"), None).unwrap();
        let o = held.db.as_ref().unwrap().options().clone();
        // The held log with no frames: the one option, under the same
        // policy, and a commit holds nothing.
        let mut n = open("supdb-heldnoframes", &root.join("heldnoframes"), 1).unwrap();
        assert_eq!(n.name(), "supdb-heldnoframes");
        assert_eq!(guarantee("supdb-heldnoframes"), Some(Guarantee::Memory));
        assert_eq!(n.features(), base.features());
        n.update_batch(&pairs).unwrap();
        let held = n
            .counters()
            .into_iter()
            .find(|(k, _)| *k == "wal_held")
            .map(|x| x.1);
        assert_eq!(held, Some(0.0), "a commit with no frames held some");
        let np = Supdb::with_policy(
            &root.join("heldnoframes-policy"),
            Policy {
                partition: false,
                durable: false,
                held: true,
                noframes: true,
                ..Policy::default()
            },
        )
        .unwrap();
        let no = np.db.as_ref().unwrap().options().clone();
        assert_eq!(o.sync, supdb::SyncPolicy::Explicit);
        assert_eq!(no.sync, supdb::SyncPolicy::Unlogged);
        assert_eq!(no.atomicity, supdb::Atomicity::Batch);
        assert_eq!(no.wal_hold_bytes, o.wal_hold_bytes);
        drop((n, np));
        // The arms beside the held log with no frames, each that arm but for
        // its one option: by name, its guarantee, and the options it opened
        // with set against that arm's.
        let nof = Supdb::with_policy(
            &root.join("heldnoframes-base"),
            Policy {
                partition: false,
                durable: false,
                held: true,
                noframes: true,
                ..Policy::default()
            },
        )
        .unwrap();
        let fo = nof.db.as_ref().unwrap().options().clone();
        assert!(fo.scan_block_cache && fo.upkeep_alert && fo.index_populated);
        for (arm, differs) in [
            (
                "supdb-heldnfnocache",
                (|a: &supdb::Options| !a.scan_block_cache) as fn(&supdb::Options) -> bool,
            ),
            ("supdb-heldnoalert", |a| !a.upkeep_alert),
            ("supdb-heldinline", |a| a.upkeep == supdb::Upkeep::Inline),
            ("supdb-heldindexzeropage", |a| !a.index_populated),
        ] {
            let e = open(arm, &root.join(arm), 1).unwrap();
            assert_eq!(e.name(), arm);
            assert_eq!(guarantee(arm), Some(Guarantee::Memory), "{arm}");
            assert_eq!(e.features(), base.features(), "{arm}");
            drop(e);
            let a = match arm {
                "supdb-heldnfnocache" => Policy {
                    block_cache: false,
                    ..Policy::default()
                },
                "supdb-heldnoalert" => Policy {
                    noalert: true,
                    ..Policy::default()
                },
                "supdb-heldindexzeropage" => Policy {
                    indexzeropage: true,
                    ..Policy::default()
                },
                _ => Policy {
                    upkeep: Some(supdb::Upkeep::Inline),
                    ..Policy::default()
                },
            };
            let a = Supdb::with_policy(
                &root.join(format!("{arm}-policy")),
                Policy {
                    partition: false,
                    durable: false,
                    held: true,
                    noframes: true,
                    ..a
                },
            )
            .unwrap();
            assert_eq!(a.name(), arm);
            let ao = a.db.as_ref().unwrap().options().clone();
            assert!(differs(&ao) && !differs(&fo), "{arm}: its option");
            assert_eq!(ao.sync, supdb::SyncPolicy::Unlogged, "{arm}");
        }
        // And the default arm's: the index left to its zero-page faults.
        let e = open("supdb-indexzeropage", &root.join("indexzeropage"), 1).unwrap();
        assert_eq!(e.name(), "supdb-indexzeropage");
        assert_eq!(guarantee("supdb-indexzeropage"), guarantee("supdb"));
        drop(e);
        let e = open("supdb", &root.join("supdb"), 1).unwrap();
        drop((e, nof));
        drop(base);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The arms that stand with FASTER promise what it does: a write is seen as
    /// it is made and by itself, by the writer and by a reader on a thread, with
    /// no commit between, so half a batch is seen and `Features` says no batch
    /// is whole. An update lies over the value it replaces; three threads that
    /// write do so through handles, into one shared table.
    #[test]
    fn the_arms_beside_faster_show_each_write_as_it_is_made() {
        let root = std::env::temp_dir().join(format!("supdb-bench-inplace-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        // The value the last `get` of this thread copied out.
        let holds = |v: &[u8; 100]| {
            // SAFETY: the buffer is this thread's, and no read of it runs.
            SINK_BUF.with(|s| unsafe { &*s.get() }[..100] == v[..])
        };
        for (arm, partitions) in [
            ("supdb-heldinplace", false),
            ("supdb-heldpartinplace", true),
        ] {
            let mut e = Supdb::with_policy(
                &root.join(arm),
                Policy {
                    partition: partitions,
                    durable: false,
                    held: true,
                    noframes: true,
                    inplace: true,
                    ..Policy::default()
                },
            )
            .unwrap();
            assert_eq!(e.name(), arm);
            assert_eq!(open(arm, &root.join("named"), 1).unwrap().name(), arm);
            assert_eq!(guarantee(arm), guarantee("faster"), "{arm}");
            let f = e.features();
            assert!(!f.transactions && !f.durable_commit, "{arm}: {f:?}");
            let o = e.db.as_ref().unwrap().options().clone();
            assert_eq!(o.partition_on_flush, partitions, "{arm}");
            assert_eq!(o.sync, supdb::SyncPolicy::Unlogged, "{arm}");
            assert_eq!(o.atomicity, supdb::Atomicity::Write, "{arm}");
            assert!(
                o.shared_table_bytes > 0 && o.shared_index_slots > 0,
                "{arm}: its table sized as the big shared arm's"
            );
            let (was, now) = ([7u8; 100], [9u8; 100]);
            let keys: Vec<Vec<u8>> = (0..300).map(|i| format!("{i:016}").into_bytes()).collect();
            let all = |v| keys.iter().map(|k| (k.as_slice(), v)).collect::<Vec<_>>();
            e.write_batch(&all(&was[..])).unwrap();
            // Twice: the first may be laid down before the shared table is
            // there, by the commit after it.
            e.update_batch(&all(&was[..])).unwrap();
            e.update_batch(&all(&was[..])).unwrap();
            let over = |e: &Supdb| e.db.as_ref().unwrap().puts_in_place();
            let before = over(&e);
            e.update_batch(&all(&now[..])).unwrap();
            assert_eq!(over(&e), before + 300, "{arm}: over what they replace");
            let open_reader = e.thread_reader().unwrap();
            // One write of a batch, with no commit after it.
            let db = e.db.as_mut().unwrap();
            db.put(&keys[0], &was);
            std::thread::scope(|s| {
                s.spawn(|| {
                    let mut r = open_reader().unwrap();
                    assert_eq!(r.get(&keys[0]).unwrap(), 100);
                    assert!(holds(&was), "{arm}: a write not committed is not seen");
                    assert_eq!(r.get(&keys[1]).unwrap(), 100);
                    assert!(holds(&now), "{arm}");
                });
            });
            e.update_batch(&[]).unwrap();
            let writers = e.thread_writers(3).unwrap();
            std::thread::scope(|s| {
                for (t, open) in writers.into_iter().enumerate() {
                    let keys = &keys;
                    s.spawn(move || {
                        let mut w = open().unwrap();
                        for k in keys.iter().skip(t).step_by(3) {
                            w.update_batch(&[(k.as_slice(), &[1u8; 100][..])]).unwrap();
                        }
                    });
                }
            });
            assert!(
                e.db.as_ref().unwrap().share_counts()[0] > 0,
                "{arm}: no table shared"
            );
            for k in &keys {
                assert_eq!(e.get(k).unwrap(), 100);
                assert!(holds(&[1u8; 100]), "{arm}");
            }
            drop(e);
            let _ = std::fs::remove_dir_all(&root);
        }
    }

    /// The shared arm is `supdb-heldnfinline` with the live table shared
    /// by every handle's writes, and ordered ingest off, which the sharing
    /// needs: named, in FASTER's row, and opened with those two options
    /// set against that arm's and the held log's shape the same.
    #[test]
    fn the_shared_arm_is_the_inline_held_arm_with_its_table_shared() {
        let root =
            std::env::temp_dir().join(format!("supdb-bench-sharedarm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let e = open("supdb-heldshared", &root.join("shared"), 1).unwrap();
        assert_eq!(e.name(), "supdb-heldshared");
        assert_eq!(guarantee("supdb-heldshared"), Some(Guarantee::Memory));
        let base = open("supdb-heldnfinline", &root.join("inline"), 1).unwrap();
        let by_itself = Features {
            transactions: false,
            ..base.features()
        };
        assert_eq!(e.features(), by_itself);
        drop((e, base));
        let made = |name: &str, shared: bool| {
            Supdb::with_policy(
                &root.join(name),
                Policy {
                    partition: false,
                    durable: false,
                    held: true,
                    noframes: true,
                    block_cache: false,
                    upkeep: Some(supdb::Upkeep::Inline),
                    shared,
                    ..Policy::default()
                },
            )
            .unwrap()
        };
        let (s, b) = (made("shared-policy", true), made("inline-policy", false));
        assert_eq!(
            (s.name(), b.name()),
            ("supdb-heldshared", "supdb-heldnfinline")
        );
        let (so, bo) = (
            s.db.as_ref().unwrap().options().clone(),
            b.db.as_ref().unwrap().options().clone(),
        );
        assert!(so.shared_writers && !bo.shared_writers);
        assert!(!so.direct_ingest && bo.direct_ingest);
        assert_eq!(so.atomicity, supdb::Atomicity::Write);
        assert_eq!(bo.atomicity, supdb::Atomicity::Batch);
        for o in [&so, &bo] {
            assert_eq!(o.sync, supdb::SyncPolicy::Unlogged);
            assert!(!o.scan_block_cache);
            assert_eq!(o.upkeep, supdb::Upkeep::Inline);
        }
        assert!(so.shared_table_bytes == 0);
        drop((s, b));
        // And its siblings, each the arm, or the big arm, but for one
        // option.
        let shape = |big, capindex| SharedShape {
            big,
            capindex,
            asym: false,
            nomarks: false,
        };
        for (arm, s) in [
            ("supdb-heldsharedbig", shape(true, false)),
            ("supdb-heldsharedbigcapindex", shape(true, true)),
            (
                "supdb-heldsharedbigasym",
                SharedShape {
                    asym: true,
                    ..shape(true, false)
                },
            ),
            (
                "supdb-heldsharedbignomarks",
                SharedShape {
                    nomarks: true,
                    ..shape(true, false)
                },
            ),
        ] {
            let e = open(arm, &root.join(arm), 1).unwrap();
            assert_eq!(e.name(), arm);
            assert_eq!(guarantee(arm), Some(Guarantee::Memory), "{arm}");
            drop(e);
            let a = Supdb::create_held_shared(&root.join(format!("{arm}-policy")), s).unwrap();
            assert_eq!(a.name(), arm);
            let ao = a.db.as_ref().unwrap().options().clone();
            assert!(ao.shared_writers && !ao.direct_ingest, "{arm}");
            assert_eq!(ao.shared_table_bytes > 0, s.big, "{arm}");
            assert_eq!(ao.shared_index_slots > 0, s.big && !s.capindex, "{arm}");
            assert_eq!(ao.asym_pins, s.asym, "{arm}");
            assert_eq!(ao.shared_marks, !s.nomarks, "{arm}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A one-writer arm's read-modify-write is a read through the thread's
    /// handle and a put the thread makes later, a hundred at a time in one
    /// hold of the writer (`SupdbWriter::rmw`): a thread's second one of a
    /// key is made over its first, which its own reads see before it is
    /// made, and where another thread's write of the key -- a batch, or
    /// another thread's read-modify-writes -- lands between the read and
    /// the put, the hold that wrote it has recorded the key (`WriteRing`),
    /// and the put is made over the writer's read, one refusal counted. A
    /// put made as it is over the other's write, a hold that recorded no
    /// keys, or a read of either kind that missed the thread's own put,
    /// each leaves another count or another value.
    #[test]
    fn a_one_writer_rmw_lands_over_a_write_that_came_between() {
        let root =
            std::env::temp_dir().join(format!("supdb-bench-rmwbetween-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let key = b"0000000000000007".as_slice();
        let (was, a1, a2, b) = (vec![1u8; 100], vec![2u8; 70], vec![3u8; 40], vec![4u8; 50]);
        // The durable arm, and the one that keeps no log.
        for arm in ["supdb", "supdb-heldnoframes"] {
            let mut e = open(arm, &root.join(arm), 1).unwrap();
            e.write_batch(&[(key, was.as_slice())]).unwrap();
            e.sync().unwrap();
            {
                let mut openers = e.thread_writers(2).unwrap();
                let mut wb = openers.pop().unwrap()().unwrap();
                let mut wa = openers.pop().unwrap()().unwrap();
                assert_eq!(wa.rmw(key, &a1).unwrap().unwrap(), 100, "{arm}: as loaded");
                // The thread's second read-modify-write reads its first.
                assert_eq!(wa.get(key).unwrap(), 70, "{arm}: its own put");
                assert_eq!(
                    wa.rmw(key, &a2).unwrap().unwrap(),
                    70,
                    "{arm}: over its own put"
                );
                // Another writer's write of the key, committed before the
                // thread's puts are made.
                wb.update_batch(&[(key, b.as_slice())]).unwrap();
                wa.finish().unwrap();
                let refused = wa
                    .counters()
                    .iter()
                    .find(|(name, _)| *name == "refused")
                    .map(|&(_, n)| n);
                assert_eq!(
                    refused,
                    Some(1),
                    "{arm}: the first put refused and made again, the second made over it"
                );
                // And the write between them the other thread's
                // read-modify-write, its hold made first.
                assert_eq!(
                    wa.rmw(key, &was).unwrap().unwrap(),
                    40,
                    "{arm}: its last put"
                );
                assert_eq!(
                    wb.rmw(key, &b).unwrap().unwrap(),
                    40,
                    "{arm}: the other's read"
                );
                wb.finish().unwrap();
                wa.finish().unwrap();
                let refused = wa
                    .counters()
                    .iter()
                    .find(|(name, _)| *name == "refused")
                    .map(|&(_, n)| n);
                assert_eq!(refused, Some(2), "{arm}: the other's hold recorded its key");
            }
            assert_eq!(
                e.get(key).unwrap(),
                100,
                "{arm}: the thread's last put stands"
            );
            drop(e);
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The handles a threaded mix gives its threads write the store the
    /// arm opened, and read what they wrote: three threads at once, each
    /// over keys of its own, read every key at the length the load gave it,
    /// replace it in batches with a value of another length, and read it
    /// back at the new one through the same handle. The arm's own read
    /// path then finds every key at the new length. A writer over another
    /// store, or one whose commits the readers do not see, would post a
    /// rate like any other.
    #[test]
    fn thread_writers_write_the_store_the_arm_reads() {
        let root =
            std::env::temp_dir().join(format!("supdb-bench-threadwriters-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let keys: Vec<Vec<u8>> = (0..3000u64)
            .map(|i| format!("{i:016}").into_bytes())
            .collect();
        let (was, now) = (vec![7u8; 100], vec![9u8; 60]);
        for arm in [
            "supdb-ingest",
            "supdb-heldshared",
            // The table shared on demand: a thread's claim to write has the
            // commit behind it install a shared one.
            "supdb-heldinplace",
            // And the same store with its table the one writer's.
            "supdb-heldnoframes",
            "lmdb-nosync-writemap",
            "rocksdb-tuned-nosync",
        ] {
            let mut e = open(arm, &root.join(arm), 1).unwrap();
            let pairs: Vec<(&[u8], &[u8])> = keys
                .iter()
                .map(|k| (k.as_slice(), was.as_slice()))
                .collect();
            e.write_batch(&pairs).unwrap();
            e.sync().unwrap();
            let openers = e.thread_writers(3).unwrap();
            let barrier = std::sync::Barrier::new(3);
            std::thread::scope(|s| {
                for (i, open) in openers.into_iter().enumerate() {
                    let (keys, was, now, barrier) = (&keys, &was, &now, &barrier);
                    s.spawn(move || {
                        let mut w = open().unwrap();
                        let mine: Vec<&Vec<u8>> = keys.iter().skip(i).step_by(3).collect();
                        barrier.wait();
                        for batch in mine.chunks(100) {
                            for k in batch {
                                assert_eq!(w.get(k).unwrap(), 100, "{arm}: as loaded");
                            }
                            let pairs: Vec<(&[u8], &[u8])> = batch
                                .iter()
                                .map(|k| (k.as_slice(), now.as_slice()))
                                .collect();
                            w.update_batch(&pairs).unwrap();
                            for k in batch {
                                assert_eq!(w.get(k).unwrap(), 60, "{arm}: its own commit");
                            }
                            // An arm's own read-modify-write, where it has
                            // one, reads what the batch left and puts the
                            // loaded length back, which the batch after
                            // reads as loaded.
                            for k in batch {
                                if let Some(read) = w.rmw(k, was) {
                                    assert_eq!(read.unwrap(), 60, "{arm}: its rmw's read");
                                    assert_eq!(w.get(k).unwrap(), 100, "{arm}: its rmw's put");
                                    w.update_batch(&[(k.as_slice(), now.as_slice())]).unwrap();
                                }
                            }
                        }
                    });
                }
            });
            for k in &keys {
                assert_eq!(e.get(k).unwrap(), 60, "{arm}: through the arm");
            }
            assert_eq!(
                e.range(&keys[0], keys.len()).unwrap(),
                60 * keys.len(),
                "{arm}"
            );
            drop(e);
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The readahead arm is the durable LMDB arm with one flag more, and
    /// nothing else: named, durable, in the bounded roster, and opened
    /// with exactly `NO_READ_AHEAD` over the flags `lmdb` is opened with.
    /// Copied from the matching test's shape: a difference that is not
    /// the one the arm is for is a second arm nobody declared.
    #[cfg(feature = "lmdb")]
    #[test]
    fn the_readahead_arm_differs_from_lmdb_in_one_flag() {
        assert_eq!(guarantee("lmdb-nordahead"), Some(Guarantee::Durable));
        assert!(OOC_ARMS.contains(&"lmdb-nordahead"));
        assert!(
            !OOC_ARMS.contains(&"lmdb"),
            "the bounded roster runs LMDB once, as its docs configure it past memory"
        );
        let root =
            std::env::temp_dir().join(format!("supdb-bench-nordahead-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let plain = Lmdb::create(&root.join("lmdb"), 1).unwrap();
        let off = Lmdb::create_nordahead(&root.join("lmdb-nordahead"), 1).unwrap();
        assert_eq!(plain.name(), "lmdb");
        assert_eq!(off.name(), "lmdb-nordahead");
        assert_eq!(plain.features(), off.features());
        assert!(plain.features().durable_commit);
        assert_eq!(
            off.env_flags() ^ plain.env_flags(),
            heed::EnvFlags::NO_READ_AHEAD
        );
        assert!(!plain.env_flags().contains(heed::EnvFlags::NO_READ_AHEAD));
        drop(plain);
        drop(off);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// LMDB's ordered load takes `MDB_APPEND` for every key above the
    /// tree's greatest, and a key that is not is put as any other rather
    /// than refused: the count is the records appended, the reads are the
    /// records written, and the verb is off again once the load says so.
    #[cfg(feature = "lmdb")]
    #[test]
    fn lmdb_appends_an_ordered_load_and_puts_what_is_not_above_it() {
        let root = std::env::temp_dir().join(format!("supdb-bench-append-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut e = Lmdb::create(&root.join("lmdb"), 1).unwrap();
        let key = |i: u64| format!("{i:016}").into_bytes();
        let val = [7u8; 100];
        // A store that holds a key first: LMDB compares each appended key
        // with it.
        e.write_batch(&[(&key(5000), &val)]).unwrap();
        assert_eq!(e.appended(), Some(0), "no append outside an ordered load");
        e.ordered_load(true).unwrap();
        // 5000 is the tree's greatest: 0..5000 are below it and are put,
        // 5001.. are above it and appended, and 5000 again is put.
        let keys: Vec<Vec<u8>> = (0..10_000u64).map(key).collect();
        for chunk in keys.chunks(1000) {
            let items: Vec<(&[u8], &[u8])> =
                chunk.iter().map(|k| (k.as_slice(), &val[..])).collect();
            e.write_batch(&items).unwrap();
        }
        assert_eq!(e.appended(), Some(4999));
        // A key below the greatest inside the load is put, not refused.
        e.write_batch(&[(&key(3), &val), (&key(20_000), &val)])
            .unwrap();
        assert_eq!(e.appended(), Some(5000));
        e.ordered_load(false).unwrap();
        e.write_batch(&[(&key(30_000), &val)]).unwrap();
        assert_eq!(e.appended(), Some(5000), "the verb ends with the load");
        for i in (0..10_000u64).chain([20_000, 30_000]) {
            assert_eq!(e.get(&key(i)).unwrap(), 100, "key {i}");
        }
        assert_eq!(e.range(&key(0), 20_000).unwrap(), 10_002 * 100);
        drop(e);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// LMDB's thread reader reads the version its transaction began at
    /// until it is asked for the last commit, and then reads that.
    #[cfg(feature = "lmdb")]
    #[test]
    fn lmdbs_thread_reader_sees_a_later_commit_once_freshened() {
        let root = std::env::temp_dir().join(format!("supdb-bench-fresh-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut e = Lmdb::create(&root.join("lmdb"), 1).unwrap();
        let val = [3u8; 100];
        e.write_batch(&[(b"a", &val)]).unwrap();
        let mut r = (e.thread_reader().unwrap())().unwrap();
        e.write_batch(&[(b"b", &val)]).unwrap();
        assert_eq!(r.get(b"a").unwrap(), 100);
        assert_eq!(r.get(b"b").unwrap(), 0, "the held version predates b");
        r.fresh().unwrap();
        assert_eq!(r.get(b"b").unwrap(), 100);
        drop(r);
        drop(e);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// FASTER's arm takes the suite's records alone; every other arm takes
    /// any.
    #[test]
    fn only_fasters_arm_takes_one_record_alone() {
        assert!(takes_record("faster", 16, 100));
        assert!(!takes_record("faster", 20, 100));
        assert!(!takes_record("faster", 16, 1024));
        for arm in ["supdb", "lmdb", "rocksdb-tuned", "supdb-heldnoframes"] {
            assert!(takes_record(arm, 20, 1024), "{arm}");
        }
    }

    /// RocksDB's write buffers follow the store and its block cache the
    /// bound: a buffer a thirty-second of the records, between four
    /// commits and 128 MiB; thirty-two of them while their total stays within
    /// the base's four of 128 MiB, fewer as the buffer rises and four at
    /// its cap; under a bound, the buffers together a third of it; and the
    /// block cache a third of the bound, or of the machine's memory.
    #[cfg(feature = "rocksdb")]
    #[test]
    fn rocksdb_is_sized_from_the_store_and_the_bound() {
        let batch = 116_000;
        assert_eq!(rocks_write_side(0, 0, batch), None);
        // The quick rungs: four commits a buffer at ten and thirty
        // thousand keys and at a hundred thousand, a thirty-second of the
        // store at three hundred thousand; thirty-two buffers.
        assert_eq!(rocks_write_side(1_160_000, 0, batch), Some((464_000, 32)));
        assert_eq!(rocks_write_side(11_600_000, 0, batch), Some((464_000, 32)));
        assert_eq!(
            rocks_write_side(34_800_000, 0, batch),
            Some((1_087_500, 32))
        );
        // A commit of no size said: 64 KiB the least.
        assert_eq!(rocks_write_side(1 << 20, 0, 0), Some((64 << 10, 32)));
        // The count falls as the buffer rises, the total within four of
        // 128 MiB, and four at the cap.
        assert_eq!(rocks_write_side(1 << 30, 0, batch), Some((32 << 20, 16)));
        assert_eq!(rocks_write_side(2 << 30, 0, batch), Some((64 << 20, 8)));
        assert_eq!(rocks_write_side(32 << 30, 0, batch), Some((128 << 20, 4)));
        for bytes in [1u64 << 20, 1 << 28, 1 << 30, 3 << 30, 1 << 40] {
            let (wb, n) = rocks_write_side(bytes, 0, batch).unwrap();
            assert!(wb * n <= 4 * (128 << 20), "{bytes}: {wb} x {n}");
            // Under a bound the buffers hold a third of it at most.
            for bound in [256u64 << 20, 1 << 30, 3 << 30] {
                let (bwb, bn) = rocks_write_side(bytes, bound, batch).unwrap();
                assert_eq!(bn, n);
                assert!(
                    bwb * bn <= bound / 3 || bwb == 64 << 10,
                    "{bytes} under {bound}"
                );
            }
        }
        assert_eq!(
            rocks_write_side(32 << 30, 3 << 30, batch),
            Some((128 << 20, 4))
        );
        assert_eq!(
            rocks_write_side(32 << 30, 384 << 20, batch),
            Some((32 << 20, 4))
        );
        let third = crate::env::memory_bytes().unwrap() / 3;
        assert_eq!(rocks_block_cache(0), Ok(third));
        assert_eq!(rocks_block_cache(3 << 30), Ok(1 << 30));
        // The lock-free cache in core and the LRU one under a bound.
        for (bound, hyper) in [(None, true), (Some(3u64 << 30), false)] {
            let s = Sizing {
                bound,
                ..Sizing::map(1)
            };
            assert_eq!(
                rocks_settings(&s, true, None).unwrap().hyper,
                hyper,
                "{bound:?}"
            );
        }
        // A store opened under a bound has the bound's third, as RocksDB
        // reads its own cache's capacity; in core, the machine's.
        let root = std::env::temp_dir().join(format!("supdb-bench-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (bound, cache) in [(Some(3u64 << 30), 1u64 << 30), (None, third)] {
            let sizing = Sizing {
                keys: 10_000,
                value: 100,
                bound,
                ..Sizing::map(1)
            };
            let dir = root.join(format!("{bound:?}"));
            let r = sized(&sizing, || Rocks::create_tuned(&dir)).unwrap();
            assert_eq!(r.block_cache_bytes(), Some(cache), "{bound:?}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A load's background work still running is read off the engine as
    /// it stands: a supdb store whose merge is held at its start reads one
    /// merge in flight, and none once it is let go and settled; a
    /// RocksDB store reads its running work and pending bytes by name.
    #[cfg(feature = "rocksdb")]
    #[test]
    fn the_background_a_load_leaves_is_read_as_it_stands() {
        let root =
            std::env::temp_dir().join(format!("supdb-bench-background-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut e = Supdb::create(&root.join("supdb")).unwrap();
        let named = |e: &Supdb, n: &str| {
            e.background()
                .into_iter()
                .find(|(k, _)| *k == n)
                .map(|(_, v)| v)
        };
        assert_eq!(named(&e, "merge_in_flight"), Some(0));
        e.db.as_ref().unwrap().hold_merge_start(true);
        let val = [5u8; 100];
        let mut seals = 0;
        while e.db.as_ref().unwrap().stats().merges_in_flight == 0 {
            assert!(seals < 64, "no merge started after {seals} seals");
            let keys: Vec<Vec<u8>> = (0..200u64)
                .map(|i| format!("{:016}", i * 64 + seals).into_bytes())
                .collect();
            let items: Vec<(&[u8], &[u8])> =
                keys.iter().map(|k| (k.as_slice(), &val[..])).collect();
            e.write_batch(&items).unwrap();
            e.db.as_mut().unwrap().seal().unwrap();
            seals += 1;
        }
        // The seals landed, the merge alone in flight.
        let t = std::time::Instant::now();
        while e.db.as_ref().unwrap().in_flight().0 {
            assert!(t.elapsed().as_secs() < 30, "a seal still in flight");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(named(&e, "seal_in_flight"), Some(0), "the seals landed");
        assert_eq!(
            named(&e, "merge_in_flight"),
            Some(1),
            "a merge held in flight"
        );
        e.db.as_ref().unwrap().hold_merge_start(false);
        e.db.as_mut().unwrap().settle().unwrap();
        assert_eq!(named(&e, "merge_in_flight"), Some(0), "settled");
        // Its rewrites: every seal joined and the merge landed.
        let w = e.db.as_ref().unwrap().seal_waits();
        assert!(w.merges >= 1, "the merge landed: {}", w.merges);
        assert_eq!(e.rewrites(), Some(w.joins + w.merges));
        assert!(w.joins >= seals, "{} joins of {seals} seals", w.joins);
        assert_eq!(named(&e, "seal_in_flight"), Some(0));
        drop(e);
        let r = Rocks::create_tuned(&root.join("rocks")).unwrap();
        assert_eq!(
            r.stall_counts(),
            ROCKS_STALLS.map(|(_, ours)| (ours, 0)).to_vec(),
            "a fresh store held nothing back"
        );
        // RocksDB's count of its own jobs, read from its stats: none on a
        // fresh store, one a flush.
        assert_eq!(r.rewrites(), Some(0));
        for round in 0..3u64 {
            let key = format!("{round:016}").into_bytes();
            r.db.put(&key, [1u8; 100]).unwrap();
            r.db.flush().unwrap();
        }
        assert_eq!(r.rewrites(), Some(3), "three flushes");
        let names: Vec<&str> = r.background().into_iter().map(|(k, _)| k).collect();
        assert_eq!(
            names,
            [
                "running_compactions",
                "running_flushes",
                "pending_compaction_bytes"
            ]
        );
        drop(r);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A `Supdb` on the default's options but for what `change` makes of
    /// them, over an empty store.
    fn supdb_with(dir: &Path, change: impl FnOnce(&mut supdb::Options)) -> Supdb {
        let _ = std::fs::remove_dir_all(dir);
        let mut e = Supdb::create(dir).unwrap();
        let mut o = e.db.take().unwrap().options().clone();
        std::fs::remove_dir_all(dir).unwrap();
        change(&mut o);
        e.db = Some(supdb::Db::create(dir, o).unwrap());
        e
    }

    /// The stall mark is the writer's waits, each counted once: a wait on a
    /// seal that the frozen tables' bytes made, which the engine books under
    /// both names, and a commit's hold for the upkeep thread.
    #[test]
    fn the_stall_mark_is_each_wait_of_the_writer_once() {
        let root = std::env::temp_dir().join(format!("supdb-bench-stall-{}", std::process::id()));
        let stall = |e: &Supdb| e.marks().iter().find(|m| m.0 == "stall_us").unwrap().1;
        let val = [7u8; 400];
        let write = |e: &mut Supdb, from: u64, n: u64| {
            let keys: Vec<Vec<u8>> = (from..from + n)
                .map(|i| format!("{:016}", i.wrapping_mul(7919) % 1_000_003).into_bytes())
                .collect();
            let items: Vec<(&[u8], &[u8])> = keys.iter().map(|k| (&k[..], &val[..])).collect();
            e.write_batch(&items).unwrap();
        };
        // One table frozen at a time, its seal held until the writer has
        // parked for its room, which only a handle's thread can see and end.
        let mut e = supdb_with(&root.join("frozen"), |o| {
            o.sync = supdb::SyncPolicy::EveryN(u32::MAX);
            o.seal_bytes = 1 << 20;
            o.seal_max_pct = 0;
            o.frozen_bytes = 1;
        });
        e.db.as_ref().unwrap().hold_seal_landing(true);
        let handle = e.db.as_ref().unwrap().reader().unwrap();
        let lifter = std::thread::spawn(move || {
            let parks = || handle.wake_counts().room.0;
            // Half a minute at most, so that a writer that never parks has an
            // end, and the test its own words for it.
            let parked = (0..30_000).any(|_| {
                std::thread::sleep(Duration::from_millis(1));
                parks() > 0
            });
            std::thread::sleep(Duration::from_millis(5));
            handle.lift_landing_holds_from_handle();
            parked
        });
        let waits = |e: &Supdb| e.db.as_ref().unwrap().seal_waits();
        for i in 0.. {
            assert!(i < 1_000, "no commit waited on the frozen bytes");
            write(&mut e, i * 100, 100);
            if waits(&e).frozen_byte_waits > 0 {
                break;
            }
        }
        assert!(
            lifter.join().unwrap(),
            "the hold ended with no writer parked"
        );
        let w = waits(&e);
        assert!(w.frozen_byte_wait_ns > 1_000_000, "{w:?}");
        assert_eq!(e.db.as_ref().unwrap().upkeep_counts()[5], 0, "none held");
        assert_eq!(stall(&e), w.join_wait_ns / 1_000);
        // Commits beside scans over a store with partitions, each of which
        // holds for the thread that files it, if only for as long as it takes
        // to find the thread done: a disk slower than the thread too brings
        // the holds to a microsecond, a commit at a time.
        let mut e = supdb_with(&root.join("held"), |_| {});
        write(&mut e, 0, 20_000);
        e.db.as_mut().unwrap().flush().unwrap();
        // The flush is answered before its landing, which makes the partitions.
        e.db.as_mut().unwrap().settle().unwrap();
        let held = |e: &Supdb| e.db.as_ref().unwrap().upkeep_counts()[5];
        for i in 1.. {
            assert!(i < 1_000, "a thousand holds took no microsecond");
            e.range(b"0", 1).unwrap();
            write(&mut e, 0, 1_000);
            let commits_held = e.db.as_ref().unwrap().upkeep_counts()[4];
            assert_eq!(commits_held, i, "a commit did not hold");
            if held(&e) > 0 {
                break;
            }
        }
        assert_eq!(stall(&e), waits(&e).join_wait_ns / 1_000 + held(&e));
        drop(e);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The end of a long run is after the form files the controller builds
    /// by itself: those it begins on once the store has settled are waited
    /// for, however long one takes, and the wait that finds it at rest is
    /// not in the seconds the settle took. On Linux alone, where the engine
    /// has a controller (`zpage_counts`, `auto_inert`).
    #[cfg(target_os = "linux")]
    #[test]
    fn a_run_ends_once_the_controller_has_built_what_it_wants() {
        let root = std::env::temp_dir().join(format!("supdb-bench-rest-{}", std::process::id()));
        // Loaded far within its budget, the store wants no form file.
        let inject = std::sync::Arc::new(supdb::ZInject::new());
        inject.set_budget(8 << 30);
        let mut e = supdb_with(&root, |o| {
            o.zpages_inject = Some(inject.clone());
            o.partition_bytes = Some(4 << 20);
        });
        let plan = crate::run::Plan::new(crate::Scale::Full, Vec::new(), 250_000, 1);
        let payload = crate::workload::Payload::new(plan.value_size, plan.compress, 0xE1);
        crate::long::load(&mut e, 250_000, &plan, &payload).unwrap();
        let counts = |e: &Supdb| e.db.as_ref().unwrap().zpage_counts();
        let at = counts(&e);
        assert!(at.build_starts == 0 && at.partitions > 2, "{at:?}");
        // Near its budget, its partitions' files are built ahead of any
        // need, the first of them held for longer than a store at rest is
        // looked at.
        e.db.as_ref().unwrap().hold_zpage_build(true);
        inject.set_budget(48 << 20);
        let lifted = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (h, lift) = (e.db.as_ref().unwrap().reader().unwrap(), lifted.clone());
        let lifter = std::thread::spawn(move || {
            std::thread::sleep(RESTS_AFTER + Duration::from_secs(1));
            lift.store(true, std::sync::atomic::Ordering::SeqCst);
            h.hold_zpage_build(false);
        });
        let mut end = crate::long::End::default();
        let t = Instant::now();
        crate::long::end(&mut e, &root, &|| None, &mut end).unwrap();
        let took = t.elapsed().as_secs_f64();
        assert!(
            lifted.load(std::sync::atomic::Ordering::SeqCst),
            "it ended over a build"
        );
        lifter.join().unwrap();
        let z = counts(&e);
        assert_eq!(z.build_starts, z.build_collected, "{z:?}");
        assert_eq!(z.prebuilt, z.partitions, "every partition's, ahead: {z:?}");
        assert!(
            end.settle_secs + RESTS_AFTER.as_secs_f64() <= took,
            "{end:?} {took}"
        );
        drop(e);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A store whose flushes are held to 2 MB a second, sized for ten
    /// thousand keys and given sixty thousand, fills its 64 KiB buffers
    /// faster than it flushes them and stalls its writer: the time it held
    /// writes back reads more than none, and so does a condition's count.
    #[cfg(feature = "rocksdb")]
    #[test]
    fn a_rocksdb_store_that_stalls_says_so_and_why() {
        let root = std::env::temp_dir().join(format!("supdb-bench-stalls-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let n = 60_000u64;
        let sizing = Sizing {
            keys: 10_000,
            value: 100,
            ..Sizing::map(1)
        };
        ROCKS_TEST_RATE.with(|r| r.set(Some(2 << 20)));
        let small =
            || Rocks::create_moved(&root.join("rocks"), Tuned::Buffered, Moved::SmallBuffers);
        let mut e = sized(&sizing, small).unwrap();
        ROCKS_TEST_RATE.with(|r| r.set(None));
        assert_eq!(e.write_stall_us(), Some(0));
        let val = [9u8; 100];
        let keys: Vec<Vec<u8>> = (0..n).map(|i| format!("{i:016}").into_bytes()).collect();
        for chunk in keys.chunks(1000) {
            let items: Vec<(&[u8], &[u8])> =
                chunk.iter().map(|k| (k.as_slice(), &val[..])).collect();
            e.write_batch(&items).unwrap();
        }
        let us = e.write_stall_us().unwrap();
        let held: u64 = e.stall_counts().iter().map(|(_, c)| c).sum();
        assert!(us > 0 && held > 0, "{us} µs held, {:?}", e.stall_counts());
        // Eight megabytes through buffers of 64 KiB: the flushes are the jobs
        // of the high priority, told from the merges of what they left.
        let marks = e.marks();
        let of = |name: &str| marks.iter().find(|m| m.0 == name).unwrap().1;
        assert!(of("flushes") > of("merges"), "{marks:?}");
        drop(e);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// RocksDB's stall counts by condition, read from its own line.
    #[cfg(feature = "rocksdb")]
    #[test]
    fn rocksdbs_stall_counts_are_read_by_condition() {
        let line =
            "Write Stall (count): cf-l0-file-count-limit-delays-with-ongoing-compaction: 2, \
                    cf-l0-file-count-limit-stops-with-ongoing-compaction: 0, \
                    l0-file-count-limit-delays: 3, l0-file-count-limit-stops: 1, \
                    memtable-limit-delays: 16, memtable-limit-stops: 0, \
                    pending-compaction-bytes-delays: 0, pending-compaction-bytes-stops: 0, \
                    total-delays: 19, total-stops: 1\n";
        assert_eq!(
            rocks_stall_counts(line),
            vec![
                ("memtable_delays", 16),
                ("memtable_stops", 0),
                ("l0_delays", 3),
                ("l0_stops", 1),
                ("pending_bytes_delays", 0),
                ("pending_bytes_stops", 0),
            ]
        );
    }

    /// The DB stats' stall line, as RocksDB prints it, read to the
    /// microsecond it carries, and anything else refused.
    #[cfg(feature = "rocksdb")]
    #[test]
    fn rocksdbs_stall_line_is_read_to_its_millisecond() {
        let at = |l: &str| {
            rocks_cumulative_stall_us(&format!(
                "** DB Stats **\n{l}\nInterval stall: 00:00:0.000 H:M:S, 0.0 percent\n"
            ))
        };
        assert_eq!(
            at("Cumulative stall: 00:00:0.000 H:M:S, 0.0 percent"),
            Some(0)
        );
        assert_eq!(
            at("Cumulative stall: 00:00:0.004 H:M:S, 0.1 percent"),
            Some(4_000)
        );
        assert_eq!(
            at("Cumulative stall: 01:02:13.456 H:M:S, 9.0 percent"),
            Some(3_733_456_000)
        );
        assert_eq!(at("Cumulative writes: 1 writes"), None);
        assert_eq!(at("Cumulative stall: 00:0.004 M:S, 0.1 percent"), None);
        assert_eq!(
            at("Cumulative stall: 00:00:0.0045 H:M:S, 0.1 percent"),
            None
        );
    }

    /// The tuned RocksDB's loaded store is its table files when its sync
    /// returns: its memtables flushed, as the engine's default sync seals
    /// its live table, and nothing its writes queued, flush or compaction,
    /// pending or running. Every key reads back through its tables.
    #[cfg(feature = "rocksdb")]
    #[test]
    fn the_tuned_rocksdb_store_is_its_tables_before_its_reads() {
        let root = std::env::temp_dir().join(format!("supdb-bench-levels-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        // A store whose one flush wrote level 0 alone: one level, and no
        // file below it.
        let sized_to = |keys| Sizing {
            keys,
            value: 100,
            ..Sizing::map(1)
        };
        let mut one = sized(&sized_to(30_000), || Rocks::create_tuned(&root.join("one"))).unwrap();
        one.write_batch(&[(b"k", &[1u8; 100][..])]).unwrap();
        one.db.flush().unwrap();
        assert_eq!(one.sst_levels(), Some((1, 0)));
        drop(one);
        // Flushes and compactions held to 8 MB a second, so they run past
        // the writes: the sync is what waits them out.
        let n = 60_000u64;
        ROCKS_TEST_RATE.with(|r| r.set(Some(8 << 20)));
        let mut e = sized(&sized_to(n), || Rocks::create_tuned(&root.join("rocks"))).unwrap();
        ROCKS_TEST_RATE.with(|r| r.set(None));
        let key = |i: u64| format!("{i:016}").into_bytes();
        let val = [9u8; 100];
        let keys: Vec<Vec<u8>> = (0..n).map(key).collect();
        for chunk in keys.chunks(1000) {
            let items: Vec<(&[u8], &[u8])> =
                chunk.iter().map(|k| (k.as_slice(), &val[..])).collect();
            e.write_batch(&items).unwrap();
        }
        e.sync().unwrap();
        // Nothing the writes queued, flush or compaction, is pending or
        // running once it returns.
        for p in [
            "rocksdb.compaction-pending",
            "rocksdb.num-running-compactions",
            "rocksdb.mem-table-flush-pending",
            "rocksdb.num-running-flushes",
        ] {
            assert_eq!(e.db.property_int_value(p).unwrap(), Some(0), "{p}");
        }
        assert_eq!(e.memtable_entries(), Some(0), "the memtables flushed");
        // The write side is as RocksDB ships it, as the store's options
        // file names it.
        let opts = std::fs::read_dir(root.join("rocks"))
            .unwrap()
            .map(|d| d.unwrap().path())
            .filter(|p| {
                p.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("OPTIONS-")
            })
            .max()
            .unwrap();
        let text = std::fs::read_to_string(opts).unwrap();
        for (name, want) in [
            ("write_buffer_size", 64 << 20),
            ("max_write_buffer_number", 2),
            ("level0_file_num_compaction_trigger", 4),
            ("level0_slowdown_writes_trigger", 20),
            ("level0_stop_writes_trigger", 36),
        ] {
            let got = text
                .lines()
                .find_map(|l| l.trim().strip_prefix(&format!("{name}=")))
                .unwrap_or_else(|| panic!("no {name}"));
            assert_eq!(got, want.to_string(), "{name}");
        }
        let (levels, _) = e.sst_levels().unwrap();
        assert_eq!(
            e.block_cache_bytes(),
            Some(rocks_block_cache(0).unwrap()),
            "no bound"
        );
        assert!(levels >= 1, "no table file");
        for i in (0..n).step_by(997) {
            assert_eq!(e.get(&key(i)).unwrap(), 100, "key {i}");
        }
        drop(e);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The matching check excuses a difference by arm and axis and in one
    /// direction: FASTER's two missing features beside an arm that has
    /// them, and nothing else. The same two features missing from an arm
    /// the list does not name, an arm on the list that has a feature its
    /// neighbour lacks, and any other axis FASTER might differ on are each
    /// refused, as every difference was; and every pair of a group is
    /// asked, since two arms that each match FASTER may not match each
    /// other.
    #[test]
    fn faster_divides_a_bound_between_its_index_and_its_log() {
        const MIB: u64 = 1 << 20;
        // In core, its own benchmark's index, and a log of four times the
        // records.
        assert_eq!(
            faster_sizes(300_000, None).unwrap(),
            (262_144, 1 << 30, 0.9)
        );
        assert_eq!(
            faster_sizes(10_000_000, None).unwrap(),
            (8_388_608, 6 << 30, 0.9)
        );
        // Under a bound: the index rounded down, its two overflow pages, a
        // sixteenth left, and the rest in whole pages with exactly four read-only
        // ones where the default fraction would leave fewer, as FASTER counts them.
        for (keys, bound, table, pages) in [
            (10_000_000u64, 1024 * MIB, 4_194_304u64, 18u64),
            (10_000_000, 1280 * MIB, 4_194_304, 25),
            (3_000_000, 1024 * MIB, 1_048_576, 24),
            (1_000_000, 4096 * MIB, 262_144, 115),
            (10_000_000, 768 * MIB, 4_194_304, 10),
        ] {
            let (t, log, f) = faster_sizes(keys, Some(bound)).unwrap();
            assert_eq!((t, log), (table, pages * 32 * MIB), "{keys} under {bound}");
            assert!(t * 64 + 128 * MIB + log + bound / 16 <= bound);
            let mutable = (f * pages as f64) as u64;
            assert!(
                mutable >= 2 && pages - mutable >= 4,
                "{keys}: {mutable} of {pages}"
            );
            if pages >= 40 {
                assert_eq!(f, 0.9);
            } else {
                assert_eq!(pages - mutable, 4, "{keys} under {bound}");
            }
        }
        // A bound with no room for six pages beside the index is refused.
        assert!(faster_sizes(10_000_000, Some(400 * MIB)).is_err());
        assert!(faster_sizes(1_000_000, Some(200 * MIB)).is_err());
        // Of the same memory, the copy its checkpoint makes of the index and
        // of a page of its overflow is left free, and a third of the rest of
        // the log's is the read cache's, or the six pages it takes at the
        // least, none of it taken from the sixteenth.
        for (keys, bound, left, cache) in [
            (10_000_000, 1280 * MIB, 9, 6),
            (3_000_000, 1024 * MIB, 14, 6),
            (3_000_000, 1280 * MIB, 18, 9),
        ] {
            let whole = faster_sizes(keys, Some(bound)).unwrap();
            let ((t, log, f), c) = faster_cache_sizes(whole).unwrap();
            assert_eq!(t, whole.0, "{bound}");
            assert_eq!((log, c), (left * 32 * MIB, cache * 32 * MIB), "{bound}");
            assert_eq!((f * left as f64) as u64, left - 4, "{bound}");
            let copied = t * 64 + 64 * MIB;
            let took = t * 64 + 128 * MIB + log + c + copied + bound / 16;
            assert!(took <= bound && bound - took < 64 * MIB, "{keys}: {took}");
        }
        for bound in [768 * MIB, 1024 * MIB] {
            let small = faster_sizes(10_000_000, Some(bound)).unwrap();
            assert!(faster_cache_sizes(small).is_err(), "{bound}");
        }
    }

    /// An engine says of a key whether it holds a value, wherever its get
    /// copies one: not another of the same length, and nothing of a key it
    /// has not.
    #[test]
    fn an_engine_says_whether_it_holds_a_value() {
        let root = std::env::temp_dir().join(format!("supdb-bench-holds-{}", std::process::id()));
        let sizing = Sizing {
            keys: 1_000,
            ..Sizing::map(1)
        };
        for arm in [
            "supdb",
            "supdb-cursor",
            "lmdb",
            "rocksdb-tuned",
            #[cfg(faster)]
            "faster",
            "proto-shared",
        ] {
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).unwrap();
            let mut e = open_sized(arm, &root, &sizing).unwrap();
            let (old, new) = ([1u8; 100], [2u8; 100]);
            e.write_batch(&[(&sixteen(1), &old), (&sixteen(2), &old)])
                .unwrap();
            e.update_batch(&[(&sixteen(1), &new)]).unwrap();
            for (k, v, held) in [(1, &new, true), (1, &old, false), (2, &old, true)] {
                assert_eq!(e.holds(&sixteen(k), v).unwrap(), held, "{arm} {k}");
            }
            assert!(!e.holds(&sixteen(3), &old).unwrap(), "{arm}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// FASTER with its read cache answers as it does without, over a log
    /// longer than its memory, and is the arm its row names.
    #[cfg(faster)]
    #[test]
    fn a_faster_read_cache_hands_back_what_the_log_holds() {
        let root =
            std::env::temp_dir().join(format!("supdb-bench-fasterrc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let n = 1_600_000u64;
        // Six pages of 32 MiB for the log, under 218 MB of records, and six
        // for the cache.
        let sizing = Sizing {
            keys: n,
            bound: Some(736 << 20),
            ..Sizing::map(1)
        };
        let mut e = open_sized("faster-readcache", &root, &sizing).unwrap();
        assert_eq!(e.name(), "faster-readcache");
        for i in 0..n {
            e.write_batch(&[(&sixteen(i), &[i as u8; FASTER_VALUE])])
                .unwrap();
        }
        // The first keys, which the log's memory no longer holds, each read
        // from the device and then from the cache.
        let asks = || {
            let io = std::fs::read_to_string("/proc/thread-self/io").unwrap();
            let of = io.lines().find_map(|l| l.strip_prefix("read_bytes: "));
            of.unwrap().parse::<u64>().unwrap()
        };
        let mut cost = [0; 2];
        for c in &mut cost {
            let before = asks();
            for i in 0..500 {
                assert_eq!(e.get(&sixteen(i)).unwrap(), FASTER_VALUE);
            }
            *c = asks() - before;
        }
        assert!(cost[0] > 0 && cost[1] == 0, "{cost:?} bytes read");
        drop(e);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// An open FASTER refuses for a reason of its own, a log too short for
    /// its pages, is told apart from one refused for a neighbour's pages.
    #[cfg(faster)]
    #[test]
    fn a_faster_open_that_fails_says_which_of_two_reasons() {
        let root =
            std::env::temp_dir().join(format!("supdb-bench-fasterno-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let dir = std::ffi::CString::new(root.to_str().unwrap()).unwrap();
        let open = |log: u64, huge| {
            let mut other = 7;
            let h = unsafe {
                faster_ffi::fkv_open(dir.as_ptr(), 1024, log, 0.9, 0, 0, huge, &mut other)
            };
            (h, other)
        };
        let (stands, other) = open(1 << 30, 1);
        assert!(!stands.is_null());
        assert_eq!(other, 0);
        assert_eq!(open(1, 1), (std::ptr::null_mut(), 0));
        assert_eq!(open(1 << 30, 0), (std::ptr::null_mut(), 1));
        unsafe { faster_ffi::fkv_close(stands) };
        assert!(!faster_unopened(&root, false).contains("pages"));
        assert!(faster_unopened(&root, true).contains("pages of the other size"));
        let _ = std::fs::remove_dir_all(&root);
    }

    fn sixteen(i: u64) -> [u8; 16] {
        format!("{i:016}").into_bytes().try_into().unwrap()
    }

    /// Every `sync` of the FASTER arm is a point its store recovers to: the
    /// first, whose log checkpoint goes with the index's of the open, and a
    /// later one, which checkpoints both. The store closed and opened again
    /// is given each checkpoint's tokens and answers with that sync's
    /// values.
    #[cfg(faster)]
    #[test]
    fn a_faster_store_recovers_to_each_of_its_syncs() {
        let root =
            std::env::temp_dir().join(format!("supdb-bench-fasterrec-{}", std::process::id()));
        let n = 5_000u64;
        for syncs in 1..=3u8 {
            let _ = std::fs::remove_dir_all(&root);
            let mut e = Faster::create(&root).unwrap();
            for round in 1..=syncs {
                for i in 0..n {
                    e.write_batch(&[(&sixteen(i), &[round; FASTER_VALUE])])
                        .unwrap();
                }
                e.sync().unwrap();
            }
            let (mut index, mut log) = ([0 as std::os::raw::c_char; 37], [0; 37]);
            unsafe { faster_ffi::fkv_tokens(e.h.0, index.as_mut_ptr(), log.as_mut_ptr()) };
            drop(e);
            let (table, bytes, mutable) = faster_sizes(1 << 20, None).unwrap();
            let dir = std::ffi::CString::new(root.to_string_lossy().as_bytes()).unwrap();
            unsafe {
                let h = faster_ffi::fkv_open(dir.as_ptr(), table, bytes, mutable, 0, 0, 1, &mut 0);
                assert!(!h.is_null());
                assert_eq!(
                    faster_ffi::fkv_recover(h, index.as_ptr(), log.as_ptr()),
                    0,
                    "{syncs} syncs: FASTER refused its own checkpoint"
                );
                faster_ffi::fkv_start_session(h);
                let mut out = [0u8; FASTER_VALUE];
                for i in 0..n {
                    let k = sixteen(i);
                    assert_eq!(faster_ffi::fkv_read(h, k.as_ptr(), out.as_mut_ptr()), 1);
                    assert_eq!(out, [syncs; FASTER_VALUE], "key {i} after {syncs} syncs");
                }
                faster_ffi::fkv_stop_session(h);
                faster_ffi::fkv_close(h);
            }
            assert_eq!(index == log, syncs > 1, "the index with a later sync's log");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// `faster` writes its log at a `sync` and `faster-nocheckpoint` none.
    #[cfg(faster)]
    #[test]
    fn a_faster_told_to_take_no_checkpoint_writes_no_log() {
        let root =
            std::env::temp_dir().join(format!("supdb-bench-fasternock-{}", std::process::id()));
        let grew = [Faster::create, Faster::create_nocheckpoint].map(|create| {
            let _ = std::fs::remove_dir_all(&root);
            let mut e = create(&root).unwrap();
            let before = e.size_bytes();
            e.write_batch(&[(&sixteen(1), &[1; FASTER_VALUE])]).unwrap();
            e.sync().unwrap();
            e.size_bytes() - before
        });
        assert!(grew[0] >= FASTER_PAGE && grew[1] < 1 << 20, "{grew:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A write FASTER took as pending and then failed is refused, an upsert
    /// and a read-modify-write, and the next of each is not.
    #[cfg(faster)]
    #[test]
    fn a_faster_write_that_went_pending_and_failed_is_refused() {
        let root =
            std::env::temp_dir().join(format!("supdb-bench-fasterpend-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let e = Faster::create(&root).unwrap();
        let (key, value) = (sixteen(1), [1u8; FASTER_VALUE]);
        let mut out = [0u8; FASTER_VALUE];
        // SAFETY: an open store with this thread's session, and buffers of
        // the lengths the shim reads and writes.
        let mut wrote = |fail: bool| unsafe {
            [false, true].map(|rmw| {
                if fail {
                    faster_ffi::fkv_fail_pending();
                }
                if rmw {
                    faster_ffi::fkv_rmw(e.h.0, key.as_ptr(), value.as_ptr(), out.as_mut_ptr())
                } else {
                    faster_ffi::fkv_upsert(e.h.0, key.as_ptr(), value.as_ptr())
                }
            })
        };
        assert_eq!(wrote(true), [-1, -1]);
        assert_eq!(wrote(false), [0, 1]);
        drop(e);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_matching_check_excuses_what_one_arm_cannot_have_and_nothing_else() {
        // What the arm beside FASTER and FASTER's report, written out: the
        // engine's side has every feature but the durable commit and the
        // batch seen whole, which it gives up to be beside FASTER.
        let full = Features {
            durable_commit: false,
            transactions: false,
            checksums: false,
            reopen_for_write: true,
            read_your_writes: true,
            ordered_scan: true,
            write_calls: true,
        };
        let bare = Features {
            reopen_for_write: false,
            ordered_scan: false,
            write_calls: true,
            ..full
        };
        let none: Vec<&str> = Vec::new();
        let both = vec!["ordered_scan", "reopen_for_write"];
        // Excused, whichever way the pair is written.
        assert_eq!(unexcused(("supdb-held", &full), ("faster", &bare)), none);
        assert_eq!(unexcused(("faster", &bare), ("supdb-held", &full)), none);
        // Not for an arm the list does not name.
        assert_eq!(
            unexcused(("supdb-held", &full), ("lmdb-nosync", &bare)),
            both
        );
        // Not where the arm on the list is the one that has the feature.
        assert_eq!(unexcused(("faster", &full), ("supdb-held", &bare)), both);
        // One axis of the two excused, the other still a difference to
        // excuse or refuse on its own.
        let no_scan = Features {
            ordered_scan: false,
            write_calls: true,
            ..full
        };
        assert_eq!(unexcused(("supdb-held", &full), ("faster", &no_scan)), none);
        assert_eq!(
            unexcused(("supdb-held", &full), ("supdb-ingest", &no_scan)),
            vec!["ordered_scan"]
        );
        // And no other axis, for FASTER or anyone.
        for (axis, other) in [
            (
                "durable_commit",
                Features {
                    durable_commit: true,
                    ..bare
                },
            ),
            (
                "transactions",
                Features {
                    transactions: true,
                    ..bare
                },
            ),
            (
                "checksums",
                Features {
                    checksums: true,
                    ..bare
                },
            ),
            (
                "read_your_writes",
                Features {
                    read_your_writes: false,
                    ..bare
                },
            ),
        ] {
            assert_eq!(
                unexcused(("supdb-held", &full), ("faster", &other)),
                vec![axis],
                "{axis}"
            );
            assert_eq!(unexcused(("faster", &other), ("faster", &bare)), vec![axis]);
        }
        // Every axis `unmatched` names is one `has` answers.
        let flipped = Features {
            durable_commit: true,
            transactions: true,
            checksums: true,
            reopen_for_write: false,
            read_your_writes: false,
            ordered_scan: false,
            write_calls: true,
        };
        for axis in full.unmatched(&flipped) {
            assert!(full.has(axis) != flipped.has(axis), "{axis}");
        }
        assert_eq!(full.unmatched(&flipped).len(), 6);

        // A group of three: an arm without the scan that the list does not
        // name matches FASTER, the held arm matches FASTER, and the two do
        // not match each other, which only asking every pair finds.
        let named = |arm: &str, f: Features| (arm.to_string(), f);
        let group = [
            named("supdb-held", full),
            named("faster", bare),
            named("some-arm", bare),
        ];
        assert_eq!(
            first_mismatch(&group),
            Some(("supdb-held", "some-arm", both.clone()))
        );
        assert_eq!(first_mismatch(&group[..2]), None);
        assert_eq!(first_mismatch(&group[1..]), None);
        // And the arms themselves, opened: the pair passes where FASTER is
        // built, and the held arm beside a buffered comparator's features
        // would not.
        let root = std::env::temp_dir().join(format!("supdb-bench-matched-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        #[cfg(faster)]
        {
            let held = |a: &&&str| guarantee(a) == Some(Guarantee::Memory);
            for roster in [&ARMS[..], &OOC_ARMS] {
                let of: Vec<&str> = roster.iter().filter(held).copied().collect();
                let beside = of.iter().filter(|a| a.starts_with("supdb"));
                assert_eq!(beside.collect::<Vec<_>>(), [&"supdb-heldpartinplace"]);
                assert!(of.contains(&"faster"), "{of:?}");
            }
            let pair = ["supdb-heldpartinplace".to_string(), "faster".to_string()];
            assert_eq!(check_matched(&pair, &root), Ok(()));
        }
        #[cfg(not(faster))]
        assert!(
            (ARMS.iter().chain(&OOC_ARMS)).all(|a| guarantee(a) != Some(Guarantee::Memory)),
            "the held arm without its pair"
        );
        let whole: Vec<String> = ARMS.iter().map(|a| a.to_string()).collect();
        assert_eq!(check_matched(&whole, &root), Ok(()), "the roster");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The compressing RocksDB is the tuned durable arm with LZ4 over its
    /// SSTs and nothing else: named for it, durable, in the bounded roster,
    /// and its features the tuned arm's.
    #[cfg(feature = "rocksdb")]
    #[test]
    fn the_compressing_rocksdb_is_the_tuned_arm_with_lz4() {
        assert_eq!(guarantee("rocksdb-tuned-lz4"), Some(Guarantee::Durable));
        assert!(OOC_ARMS.contains(&"rocksdb-tuned-lz4"));
        assert!(!ARMS.contains(&"rocksdb-tuned-lz4"));
        let root = std::env::temp_dir().join(format!("supdb-bench-lz4-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let plain = Rocks::create_tuned(&root.join("rocksdb-tuned")).unwrap();
        let lz4 = Rocks::create_tuned_lz4(&root.join("rocksdb-tuned-lz4")).unwrap();
        assert_eq!(lz4.name(), "rocksdb-tuned-lz4");
        assert_eq!(lz4.features(), plain.features());
        assert!(lz4.features().durable_commit);
        drop(plain);
        drop(lz4);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The two comparators opened in their engine's other form, in the
    /// in-core roster alone: PlainTable files under RocksDB and LMDB's
    /// writable map.
    /// Each is durable, is opened as it is named for, reads back every
    /// value after its files are written and after a reopen, and answers
    /// nothing for a key it does not hold.
    #[cfg(feature = "lmdb")]
    #[test]
    fn the_comparators_other_forms_hold_what_they_were_given() {
        let root = std::env::temp_dir().join(format!("supdb-bench-forms-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let key = |i: u32| format!("key-{i:012}").into_bytes();
        let value = |i: u32| vec![i as u8; 1 + i as usize % 200];
        for arm in ["rocksdb-plain", "lmdb-writemap"] {
            assert_eq!(guarantee(arm), Some(Guarantee::Durable), "{arm}");
            assert_eq!(ARMS.contains(&arm), arm == "rocksdb-plain", "{arm}");
            assert!(!OOC_ARMS.contains(&arm), "{arm}");
            let dir = root.join(arm);
            let mut e = open(arm, &dir, 1).unwrap();
            assert_eq!(e.name(), arm);
            assert!(e.features().durable_commit, "{arm}");
            assert_eq!(e.features().ordered_scan, arm == "lmdb-writemap");
            let held: Vec<(Vec<u8>, Vec<u8>)> = (0..5000).map(|i| (key(i * 2), value(i))).collect();
            for part in held.chunks(100) {
                let items: Vec<(&[u8], &[u8])> =
                    part.iter().map(|(k, v)| (&k[..], &v[..])).collect();
                e.write_batch(&items).unwrap();
            }
            e.sync().unwrap();
            let check = |e: &mut dyn Engine, when: &str| {
                for (k, v) in &held {
                    assert_eq!(e.get(k).unwrap(), v.len(), "{arm} {when}");
                }
                assert_eq!(e.get(&key(4_001)).unwrap(), 0, "{arm} {when}");
            };
            check(&mut *e, "as written");
            drop(e);
            check(&mut *reopen(arm, &dir, 1).unwrap(), "reopened");
        }
        let options = std::fs::read_dir(root.join("rocksdb-plain"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p.to_string_lossy().contains("OPTIONS-"))
            .expect("RocksDB names its options in a file");
        let options = std::fs::read_to_string(options).unwrap();
        assert!(options.contains("table_factory=PlainTable"), "{options}");
        assert!(options.contains("allow_mmap_reads=true"), "{options}");
        let flags = Lmdb::create_writemap(&root.join("flags"), 1).unwrap();
        assert!(flags.env_flags().contains(heed::EnvFlags::WRITE_MAP));
        drop(flags);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(feature = "rocksdb")]
    fn rocks_options(dir: &Path) -> std::collections::BTreeMap<String, String> {
        super::rocks_options(dir).unwrap()
    }

    /// The tuned RocksDB writes its retired logs over and its bytes on disk
    /// are none of theirs: of eight logs filled and flushed in turn,
    /// two files stand, the live one and one kept, and the kept one is no byte
    /// of the store's. The logs of what is not flushed are its bytes.
    #[cfg(feature = "rocksdb")]
    #[test]
    fn a_log_kept_to_be_written_over_is_no_byte_of_rocksdbs_store() {
        use std::os::unix::fs::MetadataExt;
        let root = std::env::temp_dir().join(format!("supdb-bench-logs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        // The files a store's logs are, by inode, over eight flushes; the
        // logs that stand after them; the store's bytes and its directory's.
        let after = |moved: Option<Moved>| {
            let dir = root.join(format!("{moved:?}"));
            let shape = RocksShape {
                moved,
                ..RocksShape::TUNED
            };
            let sizing = Sizing {
                keys: 80_000,
                value: 100,
                batch: 1000,
                ..Sizing::map(1)
            };
            let mut e = sized(&sizing, || Rocks::with(&dir, shape)).unwrap();
            let logs = || -> Vec<u64> {
                let files = std::fs::read_dir(&dir).unwrap().flatten();
                files
                    .filter(|f| f.path().extension().is_some_and(|x| x == "log"))
                    .map(|f| f.metadata().unwrap().ino())
                    .collect()
            };
            let write = |e: &mut Rocks, from: u64| {
                for b in 0..10 {
                    let keys: Vec<Vec<u8>> = (0..1000)
                        .map(|i| format!("{:016}", from + b * 1000 + i).into_bytes())
                        .collect();
                    let items: Vec<(&[u8], &[u8])> =
                        keys.iter().map(|k| (&k[..], &[9u8; 100][..])).collect();
                    e.write_batch(&items).unwrap();
                }
            };
            let mut inodes = std::collections::BTreeSet::new();
            for n in 0..8 {
                write(&mut e, n * 10_000);
                inodes.extend(logs());
                e.sync().unwrap();
            }
            let flushed = (e.size_bytes(), dir_size(&dir));
            let stand = logs().len();
            write(&mut e, 80_000);
            let live = (e.size_bytes(), dir_size(&dir));
            (inodes.len(), stand, flushed, live)
        };
        let (inodes, stand, kept, live) = after(None);
        assert_eq!((inodes, stand), (2, 2), "the logs written over");
        let (_, alone, none, _) = after(Some(Moved::NoRecycleLog));
        assert_eq!((alone, none.0), (1, none.1));
        // Two logs of a mebibyte and more, one retired and one a retired
        // file to be written next; flushed, the store is as large as one
        // that keeps no log, to a page a file.
        assert!(kept.1 > kept.0 + (2 << 20), "{kept:?}");
        assert!(kept.0.abs_diff(none.0) < 64 << 10, "{kept:?}, {none:?}");
        assert!(live.0 > kept.0 + 1_100_000, "{live:?} after {kept:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A log is walked to the byte its last record ends at: over the padding
    /// that ends a block, and up to another log's record, a preallocated
    /// tail, or a length past its block. One whose records name no log is
    /// not walked.
    #[cfg(feature = "rocksdb")]
    #[test]
    fn a_rocksdb_log_is_walked_to_its_last_record() {
        const BLOCK: usize = 32 << 10;
        let path = std::env::temp_dir().join(format!("supdb-bench-walk-{}", std::process::id()));
        let record = |kind: u8, number: u32, len: usize| {
            let mut r = vec![0xAB; 4];
            r.extend((len as u16).to_le_bytes());
            r.push(kind);
            r.extend(number.to_le_bytes());
            r.resize(r.len() + len, 0xCD);
            r
        };
        let walked = |log: &[u8]| {
            std::fs::write(&path, log).unwrap();
            rocks_log_written(&path, 7).unwrap()
        };
        // A block but for five bytes, its padding, and a record of the next.
        let mut log = record(6, 7, BLOCK - 11 - 5);
        log.resize(BLOCK, 0);
        assert_eq!(walked(&log), Some(BLOCK as u64));
        log.extend(record(8, 7, 100));
        let end = BLOCK as u64 + 111;
        assert_eq!(walked(&log), Some(end), "the file's end");
        let then = |more: &[u8]| walked(&[&log[..], more].concat());
        assert_eq!(then(&record(5, 6, 50)), Some(end), "another log's record");
        assert_eq!(then(&record(5, 7, 50)), Some(end + 61), "one more");
        assert_eq!(then(&[0; 4096]), Some(end), "a preallocated tail");
        assert_eq!(then(&record(0, 7, 50)), Some(end), "no kind of record");
        let long = &record(5, 7, 60_000)[..BLOCK];
        assert_eq!(then(long), Some(end), "a length past its block");
        let full = [record(6, 7, BLOCK - 22), record(6, 6, 0)].concat();
        assert_eq!(walked(&full), Some(BLOCK as u64 - 11), "a header alone");
        assert_eq!(walked(&[]), Some(0));
        assert_eq!(walked(&record(1, 7, 50)), None, "a record naming no log");
        let _ = std::fs::remove_file(&path);
    }

    /// The bytes on disk of a RocksDB whose live log is a retired one being
    /// written over are none of what that log held before. RocksDB cuts it
    /// to its last record at the close, and they are what the directory then
    /// holds less the other retired log, but for a page a file.
    #[cfg(feature = "rocksdb")]
    #[test]
    fn a_live_log_written_over_counts_as_far_as_it_is_written() {
        let root = std::env::temp_dir().join(format!("supdb-bench-live-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let shape = RocksShape {
            moved: Some(Moved::Memtable),
            ..RocksShape::TUNED
        };
        let mut e = Rocks::with(&root, shape).unwrap();
        let value: Vec<u8> = (0..8192).map(|i| (i * 7 % 251) as u8).collect();
        let write = |e: &mut Rocks, from: u64, n: u64| {
            for i in from..from + n {
                let key = format!("{i:016}");
                e.write_batch(&[(key.as_bytes(), &value)]).unwrap();
            }
        };
        // Two memtables of 64 MiB in turn, each flushed as it fills.
        write(&mut e, 0, 8_400);
        e.sync().unwrap();
        write(&mut e, 8_400, 8_400);
        e.sync().unwrap();
        write(&mut e, 16_800, 300);
        e.sync().unwrap();
        let (open, whole) = (e.size_bytes(), dir_size(&root));
        drop(e);
        let mut logs: Vec<PathBuf> = std::fs::read_dir(&root)
            .unwrap()
            .map(|f| f.unwrap().path())
            .filter(|p| p.extension().is_some_and(|x| x == "log"))
            .collect();
        logs.sort();
        assert_eq!(logs.len(), 2, "one kept and one live");
        std::fs::remove_file(&logs[0]).unwrap();
        let closed = dir_size(&root);
        println!("{open} counted, {whole} in the directory, {closed} once closed");
        assert!(whole > open + (96 << 20), "both logs hold a retired one's");
        assert!(open.abs_diff(closed) < 64 << 10, "{open}, {closed}");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A RocksDB arm settled has no flush or compaction running or queued,
    /// and its memtable as it stood: level 0 filled past its trigger with
    /// the compaction held to 2 MB a second is what it waits for. The
    /// `sync` that waits for none leaves it.
    #[cfg(feature = "rocksdb")]
    #[test]
    fn a_rocksdb_store_settles_by_waiting_out_its_compactions() {
        let root = std::env::temp_dir().join(format!("supdb-bench-settle-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        ROCKS_TEST_RATE.with(|r| r.set(Some(2 << 20)));
        let mut e = Rocks::create_moved(&root, Tuned::Buffered, Moved::NoCompactionWait).unwrap();
        ROCKS_TEST_RATE.with(|r| r.set(None));
        let owed = |e: &Rocks| {
            let of = |p: &str| e.db.property_int_value(p).unwrap().unwrap();
            of("rocksdb.num-running-compactions") + of("rocksdb.compaction-pending")
        };
        for n in 0..4u64 {
            let keys: Vec<Vec<u8>> = (0..20_000)
                .map(|i| format!("{:016}", i * 4 + n).into_bytes())
                .collect();
            let items: Vec<(&[u8], &[u8])> =
                keys.iter().map(|k| (&k[..], &[9u8; 100][..])).collect();
            e.write_batch(&items).unwrap();
            e.sync().unwrap();
        }
        assert!(owed(&e) > 0, "a compaction is owed");
        e.write_batch(&[(b"k", b"v")]).unwrap();
        e.settle().unwrap();
        assert_eq!(owed(&e), 0);
        assert_eq!(e.memtable_entries(), Some(1), "and nothing is flushed");
        drop(e);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// What a store's files are said to hold while it is open is what they
    /// hold once it is closed, but for a tenth: what it allocates ahead of its
    /// writes, or maps and has not filled, is no part of either.
    #[test]
    fn a_stores_bytes_are_those_it_holds_once_closed() {
        let root = std::env::temp_dir().join(format!("supdb-bench-held-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let keys: Vec<Vec<u8>> = (0..10_000)
            .map(|i| format!("{i:016}").into_bytes())
            .collect();
        let arms = ["supdb", "supdb-ingest"].into_iter();
        #[cfg(feature = "lmdb")]
        let arms = arms.chain(["lmdb", "lmdb-nosync-writemap"]);
        #[cfg(feature = "rocksdb")]
        let arms = arms.chain([
            "rocksdb-tuned",
            "rocksdb-tuned-nosync",
            "rocksdb-tuned-memtable",
            "rocksdb-tuned-nosync-memtable",
        ]);
        #[cfg(faster)]
        let arms = arms.chain(["faster"]);
        for arm in arms {
            let dir = root.join(arm);
            let mut e = open(arm, &dir, 1).unwrap();
            for chunk in keys.chunks(1000) {
                let items: Vec<(&[u8], &[u8])> =
                    chunk.iter().map(|k| (&k[..], &[9u8; 100][..])).collect();
                e.write_batch(&items).unwrap();
            }
            e.sync().unwrap();
            e.settle().unwrap();
            let open = dir_size(&dir);
            assert!(e.size_bytes() <= open, "{arm}");
            if arm == "rocksdb-tuned-nosync-memtable" {
                assert_eq!(e.size_bytes(), open, "a log that is no retired one");
            }
            // FASTER's checkpoint writes its index whole, which is sized
            // here to no count of keys.
            let most = if arm == "faster" {
                1 << 28
            } else {
                3 * 10_000 * 116
            };
            assert!(open < most, "{arm}: {open}");
            drop(e);
            let closed = dir_size(&dir);
            eprintln!("{arm}: {open} open, {closed} closed");
            assert!(
                open.abs_diff(closed) * 10 < closed,
                "{arm}: {open}, {closed}"
            );
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The arm that keeps its memtable reads what a `sync` left there and
    /// no file, and has it back from the log after a crash's copy.
    #[cfg(feature = "rocksdb")]
    #[test]
    fn a_sync_that_keeps_the_memtable_flushes_nothing() {
        let root = std::env::temp_dir().join(format!("supdb-bench-memt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for of in [Tuned::Durable, Tuned::Buffered] {
            let (live, copy) = (root.join("live"), root.join("copy"));
            let mut e = Rocks::create_moved(&live, of, Moved::Memtable).unwrap();
            e.write_batch(&[(b"k", b"vv"), (b"l", b"v")]).unwrap();
            e.sync().unwrap();
            assert_eq!(e.memtable_entries(), Some(2), "{of:?}");
            assert_eq!(e.sst_levels(), Some((0, 0)), "{of:?}");
            assert_eq!(e.get(b"k").unwrap(), 2);
            std::fs::create_dir_all(&copy).unwrap();
            for f in std::fs::read_dir(&live).unwrap().flatten() {
                std::fs::copy(f.path(), copy.join(f.file_name())).unwrap();
            }
            let mut back = Rocks::create_moved(&copy, of, Moved::Memtable).unwrap();
            assert_eq!(back.get(b"k").unwrap(), 2, "{of:?}");
            drop((e, back));
            std::fs::remove_dir_all(&root).unwrap();
        }
    }

    /// The arm that has RocksDB flush its memtable for the scans has it
    /// flushed by a scan over keys written many times since the load, where
    /// the arm that keeps its memtable alone keeps it.
    #[cfg(feature = "rocksdb")]
    #[test]
    fn scans_over_old_versions_flush_the_arm_that_asks_for_it() {
        let root = std::env::temp_dir().join(format!("supdb-bench-scanf-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (moved, flushed) in [(Moved::Memtable, false), (Moved::ScanFlush, true)] {
            let mut e = Rocks::create_moved(&root, Tuned::Buffered, moved).unwrap();
            let keys: Vec<Vec<u8>> = (0..100).map(|i| format!("{i:016}").into_bytes()).collect();
            let items: Vec<(&[u8], &[u8])> =
                keys.iter().map(|k| (&k[..], &[9u8; 100][..])).collect();
            for _ in 0..100 {
                e.write_batch(&items).unwrap();
            }
            e.sync().unwrap();
            assert_eq!(e.memtable_entries(), Some(10_000), "kept by the sync");
            assert!(e.range(&keys[0], 100).unwrap() > 0);
            // RocksDB marks the memtable at the scan, asks for its flush at
            // the write after it and makes it at the next.
            for _ in 0..2 {
                e.write_batch(&items[..1]).unwrap();
            }
            e.settle().unwrap();
            let kept = e.memtable_entries().unwrap() > 1;
            assert_eq!(!kept, flushed, "{moved:?}: {:?}", e.memtable_entries());
            drop(e);
            std::fs::remove_dir_all(&root).unwrap();
        }
    }

    /// What the row says a RocksDB arm was opened with is what the arm
    /// opens with that a stock store does not, and moves with a setting.
    #[test]
    fn a_comparators_settings_are_one_string() {
        let of = |arm: &str, bound| -> String {
            let arms = ["supdb".to_string(), arm.to_string(), "lmdb".to_string()];
            let said = opened_with(&arms, bound);
            assert_eq!(said.len(), 1);
            assert_eq!(said[0].0, arm);
            said[0].1.clone()
        };
        let tuned = of("rocksdb-tuned", None);
        assert!(tuned.contains("recycle_log_file_num="), "{tuned}");
        assert!(tuned.contains("block_size=16384"), "{tuned}");
        let ends = "; block cache HyperClock a third of the memory";
        assert!(tuned.ends_with(ends), "{tuned}");
        let buffered = tuned.replace("recycle_log_file_num=1; ", "");
        assert_ne!(buffered, tuned);
        assert_eq!(of("rocksdb-tuned-nosync", None), buffered);
        let lz4 = of("rocksdb-tuned-lz4", None);
        for (arm, of_, moved) in ROCKS_PRICED {
            // A wait is no option of RocksDB's.
            let same = matches!(moved, Moved::NoCompactionWait | Moved::Memtable);
            let base = match of_ {
                Tuned::Durable => &tuned,
                Tuned::Buffered => &buffered,
                Tuned::Lz4 => &lz4,
            };
            assert_eq!(&of(arm, None) == base, same, "{arm}");
        }
        let bound = of("rocksdb-tuned", Some(1 << 30));
        assert!(bound.ends_with("; block cache a third of the memory"));
        assert!(bound.contains("recycle_log_file_num=1; "), "{bound}");
        assert_eq!(of("rocksdb-nosync", None), "block cache 33554432");
        assert!(of("rocksdb-none", None).starts_with("not read: "));
        // And FASTER's arms their pages, but the one on FASTER's own, and
        // the hash of their keys.
        let hashed = "keys hashed two bytes at a time";
        let paged = format!("asked for pages of 2 MiB; {hashed}");
        assert_eq!(of("faster", None), paged);
        assert_eq!(of("faster-readcache", Some(1 << 30)), paged);
        assert_eq!(of("faster-smallpages", None), hashed);
    }

    /// `ARMS.md` names the versions of the comparators this tree links.
    #[test]
    fn the_comparators_versions_are_the_ones_said() {
        let said = include_str!("../ARMS.md");
        let lock = include_str!("../Cargo.lock");
        let rocks = lock.split("name = \"librocksdb-sys\"\nversion = \"").nth(1);
        let rocks = rocks.and_then(|l| l.split('"').next()?.split_once('+'));
        let faster = &include_str!("../vendor/faster/PIN")[..7];
        for line in [
            format!("| RocksDB | {} |", rocks.unwrap().1),
            format!("| LMDB | {}, ", lmdb_version().unwrap()),
            format!("[{faster}](https://github.com/microsoft/FASTER/commit/{faster}),"),
        ] {
            assert!(said.contains(&line), "{line}");
        }
    }

    /// db_bench is handed the arm's own options: every option in which the
    /// tuned store, or one that prices a setting, differs from a store at
    /// RocksDB's defaults is a flag of the same value, and every flag is an
    /// option of the store's. Read from the options files RocksDB writes.
    #[cfg(feature = "rocksdb")]
    #[test]
    fn db_bench_is_handed_the_options_the_arm_opens_with() {
        let root = std::env::temp_dir().join(format!("supdb-bench-flags-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let plain = root.join("plain");
        drop(Rocks::create(&plain, true).unwrap());
        let plain = rocks_options(&plain);
        assert!(db_bench_flags("lmdb", 10_000).is_err());
        let priced = ROCKS_PRICED
            .iter()
            .filter(|(_, of, _)| *of == Tuned::Durable);
        for arm in priced.map(|p| p.0).chain(["rocksdb-tuned"]) {
            for keys in [10_000, 300_000, 3_000_000] {
                let dir = root.join(format!("{arm}-{keys}"));
                let sizing = Sizing {
                    keys,
                    value: 100,
                    batch: 1000,
                    ..Sizing::map(1)
                };
                let e = open_sized(arm, &dir, &sizing).unwrap();
                let cache = e.block_cache_bytes().unwrap();
                drop(e);
                let set = rocks_options(&dir);
                let flags = db_bench_flags(arm, keys).unwrap();
                let mut flags: std::collections::BTreeMap<&str, &str> = flags
                    .split(' ')
                    .map(|f| f.strip_prefix("--").unwrap().split_once('=').unwrap())
                    .collect();
                // What the options file does not say, or says in words of
                // its own.
                assert_eq!(flags.remove("cache_size").unwrap(), cache.to_string());
                assert_eq!(
                    flags.remove("cache_type"),
                    (!arm.ends_with("lrucache")).then_some("auto_hyper_clock_cache")
                );
                // A read option, in no options file.
                assert_eq!(flags.remove("auto_readahead_size"), Some("1"));
                // The header's default, which no arm sets.
                assert_eq!(flags.remove("cache_high_pri_pool_ratio"), Some("0.5"));
                // What db_bench would open with that RocksDB does not.
                for name in [
                    "enable_pipelined_write",
                    "delayed_write_rate",
                    "table_cache_numshardbits",
                    "pin_top_level_index_and_filter",
                    "hard_pending_compaction_bytes_limit",
                    "dump_malloc_stats",
                ] {
                    assert!(flags.contains_key(name), "{name}");
                }
                assert_eq!(flags.remove("index_shortening_mode"), Some("1"));
                assert_eq!(set["index_shortening"], "kShortenSeparators");
                assert_eq!(flags.remove("compression_type"), Some("none"));
                assert_eq!(set["compression"], "kNoCompression");
                assert_eq!(set["filter_policy"], "bloomfilter");
                assert_eq!(flags.remove("bloom_bits"), Some("10"));
                let hash = flags.remove("use_data_block_hash_index").is_some();
                assert_eq!(set["data_block_index_type"].contains("AndHash"), hash);
                // db_bench's name for it leaves out the prefix.
                let bloom = "memtable_prefix_bloom_size_ratio";
                let told = flags.remove("memtable_bloom_size_ratio").unwrap_or("0");
                let share = |v: &str| v.parse::<f64>().unwrap();
                assert_eq!(share(&set[bloom]), share(told), "{arm}");
                let mapped = flags.remove("mmap_read").unwrap_or("false");
                assert_eq!(set["allow_mmap_reads"], mapped, "{arm}");
                let none = flags.remove("checksum_type") == Some("0");
                assert_eq!(set["checksum"] == "kNoChecksum", none, "{arm}");
                for (name, v) in &flags {
                    let v = match *v {
                        "1" if set[*name] == "true" => "true",
                        "0" if set[*name] == "false" => "false",
                        v => v,
                    };
                    assert_eq!(set[*name], v, "{arm} at {keys}: {name}");
                }
                // RocksDB sizes the arena's blocks from the buffer, and
                // db_bench has no flag for the logs it writes over, nor for
                // the versions a scan steps over on average.
                let said = [
                    "memtable_avg_op_scan_flush_trigger",
                    "filter_policy",
                    "data_block_index_type",
                    "arena_block_size",
                    "recycle_log_file_num",
                    "allow_mmap_reads",
                    "checksum",
                    bloom,
                ];
                for (name, v) in &set {
                    if plain.get(name) != Some(v) && !said.contains(&&name[..]) {
                        assert!(
                            flags.contains_key(&name[..]),
                            "{arm} at {keys}: db_bench is not told {name}={v}"
                        );
                    }
                }
            }
        }
        // A store of the arm's own is of its options, and one of another's
        // is told apart by the option that differs, but for those db_bench
        // may differ in.
        let apart = |arm: &str| {
            db_bench_apart("rocksdb-tuned", 10_000, &root.join(format!("{arm}-10000"))).unwrap()
        };
        assert_eq!(apart("rocksdb-tuned"), [""; 0]);
        assert_eq!(apart("rocksdb-tuned-norecyclelog"), [""; 0]);
        assert_eq!(
            apart("rocksdb-tuned-block4k"),
            ["block_size: rocksdb-tuned 16384, db_bench 4096"]
        );
        let script = include_str!("../scripts/comparators.sh");
        assert!(script.contains("db-bench-apart"));
        for name in [
            "cache_size",
            "write_buffer",
            "background_jobs",
            "level0_",
            "bloom",
        ] {
            assert!(!script.contains(&format!("--{name}")), "typed: {name}");
        }
        assert!(script.contains("db-bench-flags"));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// An arm that prices a setting of the tuned RocksDB opens it with that
    /// setting moved, to the value written here, and no other: every line
    /// RocksDB writes of the two stores' options is compared.
    #[cfg(feature = "rocksdb")]
    #[test]
    fn a_priced_rocksdb_arm_moves_the_one_setting_it_names() {
        let root = std::env::temp_dir().join(format!("supdb-bench-priced-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let sizing = Sizing {
            keys: 300_000,
            value: 100,
            batch: 1000,
            ..Sizing::map(1)
        };
        let moves: &[(Moved, &[(&str, &str)])] = &[
            (
                Moved::SmallBuffers,
                &[
                    ("level0_file_num_compaction_trigger", "8"),
                    ("level0_slowdown_writes_trigger", "24"),
                    ("level0_stop_writes_trigger", "40"),
                    ("max_write_buffer_number", "32"),
                    ("write_buffer_size", "1087500"),
                ],
            ),
            (
                Moved::L0Eight,
                &[
                    ("level0_file_num_compaction_trigger", "8"),
                    ("level0_slowdown_writes_trigger", "24"),
                    ("level0_stop_writes_trigger", "40"),
                ],
            ),
            (Moved::Block4k, &[("block_size", "4096")]),
            (Moved::NoBytesPerSync, &[("bytes_per_sync", "0")]),
            // RocksDB writes neither the cache nor its capacity in the file.
            (Moved::LruCache, &[]),
            (Moved::Cache256, &[]),
            (
                Moved::DataHash,
                &[("data_block_index_type", "kDataBlockBinaryAndHash")],
            ),
            (
                Moved::PointLookup,
                &[
                    ("data_block_index_type", "kDataBlockBinaryAndHash"),
                    ("memtable_prefix_bloom_size_ratio", "0.020000"),
                    ("memtable_whole_key_filtering", "true"),
                ],
            ),
            (Moved::MmapReads, &[("allow_mmap_reads", "true")]),
            (Moved::NoChecksum, &[("checksum", "kNoChecksum")]),
            (Moved::NoRecycleLog, &[("recycle_log_file_num", "0")]),
            (Moved::RecycleOne, &[("recycle_log_file_num", "1")]),
            (Moved::RecycleFour, &[("recycle_log_file_num", "4")]),
            (
                Moved::NoPin,
                &[("pin_l0_filter_and_index_blocks_in_cache", "false")],
            ),
            // A wait is no option of RocksDB's.
            (Moved::NoCompactionWait, &[]),
            (Moved::Memtable, &[]),
            (
                Moved::ScanFlush,
                &[
                    ("memtable_avg_op_scan_flush_trigger", "2"),
                    ("memtable_op_scan_flush_trigger", "50"),
                ],
            ),
        ];
        for (m, _) in moves {
            assert!(ROCKS_PRICED.iter().any(|(.., of)| of == m), "{m:?}");
        }
        let cache = |e: &dyn Engine| e.block_cache_bytes().unwrap();
        let base = |of: Tuned| {
            let arm = match of {
                Tuned::Durable => "rocksdb-tuned",
                Tuned::Buffered => "rocksdb-tuned-nosync",
                Tuned::Lz4 => "rocksdb-tuned-lz4",
            };
            let dir = root.join(format!("base-{arm}"));
            drop(open_sized(arm, &dir, &sizing).unwrap());
            rocks_options(&dir)
        };
        for (arm, of, moved) in ROCKS_PRICED {
            let (base, sync) = (base(of), of != Tuned::Buffered);
            let dir = root.join(arm);
            let e = open_sized(arm, &dir, &sizing).unwrap();
            assert_eq!(e.name(), arm);
            assert_eq!(e.features().durable_commit, sync, "{arm}");
            assert_eq!(arm.contains("-nosync-"), !sync, "{arm}");
            assert!(crate::gate::is_comparator(arm), "{arm}");
            // Those that show a setting's other answer are rostered: the
            // write side's, the kept memtable's in core, and the blocks'
            // under a bound and LZ4.
            let shown =
                moved == Moved::SmallBuffers || (moved == Moved::Memtable && of != Tuned::Lz4);
            assert_eq!(ARMS.contains(&arm), shown, "{arm} in the roster");
            let shown = matches!(
                (moved, of),
                (Moved::Block4k, Tuned::Lz4) | (Moved::SmallBuffers, Tuned::Durable)
            );
            assert_eq!(OOC_ARMS.contains(&arm), shown, "{arm} under a bound");
            let third = crate::env::memory_bytes().unwrap() / 3;
            let want = if moved == Moved::Cache256 {
                256 << 20
            } else {
                third
            };
            assert_eq!(cache(&*e), want, "{arm}");
            drop(e);
            // RocksDB sizes the memtable's arena blocks from its buffer.
            let got: Vec<(String, String)> = rocks_options(&dir)
                .into_iter()
                .filter(|(k, v)| base.get(k) != Some(v) && k != "arena_block_size")
                .collect();
            let want = moves.iter().find(|(m, _)| *m == moved).unwrap().1;
            let want: Vec<(String, String)> = want
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            assert_eq!(got, want, "{arm}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The buffered comparators are the durable ones with commits that do
    /// not reach the device, and what a sync decides: `rocksdb-tuned-nosync`
    /// is `rocksdb-tuned` in every option but the sync and the logs recycled,
    /// and `lmdb-nosync` is `lmdb` with `NO_SYNC` over its flags. The
    /// roster's LMDB writes through its map as well, which only a commit with
    /// no sync gains by.
    #[cfg(all(feature = "lmdb", feature = "rocksdb"))]
    #[test]
    fn the_buffered_comparators_differ_from_the_durable_ones_in_the_sync() {
        assert_eq!(guarantee("rocksdb-tuned-nosync"), Some(Guarantee::Buffered));
        assert!(ARMS.contains(&"rocksdb-tuned-nosync"));
        assert!(!ARMS.contains(&"rocksdb-nosync"));
        let root = std::env::temp_dir().join(format!("supdb-bench-nosync-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let durable = Rocks::create_tuned(&root.join("rocksdb-tuned")).unwrap();
        let buffered = Rocks::create_tuned_nosync(&root.join("rocksdb-tuned-nosync")).unwrap();
        assert_eq!(durable.name(), "rocksdb-tuned");
        assert_eq!(buffered.name(), "rocksdb-tuned-nosync");
        assert!(durable.features().durable_commit);
        assert!(!buffered.features().durable_commit);
        assert_eq!(
            Features {
                durable_commit: true,
                ..buffered.features()
            },
            durable.features()
        );
        assert_eq!(
            (buffered.tuned, buffered.drain),
            (durable.tuned, durable.drain)
        );
        let d = Lmdb::create(&root.join("lmdb"), 1).unwrap();
        let b = Lmdb::create_nosync(&root.join("lmdb-nosync"), 1).unwrap();
        assert_eq!(d.name(), "lmdb");
        assert_eq!(b.name(), "lmdb-nosync");
        assert!(!b.features().durable_commit);
        assert_eq!(b.env_flags() ^ d.env_flags(), heed::EnvFlags::NO_SYNC);
        let m = Lmdb::create_nosync_writemap(&root.join("mapped"), 1).unwrap();
        assert_eq!(m.name(), "lmdb-nosync-writemap");
        assert_eq!(m.env_flags() ^ b.env_flags(), heed::EnvFlags::WRITE_MAP);
        assert_eq!(guarantee(m.name()), Some(Guarantee::Buffered));
        assert!(ARMS.contains(&m.name()) && !ARMS.contains(&b.name()));
        // It writes pages where they are mapped and makes no call for them.
        assert_eq!(
            Features {
                write_calls: true,
                ..m.features()
            },
            b.features()
        );
        drop(m);
        drop((durable, buffered, d, b));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The buffered group is defined by what it gives up: an arm that
    /// commits durably does not belong in it, whatever its row says.
    #[test]
    fn durability_is_an_axis_the_matching_checks() {
        let buffered = Features {
            durable_commit: false,
            transactions: false,
            checksums: false,
            reopen_for_write: true,
            read_your_writes: true,
            ordered_scan: true,
            write_calls: true,
        };
        let durable = Features {
            durable_commit: true,
            ..buffered
        };
        assert_eq!(durable.unmatched(&buffered), vec!["durable_commit"]);
        assert!(buffered.unmatched(&buffered).is_empty());
    }

    /// A pass drops its first store, removes the directory and opens a
    /// second at the same path, so every arm's drop must close what it
    /// opened. heed keeps each environment in a registry of its own until
    /// asked to close it, and the LMDB arm never asked: its second open got
    /// the first store back, deleted from the directory and still mapped, so
    /// LMDB's shuffled load and lag sweep ran over its ordered load's tree,
    /// and every store it opened held its disk until the run exited.
    #[test]
    fn a_store_reopened_where_its_predecessor_was_is_a_fresh_store() {
        let root = std::env::temp_dir().join(format!("supdb-bench-reopen-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        // Sixteen bytes and a hundred, the suite's shape, which is the only
        // one the `faster` arm's fixed-size records take.
        let (k, v) = (b"k000000000000001".as_slice(), [7u8; 100]);
        for arm in every_arm() {
            let dir = root.join(arm);
            std::fs::create_dir_all(&dir).unwrap();
            let mut e = open(arm, &dir, 1).unwrap();
            e.write_batch(&[(k, &v)]).unwrap();
            e.sync().unwrap();
            assert_eq!(e.get(k).unwrap(), v.len(), "{arm}: the first store");
            drop(e);
            std::fs::remove_dir_all(&dir).unwrap();
            #[cfg(target_os = "linux")]
            {
                let held: Vec<_> = std::fs::read_dir("/proc/self/fd")
                    .unwrap()
                    .filter_map(|f| std::fs::read_link(f.ok()?.path()).ok())
                    .filter(|p| p.starts_with(&dir))
                    .collect();
                assert!(held.is_empty(), "{arm}: dropped and still open: {held:?}");
            }
            std::fs::create_dir_all(&dir).unwrap();
            let mut e = open(arm, &dir, 1).unwrap();
            assert_eq!(
                e.get(k).unwrap(),
                0,
                "{arm}: the second store read the first's key"
            );
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The cipher arms are `supdb` under a cipher, and each of the two
    /// shapes they are priced against differs from `supdb-cipher` in its
    /// one option: `supdb-cipherlog` loads an ordered run through the log
    /// (`direct_ingest` off), `supdb-ciphernoauto` keeps the compact form's
    /// controller out (`zpages_under_cipher`). A store under a cipher keeps
    /// its plaintext in memory files, which Linux alone has.
    #[cfg(all(target_os = "linux", feature = "cipher"))]
    #[test]
    fn the_cipher_arms_differ_from_supdb_cipher_in_their_one_option() {
        let root =
            std::env::temp_dir().join(format!("supdb-bench-cipherarms-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let arm = |name: &str, f: fn(&Path) -> Res<Supdb>| {
            let d = root.join(name);
            std::fs::create_dir_all(&d).unwrap();
            let a = f(&d).unwrap();
            assert_eq!(a.name(), name);
            a
        };
        let plain = arm("supdb", Supdb::create);
        let cipher = arm("supdb-cipher", Supdb::create_cipher);
        let log = arm("supdb-cipherlog", Supdb::create_cipherlog);
        let noauto = arm("supdb-ciphernoauto", Supdb::create_ciphernoauto);
        let zblock = arm("supdb-cipherzpages", Supdb::create_cipher_zpages);
        let zstride = arm("supdb-cipherzstride", Supdb::create_cipher_zstride);
        let o = |a: &Supdb| a.db.as_ref().unwrap().options().clone();
        let (p, c, l) = (o(&plain), o(&cipher), o(&log));
        let z = &c;
        assert!(
            !o(&noauto).zpages_under_cipher,
            "supdb-ciphernoauto leaves the controller out"
        );
        let (zb, zs) = (o(&zblock), o(&zstride));
        // The store's options give the cipher to the store, which holds it
        // where the options do not (`Db::cipher_counts` answers for it).
        let under = |a: &Supdb| a.db.as_ref().unwrap().cipher_counts().is_some();
        assert!(!under(&plain), "supdb is in the clear");
        for (name, a) in [
            ("supdb-cipher", &cipher),
            ("supdb-cipherlog", &log),
            ("supdb-cipherzpages", &zblock),
            ("supdb-cipherzstride", &zstride),
        ] {
            assert!(under(a), "{name}: under a cipher");
        }
        // The forced arms: the form at every build, in the coding each
        // names, and nothing else of `supdb-cipher` moved.
        for (name, f) in [("supdb-cipherzpages", &zb), ("supdb-cipherzstride", &zs)] {
            assert_eq!(f.zpages, supdb::ZPages::Always, "{name}: the form forced");
            assert!(
                !f.zpages_stride_room,
                "{name}: no room asked of a forced form"
            );
            assert_eq!(f.direct_ingest, c.direct_ingest, "{name}");
            assert_eq!(f.scan_cache_bytes, c.scan_cache_bytes, "{name}");
        }
        assert_eq!(zb.zpages_stride, supdb::ZStride::Off, "supdb-cipherzpages");
        assert_eq!(
            zs.zpages_stride,
            supdb::ZStride::Forced,
            "supdb-cipherzstride"
        );
        for name in ["supdb-cipherzpages", "supdb-cipherzstride"] {
            assert_eq!(guarantee(name), guarantee("supdb-cipher"), "{name}");
        }
        assert_eq!(
            c.direct_ingest, p.direct_ingest,
            "supdb-cipher keeps supdb's ordered ingest"
        );
        assert!(p.direct_ingest, "supdb's ordered loads go to a run");
        assert!(
            c.zpages_under_cipher,
            "supdb-cipher lets the controller in, as the engine ships"
        );
        assert!(!l.direct_ingest, "supdb-cipherlog loads through the log");
        assert_eq!(
            l.zpages_under_cipher, c.zpages_under_cipher,
            "supdb-cipherlog"
        );
        // The controller's arm with its builds ahead's line as it was:
        // its sibling but for the one option.
        let landmodel = arm(
            "supdb-cipherautolandmodel",
            Supdb::create_cipherauto_landmodel,
        );
        assert!(
            under(&landmodel),
            "supdb-cipherautolandmodel: under a cipher"
        );
        let m = o(&landmodel);
        assert!(m.zpages_under_cipher, "supdb-cipherautolandmodel");
        assert!(
            z.zpages_land_cache_pct > 0 && m.zpages_land_cache_pct == 0,
            "supdb-cipherautolandmodel starts its builds ahead by the controller's budget alone"
        );
        assert_eq!(m.zpages_land_pct, z.zpages_land_pct);
        assert_eq!(
            guarantee("supdb-cipherautolandmodel"),
            guarantee("supdb-cipher")
        );
        drop(landmodel);
        let apart = arm(
            "supdb-cipherautomergeapart",
            Supdb::create_cipherauto_mergeapart,
        );
        assert!(under(&apart), "supdb-cipherautomergeapart: under a cipher");
        let a = o(&apart);
        assert!(a.zpages_under_cipher, "supdb-cipherautomergeapart");
        assert!(
            z.merge_read_ahead_cipher > 0 && a.merge_read_ahead_cipher == 0,
            "supdb-cipherautomergeapart asks nothing ahead of its merges' walks"
        );
        assert_eq!(a.zpages_land_cache_pct, z.zpages_land_cache_pct);
        assert_eq!(
            guarantee("supdb-cipherautomergeapart"),
            guarantee("supdb-cipher")
        );
        drop(apart);
        let stream = arm(
            "supdb-cipherautomergestream",
            Supdb::create_cipherauto_mergestream,
        );
        assert!(
            under(&stream),
            "supdb-cipherautomergestream: under a cipher"
        );
        let m = o(&stream);
        assert!(m.zpages_under_cipher, "supdb-cipherautomergestream");
        // What it changes is the cipher's, which the options hand to the
        // store: the arm's policy, held to the cipher it makes below
        // (`the_dirkey_arm_asks_the_kernel_and_the_cipher_arms_a_cipher`).
        assert!(
            !cipher.cipher_merge_stream && stream.cipher_merge_stream,
            "supdb-cipherautomergestream reads its merges' inputs beside the cache"
        );
        assert_eq!(m.merge_read_ahead_cipher, z.merge_read_ahead_cipher);
        assert_eq!(
            guarantee("supdb-cipherautomergestream"),
            guarantee("supdb-cipher")
        );
        drop(stream);
        let flat = arm(
            "supdb-cipherautoaheadflat",
            Supdb::create_cipherauto_aheadflat,
        );
        assert!(under(&flat), "supdb-cipherautoaheadflat: under a cipher");
        let f = o(&flat);
        assert!(
            z.merge_ahead_shares && !f.merge_ahead_shares,
            "supdb-cipherautoaheadflat asks its merges' windows whole"
        );
        assert_eq!(f.merge_read_ahead_cipher, z.merge_read_ahead_cipher);
        assert_eq!(
            guarantee("supdb-cipherautoaheadflat"),
            guarantee("supdb-cipher")
        );
        drop(flat);
        drop((plain, cipher, log, zblock, zstride));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The arms' encryption by their policy's two switches: the dirkey arm's
    /// store asks the kernel (`supdb-dirkey` opens only on a filesystem that
    /// encrypts, so no test here opens it), the cipher arms' a cipher with
    /// their cache, and the rest nothing.
    #[test]
    #[cfg(feature = "cipher")]
    fn the_dirkey_arm_asks_the_kernel_and_the_cipher_arms_a_cipher() {
        use supdb::Encryption;
        let encryption_of =
            |k, c, b, s| encryption_of(k, c, b, s).expect("a build with the cipher");
        assert!(matches!(
            encryption_of(true, false, 0, CipherShape::default()),
            Encryption::Kernel(_)
        ));
        assert!(matches!(
            encryption_of(true, true, 0, CipherShape::default()),
            Encryption::Kernel(_)
        ));
        assert!(matches!(
            encryption_of(false, true, 0, CipherShape::default()),
            Encryption::Cipher(_)
        ));
        assert!(matches!(
            encryption_of(false, true, 64 << 20, CipherShape::default()),
            Encryption::Cipher(_)
        ));
        assert!(matches!(
            encryption_of(false, false, 0, CipherShape::default()),
            Encryption::None
        ));
        // The merges' reads beside the cache are the cipher's knob.
        let beside = |e: Encryption| match e {
            Encryption::Cipher(c) => c.merges_beside_cache_set(),
            _ => false,
        };
        assert!(beside(encryption_of(
            false,
            true,
            0,
            CipherShape { merge_stream: true }
        )));
        assert!(!beside(encryption_of(
            false,
            true,
            0,
            CipherShape::default()
        )));
        // And the bound reaches the store: `supdb-cipher64`'s cache is its
        // policy's sixty-four mebibytes, `supdb-cipher`'s the engine's own.
        // The stores are opened where a store under a cipher can be, which
        // is Linux, with the memory files its plaintext is kept in.
        #[cfg(target_os = "linux")]
        {
            let root =
                std::env::temp_dir().join(format!("supdb-bench-encryption-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            let budget = |name: &str, f: fn(&Path) -> Res<Supdb>| {
                let d = root.join(name);
                std::fs::create_dir_all(&d).unwrap();
                let a = f(&d).unwrap();
                assert_eq!(a.name(), name);
                a.db.as_ref().unwrap().cipher_counts().unwrap().cache.budget
            };
            assert_eq!(budget("supdb-cipher64", Supdb::create_cipher64), 64 << 20);
            // Opened for its name; its budget is the room's, of any size the
            // floor allows, sixty-four mebibytes among them.
            let _ = budget("supdb-cipher", Supdb::create_cipher);
            let _ = std::fs::remove_dir_all(&root);
        }
        // `supdb-cipher`'s is the engine's own: the cipher its policy makes
        // sets no size, so its cache follows the room, where
        // `supdb-cipher64`'s sets its policy's. Held by the cipher and not
        // by the budget beside a store opened for the comparison: the
        // budget is a reading of the room, shared between the stores of
        // the process that follow it, so another test's store under a
        // cipher open in the same instant halved it -- 6.8 GB against 13.5
        // in a gate's bench group, where the two were held within a
        // quarter of each other. A store keeps no cipher in its options
        // past its open, so the cipher is the policy's.
        let size = |cache: u64| match encryption_of(false, true, cache, CipherShape::default()) {
            Encryption::Cipher(c) => c.cache_bytes_set(),
            _ => panic!("a cipher"),
        };
        assert_eq!(size(0), None, "supdb-cipher's cache follows the room");
        assert_eq!(
            size(64 << 20),
            Some(64 << 20),
            "supdb-cipher64's is its policy's"
        );
    }

    /// A suite built without the `cipher` feature links the engine as it
    /// ships, which has no cipher: a cipher arm is refused by name, and the
    /// arms that are not under one open as they do in every build.
    #[test]
    #[cfg(not(feature = "cipher"))]
    fn a_cipher_arm_is_refused_by_a_build_without_the_cipher() {
        use supdb::Encryption;
        let e = encryption_of(false, true, 0, CipherShape::default()).err();
        assert_eq!(e.as_deref(), Some(CIPHER_REFUSED));
        assert!(CIPHER_REFUSED.contains("`--features cipher`"));
        assert!(matches!(
            encryption_of(true, true, 0, CipherShape::default()),
            Ok(Encryption::Kernel(_))
        ));
        assert!(matches!(
            encryption_of(false, false, 0, CipherShape::default()),
            Ok(Encryption::None)
        ));
        let root = std::env::temp_dir().join(format!("supdb-bench-refused-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let e = Supdb::create_cipher(&root).err().expect("refused");
        assert!(e.contains(CIPHER_REFUSED), "{e}");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// FASTER's arm takes the suite's record alone: a roster over the long
    /// keys or over values of another length leaves it out and nothing
    /// else, says so with why, and the suite's records leave the roster
    /// whole.
    #[test]
    fn only_fasters_arm_refuses_the_long_keys_and_other_values() {
        use crate::workload::KeyShape;
        for shape in [KeyShape::Numbered, KeyShape::Ids] {
            assert!(ARMS.iter().all(|a| takes_record(a, shape.key_len(), 100)));
            assert!(left_out(shape.key_len(), 100).is_empty());
        }
        for (key, value) in [(KeyShape::Long.key_len(), 100), (16, 1024)] {
            let refused: Vec<&str> = ARMS
                .iter()
                .copied()
                .filter(|a| !takes_record(a, key, value))
                .collect();
            assert!(
                refused.iter().all(|a| a.starts_with("faster")),
                "{refused:?}"
            );
            let said = left_out(key, value);
            assert_eq!(
                said.iter().map(|(a, _)| a.as_str()).collect::<Vec<_>>(),
                refused,
                "the row says what the roster left out"
            );
            for (_, why) in &said {
                assert!(
                    why.contains(&format!("these are {key} and {value}")),
                    "{why}"
                );
            }
        }
        assert!(!takes_record("faster", KeyShape::Long.key_len(), 100));
    }

    /// `supdb-cursor` is `supdb` with its scans held as cursors: named,
    /// durable like `supdb`, opened under its name by the dispatch, over a
    /// `supdb` store of the default policy, and its scans -- the writer's
    /// handle's and a thread's -- are made through a cursor and hand over
    /// what the default's do, which the counters a pairing prints say, and
    /// the default's none.
    #[test]
    fn the_cursor_arm_differs_from_supdb_in_how_a_scan_is_handed_over_alone() {
        let root = std::env::temp_dir().join(format!("supdb-bench-cursor-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let at = |name: &str| {
            let d = root.join(name);
            std::fs::create_dir_all(&d).unwrap();
            d
        };
        let mut arm = SupdbCursor::create(&at("arm")).unwrap();
        let mut base = Supdb::create(&at("base")).unwrap();
        assert_eq!(arm.name(), "supdb-cursor");
        assert_eq!(base.name(), "supdb");
        assert_eq!(arm.inner.name(), "supdb", "the default arm's store inside");
        assert_eq!(guarantee("supdb-cursor"), guarantee("supdb"));
        assert_eq!(arm.features(), base.features());
        assert_eq!(
            open("supdb-cursor", &at("opened"), 1).unwrap().name(),
            "supdb-cursor"
        );
        let value = [7u8; 100];
        let keys: Vec<[u8; 16]> = (0..5_000u64)
            .map(|i| {
                let mut k = [0u8; 16];
                crate::workload::db_key_into(i, &mut k);
                k
            })
            .collect();
        let engines: [&mut dyn Engine; 2] = [&mut arm, &mut base];
        for e in engines {
            for chunk in keys.chunks(1_000) {
                let items: Vec<(&[u8], &[u8])> =
                    chunk.iter().map(|k| (&k[..], &value[..])).collect();
                e.write_batch(&items).unwrap();
            }
            e.sync().unwrap();
        }
        let mut scans = 0f64;
        for k in keys.iter().step_by(97) {
            for n in [1, 100, 2_000] {
                assert_eq!(arm.range(k, n).unwrap(), base.range(k, n).unwrap());
                scans += 1.0;
            }
        }
        let count = |e: &dyn Engine, name: &str| {
            e.counters()
                .iter()
                .find(|(n, _)| *n == name)
                .map_or(0.0, |c| c.1)
        };
        assert_eq!(count(&arm, "cursor_scans"), scans, "every scan");
        assert_eq!(count(&base, "cursor_scans"), 0.0, "the default's path");
        let mut handle_scans = 0f64;
        let mut got = [0usize; 2];
        let engines: [&dyn Engine; 2] = [&arm, &base];
        for (i, e) in engines.into_iter().enumerate() {
            let mut r = (e.thread_reader().unwrap())().unwrap();
            for k in keys.iter().step_by(101) {
                got[i] += r.range(k, 100).unwrap();
                handle_scans += (i == 0) as u8 as f64;
            }
            drop(r);
        }
        assert_eq!(got[0], got[1], "the threads' scans hand over the same");
        assert_eq!(count(&arm, "cursor_scans_threads"), handle_scans);
        assert_eq!(count(&base, "cursor_scans_threads"), 0.0);
        drop((arm, base));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// `supdb-nocacheordread` is the nocache policy with `ordread` alone
    /// set over `supdb-nocache`: named, durable like it, opened under its
    /// name by the dispatch, and opened on options that differ from
    /// `supdb-nocache`'s in `point_via_ord` alone among the read path's and
    /// the policy's. And the path is taken: the
    /// same keys written and read through each, the arm's reads are
    /// answered through the partition's ordered index and the base's are
    /// not, and the counters a pairing prints say so, for the writer's
    /// handle and for the handles a threaded pass hands its threads.
    #[test]
    fn the_ordread_arm_differs_from_nocache_in_the_partition_read_path_alone() {
        let root = std::env::temp_dir().join(format!("supdb-bench-ordread-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let new = |name: &str, arm: bool| {
            let d = root.join(name);
            std::fs::create_dir_all(&d).unwrap();
            if arm {
                Supdb::create_nocache_ordread(&d)
            } else {
                Supdb::create_nocache(&d)
            }
            .unwrap()
        };
        let (mut arm, mut base) = (new("arm", true), new("base", false));
        assert_eq!(arm.name(), "supdb-nocacheordread");
        assert_eq!(base.name(), "supdb-nocache");
        assert_eq!(guarantee("supdb-nocacheordread"), Some(Guarantee::Durable));
        assert_eq!(
            guarantee("supdb-nocacheordread"),
            guarantee("supdb-nocache")
        );
        assert!(arm.ordread && !base.ordread);
        // The policy: every flag the arm could have set beside its own.
        assert_eq!(arm.partition, base.partition, "the row's shape");
        assert_eq!(arm.drain, base.drain);
        assert_eq!(arm.durable, base.durable, "the row's guarantee");
        assert_eq!(arm.block_cache, base.block_cache);
        assert!(!arm.block_cache, "the nocache policy");
        assert_eq!(arm.budget, base.budget);
        assert_eq!(arm.advice, base.advice);
        assert_eq!(arm.features(), base.features());
        assert!(!arm.lazyforms);
        let (a, b) = (
            arm.db.as_ref().unwrap().options(),
            base.db.as_ref().unwrap().options(),
        );
        assert!(a.point_via_ord && !b.point_via_ord, "the one option");
        assert_eq!(a.scan_block_cache, b.scan_block_cache);
        assert_eq!(a.scan_cache_bytes, b.scan_cache_bytes);
        assert_eq!(a.read_advice, b.read_advice);
        assert_eq!(a.inline_bytes, b.inline_bytes);
        assert_eq!(a.partition_bytes, b.partition_bytes);
        assert_eq!(a.seal_bytes, b.seal_bytes);
        assert_eq!(a.compact, b.compact);
        assert_eq!(a.promote, b.promote);
        assert_eq!(a.sync, b.sync);
        assert_eq!(a.upkeep, b.upkeep);
        assert_eq!(a.publish_in_background, b.publish_in_background);
        // The default is untouched: the shipping arm reads as it always did.
        assert!(!supdb::Options::default().point_via_ord);

        // The path is taken by the arm and by nothing else. Keys of the
        // suite's shape, in key order, drained into a partition.
        let value = [7u8; 100];
        let keys: Vec<[u8; 16]> = (0..20_000u64)
            .map(|i| {
                let mut k = [0u8; 16];
                crate::workload::db_key_into(i, &mut k);
                k
            })
            .collect();
        for e in [&mut arm, &mut base] {
            for chunk in keys.chunks(1_000) {
                let items: Vec<(&[u8], &[u8])> =
                    chunk.iter().map(|k| (&k[..], &value[..])).collect();
                e.write_batch(&items).unwrap();
            }
            e.sync().unwrap();
            assert!(e.db.as_ref().unwrap().levels().0 >= 1, "a partition");
        }
        let (mut reads, absent) = (0f64, [0xffu8; 16]);
        for k in keys.iter().step_by(7) {
            assert_eq!(arm.get(k).unwrap(), value.len());
            assert_eq!(base.get(k).unwrap(), value.len());
            reads += 1.0;
        }
        assert_eq!(arm.get(&absent).unwrap(), 0);
        assert_eq!(base.get(&absent).unwrap(), 0);
        reads += 1.0;
        let count = |e: &Supdb, name: &str| {
            e.counters()
                .iter()
                .find(|(n, _)| *n == name)
                .unwrap_or_else(|| panic!("no counter {name}"))
                .1
        };
        assert_eq!(count(&arm, "ord_point_reads"), reads, "every read");
        assert_eq!(count(&arm, "ord_point_declined"), 0.0);
        assert_eq!(count(&base, "ord_point_reads"), 0.0, "the default's path");
        assert_eq!(count(&base, "ord_point_declined"), 0.0);
        assert_eq!(count(&arm, "ord_point_reads_threads"), 0.0, "no handle yet");

        // The handles a threaded pass hands its threads count apart, and
        // what each answered reaches the store's counters when it is
        // dropped, so the threaded cells of a pairing print whether they
        // took the path. A handle on each store reads the same keys, and
        // the writer's own words stay where they were.
        let handle_reads = (keys.iter().step_by(11).count() + 1) as f64;
        for e in [&arm, &base] {
            let mut r = (e.thread_reader().unwrap())().unwrap();
            for k in keys.iter().step_by(11) {
                assert_eq!(r.get(k).unwrap(), value.len());
            }
            assert_eq!(r.get(&absent).unwrap(), 0);
            drop(r);
        }
        assert_eq!(count(&arm, "ord_point_reads_threads"), handle_reads);
        assert_eq!(count(&arm, "ord_point_declined_threads"), 0.0);
        assert_eq!(count(&base, "ord_point_reads_threads"), 0.0);
        assert_eq!(count(&base, "ord_point_declined_threads"), 0.0);
        assert_eq!(count(&arm, "ord_point_reads"), reads, "the writer's own");
        drop(arm);
        drop(base);
        // The dispatch opens the arm by its name.
        let opened = root.join("open");
        std::fs::create_dir_all(&opened).unwrap();
        let e = open("supdb-nocacheordread", &opened, 1).unwrap();
        assert_eq!(e.name(), "supdb-nocacheordread", "the dispatch");
        drop(e);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// `supdb-nocachezpages` is the nocache policy with `zpages` alone set
    /// over `supdb-nocache`: named, durable like it, opened under its name
    /// by the dispatch, and opened on options that differ from
    /// `supdb-nocache`'s in `Options::zpages` alone, the floor under which
    /// a partition is left raw included. And the form
    /// is used: the same keys written and read through each, the arm's
    /// partition is given its form file by its `sync` and its reads are
    /// answered from it, the base's are not, for the writer's own handle
    /// and for the handles a threaded pass hands its threads, whose counts
    /// are in the store's after they are dropped.
    #[test]
    fn the_zpages_arm_differs_from_nocache_in_the_option_alone() {
        let root = std::env::temp_dir().join(format!("supdb-bench-zpages-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let new = |name: &str, arm: bool| {
            let d = root.join(name);
            std::fs::create_dir_all(&d).unwrap();
            if arm {
                Supdb::create_nocache_zpages(&d)
            } else {
                Supdb::create_nocache(&d)
            }
            .unwrap()
        };
        let (mut arm, mut base) = (new("arm", true), new("base", false));
        assert_eq!(arm.name(), "supdb-nocachezpages");
        assert_eq!(base.name(), "supdb-nocache");
        assert_eq!(guarantee("supdb-nocachezpages"), Some(Guarantee::Durable));
        assert_eq!(guarantee("supdb-nocachezpages"), guarantee("supdb-nocache"));
        assert!(arm.zpages && !base.zpages);
        // The policy: every flag the arm could have set beside its own.
        assert_eq!(arm.partition, base.partition, "the row's shape");
        assert_eq!(arm.drain, base.drain);
        assert_eq!(arm.durable, base.durable, "the row's guarantee");
        assert_eq!(arm.block_cache, base.block_cache);
        assert!(!arm.block_cache, "the nocache policy");
        assert_eq!(arm.budget, base.budget);
        assert_eq!(arm.advice, base.advice);
        assert_eq!(arm.features(), base.features());
        assert!(!arm.ordread && !arm.lazyforms);
        let (a, b) = (
            arm.db.as_ref().unwrap().options(),
            base.db.as_ref().unwrap().options(),
        );
        assert!(
            a.zpages == supdb::ZPages::Always && b.zpages == supdb::ZPages::Auto,
            "the one option: forced against the controller the default carries"
        );
        assert_eq!(a.zpages_min_bytes, b.zpages_min_bytes, "the engine's floor");
        assert_eq!(
            a.zpages_drop_behind, b.zpages_drop_behind,
            "the drop behind the build"
        );
        assert!(a.zpages_drop_behind, "the engine's own, on");
        assert_eq!(a.point_via_ord, b.point_via_ord);
        assert_eq!(a.scan_block_cache, b.scan_block_cache);
        assert_eq!(a.scan_cache_bytes, b.scan_cache_bytes);
        assert_eq!(a.read_advice, b.read_advice);
        assert_eq!(a.inline_bytes, b.inline_bytes);
        assert_eq!(a.partition_bytes, b.partition_bytes);
        assert_eq!(a.seal_bytes, b.seal_bytes);
        assert_eq!(a.compact, b.compact);
        assert_eq!(a.promote, b.promote);
        assert_eq!(a.sync, b.sync);
        assert_eq!(a.upkeep, b.upkeep);
        assert_eq!(a.publish_in_background, b.publish_in_background);
        // The default is the controller's, and the shipping arm carries it.
        assert_eq!(supdb::Options::default().zpages, supdb::ZPages::Auto);
        let shipping = {
            let d = root.join("shipping");
            std::fs::create_dir_all(&d).unwrap();
            Supdb::create(&d).unwrap()
        };
        assert!(!shipping.zpages && !shipping.zpages_off);
        assert_eq!(
            shipping.db.as_ref().unwrap().options().zpages,
            supdb::ZPages::Auto
        );
        drop(shipping);

        // The form is used by the arm and by nothing else. Keys of the
        // suite's shape in key order, drained into a partition, and enough
        // of them to stand over the floor a partition is left raw under.
        let value = [7u8; 100];
        let keys: Vec<[u8; 16]> = (0..30_000u64)
            .map(|i| {
                let mut k = [0u8; 16];
                crate::workload::db_key_into(i, &mut k);
                k
            })
            .collect();
        for e in [&mut arm, &mut base] {
            for chunk in keys.chunks(1_000) {
                let items: Vec<(&[u8], &[u8])> =
                    chunk.iter().map(|k| (&k[..], &value[..])).collect();
                e.write_batch(&items).unwrap();
            }
            e.sync().unwrap();
            assert!(e.db.as_ref().unwrap().levels().0 >= 1, "a partition");
        }
        let (az, bz) = (arm.zpages_state().unwrap(), base.zpages_state().unwrap());
        assert!(az.forced && !bz.forced, "{az:?} {bz:?}");
        assert!(
            az.partitions >= 1 && az.form_files == az.partitions && az.small == 0,
            "every partition has its form file when the sync returns: {az:?}"
        );
        assert_eq!((bz.form_files, bz.small), (0, 0), "{bz:?}");
        // The directory holds the form files and no other file of the
        // form, which is what a pass asks of it.
        assert_eq!((az.files, az.stray), (az.form_files, 0), "{az:?}");
        assert_eq!((bz.files, bz.stray), (0, 0), "{bz:?}");
        // And the count sees a file that is not a live form file's, of either
        // kind: a whole one nobody claims, and a build's temp name.
        let (whole, temp) = (
            arm.path.join("zpg-00000999-0000000000000999.zpg"),
            arm.path.join("zpg-00000999-0000000000000999.zpg.tmp"),
        );
        std::fs::write(&whole, b"nobody's").unwrap();
        std::fs::write(&temp, b"half a build").unwrap();
        let planted = arm.zpages_state().unwrap();
        assert_eq!(
            (planted.files, planted.stray),
            (az.files + 1, 1),
            "{planted:?}"
        );
        std::fs::remove_file(&whole).unwrap();
        std::fs::remove_file(&temp).unwrap();
        let (mut reads, absent) = (0f64, [0xffu8; 16]);
        for k in keys.iter().step_by(7) {
            assert_eq!(arm.get(k).unwrap(), value.len());
            assert_eq!(base.get(k).unwrap(), value.len());
            reads += 1.0;
        }
        assert_eq!(arm.get(&absent).unwrap(), 0);
        assert_eq!(base.get(&absent).unwrap(), 0);
        let count = |e: &Supdb, name: &str| {
            e.counters()
                .iter()
                .find(|(n, _)| *n == name)
                .unwrap_or_else(|| panic!("no counter {name}"))
                .1
        };
        // A key the segment's Bloom rules out never reaches the partition's
        // read, so the absent key is in the count when the filter lets it
        // through and not when it does not.
        let served = count(&arm, "zpage_reads");
        assert!(
            served == reads || served == reads + 1.0,
            "{served} of {reads}"
        );
        assert_eq!(count(&arm, "zpage_rawserves"), 0.0, "none left raw");
        assert_eq!(count(&arm, "zpage_fallbacks"), 0.0, "none refused");
        assert_eq!(count(&arm, "zpage_forced"), 1.0);
        assert_eq!(count(&arm, "zpage_form_files_at_end"), az.form_files as f64);
        assert_eq!(count(&base, "zpage_forced"), 0.0);
        for name in [
            "zpage_reads",
            "zpage_rawserves",
            "zpage_builds",
            "zpage_form_files_at_end",
        ] {
            assert_eq!(count(&base, name), 0.0, "the default's path: {name}");
        }
        assert_eq!(count(&arm, "zpage_builds"), az.form_files as f64);

        // The handles a threaded pass hands its threads count on their
        // slots, which a handle's drop leaves where they are: the counters
        // read after a pass carry the whole of it.
        let handle_reads = keys.iter().step_by(11).count() as f64;
        for e in [&arm, &base] {
            let mut r = (e.thread_reader().unwrap())().unwrap();
            for k in keys.iter().step_by(11) {
                assert_eq!(r.get(k).unwrap(), value.len());
            }
            drop(r);
        }
        assert_eq!(count(&arm, "zpage_reads"), served + handle_reads);
        assert_eq!(count(&base, "zpage_reads"), 0.0);
        // A scan's walk of the partition is served by its form file, and
        // counted as such; the base's is nobody's to count.
        assert_eq!(arm.range(&keys[0], 10).unwrap(), 10 * value.len());
        assert_eq!(count(&arm, "zpage_scans"), 1.0);
        assert_eq!(count(&arm, "zpage_raw_scans"), 0.0);
        assert_eq!(count(&base, "zpage_scans"), 0.0);
        assert_eq!(count(&base, "zpage_raw_scans"), 0.0);
        drop(arm);
        drop(base);
        // The dispatch opens the arm by its name.
        let opened = root.join("open");
        std::fs::create_dir_all(&opened).unwrap();
        let e = open("supdb-nocachezpages", &opened, 1).unwrap();
        assert_eq!(e.name(), "supdb-nocachezpages", "the dispatch");
        drop(e);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// What the arm's state says of a store whose form file a check refused: the
    /// refusal that reads it is tested on states it is handed, and this is
    /// the state a real engine hands it. A page of a form file is damaged
    /// before anything reads it; the read that meets it falls back to the raw
    /// form and answers right, and the state counts that read as raw and the
    /// form file as out of service, then the reads after it as raw too.
    #[test]
    fn the_arms_state_says_what_a_damaged_form_file_did() {
        let root =
            std::env::temp_dir().join(format!("supdb-bench-zdamaged-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let mut arm = Supdb::create_nocache_zpages(&root).unwrap();
        let value = [7u8; 100];
        let keys: Vec<[u8; 16]> = (0..30_000u64)
            .map(|i| {
                let mut k = [0u8; 16];
                crate::workload::db_key_into(i, &mut k);
                k
            })
            .collect();
        for chunk in keys.chunks(1_000) {
            let items: Vec<(&[u8], &[u8])> = chunk.iter().map(|k| (&k[..], &value[..])).collect();
            arm.write_batch(&items).unwrap();
        }
        arm.sync().unwrap();
        let whole = arm.zpages_state().unwrap();
        assert!(whole.form_files >= 1 && whole.form_files == whole.partitions);
        assert_eq!((whole.damaged, whole.raw), (0, 0), "{whole:?}");
        // The first page of every form file, one byte changed under the file
        // the store holds mapped: the page's CRC no longer holds, and no
        // read has verified it yet.
        let mut changed = 0;
        for e in std::fs::read_dir(&root).unwrap().flatten() {
            let path = e.path();
            if path.extension().is_some_and(|x| x == "zpg") {
                use std::os::unix::fs::FileExt;
                let f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
                f.write_all_at(&[0xA5], 200).unwrap();
                changed += 1;
            }
        }
        assert_eq!(changed, whole.form_files);
        // The read is answered, from the raw form, and counted as that.
        assert_eq!(arm.get(&keys[0]).unwrap(), value.len());
        let hurt = arm.zpages_state().unwrap();
        assert_eq!((hurt.damaged, hurt.raw), (1, 1), "{hurt:?}");
        assert_eq!(hurt.reads, whole.reads, "no read was served by the form");
        // The form file is out of service from then on: the next read of the
        // partition is raw too, without a check failing again.
        assert_eq!(arm.get(&keys[1]).unwrap(), value.len());
        let after = arm.zpages_state().unwrap();
        assert_eq!((after.damaged, after.raw), (1, 2), "{after:?}");
        drop(arm);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// `supdb-nocacheautozpageseager` is `supdb-nocache` with the eager
    /// entry and nothing else: named, durable like its base, the form the
    /// controller's by the engine's own options, and every other option
    /// the base's.
    #[test]
    fn the_controller_arms_differ_from_the_controllers_in_their_option_alone() {
        let root = std::env::temp_dir().join(format!("supdb-bench-zarms-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let new = |name: &str, make: fn(&Path) -> Res<Supdb>| {
            let d = root.join(name);
            std::fs::create_dir_all(&d).unwrap();
            make(&d).unwrap()
        };
        let base = new("base", Supdb::create_nocache);
        assert_eq!(base.name(), "supdb-nocache");
        let b = base.db.as_ref().unwrap().options();
        // And the eager arm: the same base, its one option the entry.
        assert!(!supdb::Options::default().zpages_build_eager);
        let eager = new("eager", Supdb::create_nocache_auto_zpages_eager);
        assert_eq!(eager.name(), "supdb-nocacheautozpageseager");
        assert_eq!(guarantee(eager.name()), guarantee(base.name()));
        assert!(eager.zpages_auto && eager.zpages_buildeager);
        assert_eq!(eager.block_cache, base.block_cache);
        assert_eq!(eager.features(), base.features());
        let e = eager.db.as_ref().unwrap().options();
        assert!(
            e.zpages_build_eager && !b.zpages_build_eager,
            "the one option"
        );
        assert_eq!(e.zpages, b.zpages);
        assert_eq!(
            (e.zpages_warm, e.zpages_eager, e.zpages_memo),
            (b.zpages_warm, b.zpages_eager, b.zpages_memo)
        );
        drop(eager);
        drop(base);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The arms that name the controller are their bases' shape, since
    /// the controller is the engine's default, and the arm that prices
    /// the controller is the raw form's, `supdb-nozpages`, which differs
    /// from `supdb` in the second form alone: named, durable, in both
    /// rosters in the controller arm's place, and opened by the dispatch.
    #[test]
    fn each_auto_arm_is_its_base_and_the_nozpages_arm_differs_in_the_form_alone() {
        let root =
            std::env::temp_dir().join(format!("supdb-bench-autoarms-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let new = |name: &str, make: fn(&Path) -> Res<Supdb>| {
            let d = root.join(name);
            std::fs::create_dir_all(&d).unwrap();
            make(&d).unwrap()
        };
        {
            let (name, make, base_name, base_make) = (
                "supdb-cache64tofitautozpages",
                Supdb::create_cache64_tofit_auto_zpages as fn(&Path) -> Res<Supdb>,
                "supdb-cache64tofit",
                Supdb::create_cache64_tofit as fn(&Path) -> Res<Supdb>,
            );
            let arm = new(name, make);
            let base = new(base_name, base_make);
            assert_eq!(arm.name(), name);
            assert_eq!(base.name(), base_name);
            assert_eq!(guarantee(name), Some(Guarantee::Durable));
            assert_eq!(guarantee(name), guarantee(base_name));
            let (a, b) = (
                arm.db.as_ref().unwrap().options(),
                base.db.as_ref().unwrap().options(),
            );
            assert_eq!(a.zpages, supdb::ZPages::Auto);
            assert_eq!(b.zpages, supdb::ZPages::Auto, "the default's own");
            assert!(arm.zpages_auto && !base.zpages_auto && !arm.zpages && !arm.zpages_off);
            assert_eq!(arm.block_cache, base.block_cache);
            assert_eq!(a.scan_block_cache, b.scan_block_cache);
            assert_eq!(arm.partition, base.partition);
            assert_eq!(arm.drain, base.drain);
            assert_eq!(arm.durable, base.durable);
            assert_eq!(arm.budget, base.budget);
            assert_eq!(arm.advice, base.advice);
            assert_eq!(arm.features(), base.features());
            let state = arm.zpages_state().unwrap();
            assert!(state.auto && !state.forced, "{state:?}");
            let state = base.zpages_state().unwrap();
            assert!(state.auto && !state.forced, "{state:?}");
            let d = root.join(format!("{name}-dispatch"));
            std::fs::create_dir_all(&d).unwrap();
            let opened = open(name, &d, 1).unwrap();
            assert_eq!(opened.name(), name);
        }
        let raw = new("supdb-nozpages", Supdb::create_nozpages);
        let base = new("supdb-base", Supdb::create);
        assert_eq!(raw.name(), "supdb-nozpages");
        assert_eq!(base.name(), "supdb");
        assert_eq!(guarantee("supdb-nozpages"), Some(Guarantee::Durable));
        assert!(ARMS.contains(&"supdb-nozpages") && OOC_ARMS.contains(&"supdb-nozpages"));
        let (a, b) = (
            raw.db.as_ref().unwrap().options(),
            base.db.as_ref().unwrap().options(),
        );
        assert_eq!(a.zpages, supdb::ZPages::Off);
        assert_eq!(b.zpages, supdb::ZPages::Auto);
        assert!(raw.zpages_off && !raw.zpages_auto && !raw.zpages && !base.zpages_off);
        assert_eq!(raw.block_cache, base.block_cache);
        assert_eq!(a.scan_block_cache, b.scan_block_cache);
        assert_eq!(raw.partition, base.partition);
        assert_eq!(raw.drain, base.drain);
        assert_eq!(raw.durable, base.durable);
        assert_eq!(raw.budget, base.budget);
        assert_eq!(raw.advice, base.advice);
        assert_eq!(raw.features(), base.features());
        let state = raw.zpages_state().unwrap();
        assert!(!state.auto && !state.forced, "{state:?}");
        let state = base.zpages_state().unwrap();
        assert!(state.auto && !state.forced, "{state:?}");
        let d = root.join("supdb-nozpages-dispatch");
        std::fs::create_dir_all(&d).unwrap();
        assert_eq!(
            open("supdb-nozpages", &d, 1).unwrap().name(),
            "supdb-nozpages"
        );
        drop(raw);
        drop(base);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The combined arm with the raw drop differs from its base in the
    /// drop's option alone, and opens under its name; the drop waits for
    /// the install, as the engine's default does.
    #[test]
    fn the_auto_drop_arm_differs_from_its_base_in_the_drop_alone() {
        let root = std::env::temp_dir().join(format!("supdb-bench-zdrop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (name, base_name) = (
            "supdb-cache64tofitautozpagesdrop",
            "supdb-cache64tofitautozpages",
        );
        let d = root.join(name);
        std::fs::create_dir_all(&d).unwrap();
        let arm = Supdb::create_cache64_tofit_auto_zpages_drop(&d).unwrap();
        let bd = root.join(base_name);
        std::fs::create_dir_all(&bd).unwrap();
        let base = Supdb::create_cache64_tofit_auto_zpages(&bd).unwrap();
        assert_eq!(arm.name(), name);
        assert_eq!(base.name(), base_name);
        assert_eq!(guarantee(arm.name()), guarantee(base.name()));
        let (a, b) = (
            arm.db.as_ref().unwrap().options(),
            base.db.as_ref().unwrap().options(),
        );
        assert!(a.zpages_drop_raw, "{name}: the drop's option");
        assert_eq!(
            (a.zpages, a.scan_cache_bytes, a.forms_to_fit),
            (b.zpages, b.scan_cache_bytes, b.forms_to_fit),
            "{name}: the rest as {base_name}'s"
        );
        drop(arm);
        drop(base);
        let od = root.join(format!("{name}-open"));
        std::fs::create_dir_all(&od).unwrap();
        assert_eq!(open(name, &od, 1).unwrap().name(), name);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The controller's shift arms -- the builds ahead at landing by
    /// percent, the writer's reads out of the census, the residency bar
    /// kept past the line -- differ from their bases in their own option alone, and
    /// open under their names. The arms name their percent, none by default,
    /// as they name the raw drop; the land at 50 is the shape the engine
    /// ships under `Auto`, `supdb-cache64tofit`'s.
    #[test]
    fn the_auto_shift_arms_differ_from_their_bases_in_their_option_alone() {
        let root = std::env::temp_dir().join(format!("supdb-bench-zshift-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let o = supdb::Options::default();
        assert_eq!(
            (
                o.zpages_land_pct,
                o.zpages_writer_census,
                o.zpages_attach_eager,
                o.zpages_land_cold_past
            ),
            (50, true, true, true)
        );
        type Shape = (u32, bool, bool, bool);
        let shape = |s: &Supdb| -> Shape {
            let o = s.db.as_ref().unwrap().options();
            (
                o.zpages_land_pct,
                o.zpages_writer_census,
                o.zpages_attach_eager,
                o.zpages_land_cold_past,
            )
        };
        let base_drop = Supdb::create_cache64_tofit_auto_zpages_drop as fn(&Path) -> Res<Supdb>;
        let base_land50 = Supdb::create_cache64_tofit as fn(&Path) -> Res<Supdb>;
        type Make = Box<dyn Fn(&Path) -> Res<Supdb>>;
        let mut cases: Vec<(&str, Make, &str, Shape)> = vec![
            (
                "supdb-cache64tofitautozpagesdropnowritercensus",
                Box::new(Supdb::create_cache64_tofit_auto_zpages_drop_no_writer_census),
                "supdb-cache64tofitautozpagesdrop",
                (0, false, true, true),
            ),
            (
                "supdb-cache64tofitautozpagesdropland50coldskip",
                Box::new(Supdb::create_cache64_tofit_auto_zpages_drop_land50_cold_skip),
                "supdb-cache64tofit",
                (50, true, true, false),
            ),
        ];
        for pct in [25u32, 75, 100] {
            let name: &'static str =
                Box::leak(format!("supdb-cache64tofitautozpagesdropland{pct}").into_boxed_str());
            cases.push((
                name,
                Box::new(move |p: &Path| Supdb::create_cache64_tofit_auto_zpages_drop_land(p, pct)),
                "supdb-cache64tofitautozpagesdrop",
                (pct, true, true, true),
            ));
        }
        for (name, make, base_name, want) in cases {
            let d = root.join(name);
            std::fs::create_dir_all(&d).unwrap();
            let arm = make(&d).unwrap();
            let bd = root.join(format!("{name}-base"));
            std::fs::create_dir_all(&bd).unwrap();
            let base = if base_name == "supdb-cache64tofitautozpagesdrop" {
                base_drop(&bd).unwrap()
            } else {
                base_land50(&bd).unwrap()
            };
            assert_eq!(arm.name(), name);
            assert_eq!(base.name(), base_name);
            assert_eq!(guarantee(arm.name()), guarantee(base.name()));
            assert_eq!(shape(&arm), want, "{name}: its option");
            let (a, b) = (
                arm.db.as_ref().unwrap().options(),
                base.db.as_ref().unwrap().options(),
            );
            assert_eq!(
                (
                    a.zpages,
                    a.zpages_drop_raw,
                    a.scan_cache_bytes,
                    a.forms_to_fit
                ),
                (
                    b.zpages,
                    b.zpages_drop_raw,
                    b.scan_cache_bytes,
                    b.forms_to_fit
                ),
                "{name}: the rest as {base_name}'s"
            );
            let differ = [
                a.zpages_land_pct != b.zpages_land_pct,
                a.zpages_writer_census != b.zpages_writer_census,
                a.zpages_attach_eager != b.zpages_attach_eager,
                a.zpages_land_cold_past != b.zpages_land_cold_past,
            ];
            assert_eq!(
                differ.iter().filter(|d| **d).count(),
                1,
                "{name}: one option apart from {base_name}"
            );
            drop(arm);
            drop(base);
            let od = root.join(format!("{name}-open"));
            std::fs::create_dir_all(&od).unwrap();
            assert_eq!(open(name, &od, 1).unwrap().name(), name);
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The arms here are named as themselves,
    /// opened by that name, and differ from `supdb` in their one option.
    #[test]
    fn the_memory_arms_differ_from_supdb_in_their_option_alone() {
        let root = std::env::temp_dir().join(format!("supdb-bench-memarms-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = |n: &str| {
            let d = root.join(n);
            std::fs::create_dir_all(&d).unwrap();
            d
        };
        let base = Supdb::create(&dir("base")).unwrap();
        let b = base.db.as_ref().unwrap().options();
        for arm in ["supdb-nofitshort", "supdb-bglow"] {
            assert_eq!(
                open(arm, &dir(&format!("{arm}-open")), 1).unwrap().name(),
                arm
            );
            assert_eq!(guarantee(arm), guarantee("supdb"), "{arm}");
            assert!(!ARMS.contains(&arm) && !OOC_ARMS.contains(&arm), "{arm}");
        }
        let short = Supdb::create_nofitshort(&dir("short")).unwrap();
        {
            {
                let z = Supdb::create_bglow(&dir("bglow")).unwrap();
                assert_eq!(z.features(), base.features());
                let o = z.db.as_ref().unwrap().options();
                assert_eq!(b.background_io, supdb::BackgroundIo::Normal);
                assert_eq!(o.background_io, supdb::BackgroundIo::Low);
                assert_eq!(
                    (
                        o.zpages,
                        o.zpages_build_at_finish,
                        o.merge_bytes_cap,
                        o.upkeep
                    ),
                    (
                        b.zpages,
                        b.zpages_build_at_finish,
                        b.merge_bytes_cap,
                        b.upkeep
                    )
                );
            }
            {
                let z = Supdb::create_zhotline(&dir("zhotline")).unwrap();
                assert_eq!(z.name(), "supdb-zhotline");
                assert_eq!(z.features(), base.features());
                let o = z.db.as_ref().unwrap().options();
                assert!(!o.zpages_hot_raw_slack && b.zpages_hot_raw_slack);
            }
            {
                let z = Supdb::create_zhotgrowth5(&dir("zhotgrowth5")).unwrap();
                assert_eq!(z.name(), "supdb-zhotgrowth5");
                assert_eq!(z.features(), base.features());
                let o = z.db.as_ref().unwrap().options();
                assert_eq!((o.zpages_hot_growth_pct, b.zpages_hot_growth_pct), (5, 10));
            }
            {
                let z = Supdb::with_policy(
                    &dir("zhotfillquiet"),
                    Policy {
                        zhotfillquiet: true,
                        ..Policy::default()
                    },
                )
                .unwrap();
                assert_eq!(z.name(), "supdb-zhotfillquiet");
                assert_eq!(z.features(), base.features());
                let o = z.db.as_ref().unwrap().options();
                assert!(o.zpages_hot_fill_quiet && !b.zpages_hot_fill_quiet);
            }
            {
                let z = Supdb::with_policy(
                    &dir("copyspan"),
                    Policy {
                        copyspan: true,
                        ..Policy::default()
                    },
                )
                .unwrap();
                assert_eq!(z.name(), "supdb-copyspan");
                assert_eq!(z.features(), base.features());
                let o = z.db.as_ref().unwrap().options();
                assert!(o.copy_prefetch_span && !b.copy_prefetch_span);
            }
            {
                let z = Supdb::with_policy(
                    &dir("copythree"),
                    Policy {
                        copythree: true,
                        ..Policy::default()
                    },
                )
                .unwrap();
                assert_eq!(z.name(), "supdb-copythree");
                assert_eq!(z.features(), base.features());
                let o = z.db.as_ref().unwrap().options();
                assert!(!o.copy_packed && b.copy_packed);
            }
            {
                let z = Supdb::with_policy(
                    &dir("frozencount"),
                    Policy {
                        frozencount: true,
                        ..Policy::default()
                    },
                )
                .unwrap();
                assert_eq!(z.name(), "supdb-frozencount");
                assert_eq!(z.features(), base.features());
                let o = z.db.as_ref().unwrap().options();
                assert!(o.frozen_bytes == usize::MAX && b.frozen_bytes == 0);
                let z = Supdb::with_policy(
                    &dir("noroom"),
                    Policy {
                        noroom: true,
                        ..Policy::default()
                    },
                )
                .unwrap();
                assert_eq!(z.name(), "supdb-noroom");
                assert_eq!(z.features(), base.features());
                let o = z.db.as_ref().unwrap().options();
                assert!(!o.seal_room && b.seal_room);
                let z = Supdb::with_policy(
                    &dir("heldpartfrozencount"),
                    Policy {
                        durable: false,
                        held: true,
                        frozencount: true,
                        ..Policy::default()
                    },
                )
                .unwrap();
                assert_eq!(z.name(), "supdb-heldpartfrozencount");
                assert_eq!(z.db.as_ref().unwrap().options().frozen_bytes, usize::MAX);
            }
            {
                let z = Supdb::with_policy(
                    &dir("applydeaf"),
                    Policy {
                        applydeaf: true,
                        ..Policy::default()
                    },
                )
                .unwrap();
                assert_eq!(z.name(), "supdb-applydeaf");
                assert_eq!(z.features(), base.features());
                let o = z.db.as_ref().unwrap().options();
                assert!(!o.settle_apply_looks && b.settle_apply_looks);
                let z = Supdb::with_policy(
                    &dir("heldpartapplydeaf"),
                    Policy {
                        durable: false,
                        held: true,
                        applydeaf: true,
                        ..Policy::default()
                    },
                )
                .unwrap();
                assert_eq!(z.name(), "supdb-heldpartapplydeaf");
                assert!(!z.db.as_ref().unwrap().options().settle_apply_looks);
            }
            {
                let z = Supdb::with_policy(
                    &dir("settleconvertquiet"),
                    Policy {
                        settleconvertquiet: true,
                        ..Policy::default()
                    },
                )
                .unwrap();
                assert_eq!(z.name(), "supdb-settleconvertquiet");
                assert_eq!(z.features(), base.features());
                let o = z.db.as_ref().unwrap().options();
                assert!(!o.settle_convert_fills && b.settle_convert_fills);
                let z = Supdb::with_policy(
                    &dir("ingestsettleconvertquiet"),
                    Policy {
                        partition: false,
                        durable: false,
                        settleconvertquiet: true,
                        ..Policy::default()
                    },
                )
                .unwrap();
                assert_eq!(z.name(), "supdb-ingestsettleconvertquiet");
                assert!(!z.db.as_ref().unwrap().options().settle_convert_fills);
                let z = Supdb::with_policy(
                    &dir("heldpartsettleconvertquiet"),
                    Policy {
                        durable: false,
                        held: true,
                        settleconvertquiet: true,
                        ..Policy::default()
                    },
                )
                .unwrap();
                assert_eq!(z.name(), "supdb-heldpartsettleconvertquiet");
                assert!(!z.db.as_ref().unwrap().options().settle_convert_fills);
                let z = Supdb::with_policy(
                    &dir("heldnfsettleconvertquiet"),
                    Policy {
                        partition: false,
                        durable: false,
                        held: true,
                        noframes: true,
                        settleconvertquiet: true,
                        ..Policy::default()
                    },
                )
                .unwrap();
                assert_eq!(z.name(), "supdb-heldnfsettleconvertquiet");
                assert!(!z.db.as_ref().unwrap().options().settle_convert_fills);
            }
            {
                let z = Supdb::with_policy(
                    &dir("identityblob"),
                    Policy {
                        identityblob: true,
                        ..Policy::default()
                    },
                )
                .unwrap();
                assert_eq!(z.name(), "supdb-identityblob");
                assert_eq!(z.features(), base.features());
                let o = z.db.as_ref().unwrap().options();
                assert!(!o.identity_by_keys && b.identity_by_keys);
            }
            {
                let z = Supdb::with_policy(
                    &dir("convert16"),
                    Policy {
                        convert16: true,
                        ..Policy::default()
                    },
                )
                .unwrap();
                assert_eq!(z.name(), "supdb-convert16");
                assert_eq!(z.features(), base.features());
                let o = z.db.as_ref().unwrap().options();
                assert!(o.forms_convert_from == 0 && b.forms_convert_from == 4);
            }
            {
                let z = Supdb::with_policy(
                    &dir("settlebuildsfiled"),
                    Policy {
                        settlebuildsfiled: true,
                        ..Policy::default()
                    },
                )
                .unwrap();
                assert_eq!(z.name(), "supdb-settlebuildsfiled");
                assert_eq!(z.features(), base.features());
                let o = z.db.as_ref().unwrap().options();
                assert!(o.forms_settle_builds_filed && !b.forms_settle_builds_filed);
            }
            {
                let z = Supdb::create_zfilterahead(&dir("zfilterahead")).unwrap();
                assert_eq!(z.name(), "supdb-zfilterahead");
                assert_eq!(z.features(), base.features());
                let o = z.db.as_ref().unwrap().options();
                assert!(o.zpages_filter_ahead && !b.zpages_filter_ahead);
            }
            {
                let z = Supdb::create_znofilter(&dir("znofilter")).unwrap();
                assert_eq!(z.name(), "supdb-znofilter");
                assert_eq!(z.features(), base.features());
                let o = z.db.as_ref().unwrap().options();
                assert!(!o.zpages_point_filter && b.zpages_point_filter);
            }
            {
                let z = Supdb::create_settlelazyraw(&dir("settlelazyraw")).unwrap();
                assert_eq!(z.name(), "supdb-settlelazyraw");
                assert_eq!(z.features(), base.features());
                let o = z.db.as_ref().unwrap().options();
                assert!(o.settle_lazy_raw && !b.settle_lazy_raw);
            }
            {
                let z = Supdb::create_rewarmtrim(&dir("rewarmtrim")).unwrap();
                assert_eq!(z.name(), "supdb-rewarmtrim");
                assert_eq!(z.features(), base.features());
                let o = z.db.as_ref().unwrap().options();
                assert!(o.zpages_rewarm_trims && !b.zpages_rewarm_trims);
            }
            {
                let z = Supdb::create_onefile(&dir("onefile")).unwrap();
                assert_eq!(z.name(), "supdb-onefile");
                assert_eq!(z.features(), base.features());
                assert!(z.db.as_ref().unwrap().options().one_file);
                let z = Supdb::create_ingest_onefile(&dir("ingestonefile")).unwrap();
                assert_eq!(z.name(), "supdb-ingestonefile");
                assert!(z.db.as_ref().unwrap().options().one_file);
                // And under a cipher, the envelopes in the data file.
                #[cfg(all(target_os = "linux", feature = "cipher"))]
                {
                    let z = Supdb::create_cipher_onefile(&dir("cipheronefile")).unwrap();
                    assert_eq!(z.name(), "supdb-cipheronefile");
                    let o = z.db.as_ref().unwrap().options();
                    assert!(o.one_file && o.zpages_under_cipher);
                    assert!(z.db.as_ref().unwrap().stats().one.is_some());
                    let z =
                        Supdb::create_ingest_cipherauto_onefile(&dir("ingestcipherautoonefile"))
                            .unwrap();
                    assert_eq!(z.name(), "supdb-ingestcipherautoonefile");
                    assert!(z.db.as_ref().unwrap().options().one_file);
                }
                // The strict flush, differing from the default, which is
                // answered once its seal's files are written, by that alone.
                {
                    let z = Supdb::create_drainstrict(&dir("drainstrict")).unwrap();
                    assert_eq!(z.name(), "supdb-drainstrict");
                    assert_eq!(z.features(), base.features());
                    let o = z.db.as_ref().unwrap().options();
                    assert!(!o.drain_answers_readable && b.drain_answers_readable);
                    let drain = |o: &supdb::Options| o.drain_names_partition;
                    assert_eq!(drain(o), drain(b));
                    let arm = z.name();
                    assert_eq!(
                        open(arm, &dir(&format!("{arm}-open")), 1).unwrap().name(),
                        arm
                    );
                    assert_eq!(guarantee(arm), guarantee("supdb"), "{arm}");
                }
                // A buffered drain that pays the sync it owes beside its
                // seal, pinned on, differing from its sibling by that alone.
                let sib = Supdb::create_ingest(&dir("ingestsib")).unwrap();
                {
                    let (z, s, arm, on) = (
                        Supdb::create_ingest_syncbeside(&dir("ingestsyncbeside")).unwrap(),
                        &sib,
                        "supdb-ingestsyncbeside",
                        true,
                    );
                    assert_eq!(z.name(), arm);
                    assert_eq!(z.features(), s.features(), "{arm}");
                    let o = z.db.as_ref().unwrap().options();
                    let so = s.db.as_ref().unwrap().options();
                    assert_eq!(o.drain_syncs_beside, on, "{arm}");
                    assert!(so.drain_syncs_beside, "the engine's default pays beside");
                    assert_eq!(o.drain_answers_readable, so.drain_answers_readable, "{arm}");
                    assert_eq!(
                        open(arm, &dir(&format!("{arm}-open")), 1).unwrap().name(),
                        arm
                    );
                    assert_eq!(guarantee(arm), guarantee(s.name()), "{arm}");
                }
                for (z, s, arm) in [
                    (
                        Supdb::create_runcreate(&dir("runcreate")).unwrap(),
                        &base,
                        "supdb-runcreate",
                    ),
                    (
                        Supdb::create_ingest_runcreate(&dir("ingestruncreate")).unwrap(),
                        &sib,
                        "supdb-ingestruncreate",
                    ),
                ] {
                    assert_eq!(z.name(), arm);
                    assert_eq!(z.features(), s.features(), "{arm}");
                    let o = z.db.as_ref().unwrap().options();
                    let so = s.db.as_ref().unwrap().options();
                    assert!(!o.run_spare, "{arm}");
                    assert!(so.run_spare, "the engine's default");
                    assert_eq!(
                        o.close_readable_inline, so.close_readable_inline,
                        "{arm}: the arm differs in the run's file alone"
                    );
                    assert_eq!(
                        open(arm, &dir(&format!("{arm}-open")), 1).unwrap().name(),
                        arm
                    );
                    assert_eq!(guarantee(arm), guarantee(s.name()), "{arm}");
                }
            }
            {
                let z = Supdb::create_formsoffbuilt(&dir("formsoffbuilt")).unwrap();
                assert_eq!(z.name(), "supdb-formsoffbuilt");
                assert_eq!(z.features(), base.features());
                let o = z.db.as_ref().unwrap().options();
                assert!(o.scan_forms_off_counts_built && !b.scan_forms_off_counts_built);
            }
            {
                let z = Supdb::create_formson(&dir("formson")).unwrap();
                assert_eq!(z.name(), "supdb-formson");
                assert_eq!(z.features(), base.features());
                let o = z.db.as_ref().unwrap().options();
                assert!(!o.scan_forms_off_unreused && b.scan_forms_off_unreused);
            }
            {
                let z = Supdb::with_policy(
                    &dir("zbulknoahead"),
                    Policy {
                        zbulknoahead: true,
                        ..Policy::default()
                    },
                )
                .unwrap();
                assert_eq!(z.name(), "supdb-zbulknoahead");
                assert_eq!(z.features(), base.features());
                let o = z.db.as_ref().unwrap().options();
                assert!(!o.zpages_bulk_ahead && b.zpages_bulk_ahead);
            }
            {
                let z = Supdb::with_policy(
                    &dir("zbulkaheadwithin"),
                    Policy {
                        zbulkaheadwithin: true,
                        ..Policy::default()
                    },
                )
                .unwrap();
                assert_eq!(z.name(), "supdb-zbulkaheadwithin");
                assert_eq!(z.features(), base.features());
                let o = z.db.as_ref().unwrap().options();
                assert!(o.zpages_bulk_ahead_within && !b.zpages_bulk_ahead_within);
                assert!(o.zpages_bulk_ahead);
            }
            {
                let z = Supdb::create_nopacesyncs(&dir("nopacesyncs")).unwrap();
                assert_eq!(z.name(), "supdb-nopacesyncs");
                assert_eq!(z.features(), base.features());
                let o = z.db.as_ref().unwrap().options();
                assert!(o.upkeep_pace_syncs_bp == 0 && b.upkeep_pace_syncs_bp > 0);
            }
            {
                let z = Supdb::create_pacesyncs5(&dir("pacesyncs5")).unwrap();
                assert_eq!(z.name(), "supdb-pacesyncs5");
                assert_eq!(z.features(), base.features());
                let o = z.db.as_ref().unwrap().options();
                assert!(o.upkeep_pace_syncs_bp == 5 && b.upkeep_pace_syncs_bp == 25);
            }
            {
                let z = Supdb::create_oocz(&dir("oocz")).unwrap();
                assert_eq!(z.name(), "supdb-oocz");
                assert_eq!(z.features(), base.features());
                let o = z.db.as_ref().unwrap().options();
                assert!(o.out_of_core_installed && !b.out_of_core_installed);
            }
            {
                let z = Supdb::create_walprefill(&dir("walprefill")).unwrap();
                assert_eq!(z.name(), "supdb-walprefill");
                assert_eq!(z.features(), base.features());
                let o = z.db.as_ref().unwrap().options();
                assert!(o.wal_ahead_bytes == 0 && b.wal_ahead_bytes > 0);
            }
            {
                // The stride form's default, read as one tuple of the seven
                // options it is: the form, the room, the conversion, the
                // dropped file asked back, the hot-raw policy beside the
                // form, the builder's turn at a job's end and the crossing's
                // ask for raw pages.
                use supdb::ZStride::{Chosen, Forced, Off};
                let seven = |o: &supdb::Options| {
                    (
                        o.zpages_stride,
                        o.zpages_stride_room,
                        o.zpages_stride_convert,
                        o.zpages_ask_dropped,
                        o.zpages_hot_raw_beside_stride,
                        o.zpages_drive_at_job_end,
                        o.zpages_cross_asks_raw,
                    )
                };
                // `supdb` is the engine's, whatever it ships; `supdb-zblock`
                // is every one off; and each arm priced over that one is it
                // with the options its name says.
                let engine = seven(&supdb::Options::default());
                assert_eq!(seven(b), engine);
                // And the two beside them, the second drop of the ordered
                // indexes and a conversion's file dropped and asked back.
                let two = |o: &supdb::Options| (o.zpages_drop_again, o.zpages_convert_drops_output);
                assert_eq!(two(b), two(&supdb::Options::default()));
                type Make = fn(&Path) -> Res<Supdb>;
                type Seven = (supdb::ZStride, bool, bool, bool, bool, bool, bool);
                type Arm = (&'static str, Make, Seven);
                let arms: [Arm; 16] = [
                    (
                        "supdb-zblock",
                        Supdb::create_zblock,
                        (Off, false, false, false, false, false, false),
                    ),
                    (
                        "supdb-zstride",
                        Supdb::create_zstride,
                        (Forced, false, false, false, false, false, false),
                    ),
                    (
                        "supdb-zstrideroom",
                        Supdb::create_zstride_room,
                        (Forced, true, false, false, false, false, false),
                    ),
                    (
                        "supdb-zstrideconv",
                        Supdb::create_zstride_conv,
                        (Chosen, false, true, false, false, false, false),
                    ),
                    (
                        "supdb-zstrideroomconv",
                        Supdb::create_zstride_room_conv,
                        (Forced, true, true, false, false, false, false),
                    ),
                    (
                        "supdb-zstrideroomconvask",
                        Supdb::create_zstride_room_conv_ask,
                        (Forced, true, true, true, false, false, false),
                    ),
                    (
                        "supdb-zstrideroomconvaskhot",
                        Supdb::create_zstride_room_conv_ask_hot,
                        (Forced, true, true, true, true, false, false),
                    ),
                    (
                        "supdb-zstrideall",
                        Supdb::create_zstride_all,
                        (Forced, true, true, true, true, true, true),
                    ),
                    (
                        "supdb-zaskdropped",
                        Supdb::create_zaskdropped,
                        (Off, false, false, true, false, false, false),
                    ),
                    (
                        "supdb-zdriveend",
                        Supdb::create_zdriveend,
                        (Off, false, false, false, false, true, false),
                    ),
                    (
                        "supdb-zcrossraw",
                        Supdb::create_zcrossraw,
                        (Off, false, false, false, false, false, true),
                    ),
                    (
                        "supdb-zloadend",
                        Supdb::create_zloadend,
                        (Off, false, false, true, false, true, true),
                    ),
                    (
                        "supdb-znoaskdropped",
                        Supdb::create_znoaskdropped,
                        (Off, false, false, false, false, true, true),
                    ),
                    (
                        "supdb-znodriveend",
                        Supdb::create_znodriveend,
                        (Off, false, false, true, false, false, true),
                    ),
                    (
                        "supdb-znocrossraw",
                        Supdb::create_znocrossraw,
                        (Off, false, false, true, false, true, false),
                    ),
                    // The engine's own arm, which pins none of them.
                    ("supdb", Supdb::create, engine),
                ];
                for (name, make, want) in arms {
                    let z = make(&dir(&name.replace('-', ""))).unwrap();
                    assert_eq!(z.name(), name);
                    assert_eq!(z.features(), base.features(), "{name}");
                    let o = z.db.as_ref().unwrap().options();
                    assert_eq!(seven(o), want, "{name}");
                    assert!(o.zpages == b.zpages, "{name}");
                    assert!(o.zpages_hot_raw == b.zpages_hot_raw, "{name}");
                    let beside = if name == "supdb" {
                        two(b)
                    } else {
                        (false, false)
                    };
                    assert_eq!(two(o), beside, "{name}");
                }
                // The second drop of a served partition's ordered index, on
                // the block form's engine and on the stride form's with
                // every option of it.
                let z = Supdb::create_zdropagain(&dir("zdropagain")).unwrap();
                assert_eq!(z.name(), "supdb-zdropagain");
                assert_eq!(z.features(), base.features());
                let o = z.db.as_ref().unwrap().options();
                assert_eq!(two(o), (true, false));
                assert_eq!(seven(o), (Off, false, false, false, false, false, false));
                let z = Supdb::create_zstride_all_dropagain(&dir("zstridealldropagain")).unwrap();
                assert_eq!(z.name(), "supdb-zstridealldropagain");
                assert_eq!(z.features(), base.features());
                let o = z.db.as_ref().unwrap().options();
                assert!(o.zpages_drop_again);
                assert_eq!(seven(o), (Forced, true, true, true, true, true, true));
                assert!(!o.zpages_convert_drops_output);
                // A conversion's file dropped as it is written and asked
                // back, on the stride form's arm without the second drop,
                // and with it, which is the engine's own.
                let z = Supdb::create_zstride_all_cdrop(&dir("zstrideallcdrop")).unwrap();
                assert_eq!(z.name(), "supdb-zstrideallcdrop");
                assert_eq!(z.features(), base.features());
                let o = z.db.as_ref().unwrap().options();
                assert!(o.zpages_convert_drops_output && !o.zpages_drop_again);
                assert_eq!(seven(o), (Forced, true, true, true, true, true, true));
                assert!(b.zpages_convert_drops_output && b.zpages_drop_again);
                assert_eq!(seven(b), (Forced, true, true, true, true, true, true));
                assert!(!b.zpages_stride_sparse);
                // The sparse form on the engine's arm: the one option, and
                // every other the engine's.
                let z = Supdb::create_zsparse(&dir("zsparse")).unwrap();
                assert_eq!(z.name(), "supdb-zsparse");
                assert_eq!(z.features(), base.features());
                let o = z.db.as_ref().unwrap().options();
                assert!(o.zpages_stride_sparse);
                let d = supdb::Options::default();
                assert_eq!(
                    (
                        two(o),
                        o.zpages_stride,
                        o.zpages_stride_room,
                        o.zpages_stride_convert
                    ),
                    (
                        (d.zpages_drop_again, d.zpages_convert_drops_output),
                        d.zpages_stride,
                        d.zpages_stride_room,
                        d.zpages_stride_convert
                    )
                );
                assert!(o.zpages_stride_sparse_waits && d.zpages_stride_sparse_waits);
                // And its ask made at the build: the one option more.
                let z = Supdb::create_zsparse_build(&dir("zsparsebuild")).unwrap();
                assert_eq!(z.name(), "supdb-zsparsebuild");
                assert_eq!(z.features(), base.features());
                let o = z.db.as_ref().unwrap().options();
                assert!(o.zpages_stride_sparse && !o.zpages_stride_sparse_waits);
                assert_eq!(
                    (
                        o.zpages_stride,
                        o.zpages_stride_room,
                        o.zpages_stride_convert
                    ),
                    (
                        d.zpages_stride,
                        d.zpages_stride_room,
                        d.zpages_stride_convert
                    )
                );
                assert!(!o.zpages_stride_step_direct && !o.zpages_cursor_steps);
                // Its walks stepping a key by the field: the one option
                // more again, and the cursor's steps not with it.
                let z = Supdb::create_zsparse_build_step(&dir("zsparsebuildstep")).unwrap();
                assert_eq!(z.name(), "supdb-zsparsebuildstep");
                assert_eq!(z.features(), base.features());
                let o = z.db.as_ref().unwrap().options();
                assert!(o.zpages_stride_sparse && !o.zpages_stride_sparse_waits);
                assert!(o.zpages_stride_step_direct && !d.zpages_stride_step_direct);
                assert_eq!(o.zpages_cursor_steps, d.zpages_cursor_steps);
                // The cursor's steps on the engine's arm: the one option.
                let z = Supdb::create_zcursor_steps(&dir("zcursorsteps")).unwrap();
                assert_eq!(z.name(), "supdb-zcursorsteps");
                assert_eq!(z.features(), base.features());
                let o = z.db.as_ref().unwrap().options();
                assert!(o.zpages_cursor_steps && !d.zpages_cursor_steps);
                // The bounds' two options, each off alone and both.
                for (make, name, heads, lands) in [
                    (
                        Supdb::create_bounds_by_record as fn(&Path) -> Res<Supdb>,
                        "supdb-boundsbyrecord",
                        false,
                        true,
                    ),
                    (
                        Supdb::create_land_bounds_always,
                        "supdb-landboundsalways",
                        true,
                        false,
                    ),
                    (Supdb::create_bounds_old, "supdb-boundsold", false, false),
                ] {
                    let z = make(&dir(name)).unwrap();
                    assert_eq!(z.name(), name);
                    assert_eq!(z.features(), base.features());
                    let o = z.db.as_ref().unwrap().options();
                    assert_eq!(
                        (o.bounds_by_heads, o.land_bounds_read),
                        (heads, lands),
                        "{name}"
                    );
                    assert!(d.bounds_by_heads && d.land_bounds_read);
                    assert_eq!(o.zpages_cursor_steps, d.zpages_cursor_steps, "{name}");
                    assert_eq!(o.merge_parallel, d.merge_parallel, "{name}");
                }
                let z = Supdb::create_quiet0(&dir("quiet0")).unwrap();
                assert_eq!(z.name(), "supdb-quiet0");
                assert_eq!(z.features(), base.features());
                let o = z.db.as_ref().unwrap().options();
                assert!(o.bounds_by_heads && o.land_bounds_read);
                assert_eq!(o.merge_parallel, d.merge_parallel);
                assert_eq!((o.merge_parallel_quiet, d.merge_parallel_quiet), (0, 3));
                assert_eq!(
                    (
                        o.zpages_stride_sparse,
                        o.zpages_stride_sparse_waits,
                        o.zpages_stride_step_direct
                    ),
                    (
                        d.zpages_stride_sparse,
                        d.zpages_stride_sparse_waits,
                        d.zpages_stride_step_direct
                    )
                );
                // The handles' memos in slabs, on the engine's arm and on
                // the stride form's with the second drop.
                assert!(!b.zpages_memo_slab);
                let z = Supdb::create_zmemoslab(&dir("zmemoslab")).unwrap();
                assert_eq!(z.name(), "supdb-zmemoslab");
                assert_eq!(z.features(), base.features());
                let o = z.db.as_ref().unwrap().options();
                assert!(o.zpages_memo_slab && two(o) == two(b));
                assert_eq!(seven(o), seven(b));
                let z = Supdb::create_zstride_all_slab(&dir("zstrideallslab")).unwrap();
                assert_eq!(z.name(), "supdb-zstrideallslab");
                assert_eq!(z.features(), base.features());
                let o = z.db.as_ref().unwrap().options();
                assert!(o.zpages_memo_slab && o.zpages_drop_again);
                assert_eq!(seven(o), (Forced, true, true, true, true, true, true));
            }
        }
        assert_eq!(short.features(), base.features());
        {
            // The sibling beside `supdb-nozpages` differs from it in the
            // fit alone, as `supdb-nofitshort` does from `supdb`.
            let arm = "supdb-nozpagesnofitshort";
            assert_eq!(
                open(arm, &dir(&format!("{arm}-open")), 1).unwrap().name(),
                arm
            );
            assert_eq!(guarantee(arm), guarantee("supdb-nozpages"));
            let (a, z) = (
                Supdb::create_nozpages_nofitshort(&dir("nozshort")).unwrap(),
                Supdb::create_nozpages(&dir("noz")).unwrap(),
            );
            assert_eq!((a.name(), z.name()), (arm, "supdb-nozpages"));
            assert_eq!(a.features(), z.features());
            let (oa, oz) = (
                a.db.as_ref().unwrap().options(),
                z.db.as_ref().unwrap().options(),
            );
            assert!(!oa.forms_fit_when_short && oz.forms_fit_when_short);
            assert_eq!(
                (oa.forms_to_fit, oa.zpages, oa.merge_parallel),
                (oz.forms_to_fit, oz.zpages, oz.merge_parallel)
            );
        }
        {
            let s = short.db.as_ref().unwrap().options();
            assert!(!s.forms_fit_when_short && b.forms_fit_when_short);
            assert_eq!((s.forms_to_fit, s.zpages), (b.forms_to_fit, b.zpages));
        }
        drop((base, short));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_raw_cache_arm_differs_from_the_combined_arm_in_the_cache_reads_alone() {
        let root =
            std::env::temp_dir().join(format!("supdb-bench-cacherawarm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        // Each arm made in a directory of its own: one arm is made twice
        // here, and a store is created only where none stands.
        let made = std::cell::Cell::new(0);
        let new = |name: &str, make: fn(&Path) -> Res<Supdb>| {
            let d = root.join(format!("{name}-{}", made.get()));
            made.set(made.get() + 1);
            std::fs::create_dir_all(&d).unwrap();
            make(&d).unwrap()
        };
        let base = new("base", Supdb::create_cache64_tofit_auto_zpages);
        assert_eq!(base.name(), "supdb-cache64tofitautozpages");
        let b = base.db.as_ref().unwrap().options();
        assert_eq!(b.scan_cache_bytes, 64 << 20);
        for (name, make, budget) in [
            (
                "supdb-cache128tofitautozpages",
                Supdb::create_cache128_tofit_auto_zpages as fn(&Path) -> Res<Supdb>,
                128usize << 20,
            ),
            (
                "supdb-cache256tofitautozpages",
                Supdb::create_cache256_tofit_auto_zpages as fn(&Path) -> Res<Supdb>,
                256usize << 20,
            ),
        ] {
            let arm = new(name, make);
            assert_eq!(arm.name(), name);
            assert_eq!(guarantee(arm.name()), guarantee(base.name()));
            assert_eq!(arm.features(), base.features());
            let g = arm.db.as_ref().unwrap().options();
            assert_eq!(
                g.scan_cache_bytes, budget,
                "{name}: the one option, the budget"
            );
            let mut rest = g.clone();
            rest.scan_cache_bytes = b.scan_cache_bytes;
            assert_eq!(moved_options(&rest, b), [""; 0], "{name}: the rest");
            drop(arm);
        }
        for (name, make, raw) in [
            (
                "supdb-cache64tofitzpages",
                Supdb::create_cache64_tofit_zpages as fn(&Path) -> Res<Supdb>,
                false,
            ),
            (
                "supdb-cache64tofitzpagesrecordraw",
                Supdb::create_cache64_tofit_zpages_record_raw as fn(&Path) -> Res<Supdb>,
                true,
            ),
        ] {
            let arm = new(name, make);
            assert_eq!(arm.name(), name);
            assert_eq!(guarantee(arm.name()), guarantee(base.name()));
            assert_eq!(arm.features(), base.features());
            let g = arm.db.as_ref().unwrap().options();
            assert_eq!(g.zpages, supdb::ZPages::Always, "{name}: the form forced");
            assert_eq!(g.zpages_raw_tails, raw, "{name}: the tails");
            assert!(g.zpages_memo, "{name}: the memo");
            assert_eq!(
                g.forms_trim_bytes, b.forms_trim_bytes,
                "{name}: the trim's stride"
            );
            assert!(supdb::Options::default().zpages_memo);
            assert_eq!(
                (g.scan_cache_bytes, g.forms_to_fit, g.scan_block_cache,),
                (b.scan_cache_bytes, b.forms_to_fit, b.scan_block_cache,),
                "{name}: the rest as the combined arm's"
            );
            drop(arm);
        }
        // The raw pages dropped behind the form: the forced block form's arm
        // but for that one option.
        {
            let name = "supdb-cache64tofitzpagesdrop";
            let hot = new(name, Supdb::create_cache64_tofit_zpages_drop);
            assert_eq!(hot.name(), name);
            assert_eq!(guarantee(hot.name()), guarantee(base.name()));
            assert_eq!(hot.features(), base.features());
            let g = hot.db.as_ref().unwrap().options();
            assert_eq!(g.zpages, supdb::ZPages::Always);
            assert!(g.zpages_drop_raw, "{name}: the raw pages dropped");
            // The engine's settle.
            assert_eq!(
                g.forms_settle_every,
                supdb::Options::default().forms_settle_every,
                "{name}: the settle"
            );
            assert!(supdb::Options::default().zpages_drop_raw);
            assert!(!g.zpages_raw_tails && g.zpages_memo);
            assert_eq!(
                (g.scan_cache_bytes, g.forms_to_fit, g.scan_block_cache,),
                (b.scan_cache_bytes, b.forms_to_fit, b.scan_block_cache,),
                "{name}: the rest as the combined arm's"
            );
            drop(hot);
        }
        // The combined arm with settle-builds: its base's options but for
        // the two, the default pinned on a base pinned without.
        {
            let (name, base_name) = (
                "supdb-cache64tofitautozpagessettlebuilds",
                "supdb-cache64tofitautozpages",
            );
            let arm = new(name, Supdb::create_cache64_tofit_auto_zpages_settlebuilds);
            let base_arm = new(base_name, Supdb::create_cache64_tofit_auto_zpages);
            assert_eq!(arm.name(), name);
            assert_eq!(guarantee(arm.name()), guarantee(base_arm.name()));
            assert_eq!(arm.features(), base_arm.features());
            let (a, o) = (
                arm.db.as_ref().unwrap().options(),
                base_arm.db.as_ref().unwrap().options(),
            );
            assert_eq!(
                (a.forms_settle_every, a.forms_settle_builds),
                (true, true),
                "{name}"
            );
            assert_eq!(
                (o.forms_settle_every, o.forms_settle_builds),
                (false, false),
                "{base_name}"
            );
            assert_eq!(
                (
                    a.scan_cache_bytes,
                    a.zpages,
                    a.sync,
                    a.forms_settle_backlog_pct
                ),
                (
                    o.scan_cache_bytes,
                    o.zpages,
                    o.sync,
                    o.forms_settle_backlog_pct
                ),
                "{name}: the rest as {base_name}'s"
            );
            drop(arm);
            drop(base_arm);
        }
        // The whole raw-tail form with the raw pages dropped: the raw-tail
        // arm's options but for that one.
        let raw = new(
            "supdb-cache64tofitzpagesrecordraw",
            Supdb::create_cache64_tofit_zpages_record_raw,
        );
        let rawdrop = new(
            "supdb-cache64tofitzpagesrecordrawdrop",
            Supdb::create_cache64_tofit_zpages_record_raw_drop,
        );
        assert_eq!(rawdrop.name(), "supdb-cache64tofitzpagesrecordrawdrop");
        assert_eq!(guarantee(rawdrop.name()), guarantee(base.name()));
        assert_eq!(rawdrop.features(), base.features());
        let (r, d) = (
            raw.db.as_ref().unwrap().options(),
            rawdrop.db.as_ref().unwrap().options(),
        );
        assert!(d.zpages_drop_raw && !r.zpages_drop_raw, "the one option");
        assert_eq!(
            (
                d.zpages,
                d.zpages_raw_tails,
                d.zpages_memo,
                d.scan_cache_bytes,
                d.forms_to_fit
            ),
            (
                r.zpages,
                r.zpages_raw_tails,
                r.zpages_memo,
                r.scan_cache_bytes,
                r.forms_to_fit
            ),
            "the rest as the raw-tail arm's"
        );
        drop((raw, rawdrop));
        drop(base);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// `supdb-nocachezpagesnowarm`, `supdb-nocachezpagessettle`,
    /// `supdb-nocachezpagesnomemo` and `supdb-nocachezpagesprefetch` are
    /// each `supdb-nocachezpages` with one option moved -- the warm of a
    /// form file after its attach off, every build left to the settle,
    /// the memo of decoded groups off, a scan's prefetch of its pages on
    /// -- and nothing else: named, durable like it, opened
    /// under their names by the dispatch, on options that differ from the
    /// arm's in that option alone, and forced like it.
    #[test]
    fn each_single_option_arm_differs_from_the_zpages_arm_in_that_option_alone() {
        let root =
            std::env::temp_dir().join(format!("supdb-bench-zpagesarms-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let new = |name: &str, make: fn(&Path) -> Res<Supdb>| {
            let d = root.join(name);
            std::fs::create_dir_all(&d).unwrap();
            make(&d).unwrap()
        };
        let base = new("base", Supdb::create_nocache_zpages);
        assert_eq!(base.name(), "supdb-nocachezpages");
        let b = base.db.as_ref().unwrap().options();
        // The engine's own defaults: the warm on, the build at the landing,
        // so an arm that pins neither has both as the engine ships them.
        assert!(supdb::Options::default().zpages_warm);
        assert!(supdb::Options::default().zpages_eager);
        assert!(supdb::Options::default().zpages_memo);
        assert!(!supdb::Options::default().zpages_scan_prefetch);
        assert!(b.zpages_warm && b.zpages_eager && b.zpages_memo);
        assert!(!b.zpages_scan_prefetch);
        for (name, make, arm_dir) in [
            (
                "supdb-nocachezpagesnowarm",
                Supdb::create_nocache_zpages_nowarm as fn(&Path) -> Res<Supdb>,
                "nowarm",
            ),
            (
                "supdb-nocachezpagessettle",
                Supdb::create_nocache_zpages_settle,
                "settle",
            ),
            (
                "supdb-nocachezpagesnomemo",
                Supdb::create_nocache_zpages_nomemo,
                "nomemo",
            ),
            (
                "supdb-nocachezpagesprefetch",
                Supdb::create_nocache_zpages_prefetch,
                "prefetch",
            ),
            (
                "supdb-nocachezpagesnopointkeys",
                Supdb::create_nocache_zpages_nopointkeys,
                "nopointkeys",
            ),
            (
                "supdb-nocachezpagesnofilter",
                Supdb::create_nocache_zpages_nofilter,
                "nofilter",
            ),
            (
                "supdb-nocachezpagesfilterahead",
                Supdb::create_nocache_zpages_filterahead,
                "filterahead",
            ),
            (
                "supdb-nocachezpagesrecordraw",
                Supdb::create_nocache_zpages_record_raw,
                "recordraw",
            ),
        ] {
            let arm = new(arm_dir, make);
            assert_eq!(arm.name(), name);
            assert_eq!(guarantee(name), Some(Guarantee::Durable));
            assert_eq!(guarantee(name), guarantee("supdb-nocachezpages"));
            assert!(arm.zpages && base.zpages, "both force the form");
            assert!(!arm.zpages_nodrop);
            assert_eq!(arm.zpages_nowarm, arm_dir == "nowarm");
            assert_eq!(arm.zpages_settle, arm_dir == "settle");
            assert_eq!(arm.zpages_nomemo, arm_dir == "nomemo");
            assert_eq!(arm.zpages_prefetch, arm_dir == "prefetch");
            assert_eq!(arm.zrawtails, arm_dir == "recordraw");
            assert_eq!(arm.znopointkeys, arm_dir == "nopointkeys");
            assert_eq!(arm.znopointfilter, arm_dir == "nofilter");
            assert_eq!(arm.zfilterahead, arm_dir == "filterahead");
            assert_eq!(
                arm.db.as_ref().unwrap().options().zpages_point_filter,
                arm_dir != "nofilter"
            );
            assert_eq!(
                arm.db.as_ref().unwrap().options().zpages_raw_tails,
                arm_dir == "recordraw",
                "{name}: the raw tails"
            );
            assert_eq!(arm.partition, base.partition, "the row's shape");
            assert_eq!(arm.drain, base.drain);
            assert_eq!(arm.durable, base.durable);
            assert_eq!(arm.block_cache, base.block_cache);
            assert_eq!(arm.budget, base.budget);
            assert_eq!(arm.advice, base.advice);
            assert_eq!(arm.features(), base.features());
            let a = arm.db.as_ref().unwrap().options();
            assert_eq!(a.zpages_warm, arm_dir != "nowarm", "{name}: the one option");
            assert_eq!(
                a.zpages_eager,
                arm_dir != "settle",
                "{name}: the one option"
            );
            assert_eq!(a.zpages_memo, arm_dir != "nomemo", "{name}: the one option");
            assert_eq!(
                a.zpages_scan_prefetch,
                arm_dir == "prefetch",
                "{name}: the one option"
            );
            assert!(a.zpages == supdb::ZPages::Always && b.zpages == supdb::ZPages::Always);
            assert_eq!(a.zpages_drop_behind, b.zpages_drop_behind);
            assert_eq!(a.zpages_min_bytes, b.zpages_min_bytes);
            assert_eq!(a.zpages_retry_ms, b.zpages_retry_ms);
            assert_eq!(a.point_via_ord, b.point_via_ord);
            assert_eq!(a.scan_block_cache, b.scan_block_cache);
            assert_eq!(a.scan_cache_bytes, b.scan_cache_bytes);
            assert_eq!(a.read_advice, b.read_advice);
            assert_eq!(a.inline_bytes, b.inline_bytes);
            assert_eq!(a.partition_bytes, b.partition_bytes);
            assert_eq!(a.seal_bytes, b.seal_bytes);
            assert_eq!(a.compact, b.compact);
            assert_eq!(a.promote, b.promote);
            assert_eq!(a.sync, b.sync);
            assert_eq!(a.upkeep, b.upkeep);
            assert_eq!(a.publish_in_background, b.publish_in_background);
            drop(arm);
            let opened = root.join(format!("open-{arm_dir}"));
            std::fs::create_dir_all(&opened).unwrap();
            let e = open(name, &opened, 1).unwrap();
            assert_eq!(e.name(), name, "the dispatch");
            assert_eq!(e.zpages_state().map(|z| z.forced), Some(true));
        }
        drop(base);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// An arm has no room where any rung's store has none, and it is named;
    /// one that takes its memory as it goes is never refused for it.
    #[test]
    fn an_arm_has_room_for_every_rung_or_none() {
        let (quarter, five) = (Some(256 << 20), Some(1280 << 20));
        let rungs = [3_000_000, 10_000_000];
        assert_eq!(no_room("faster", &rungs, five), None);
        assert_eq!(no_room("faster", &rungs, None), None);
        assert_eq!(no_room("supdb", &rungs, quarter), None);
        let why = no_room("faster", &rungs, quarter).unwrap();
        assert!(why.starts_with("at 3000000 keys a bound of"), "{why}");
        let last = no_room("faster", &[1_000, 100_000_000], five).unwrap();
        assert!(last.starts_with("at 100000000 keys"), "{last}");
        // The arm with a read cache wants the room of two logs, and has all
        // it asks where nothing bounds it.
        let between = Some(768 << 20);
        assert_eq!(no_room("faster", &rungs[1..], between), None);
        let why = no_room("faster-readcache", &rungs[1..], between).unwrap();
        assert!(why.contains("leave none for a read cache"), "{why}");
        assert_eq!(no_room("faster-readcache", &rungs, five), None);
        let gib = Some(1 << 30);
        assert_eq!(no_room("faster-readcache", &rungs[..1], gib), None);
        let why = no_room("faster-readcache", &rungs, gib).unwrap();
        assert!(why.starts_with("at 10000000 keys"), "{why}");
        assert!(why.contains("the 320 MiB its checkpoint copies"), "{why}");
        assert_eq!(no_room("faster-readcache", &rungs, None), None);
    }

    /// Each arm that forces a layout is the default but for the options that
    /// name the layout, read off the options the engine is opened with, so
    /// that a line of `moves` prices the layout and not a cache or a budget
    /// moved with it.
    #[test]
    fn each_forced_layout_is_the_default_but_for_the_layout() {
        let lines = |arm: &str| -> Vec<String> {
            let shape = shape_of(arm).unwrap_or_else(|| panic!("{arm} opens no shape"));
            // The options, and then what the suite's own wrapper keeps, of
            // which one says that the arm's reads are held to its form.
            let (options, wrapper) = shape.split_once(" } | ").expect("options and wrapper");
            assert!(wrapper.contains(" zpages "), "{wrapper}");
            let wrapper = wrapper.replace(" zpages true", " zpages false");
            let of = options.split(", ").chain([wrapper.as_str()]);
            of.map(str::to_string).collect()
        };
        let base = lines("supdb");
        for (arm, moves) in [
            ("supdb-nozpages", &["zpages: Off"][..]),
            (
                "supdb-zpages",
                &[
                    "zpages: Always",
                    "zpages_stride: Off",
                    "zpages_stride_room: false",
                ],
            ),
            (
                "supdb-zpagesrecordraw",
                &[
                    "zpages: Always",
                    "zpages_raw_tails: true",
                    "zpages_stride: Off",
                    "zpages_stride_room: false",
                ],
            ),
            (
                "supdb-zstrideforced",
                &["zpages: Always", "zpages_stride_room: false"],
            ),
        ] {
            let mine = lines(arm);
            assert_eq!(mine.len(), base.len(), "{arm}");
            let mut moved: Vec<&str> = (mine.iter().zip(&base))
                .filter(|(m, b)| m != b)
                .map(|(m, _)| m.as_str())
                .collect();
            moved.sort_unstable();
            assert_eq!(moved, moves, "{arm}");
            assert_eq!(guarantee(arm), guarantee("supdb"), "{arm}");
            let root = std::env::temp_dir().join(format!(
                "supdb-bench-forcedlayout-{arm}-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).unwrap();
            let e = open(arm, &root, 1).unwrap();
            assert_eq!(e.name(), arm);
            drop(e);
            let _ = std::fs::remove_dir_all(&root);
        }
    }

    /// The stride form's arms are each another arm's policy with one field
    /// moved -- `supdb-nocachezstride`, `supdb-cache64tofitzstride` and
    /// `supdb-cache64tofitzstridedrop` the forced block arms with the stride
    /// form forced, the prefetch arms the stride arms with a walk's ask on
    /// (and `supdb-nocachezstrideprefetch` the block prefetch arm with the
    /// stride form) -- and nothing else: the
    /// policies compared whole, the names, the guarantee, the features, the
    /// dispatch, and on the options the engine was opened with, the one
    /// option moved of the two the arms move, the trust in this process's
    /// builds the engine's in every arm, and the form forced on both sides.
    /// No arm moves the trust: every forced build keeps its pages, so its
    /// read-back reads the cache and the trust reaches no file the forced
    /// form builds, and an arm without it is the arm it would be priced
    /// against.
    #[test]
    fn each_stride_arm_is_its_sibling_and_the_one_option_its_name_says() {
        use supdb::ZStride::Forced;
        let root =
            std::env::temp_dir().join(format!("supdb-bench-zstridearms-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        // The engine ships the stride form under its controller, where the
        // room decides which builds ask for it; an arm that forces the
        // compact form prices a form by itself, the block form unless it
        // names the other (`with_policy`), which is what the siblings here
        // are. It trusts this process's builds and asks nothing ahead of a
        // walk, and an arm that pins neither follows both.
        assert_eq!(supdb::Options::default().zpages_stride, Forced);
        assert!(supdb::Options::default().zpages_stride_trust_built);
        assert!(!supdb::Options::default().zpages_scan_prefetch);
        /// An arm and its sibling: each one's name, policy and constructor,
        /// the one field that moves the sibling's policy to the arm's, and
        /// the options the arm opens with -- the stride form, the trust, the
        /// ask.
        struct Case {
            name: &'static str,
            policy: fn() -> Policy,
            make: fn(&Path) -> Res<Supdb>,
            sib: &'static str,
            sib_policy: fn() -> Policy,
            sib_make: fn(&Path) -> Res<Supdb>,
            moved: fn(&mut Policy),
            want: (supdb::ZStride, bool, bool),
        }
        let cases = [
            Case {
                name: "supdb-nocachezstride",
                policy: Policy::nocache_zstride,
                make: Supdb::create_nocache_zstride,
                sib: "supdb-nocachezpages",
                sib_policy: Policy::nocache_zpages,
                sib_make: Supdb::create_nocache_zpages,
                moved: |p| p.zstride = Some(Forced),
                want: (Forced, true, false),
            },
            Case {
                name: "supdb-nocachezstrideprefetch",
                policy: Policy::nocache_zstride_prefetch,
                make: Supdb::create_nocache_zstride_prefetch,
                sib: "supdb-nocachezstride",
                sib_policy: Policy::nocache_zstride,
                sib_make: Supdb::create_nocache_zstride,
                moved: |p| p.zpages_prefetch = true,
                want: (Forced, true, true),
            },
            Case {
                name: "supdb-nocachezstrideprefetch",
                policy: Policy::nocache_zstride_prefetch,
                make: Supdb::create_nocache_zstride_prefetch,
                sib: "supdb-nocachezpagesprefetch",
                sib_policy: Policy::nocache_zpages_prefetch,
                sib_make: Supdb::create_nocache_zpages_prefetch,
                moved: |p| p.zstride = Some(Forced),
                want: (Forced, true, true),
            },
            Case {
                name: "supdb-cache64tofitzstride",
                policy: Policy::cache64_tofit_zstride,
                make: Supdb::create_cache64_tofit_zstride,
                sib: "supdb-cache64tofitzpages",
                sib_policy: Policy::cache64_tofit_zpages,
                sib_make: Supdb::create_cache64_tofit_zpages,
                moved: |p| p.zstride = Some(Forced),
                want: (Forced, true, false),
            },
            Case {
                name: "supdb-cache64tofitzstrideprefetch",
                policy: Policy::cache64_tofit_zstride_prefetch,
                make: Supdb::create_cache64_tofit_zstride_prefetch,
                sib: "supdb-cache64tofitzstride",
                sib_policy: Policy::cache64_tofit_zstride,
                sib_make: Supdb::create_cache64_tofit_zstride,
                moved: |p| p.zpages_prefetch = true,
                want: (Forced, true, true),
            },
            Case {
                name: "supdb-cache64tofitzstridedrop",
                policy: Policy::cache64_tofit_zstride_drop,
                make: Supdb::create_cache64_tofit_zstride_drop,
                sib: "supdb-cache64tofitzpagesdrop",
                sib_policy: Policy::cache64_tofit_zpages_drop,
                sib_make: Supdb::create_cache64_tofit_zpages_drop,
                moved: |p| p.zstride = Some(Forced),
                want: (Forced, true, false),
            },
        ];
        let three = |o: &supdb::Options| {
            (
                o.zpages_stride,
                o.zpages_stride_trust_built,
                o.zpages_scan_prefetch,
            )
        };
        for (i, c) in cases.into_iter().enumerate() {
            let Case {
                name,
                policy,
                make,
                sib,
                sib_policy,
                sib_make,
                moved,
                want,
            } = c;
            let mut p = sib_policy();
            assert_ne!(p, policy(), "{name} is not {sib}");
            moved(&mut p);
            assert_eq!(p, policy(), "{name} is {sib} and the one field");
            let new = |which: &str, make: fn(&Path) -> Res<Supdb>| {
                let d = root.join(format!("{i}-{which}"));
                std::fs::create_dir_all(&d).unwrap();
                make(&d).unwrap()
            };
            let (arm, base) = (new("arm", make), new("base", sib_make));
            assert_eq!(arm.name(), name, "the arm's branch");
            assert_eq!(base.name(), sib, "the sibling's branch");
            assert_eq!(guarantee(name), Some(Guarantee::Durable));
            assert_eq!(guarantee(name), guarantee(sib));
            assert_eq!(arm.features(), base.features(), "{name}");
            let (a, b) = (
                arm.db.as_ref().unwrap().options(),
                base.db.as_ref().unwrap().options(),
            );
            assert_eq!(three(a), want, "{name}: its options");
            let (got, was) = (three(a), three(b));
            let moved_n = usize::from(got.0 != was.0)
                + usize::from(got.1 != was.1)
                + usize::from(got.2 != was.2);
            assert_eq!(moved_n, 1, "{name} against {sib}: {got:?} {was:?}");
            assert!(a.zpages == supdb::ZPages::Always && b.zpages == supdb::ZPages::Always);
            assert_eq!(a.scan_block_cache, b.scan_block_cache);
            assert_eq!(a.scan_cache_bytes, b.scan_cache_bytes);
            assert_eq!(a.zpages_drop_raw, b.zpages_drop_raw);
            assert_eq!(a.zpages_drop_behind, b.zpages_drop_behind);
            assert_eq!(a.zpages_raw_tails, b.zpages_raw_tails);
            assert_eq!(a.zpages_min_bytes, b.zpages_min_bytes);
            assert_eq!(
                arm.zpages_state().map(|z| z.stride),
                Some(true),
                "{name}: the state says what the options ask"
            );
            assert_eq!(base.zpages_state().map(|z| z.stride), Some(was.0 == Forced));
            drop(arm);
            drop(base);
            let opened = root.join(format!("{i}-open"));
            std::fs::create_dir_all(&opened).unwrap();
            let e = open(name, &opened, 1).unwrap();
            assert_eq!(e.name(), name, "the dispatch");
            assert_eq!(
                e.zpages_state().map(|z| (z.forced, z.stride)),
                Some((true, true))
            );
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// What the stride arm builds and serves, as its counters and its state
    /// say, beside the block arm it is priced against: keys of the suite's
    /// shape in key order are one run of numbers with one value of one width
    /// each, so every partition the load leaves is a stride file, the reads
    /// of it -- the writer's and a handle's -- are the stride form's, and the
    /// block arm reads the same keys through its form with none of them
    /// counted the stride form's. The stride arm checks the pages it
    /// touches, as a file found on disk is checked, since a forced build
    /// keeps its pages and its read-back read the cache, and a store of keys
    /// with holes in their run declines the form for that reason in its slot
    /// and falls to the block form, every partition covered and none a
    /// stride file.
    #[test]
    fn the_stride_arms_count_the_files_they_built_and_the_reads_those_served() {
        let root = std::env::temp_dir().join(format!("supdb-bench-zstride-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let new = |name: &str, make: fn(&Path) -> Res<Supdb>| {
            let d = root.join(name);
            std::fs::create_dir_all(&d).unwrap();
            make(&d).unwrap()
        };
        let mut arm = new("stride", Supdb::create_nocache_zstride);
        let mut cached = new("cached", Supdb::create_cache64_tofit_zstride);
        let mut base = new("block", Supdb::create_nocache_zpages);
        let mut holed = new("holed", Supdb::create_nocache_zstride);
        let value = [7u8; 100];
        let key = |i: u64| {
            let mut k = [0u8; 16];
            crate::workload::db_key_into(i, &mut k);
            k
        };
        let keys: Vec<[u8; 16]> = (0..30_000u64).map(key).collect();
        let load = |e: &mut Supdb, keys: &[[u8; 16]]| {
            for chunk in keys.chunks(1_000) {
                let items: Vec<(&[u8], &[u8])> =
                    chunk.iter().map(|k| (&k[..], &value[..])).collect();
                e.write_batch(&items).unwrap();
            }
            e.sync().unwrap();
        };
        for e in [&mut arm, &mut cached, &mut base] {
            load(e, &keys);
        }
        // Every other number: the shape, one value of one width, and holes.
        let gapped: Vec<[u8; 16]> = (0..30_000u64).map(|i| key(2 * i)).collect();
        load(&mut holed, &gapped);
        let count = |e: &Supdb, name: &str| {
            e.counters()
                .iter()
                .find(|(n, _)| *n == name)
                .unwrap_or_else(|| panic!("no counter {name}"))
                .1
        };
        const NO: [&str; 9] = [
            "zpage_stride_no_not_shaped",
            "zpage_stride_no_holes",
            "zpage_stride_no_not_one_value",
            "zpage_stride_no_width",
            "zpage_stride_no_tomb",
            "zpage_stride_no_block_backed",
            "zpage_stride_no_small",
            "zpage_stride_no_self_check",
            "zpage_stride_no_deferred",
        ];
        for (e, what) in [(&arm, "stride"), (&cached, "cached")] {
            let z = e.zpages_state().unwrap();
            assert!(z.forced && z.stride, "{what}: {z:?}");
            assert!(
                z.partitions >= 1 && z.stride_files == z.partitions && z.form_files == z.partitions,
                "{what}: every partition a stride file when the sync returns: {z:?}"
            );
            assert_eq!(count(e, "zpage_stride_forced"), 1.0, "{what}");
            assert_eq!(count(e, "zpage_stride_files_at_end"), z.stride_files as f64);
            assert_eq!(
                count(e, "zpage_stride_builds"),
                z.stride_files as f64,
                "{what}"
            );
            for n in NO {
                assert_eq!(count(e, n), 0.0, "{what}: {n}");
            }
        }
        let zb = base.zpages_state().unwrap();
        assert!(zb.forced && !zb.stride && zb.form_files >= 1, "{zb:?}");
        assert_eq!(zb.stride_files, 0);
        for n in [
            "zpage_stride_forced",
            "zpage_stride_files_at_end",
            "zpage_stride_builds",
        ] {
            assert_eq!(count(&base, n), 0.0, "the block arm: {n}");
        }
        // The reads: the stride arm's are its stride files', counted as
        // reads through the form as well; the block arm's are its form's and
        // none of them the stride form's. The stride arm checks the pages it
        // touches: the forced form's builds keep their pages, and only a
        // build whose read-back read the device is trusted.
        let mut reads = 0f64;
        for k in keys.iter().step_by(7) {
            for e in [&mut arm, &mut base] {
                assert_eq!(e.get(k).unwrap(), value.len());
            }
            reads += 1.0;
        }
        let served = count(&arm, "zpage_stride_reads");
        assert!(
            served >= reads && served <= reads + 1.0,
            "{served} of {reads}"
        );
        assert_eq!(
            count(&arm, "zpage_reads"),
            served,
            "every form read a stride read"
        );
        assert_eq!(count(&arm, "zpage_rawserves"), 0.0);
        assert!(count(&base, "zpage_reads") >= reads);
        assert_eq!(
            count(&base, "zpage_stride_reads"),
            0.0,
            "the block form's reads"
        );
        assert!(
            count(&arm, "zpage_stride_page_checks") >= 1.0,
            "the stride arm: its builds kept their pages, every page checked once"
        );
        assert_eq!(count(&base, "zpage_stride_page_checks"), 0.0);
        // A handle's reads are on its slot, which its drop leaves, so the
        // counters read after a threaded pass carry them.
        let served = count(&arm, "zpage_stride_reads");
        let handle_reads = keys.iter().step_by(11).count() as f64;
        {
            let mut r = (arm.thread_reader().unwrap())().unwrap();
            for k in keys.iter().step_by(11) {
                assert_eq!(r.get(k).unwrap(), value.len());
            }
        }
        assert_eq!(count(&arm, "zpage_stride_reads"), served + handle_reads);
        // A drained store's scan, its covered walk over the partitions
        // alone, goes through the form file's cursor, whose stride position
        // counts the values it hands over; the block arm's cursor has no
        // stride position to count.
        for e in [&mut arm, &mut base] {
            assert_eq!(e.range(&keys[0], 10).unwrap(), 10 * value.len());
        }
        assert_eq!(count(&arm, "zpage_stride_cursor_reads"), 10.0);
        assert_eq!(count(&base, "zpage_stride_cursor_reads"), 0.0);
        // The holes: each partition asked for the form, was declined for
        // its holes and built the block form in the same call, so it is
        // covered and holds no stride file.
        let zh = holed.zpages_state().unwrap();
        assert!(zh.stride && zh.partitions >= 1, "{zh:?}");
        assert_eq!(
            (zh.form_files, zh.stride_files),
            (zh.partitions, 0),
            "{zh:?}"
        );
        for n in NO {
            let want = if n == "zpage_stride_no_holes" {
                zh.partitions as f64
            } else {
                0.0
            };
            assert_eq!(count(&holed, n), want, "{n}");
        }
        assert_eq!(count(&holed, "zpage_stride_builds"), 0.0);
        drop((arm, cached, base, holed));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// `supdb-nocachezpagesnodrop` is `supdb-nocachezpages` with the build's
    /// drop of the raw records behind its walk off, and nothing else: named,
    /// durable like it, opened under its name by the dispatch, on options that
    /// differ from the arm's in `Options::zpages_drop_behind` alone, and
    /// forced like it. The drop is what the pair prices, so the arm is held
    /// to leaving the build's other settings where the arm has them.
    #[test]
    fn the_nodrop_arm_differs_from_the_zpages_arm_in_the_drop_alone() {
        let root =
            std::env::temp_dir().join(format!("supdb-bench-zpagesnodrop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let new = |name: &str, nodrop: bool| {
            let d = root.join(name);
            std::fs::create_dir_all(&d).unwrap();
            if nodrop {
                Supdb::create_nocache_zpages_nodrop(&d)
            } else {
                Supdb::create_nocache_zpages(&d)
            }
            .unwrap()
        };
        let (arm, base) = (new("arm", true), new("base", false));
        assert_eq!(arm.name(), "supdb-nocachezpagesnodrop");
        assert_eq!(base.name(), "supdb-nocachezpages");
        assert_eq!(
            guarantee("supdb-nocachezpagesnodrop"),
            Some(Guarantee::Durable)
        );
        assert_eq!(
            guarantee("supdb-nocachezpagesnodrop"),
            guarantee("supdb-nocachezpages")
        );
        assert!(arm.zpages && base.zpages, "both force the form");
        assert!(arm.zpages_nodrop && !base.zpages_nodrop);
        assert_eq!(arm.partition, base.partition, "the row's shape");
        assert_eq!(arm.drain, base.drain);
        assert_eq!(arm.durable, base.durable);
        assert_eq!(arm.block_cache, base.block_cache);
        assert_eq!(arm.budget, base.budget);
        assert_eq!(arm.advice, base.advice);
        assert_eq!(arm.features(), base.features());
        let (a, b) = (
            arm.db.as_ref().unwrap().options(),
            base.db.as_ref().unwrap().options(),
        );
        assert!(
            !a.zpages_drop_behind && b.zpages_drop_behind,
            "the one option"
        );
        assert!(a.zpages == supdb::ZPages::Always && b.zpages == supdb::ZPages::Always);
        assert_eq!(a.zpages_min_bytes, b.zpages_min_bytes);
        assert_eq!(a.point_via_ord, b.point_via_ord);
        assert_eq!(a.scan_block_cache, b.scan_block_cache);
        assert_eq!(a.scan_cache_bytes, b.scan_cache_bytes);
        assert_eq!(a.read_advice, b.read_advice);
        assert_eq!(a.inline_bytes, b.inline_bytes);
        assert_eq!(a.partition_bytes, b.partition_bytes);
        assert_eq!(a.seal_bytes, b.seal_bytes);
        assert_eq!(a.compact, b.compact);
        assert_eq!(a.promote, b.promote);
        assert_eq!(a.sync, b.sync);
        assert_eq!(a.upkeep, b.upkeep);
        assert_eq!(a.publish_in_background, b.publish_in_background);
        // The engine's own default is the drop on, so an arm that pins
        // nothing has it.
        assert!(supdb::Options::default().zpages_drop_behind);
        drop((arm, base));
        let opened = root.join("open");
        std::fs::create_dir_all(&opened).unwrap();
        let e = open("supdb-nocachezpagesnodrop", &opened, 1).unwrap();
        assert_eq!(e.name(), "supdb-nocachezpagesnodrop", "the dispatch");
        assert_eq!(e.zpages_state().map(|z| z.forced), Some(true));
        drop(e);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// `supdb-tofit`, `supdb-ingesttofit` and `supdb-cache256tofit` are
    /// `supdb`, `supdb-ingest` and `supdb-cache256` with `forms_to_fit`
    /// alone set: each opens under its name, in its default's row and
    /// under its default's guarantee, with the budget the default has and
    /// every option the forms and the cache read as the default has them.
    #[test]
    fn the_tofit_arms_differ_from_their_defaults_in_the_one_option() {
        type Make = fn(&Path) -> Res<Supdb>;
        let root = std::env::temp_dir().join(format!("supdb-bench-tofit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let pairs: [(&str, Make, &str, Make); 3] = [
            ("supdb-tofit", Supdb::create_tofit, "supdb", Supdb::create),
            (
                "supdb-ingesttofit",
                Supdb::create_ingest_tofit,
                "supdb-ingest",
                Supdb::create_ingest,
            ),
            (
                "supdb-cache256tofit",
                Supdb::create_cache256_tofit,
                "supdb-cache256",
                Supdb::create_cache256,
            ),
        ];
        for (name, make, base_name, make_base) in pairs {
            let d = root.join(name);
            std::fs::create_dir_all(&d).unwrap();
            let arm = make(&d).unwrap();
            assert_eq!(arm.name(), name);
            let base_d = root.join(base_name);
            std::fs::create_dir_all(&base_d).unwrap();
            let base = make_base(&base_d).unwrap();
            assert_eq!(base.name(), base_name);
            assert_eq!(arm.partition, base.partition, "{name}: the row's shape");
            assert_eq!(arm.durable, base.durable, "{name}: the row's guarantee");
            assert_eq!(arm.features(), base.features(), "{name}");
            assert_eq!(guarantee(name), guarantee(base_name), "{name}");
            let (a, b) = (
                arm.db.as_ref().unwrap().options(),
                base.db.as_ref().unwrap().options(),
            );
            assert!(a.forms_to_fit && !b.forms_to_fit, "{name}: the one option");
            assert_eq!(a.scan_cache_bytes, b.scan_cache_bytes, "{name}: the budget");
            assert_eq!(
                a.scan_cache_bytes,
                if name.contains("cache256") {
                    256 << 20
                } else {
                    0
                },
                "{name}"
            );
            assert_eq!(a.scan_block_cache, b.scan_block_cache, "{name}");
            assert_eq!(a.commit_forms, b.commit_forms, "{name}");
            assert_eq!(a.scan_cache_ahead, b.scan_cache_ahead, "{name}");
            assert_eq!(a.upkeep, b.upkeep, "{name}");
            // The three parts of the flag are the default's, which is on:
            // the arm is the whole of it.
            assert_eq!(a.forms_fit_shed, b.forms_fit_shed, "{name}");
            assert_eq!(a.forms_fit_sweep, b.forms_fit_sweep, "{name}");
            assert_eq!(a.forms_trim_bytes, b.forms_trim_bytes, "{name}");
            drop(arm);
            drop(base);
            // The dispatch opens the arm by its name.
            let opened_d = root.join(format!("{name}-open"));
            std::fs::create_dir_all(&opened_d).unwrap();
            let e = open(name, &opened_d, 1).unwrap();
            assert_eq!(e.name(), name, "the dispatch");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The options two stores were opened with that differ, each as its
    /// line of `a`'s: every field, so an arm said to move one option is held
    /// to the whole of the rest.
    fn moved_options(a: &supdb::Options, b: &supdb::Options) -> Vec<String> {
        let (a, b) = (format!("{a:#?}"), format!("{b:#?}"));
        assert_eq!(a.lines().count(), b.lines().count());
        a.lines()
            .zip(b.lines())
            .filter(|(x, y)| x != y)
            .map(|(x, _)| x.trim().to_string())
            .collect()
    }

    /// The three arms that take a part of `supdb-cache256tofit` away
    /// (`supdb-cache256tofitnotrim`, `...noshed`, `...nosweep`) are
    /// `supdb-cache256tofit` with that part's option alone changed: each
    /// opens under its name, in its default's row and under its default's
    /// guarantee, with the one option off and the other two as the
    /// default has them, so a pairing prices the part and nothing else.
    #[test]
    fn the_removal_arms_differ_from_their_default_in_the_one_option() {
        type Make = fn(&Path) -> Res<Supdb>;
        let root = std::env::temp_dir().join(format!("supdb-bench-removal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let base_d = root.join("tofit");
        std::fs::create_dir_all(&base_d).unwrap();
        let base = Supdb::create_cache256_tofit(&base_d).unwrap();
        assert_eq!(base.name(), "supdb-cache256tofit");
        let b = base.db.as_ref().unwrap().options().clone();
        let default = supdb::Options::default();
        assert!(b.forms_to_fit, "the default arm keeps its forms to fit");
        assert_eq!(b.forms_trim_bytes, default.forms_trim_bytes);
        assert!(b.forms_trim_bytes > 0 && b.forms_fit_shed && b.forms_fit_sweep);
        let arms: [(&str, Make); 3] = [
            (
                "supdb-cache256tofitnotrim",
                Supdb::create_cache256_tofit_notrim,
            ),
            (
                "supdb-cache256tofitnoshed",
                Supdb::create_cache256_tofit_noshed,
            ),
            (
                "supdb-cache256tofitnosweep",
                Supdb::create_cache256_tofit_nosweep,
            ),
        ];
        for (name, make) in arms {
            let d = root.join(name);
            std::fs::create_dir_all(&d).unwrap();
            let arm = make(&d).unwrap();
            assert_eq!(arm.name(), name);
            assert_eq!(arm.partition, base.partition, "{name}: the row's shape");
            assert_eq!(arm.durable, base.durable, "{name}: the row's guarantee");
            assert_eq!(arm.features(), base.features(), "{name}");
            assert_eq!(guarantee(name), guarantee(base.name()), "{name}");
            let a = arm.db.as_ref().unwrap().options();
            // Exactly the one part is off, and it is the one the name says.
            let off = [
                ("notrim", a.forms_trim_bytes == 0),
                ("noshed", !a.forms_fit_shed),
                ("nosweep", !a.forms_fit_sweep),
            ];
            let named: Vec<&str> = off.iter().filter(|(_, o)| *o).map(|(n, _)| *n).collect();
            assert_eq!(
                named.len(),
                1,
                "{name}: one part off and no other: {named:?}"
            );
            assert!(
                name.ends_with(named[0]),
                "{name}: the part off is {named:?}"
            );
            let mut rest = a.clone();
            rest.forms_trim_bytes = b.forms_trim_bytes;
            rest.forms_fit_shed = b.forms_fit_shed;
            rest.forms_fit_sweep = b.forms_fit_sweep;
            assert_eq!(moved_options(&rest, &b), [""; 0], "{name}: the rest");
            drop(arm);
            // The dispatch opens the arm by its name.
            let opened_d = root.join(format!("{name}-open"));
            std::fs::create_dir_all(&opened_d).unwrap();
            let e = open(name, &opened_d, 1).unwrap();
            assert_eq!(e.name(), name, "the dispatch");
        }
        drop(base);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The segment arms answer alike, plain and through an envelope with
    /// either reader, inline and in blocks, on the writer's thread and on
    /// another; an envelope leaves no plain file and no value in the clear;
    /// and a write-once segment says so of everything it does not take.
    #[test]
    fn a_segment_reads_the_same_plain_and_through_an_envelope() {
        let root = std::env::temp_dir().join(format!("supdb-bench-segment-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let n = 4_000u64;
        let key = |i: u64| format!("{i:016}").into_bytes();
        let value = |i: u64| {
            let mut v = format!("the value of key {i:016}, in the clear.").into_bytes();
            v.resize(100, b'.');
            v
        };
        let mut answers = Vec::new();
        for arm in [
            "supdb-segment",
            "supdb-segment-enc",
            "supdb-segment-encbounded",
            "supdb-segmentblocks",
            "supdb-segmentblocks-enc",
            "supdb-segmentblocks-encbounded",
        ] {
            assert_eq!(guarantee(arm), Some(Guarantee::Buffered), "{arm}");
            assert!(write_once(arm), "{arm}");
            let dir = root.join(arm);
            let mut e = open(arm, &dir, 1).unwrap();
            assert_eq!(e.name(), arm);
            assert!(e.get(&key(0)).is_err(), "{arm}: read before its sync");
            for chunk in (0..n).collect::<Vec<_>>().chunks(500) {
                let items: Vec<(Vec<u8>, Vec<u8>)> =
                    chunk.iter().map(|&i| (key(i), value(i))).collect();
                let refs: Vec<(&[u8], &[u8])> =
                    items.iter().map(|(k, v)| (&k[..], &v[..])).collect();
                e.write_batch(&refs).unwrap();
            }
            e.sync().unwrap();
            e.sync().unwrap();
            assert!(
                e.write_batch(&[(&key(n)[..], &value(n)[..])]).is_err(),
                "{arm}: a write after"
            );
            assert!(
                e.update_batch(&[(&key(1)[..], &value(1)[..])]).is_err(),
                "{arm}: an update"
            );

            let mut got = Vec::new();
            for i in (0..n).step_by(7) {
                got.push(e.get(&key(i)).unwrap());
            }
            assert!(
                got.iter().all(|&b| b == 100),
                "{arm}: a hundred bytes a key"
            );
            assert_eq!(e.get(b"no such key").unwrap(), 0);
            got.push(e.range(&key(1_234), 100).unwrap());
            got.push(e.range(&key(n - 10), 100).unwrap());
            assert_eq!(got[got.len() - 2..], [10_000, 1_000], "{arm}: scans");
            let opener = e.thread_reader().unwrap();
            let (k1, k2) = (key(77), key(3_000));
            let threaded = std::thread::spawn(move || {
                let mut r = opener().unwrap();
                (r.get(&k1).unwrap(), r.range(&k2, 50).unwrap())
            })
            .join()
            .unwrap();
            assert_eq!(threaded, (100, 5_000), "{arm}: another thread");
            answers.push(got);

            let files: Vec<String> = std::fs::read_dir(&dir)
                .unwrap()
                .map(|f| f.unwrap().file_name().into_string().unwrap())
                .collect();
            let enveloped = arm.contains("-enc");
            assert_eq!(
                files,
                [if enveloped {
                    "segment.sup.enc"
                } else {
                    "segment.sup"
                }],
                "{arm}"
            );
            let bytes = std::fs::read(dir.join(&files[0])).unwrap();
            let clear = bytes.windows(13).any(|w| w == b"in the clear.");
            assert_eq!(clear, !enveloped, "{arm}: a value in the clear");
            assert!(e.size_bytes() >= n * 116, "{arm}: {} bytes", e.size_bytes());
            drop(e);
        }
        assert!(
            answers.windows(2).all(|w| w[0] == w[1]),
            "the arms answered differently"
        );
        // Nothing of an envelope arm is left in memory: not after its sync,
        // and not when it is dropped before one.
        let unsynced = open("supdb-segment-enc", &root.join("unsynced"), 1).unwrap();
        drop(unsynced);
        let mine = format!("supdb-bench-segment-{}-", std::process::id());
        if let Ok(shm) = std::fs::read_dir("/dev/shm") {
            let left: Vec<_> = shm
                .map(|f| f.unwrap().file_name().into_string().unwrap())
                .filter(|f| f.starts_with(&mine))
                .collect();
            assert!(left.is_empty(), "plain files left in memory: {left:?}");
        }
        assert!(
            ARMS.iter().chain(&OOC_ARMS).all(|a| !write_once(a)),
            "a roster arm takes every load"
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
