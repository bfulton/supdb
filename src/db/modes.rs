//! What a store is opened as, one choice to a type: when a commit reaches the
//! device, who does the background work, and which forms its reads may take.

use super::*;

// The rules of a commit, in full. The type's own doc says what of them a
// program needs.
//
// When a commit reaches the device. Under `Always` and `EveryN` a commit
// is WRITTEN at the commit, to the WAL or, for a run of ordered ingest, to
// the run's own file, so a process's death takes nothing a commit
// returned for, and the policy decides only the barrier; `Explicit` is the
// one policy that writes nothing at a commit. `EveryN(n)` bounds loss at
// n - 1 batches: on a crash, replay stops at the first frame that is torn or
// missing and the sequence-gap check refuses anything past a hole, so an
// unsynced tail is lost whole and never served in part. A run's records
// stand in the same sequence as the frames, and the open takes a run only
// where the log reaches it (`Db::open`), so the tail is one tail whichever
// files it was in; and a sync, the policy's or `Db::sync`, covers every
// file written before it.
//
// `EveryN` spends fewer syncs a record, for a device whose syncs bound a
// writer.
//
// What an open replays is durable once the open returns, under every
// policy: a process's death leaves the newest frames in the page cache
// alone, so the open syncs each log file it replayed a commit from, and
// the directory, and fails where one of those syncs does. It takes the
// time of writing out what of the log no sync had covered.
//
// A commit that answers `Err` has committed none of its batch and left none
// of it staged (`Db::commit`). A write of the log the device refuses fails
// the commit that made it: whatever reached the file is cut back off it, the
// batch's frames are dropped with the batch, and the next commit writes its
// own batch where this one's would have stood, with no gap in the sequence.
// So does a `sync`, a `flush` or a `seal` that finds a batch staged and fails
// to commit it. A handle reads a batch from the table's mark, which a commit
// that syncs writes once its sync has returned: under `Always`, and at the
// commit `EveryN` syncs, no handle but one under `Isolation::Dirty` reads a
// batch the device does not hold, and between the syncs of `EveryN` and under
// `Explicit` a handle reads a batch from its commit. A failed sync of the log
// -- its fdatasync or a closed file's -- is never retried, since Linux
// reports a writeback error once and a later sync of the same file answers
// `Ok` over bytes the device does not hold: every commit, `sync` and `flush`
// after it answers with that error until the store is reopened, while reads
// go on, and the open finds a prefix of what was acknowledged before the
// failure and whatever the device kept of the rest. The batch whose commit
// made the failed sync is the one batch whose fate a commit's `Err` leaves
// open: this process reads none of it from then on, and whether a reopened
// store holds it is the device's to say. So does a failed write whose bytes
// cannot be cut back off the log. Nor is the directory's fsync a new name
// needs -- a log file a rotation began, a run's temp name -- retried where it
// fails: each name it was for is given a second entry, a hard link beside it
// under the name with `.guard` after it, and the directory is synced again,
// which makes durable what was done after the failure, and the call goes on.
// The guard stands until its file goes, and an open that finds a guard whose
// file is not there -- the entry a power cut took -- gives the file its name
// back. Where the guard cannot be made either, the failure is kept as a
// failed sync of the log is.
//
// An ordered run's file is its own log in the clear, and the same rules hold
// of it. A run's commit writes its batch to the file whatever the policy, or
// under `Explicit` and `Unlogged` leaves it for a whole write; a
// commit the policy syncs -- every one under `Always`, the due one under
// `EveryN` -- syncs whatever was written before the run and left unsynced
// first (frames of tables frozen before it, a file a rotation left loose, a
// run that closed with commits no sync covered) and then the run's file; and
// a `sync` does the same, whatever the policy. A run in the clear closed
// under `EveryN` -- by any write the run cannot take (an `append` of a key at
// or below its greatest, of an empty key or one longer than `u16::MAX` bytes,
// or of a value that does not inline; a `put` of a key at or below its
// greatest; any `delete`), or by a seal (`Db::seal`, or the one a commit
// makes at the seal threshold) -- with commits no sync covered is synced by
// the next sync, before the log, whether or not its seal has landed, unless a
// manifest covers it by then. The run's file reaches the device by other ways
// as well: the thread behind the run's writer fdatasyncs it once the file is
// `SegmentOptions::sync_ahead` long. On Linux, where the policy leaves
// commits unsynced, it also waits for the writeback of what is written, two
// megabytes at a time or a quarter of `sync_ahead` where that is less, before
// the table gives up the memory that held it, and fdatasyncs the file in
// place of the first such wait on a filesystem that has none. The kernel
// writes back the file's pages, and a run that closes has its records synced
// by the flush that closes it and its whole file by its seal. A crash that
// keeps such bytes and loses older frames of the log keeps none of them: a
// run's records take sequence numbers as frames do, its file says where it
// began and whether everything before it was synced, and the open removes a
// run that begins past where the history it finds ends, or refuses the store
// where the run says nothing before it could be lost. Its table marks a batch
// once the commit has written it, and synced it where the policy syncs, so a
// reader sees no batch of a run whose commit failed. A write of the run's
// file the device refuses fails the commit it is made in, under every policy,
// and that commit drops its batch as a refused write of the log drops one:
// the file is cut back to the run's last commit, behind a sync where anything
// was cut, and the run is closed there; the batch is read by no handle and
// written by no later call, and the next commit commits
// (`Db::unwrite_run_batch`). Under a cipher the same holds of a write of the
// log that was to carry the run's batch. The close writes too, an index of
// the run's keys above all, so the device is asked for the room first.
// Refused, as by a full disk, the run stays open, its table cut at its last
// commit and written no more, and the next call that needs the run closed --
// a write, a `flush`, a seal, the close -- asks again and answers the
// device's error for as long as it is refused (`Db::close_cut_run`). Nothing
// of a refused write is held for a later commit or sync, but under `Explicit`
// and `Unlogged`, whose run holds its commits for a whole write
// (`Options::held_runs_whole`). There the device may refuse the commits before
// the batch as well: of a commit that fails, of a rollback, of a write that
// ends the run, of a seal and of a `sync`. They stay in the run's table,
// committed and read, and the next call that needs them on the file writes
// them first, as the store's drop does where the device takes them by then.
// What the run's helper is refused is the writer's to write. A step of the cut
// that fails is kept as a failed sync is. A failed fdatasync of the run's
// file, the commit's own or the one a thread makes behind the writer, or a
// writeback that thread waited for and the device refused, is kept as the
// log's is, and the run is never closed into a segment over it. The batch of
// the commit that answers it is cut out of the run's table at the table's
// mark (`Db::cut_run_at_mark`), which stands until the store is reopened: no
// handle reads the batch, a handle that reads what is staged included, nor
// the writer, while the run stands or once a write has left it. What a
// reopened store holds of it is the device's to say.
//
// A seal that fails to make its segments durable -- a failed fsync of their
// data or of the directory that names them, a failed envelope under a cipher,
// a failed presync of a closing run's records -- a manifest slot whose write
// or fdatasync fails, and any other failed sync or barrier of the store's
// files, a merge's or a promotion's among them, is never tried again and is
// kept, as a failed sync of the log is: the seal queue stops, no seal lands
// and no manifest is written, nothing names the failed seal's segments
// durable or covers their sequence, and the log that holds their writes
// stays; a merge in flight finishes and is held, and its outputs are swept at
// the open. An ordered index written behind its segment's landing
// (`Options::ords_behind`) that fails is kept too, its segment landed and
// readable: at any step where a seal or a run made it, and of a merge's or
// one an open composed at a failed sync alone. One there is no room to write
// is not: it stays in memory, whoever made it, and the next open composes it
// again. From the failure on, every commit, `sync`, `flush` and `settle` (and
// so `Db::zpages_settle` under `ZPages::Always`, which settles first) answers
// it, of its kind and in its own words after words that say the store refuses
// them until it is reopened.
// A commit is refused before anything of its batch reaches the log, and its
// batch is dropped. A commit made before the failure stays as its policy made
// it: one whose sync returned is durable in the log, which the open replays.
// The store keeps the first failure it meets and answers that one. Every
// party that syncs the store's directory -- the writer, the segment work,
// each merge -- does so through a handle of its own held from before the
// names it covers, so a failure one reports is reported to each other's next
// fsync, and kept by whichever hears it. Reads go on. Of the writes made
// before the commit that refuses them the store takes all but three: one that
// ends an ordered run is dropped, and so is the first after a `sync` handed the
// live table to a seal (`Options::adaptive_shape`, with the segment work on a
// thread of its own), which freezes that table, where the stopped queue leaves
// no room for it among the frozen ones, and so is each of the `Db`'s under
// `Atomicity::Write` that finds the table its handles write to full or closed. A failed write that is put back -- the
// log's, a run's, a merge's whose output is dropped with its inputs standing --
// is answered once, by the call that met it or by the next commit. So is a
// rotation of the log that is refused, and the step that says in the log that a
// run of ordered ingest closed with commits no sync covered: the call that
// answers it makes the step again, before anything is logged past the run.

/// When a commit is durable: at every commit (`Always`), at every `n`th
/// (`EveryN`), or where the program says, with the commits since then kept in
/// a log (`Explicit`) or in no log (`Unlogged`).
///
/// - Under `Always` and `EveryN` a commit's writes are in a file when it
///   returns, so the process's death takes none of them. A power cut takes
///   what no sync has covered: nothing under `Always`, at most the last
///   `n - 1` commits under `EveryN(n)`. Under `Explicit` and `Unlogged` a
///   commit may stand in the process alone until a `sync`, a `flush` or
///   `close`.
/// - What is lost is lost whole and from the end: an open finds the commits
///   up to one of them and none after it, and what it finds is durable once
///   it returns. Under [`Atomicity::Write`] that is of each write and not of
///   each commit.
/// - A commit that answers `Err` leaves none of its batch staged, and the
///   next commit starts a batch of its own. After a sync that failed, every
///   `commit`, `sync`, `flush`, `settle` and `close` answers
///   `ErrorKind::Kept` until the store is opened again, once a write refused
///   before it has been told of; reads go on. Whether the batch whose commit
///   made the failed sync is in the store then is the device's to say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncPolicy {
    /// One fdatasync per commit. Durable per batch, LMDB's boundary.
    Always,
    /// One sync per `n` commits, of everything committed so far, and
    /// always at `sync`, flush and close. An open counts from zero: what it
    /// replayed is durable. An `n` of zero is refused at the create and
    /// the open (`ErrorKind::Unsupported`).
    EveryN(u32),
    /// Nothing at a commit: the commit's frames stay in the process, and
    /// nothing is promised of it until a `sync`, a `flush` or the close,
    /// each of which promises everything committed before it as it does
    /// under the other policies. A process's death, like a machine's,
    /// takes at most the commits since the last of those, the newest
    /// first and each whole, never in part, so what reopens is a prefix
    /// of what was committed.
    ///
    /// The frames the log holds (`Options::wal_hold_bytes` of them at
    /// most) are written to its file by a `sync`, which syncs them, and
    /// unsynced at a rotation, at the cap and where the store is dropped;
    /// and the frames whose records a seal has made durable meanwhile, in
    /// a segment a manifest on the device names, are dropped and never
    /// written, so a store that seals as it goes and is flushed at its
    /// end writes its log to no file at all. A run of ordered ingest holds
    /// its commits too, in its table, until two mebibytes of its records are
    /// there to be written at once (`SegmentOptions::write_piece`), and
    /// writes the rest to its own file at a `sync`, where the run ends and
    /// where the store is dropped; it stands or falls with the frames before
    /// it, so a process's death may take more of it than
    /// `Options::wal_hold_bytes`. Where the process has one processor it
    /// writes each commit as it does under `EveryN`, unsynced.
    ///
    /// Its failures are the other policies' wherever the log is written.
    /// A write of the held batches the device refuses is put back: every
    /// batch held before it stays held, and the next write of the log
    /// writes them again. At the cap, the commit that crossed it answers
    /// the error and commits nothing: its own batch is not held, and is
    /// dropped, seen by no handle and carried by no later commit, as a
    /// failed commit's batch is under `Always` (`Db::commit`). At a `sync`
    /// the sync answers the error and has promised
    /// nothing; the next `sync` writes the batches again and promises
    /// them. At a rotation the log stays on the file the batches committed
    /// under, and the next commit, `sync` or `flush` answers the error. A
    /// failed fdatasync of the log at a `sync`, after the held batches were
    /// written, is kept as under the other policies: every commit, `sync`
    /// and `flush` after it answers it until the store is reopened, and the
    /// open finds a prefix of what a `sync` acknowledged and whatever the
    /// device kept of the rest; so is a failed write whose bytes cannot be
    /// cut back off the log. A seal that fails drops no held batch: only a
    /// manifest on the device covers one, and none names the failed seal's
    /// segments, so its batches stay held, and are written to the log's
    /// file where the store is dropped; a `sync` after the failure answers
    /// it and promises nothing.
    ///
    /// A commit of an ordered run that the device refuses a write, as a full
    /// disk does, answers the error and commits nothing, its own batch alone
    /// dropped. The commits held before it stay held and are read; the next
    /// write, `sync`, `flush` or close writes them first, and answers the error
    /// while the device refuses it. Once there is room the store goes on
    /// without being reopened.
    Explicit,
    /// Nothing at a commit, as under `Explicit`, and no log of it either: a
    /// commit costs what its writes to memory do. A `sync` is a `flush`,
    /// which writes everything committed so far into segments, and it, a
    /// `flush` or the close promises everything committed before it. What
    /// FASTER promises between two checkpoints.
    ///
    /// A process's death, like a machine's, and a store dropped without its
    /// `close`, take the commits since the last of those but for what the
    /// store sealed of its own accord meanwhile: what reopens is a prefix of
    /// what was committed, each commit whole. Nothing is held for a log; what
    /// is not yet durable stands in the live table, whose size the seal's
    /// threshold bounds (`Options::seal_bytes`), and `Options::wal_hold_bytes`
    /// bounds only what of a run of ordered ingest waits for its file. Such a
    /// run is held and written as under `Explicit`, and a commit of it that the
    /// device refuses a write answers as there; under [`Atomicity::Write`],
    /// which takes no write back, its batch is held on with the commits before
    /// it, and once they come to the size a table is sealed at
    /// (`Options::seal_bytes`) no write is taken until the device takes them.
    ///
    /// Choose it over `Explicit` where syncs are rare, or never made: a `sync`
    /// here writes segments, where that one writes a log. It is the one policy
    /// under which a store may take each write by itself, from any thread
    /// ([`Atomicity::Write`]).
    Unlogged,
}

/// What is seen and kept whole: a commit's writes together (`Batch`), or each
/// write by itself (`Write`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Atomicity {
    /// A commit's writes: a read under `Isolation::Latest` or
    /// `Isolation::Snapshot` sees all of them or none, and so does an open
    /// after a crash. `Db::rollback` drops what is staged, a commit that
    /// fails has committed none of it, and a `Txn` is a transaction. The `Db`
    /// is the one writer. The default.
    #[default]
    Batch,
    /// Each write: every read sees it from when the call that made it returns,
    /// through whichever handle, and a put over a value of the same length is
    /// written where that one lies, while its key is in the live table. Any
    /// `Reader` writes as well, from its own thread (`Reader::put`, `append`,
    /// `delete`, `rmw`, `put_if`, `delete_if`), with no lock of the program's
    /// between them. What FASTER promises of its records.
    ///
    /// Nothing is staged. A commit shows nothing that was not seen, and is
    /// upkeep: it makes room where the live table is full, for the handles
    /// that write too, so a store whose handles write is committed to now and
    /// then by whoever holds the `Db`. `Db::rollback` drops nothing, and a
    /// `Txn` applies its writes one by one.
    ///
    /// Each write stands or fails by itself. A conditional write and a handle's
    /// answer for their own: an `Err` is of a write not made. A `put`, an
    /// `append` or a `delete` of the `Db`'s answers nothing, and where the
    /// store did not take one -- a key or a value past its limits, its memory
    /// refused, or no room on the device for the ordered load it ends, or for
    /// one that has come to the size a table is sealed at
    /// (`Options::seal_bytes`) -- the next `commit`, `rollback`, `sync`, `flush`
    /// or `close` says so, once, of the first of them, and of no other that was
    /// refused behind it. Any other `Err` of
    /// those is of the store's work behind the writes. Neither drops a write the
    /// store took, and while either waits to be answered the writes after it
    /// are made, where nothing refuses them too.
    /// Behind a failure the store keeps (`ErrorKind::Kept`) nothing more is
    /// promised until it is reopened.
    ///
    /// A read sees each key as it was at one moment, and a scan sees each key
    /// so, at moments of its own. A snapshot is of one moment
    /// (`Reader::snapshot`): it closes the live table, which costs the store a
    /// seal, and a handle's write after it waits for the writer's next commit.
    ///
    /// Taken with `SyncPolicy::Unlogged` alone, since nothing logs a handle's
    /// write; an open under any other policy is refused
    /// (`ErrorKind::Unsupported`). A crash leaves every write that had returned
    /// by some moment, at or after the last `sync`, `flush` or close, and none
    /// begun after it.
    Write,
}

impl SyncPolicy {
    /// Whether no commit is synced, or written out, for its own sake: what is
    /// durable is the program's `sync`, `flush` or close to say.
    #[inline]
    pub(super) fn by_hand(self) -> bool {
        matches!(self, SyncPolicy::Explicit | SyncPolicy::Unlogged)
    }

    /// Whether a commit builds the frames of a log.
    #[inline]
    pub(super) fn logs(self) -> bool {
        self != SyncPolicy::Unlogged
    }
}

/// What a log that holds its commits in the process is holding, and what
/// its holding has come to (`Db::wal_held`, `SyncPolicy::Explicit`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)]
pub struct WalHeld {
    /// Bytes of committed batches in the process now, in no file.
    pub held: u64,
    /// Bytes dropped unwritten, their records durable in a segment.
    pub dropped: u64,
    /// Bytes written to the log's file by a spill, and the spills.
    pub spilled: u64,
    /// The spills those bytes were written by.
    pub spills: u64,
    /// The page headers the log's writes laid (`WAL_PAGED`), under every
    /// policy: a file's page 0 header, written with the file's own, is
    /// not among them.
    pub pages: u64,
}

/// The window a merge under a cipher asks ahead of its second pass
/// (`Options::merge_read_ahead_cipher`): four mebibytes, the
/// device's largest request here and the window the controller's build asks
/// ahead of its walk (`ZBUILD_AHEAD`).
#[doc(hidden)]
pub const MERGE_AHEAD_WINDOW: usize = 4 << 20;

/// The bytes of a partition's raw records a build asks the kernel for
/// ahead of its walk, a window at a time (`MADV_WILLNEED`). Asking
/// nothing, the walk's page faults fetched the device's readahead, 128 KB
/// here, one window a wait; under a bound the walk's waits queued behind
/// the readers' faults, and a build of a gigabyte ran at 5-15 MB/s
/// whatever its I/O class, where four mebibytes asked ahead took its wall
/// to a little over half. The bytes asked are counted
/// (`ZCounts::build_ahead_bytes`).
pub(super) const ZBUILD_AHEAD: usize = 4 << 20;

/// I/O priority for the seal and merge threads. `Low` asks the block layer
/// for the best-effort class at its lowest level, seven, so that a
/// scheduler that weighs levels serves the store's other I/O -- the commit
/// path's barrier above all -- before these threads' pages; the commit
/// phase was measured slowing whenever a seal ran beside it. On a
/// scheduler that queues by class alone (mq-deadline) it reads as
/// `Normal`. No thread of the store asks for the idle class: these
/// threads take locks every file operation of the process can wait on,
/// whenever a store kept in one file or under a cipher is open in it, and
/// an idle-class request waits behind everyone's (`onefile::idle_class_refused`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackgroundIo {
    /// The class and level the process's own threads have.
    Normal,
    /// The best-effort class at its lowest level.
    Low,
}

/// Ask the block layer for the best-effort class at its lowest level,
/// seven, for the calling thread's I/O: served after the store's other
/// threads' requests where a scheduler weighs levels, and never starved by
/// one, as the idle class can be -- served behind everything else, under
/// mq-deadline for as long as its aging allows, ten seconds by default, and
/// under BFQ with no bound. The form builder, the warm thread, and the seal
/// and merge threads under `BackgroundIo::Low` take the store's locks
/// across the I/O they issue -- a store kept in one file holds its table
/// across a growth's `fallocate` and copy (`onefile::ExtFile::grow`) -- so
/// a writer waiting on one of those locks waits for I/O the device serves.
/// Linux only; elsewhere a no-op. A failure is ignored on purpose: a
/// scheduler that does not honour classes leaves the writes where they
/// were, which is a fact about the host that the measurement records
/// rather than an error.
// The door (tests/data/door.txt): not a file: a thread's I/O class.
#[allow(clippy::disallowed_methods)]
pub(super) fn low_io_priority() {
    #[cfg(target_os = "linux")]
    // SAFETY: a call that takes no pointer, on the calling thread's own
    // I/O priority (IOPRIO_WHO_PROCESS = 1, who = 0 is this thread): the
    // class in bits 13 and up, best effort 2, and the level below them.
    unsafe {
        let _ = libc::syscall(
            libc::SYS_ioprio_set,
            1 as libc::c_int,
            0 as libc::c_int,
            ((2 << 13) | 7) as libc::c_int,
        );
    }
}

/// The form builder's or the warm thread's I/O asked for, where `low`
/// says (`Options::zpages_build_low_io`), and the class and level the
/// kernel then reports kept in `class` and `level`.
pub(super) fn low_background(low: bool, class: &AtomicU64, level: &AtomicU64) {
    if low {
        low_io_priority();
    }
    let (c, l) = io_priority_class();
    class.store(c, AtomicOrdering::Relaxed);
    level.store(l, AtomicOrdering::Relaxed);
}

/// The calling thread's I/O class and its level as the kernel reports
/// them: the class 3 idle, 2 best effort, 1 real time, 0 none, which the
/// kernel serves as best effort at the thread's nice level, and the level
/// within it. Zeros where the call is not had or fails.
// The door (tests/data/door.txt): not a file: a thread's I/O class.
#[allow(clippy::disallowed_methods)]
pub(super) fn io_priority_class() -> (u64, u64) {
    // SAFETY: a call with two integers, which reads and writes no memory of
    // ours.
    #[cfg(target_os = "linux")]
    unsafe {
        let v = libc::syscall(libc::SYS_ioprio_get, 1 as libc::c_int, 0 as libc::c_int);
        if v < 0 {
            (0, 0)
        } else {
            ((v as u64) >> 13, (v as u64) & 0x1fff)
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        (0, 0)
    }
}

/// Who keeps the writer's upkeep current: the block forms its range
/// reads walk and the scan snapshot of the unsealed keys, both filed with
/// every commit's writes. `Background(1)` by default.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Upkeep {
    /// The writer, on its own thread: a commit files its writes when a
    /// scan preceded it or enough of them wait, and the first read after a
    /// burst files what the last commits left.
    Inline,
    /// A thread of the store's own, while the writer is elsewhere. A
    /// commit hands the upkeep over, before its barrier so the work runs
    /// while the device syncs, and the writer takes it back at the next
    /// thing that needs it -- a scan through the writer, a publish, a
    /// handle -- waiting only for a pass in flight. Puts, point reads and
    /// commits that file nothing themselves do not take it back, so the thread
    /// works beside the next batch. The level is how eagerly it files:
    ///
    /// - 1: what a commit would have filed, by the same rules: the default.
    ///   With no scan near no commit waits for it. Beside scans a commit
    ///   that syncs waits until the thread is close behind it, and one that
    ///   does not may file its batch itself (`Options::upkeep`).
    /// - 2: what `Inline` does, except that while reads are around -- a
    ///   scan over the store within the last two stores' worth of writes
    ///   -- a commit whose own rules would leave its batch to the next
    ///   read hands it to the thread and holds until the thread has filed
    ///   everything, so that read finds nothing left. It lends nothing
    ///   else, and a store whose commits never hold runs no thread.
    /// - 3: everything, at every commit, whether or not a scan came lately;
    ///   and while reads are around a commit holds for every batch, however
    ///   small, where level 2 files a small one itself.
    ///
    /// At every level the forms are given up where nobody scans and keeping
    /// them has cost the point reads, the merges that land and, beside point
    /// reads, the writer more than building them again would, or where the
    /// writes outrun the thread: nothing is filed from then on, and the next
    /// scan has them built again.
    ///
    /// A level past 3 is 3, and 0 lends a commit's batch as 1 does without
    /// the cases in which a commit of 1 files or waits for a burst's.
    ///
    /// Whatever the level, the thread takes the latest commit at each
    /// pass rather than one pass per commit, is woken only for a batch
    /// worth waking it for or a commit that holds, and a read that arrives
    /// before it has begun takes the upkeep back untouched.
    Background(u8),
}

impl Default for Upkeep {
    fn default() -> Upkeep {
        Upkeep::Background(1)
    }
}

/// How a store advises the kernel about its segment mappings.
///
/// Once a store outgrows the page cache the kernel's default readahead is
/// the whole out-of-core cliff: cold point reads run 75.8x and 78.9x faster
/// under `MADV_RANDOM`, at 1.0x read amplification against 1800x -- the
/// default fetched 157 GB off the device to serve 89 MB anybody asked for.
/// It is a trade rather than a win, because an ordered scan wants exactly
/// the pages a point read does not and pays 2.3x to 2.5x for losing them.
///
/// A mapping's advice applies to the reader that set it and not to the file,
/// so a merge streams its inputs under the kernel's default however this is
/// set: it maps them for itself.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ReadAdvice {
    /// The kernel's own readahead, for every access -- `MADV_NORMAL`, and
    /// what the engine did before there was a choice.
    ///
    /// Named for the `madvise` mode rather than called `Default`, because
    /// `ReadAdvice::default()` is `Adaptive`: a variant of that name would
    /// read as the type's default while meaning the opposite of it, and
    /// somebody reaching for one would silently get the other.
    Normal,
    /// `MADV_RANDOM` for the life of the store. For one whose working set
    /// outgrows memory and whose reads are points.
    Random,
    /// Follow the workload: `MADV_RANDOM` while the store is answering point
    /// reads and short scans, and the kernel's default for the segments a
    /// long scan walks, from the scan's entry of each until the next point
    /// read puts them back. Under a memory limit whose page cache
    /// has room standing unused, point reads keep the kernel's default too,
    /// until the room is gone: what is read around one then costs a later
    /// read no device round trip and pushes nothing out. And under such a
    /// limit, while the writer commits and nobody reads, whatever the room:
    /// the kernel then knows the pages the last reads used from those they
    /// did not, as it gives up some for what the writer brings in. The
    /// compact form's files, which only point reads use, are advised by
    /// the room and by such a stretch.
    ///
    /// The store does not have to infer which it is doing -- `read_all` and
    /// `scan` are different calls -- so the phase signal is free and exact.
    /// How long a scan must be is `Options::scan_readahead_bytes`. There is no
    /// count of scans to tune: a sweep of one found that waiting for
    /// a second consecutive scan before switching falls to 33.2% and 30.8% of
    /// the better fixed advice on a workload with no phases, where switching
    /// on the first is 1.5x it. A switch is a `madvise` for each segment the
    /// scan walks, there and back, whatever the store holds.
    ///
    /// The default, because it wins where the advice matters and costs
    /// nothing where it does not. Out-of-core it is 4.3-4.4x the kernel's
    /// default and 6.5-6.6x a fixed `MADV_RANDOM` over a store of several
    /// segments, and 2.0-2.1x the better of the two on a workload with no
    /// phases. On a store that fits in memory, where it can win nothing and
    /// can only cost, it is a tie -- as it is on the canonical comparison
    /// this project quotes.
    #[default]
    Adaptive,
    /// Never leave `MADV_RANDOM`, and prefetch the value bytes a scan is
    /// about to walk before walking them.
    ///
    /// The other three tell the kernel what kind of access to expect and let
    /// it decide what to fetch. This one stops guessing: the reader is handed
    /// a `limit`, so it knows the span, plans the exact ranges its records
    /// name and asks for those, a window of at most a megabyte of an average
    /// key's values and 1,024 keys ahead of the walk. There is no phase to
    /// detect and no mode to switch, which makes it the simplest of the four
    /// rather than the most elaborate -- whether it is also the fastest is a
    /// question for the measurement.
    Prefetch,
}

impl ReadAdvice {
    /// The mode a store's mappings start in.
    ///
    /// `Adaptive` starts advised because it leaves that mode on the first
    /// scan and being wrong in the other direction is the expensive one:
    /// measured, a cold point read under the kernel's default ran at about
    /// a seventy-fifth of an advised one, against 2.4x for a scan under
    /// `MADV_RANDOM`.
    pub(super) fn starts_random(self) -> bool {
        matches!(
            self,
            ReadAdvice::Random | ReadAdvice::Adaptive | ReadAdvice::Prefetch
        )
    }
}

/// Whether a partition's records are also kept in a second form, a form file
/// of the same records packed into groups that each compress into one 4 KiB
/// page, and read from it (`zpages`).
///
/// Out of core a point read of the raw form touches the hash region, which
/// every read does and which therefore stays resident, and the record, which
/// is the page a read misses on; the cache holds both, and the records do
/// not fit beside it. The form file is smaller than the records it copies, so
/// a store whose raw form misses on nearly every read can hold the form file
/// whole, and a read then takes one page of it at most. Both forms answer
/// every read identically, and the form file is derived data: deleting its
/// files and setting `Off` is the whole of the undo.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ZPages {
    /// No form file is built, read or attached. One already on disk is not
    /// read, and goes with its segment when the store retires the segment.
    /// The raw form alone, the shape the engine shipped before the
    /// controller was its default; `supdb-nozpages` is its arm.
    Off,
    /// Every partition has a form file, and every read, count and scan of a
    /// partition is answered from it. A thread of the store's builds each as
    /// its partition lands, and an open attaches them. A partition that has
    /// none -- being built, declined, damaged -- is read from the raw form and
    /// counted.
    /// This is the arm that prices the form: it is built and read whether
    /// or not the store needs it.
    Always,
    /// The controller (`zselect`): the form is entered when the store's
    /// reads block past the cache and left when they do not, the gate word
    /// saying which form a read takes. Inert on a platform that is not Linux,
    /// behaving as `Off` there, counted (`ZCounts::auto_inert`) and never
    /// refusing the open. It reads the
    /// model (the cache budget against the partitions' footprint) once a
    /// second, moves between FITS and SUSPECT on it, samples the partitions
    /// and buys the form by the ski rental or on the model's prediction,
    /// builds or attaches its files (and, past the budget's share
    /// `Options::zpages_land_pct`, builds them ahead at the landings), and
    /// leaves the form when the reads stop blocking
    /// (`docs/measurements.md`, "The controller"). The default: in memory
    /// it runs its tick on the segment work's thread, counts nothing and
    /// builds nothing, and a read pays the hooks' loads and branches,
    /// twelve instructions by callgrind.
    #[default]
    Auto,
}

/// Whether a partition's form file may be the stride form
/// (`zpages::StrideTrailer`): a partition whose keys are an exact run of
/// numbers at one width and whose every record is one inline fixed value,
/// held as its values alone, value `r` at `r * W`, so that a point read is
/// a key's parse and one or two pages with nothing searched.
///
/// No `Auto`: under `Forced` the choice is the room's at a build
/// (`Options::zpages_stride_room`) and the conversion's while the partition
/// serves (`Options::zpages_stride_convert`).
#[doc(hidden)]
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ZStride {
    /// Nothing is built in the stride form, and a stride file found under a
    /// partition's name is refused at its attach as another engine's
    /// (`zfile::Reject::Identity`) and built again in the block coding:
    /// what an engine from before the form does with it, which refuses it
    /// at the trailer's magic. The engine as it was but for that refusal's
    /// account: counted as an identity rejection (`ZCounts::rejected_identity`)
    /// where an engine from before counts damage at the magic, and named so
    /// in the reject's text.
    Off,
    /// Every build of a partition's form file asks for the stride form and
    /// builds the block body in the same call where the partition does not
    /// qualify (`zfile::StrideAsk::OrBlock`), the reason kept on the
    /// segment (`Seg::z_stride_no`); a stride file on disk is attached. The
    /// engine's (`Options::zpages_stride`), with the room deciding which
    /// builds ask (`Options::zpages_stride_room`).
    #[default]
    Forced,
    /// No build of a partition's own asks for the stride form: a partition
    /// is built in the block form as under `Off`, and a stride file on disk
    /// is attached as under `Forced`. The builds that ask are a
    /// conversion's of a served partition
    /// (`Options::zpages_stride_convert`), for the stride form alone, and a
    /// merge output's in a key range the stride form served as the merge
    /// began, while the forms as they stand fit the room
    /// (`Maint::z_stride_ask_finish`).
    Chosen,
}
