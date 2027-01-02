//! The manifest, the store's format version, and what an open makes of the
//! directory it finds.

use super::*;

/// The mapping an ordered table's committed references read through: the
/// direct run's temp file, mapped longer than it is -- the pages past its
/// end are never reached, since a reference is published only once the
/// writer has pushed the bytes it names to the file, and the file is
/// only ever appended to and never truncated under the mapping.
// The door (tests/data/door.txt): the run's mapping of the file vault::open_mapped gave.
#[allow(clippy::disallowed_types)]
pub(super) struct RunMap {
    pub(super) map: memmap2::Mmap,
    /// Under a cipher, what keeps the run's memory under this mapping
    /// (`vault::Mapped`).
    pub(super) _held: vault::Mapped,
}

/// The run's mapping grown past the file's `written` bytes where it falls
/// short, doubling from a megabyte, the one replaced retired under the
/// readers' epoch (`MemTable::set_run`); the caller publishes the length
/// after, before any reference that needs it.
#[inline(never)]
pub(super) fn grow_run_map(
    w: Writing<'_>,
    mem: &MemTable,
    tmp: &Path,
    written: u64,
    shared: &Shared,
) -> Result<()> {
    let cap = mem.run().map_or(0, |r| r.cap() as u64);
    if written > cap {
        let mut grown = cap.max(1 << 20);
        while grown < written {
            grown *= 2;
        }
        mem.set_run(w, RunMap::open(tmp, grown as usize)?, &shared.readers);
        shared.run_remaps.fetch_add(1, AtomicOrdering::Relaxed);
    }
    Ok(())
}

impl RunMap {
    // The door (tests/data/door.txt): maps the handle vault::open_mapped gave.
    #[allow(clippy::disallowed_methods, clippy::disallowed_types)]
    pub(super) fn open(path: &Path, cap: usize) -> Result<RunMap> {
        let (file, held) = vault::open_mapped(path)?;
        // SAFETY: the file is appended to, and edited in no record bytes
        // while a table maps it (`SegmentWriter` patches only its head
        // reserve, which no reference names); it is cut only behind the
        // last commit's marker (`Db::unwrite_run_batch`), and a read stays
        // below `run_flushed`, which a commit publishes once nothing of it
        // can fail. Under a cipher the file is the run's
        // memory file, and `held` keeps the store's cache from giving its
        // pages back for as long as this maps them.
        let map =
            vault::mapped(unsafe { memmap2::MmapOptions::new().len(cap).map(file.as_os()?) })?;
        // Under a cipher the mapping reads the run's plaintext.
        held.keep_out_of_core(&map);
        Ok(RunMap { map, _held: held })
    }

    pub(super) fn cap(&self) -> usize {
        self.map.len()
    }
}

/// A staged value's head in a table with `refs`: the arena offset with
/// this bit, and `REF_ARENA2` for the second arena.
pub(super) const REF_STAGED: u64 = 1 << 62;
pub(super) const REF_ARENA2: u64 = 1 << 61;
pub(super) const REF_TAGS: u64 = REF_STAGED | REF_ARENA2;
/// A stream table's head: the value's offset in
/// the record stream above `REF_LEN_BITS` and its length in them, as a
/// committed reference packs a file offset, with `REF_ARENA2` where the
/// value is the copy in the second arena.
pub(super) const REF_STREAM: u64 = 1 << 60;
/// A committed reference: the value's file offset above these bits, its
/// length in them.
pub(super) const REF_LEN_BITS: u32 = 24;
pub(super) const REF_LEN_MASK: u64 = (1 << REF_LEN_BITS) - 1;

pub(super) fn ref_pack(off: u64, len: u32) -> u64 {
    debug_assert!(
        u64::from(len) <= REF_LEN_MASK,
        "a direct value fits the record"
    );
    (off << REF_LEN_BITS) | u64::from(len)
}

/// `MemTable::after`: the batch sealed into the log as well (a store
/// under a cipher).
pub(super) const RUN_LOGGED: u8 = 2;

/// The compact form's controller under a cipher, left out where the store
/// is told to leave it (`Options::zpages_under_cipher` off): the raw form
/// whatever the store measures. The form itself builds, seals and reads
/// there under `ZPages::Always` either way.
#[cfg(feature = "cipher")]
pub(super) fn cipher_controller(opts: &mut Options) {
    if opts.zpages == ZPages::Auto && !opts.zpages_under_cipher {
        opts.zpages = ZPages::Off;
    }
}

/// The most a write's record takes in a segment past its key's and its
/// value's bytes: a record's header, its extent written whole, and a
/// value's length.
pub(super) const RECORD_OVERHEAD: usize = 32;

/// The seal's threshold held to a quarter of the key section's limit
/// (`SegmentOptions::max_recs`), and a table full where its records reach
/// another quarter (`MemTable::recs_bound`, `RECORD_OVERHEAD`), read at
/// each new block of its log: past it by at most a block's writes, with
/// their bytes under the threshold, a seal writes no key section past the
/// limit and the seal queue never meets the writer's refusal of one. A
/// batch larger than the limit in one commit is one table, whose seal is
/// cut into pieces under it (`Db::seal_table`).
pub(super) fn hold_seal_under_recs(opts: &mut Options) {
    opts.seal_bytes = opts.seal_bytes.min(opts.segment.max_recs() / 4);
}

/// Where a writer's key section is full ahead of a key (`SegmentWriter::
/// recs_full`): `cap` less the most a record of an empty key takes, its
/// padded key, one extent and `inline_max` bytes inline padded
/// (`flatindex::record_len_tail`, which the compact form never passes), and
/// the three bytes of padding a key's length adds at the most past its own.
/// Zero where not even that fits, a writer of a record past its limit,
/// which the open refuses for a store (`check_options`).
pub(super) fn recs_cut_of(cap: usize, inline_max: usize) -> usize {
    cap.saturating_sub(record_past_key(inline_max))
}

/// The most a record takes past its key's bytes, with `inline_max` bytes
/// inline (`recs_cut_of`).
pub(super) fn record_past_key(inline_max: usize) -> usize {
    flatindex::record_len_tail(0, 1, inline_max).saturating_add(3)
}

/// The most bytes one record a store writes can take: its longest key
/// padded, one extent, and `inline_bytes` inline (`recs_cut_of`). `None`
/// past what a length holds.
pub(super) fn record_most(inline_bytes: usize) -> Option<usize> {
    if inline_bytes > flatindex::MAX_RECS {
        return None;
    }
    flatindex::record_len_tail(MAX_KEY_LEN, 1, inline_bytes).checked_add(3)
}

/// The records a table may hold before it is full (`MemTable::recs_bound`).
pub(super) fn recs_bound(opts: &Options) -> usize {
    opts.segment.max_recs() / 4
}

/// The bytes of a merge's input files together, each read by `len`
/// (`vault::len`, or a test's liar): a length that cannot be read is an
/// error, which the merge's start answers, and never a file of no bytes.
pub(super) fn inputs_bytes(
    dir: &Path,
    inputs: &[String],
    len: impl Fn(&Path) -> Result<u64>,
) -> Result<u64> {
    let mut b = 0u64;
    for n in inputs {
        b = b.saturating_add(len(&dir.join(n))?);
    }
    Ok(b)
}

#[cfg(test)]
mod inputs_bytes_read {
    use super::*;

    /// A length that cannot be read is the merge's error, never a file of
    /// no bytes: counted short, the inputs' bytes fell under the records
    /// cut (`Maint::start_compact`, `bytes < recs_cut`), which then was
    /// left off, and the merge met the writer's refusal of a key section
    /// past its limit.
    #[test]
    fn a_length_that_cannot_be_read_is_an_error() {
        let names = vec!["par-a".to_string(), "par-b".to_string()];
        let liar = |p: &Path| -> Result<u64> {
            if p.ends_with("par-b") {
                Err(std::io::Error::other("the length lied"))
            } else {
                Ok(7)
            }
        };
        let got = inputs_bytes(Path::new("d"), &names, liar);
        assert_eq!(
            got.map_err(|e| e.to_string()),
            Err("the length lied".to_string()),
            "a length that failed counted as no bytes"
        );
        let honest = |_: &Path| -> Result<u64> { Ok(7) };
        assert_eq!(inputs_bytes(Path::new("d"), &names, honest).unwrap(), 14);
    }
}

/// The bytes of segments below which an open keeps to its own thread: a
/// section is checked at some gigabytes a second, so a thread's start is
/// worth its price from a few milliseconds of them. The tests' stores are
/// small, and are opened by several threads whatever they hold.
pub(super) const OPEN_ALONE_BYTES: u64 = 16 << 20;

/// The threads an open of `live` runs on, itself among them.
pub(super) fn open_threads(dir: &Path, live: &[String]) -> usize {
    if live.len() < 2 {
        return 1;
    }
    // A length the open cannot read is answered by the segment's own open.
    let bytes: u64 = live
        .iter()
        .map(|n| vault::len(dir.join(n)).unwrap_or(0))
        .sum();
    if bytes < OPEN_ALONE_BYTES && !cfg!(feature = "testing") {
        return 1;
    }
    std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(live.len())
        .min(8)
}

/// `body` on a thread an open makes and joins before it returns, which says
/// so to the door.
pub(super) fn on_an_opens_thread<R>(body: impl FnOnce() -> R) -> R {
    let _covered = vault::counted("joined by the open, before there is a store");
    body()
}

/// `f` of every job, answered in the jobs' order, by `threads` threads, this
/// one among them, each taking the next job not taken. A thread that cannot
/// start leaves its share to the others. After a job that fails no later
/// one is begun, so the first failure in the answers is the one a single
/// thread would have met: every job before it was begun, and is answered.
///
/// None is begun until every thread stands: the jobs map files, and a thread
/// whose signal stack the kernel then has no mapping for (`vm.max_map_count`)
/// ends the process.
pub(super) fn in_order<J: Default + Send, T: Send>(
    threads: usize,
    jobs: &[std::sync::Mutex<J>],
    f: impl Fn(J) -> Result<T> + Sync,
) -> Vec<Result<T>> {
    let answers = Answers::of(jobs.len());
    let turn = OpenTurn::default();
    let (stands, stood) = std::sync::mpsc::channel();
    let go = std::sync::RwLock::new(());
    let held = go.write();
    #[cfg(test)]
    let standing = STANDING.take();
    let help = |stands: std::sync::mpsc::Sender<()>| {
        #[cfg(test)]
        if let Some(n) = &standing {
            n.fetch_add(1, AtomicOrdering::SeqCst);
        }
        let _ = stands.send(());
        drop(go.read());
        turn.take(jobs, &answers.each, &f);
    };
    let help = &help;
    std::thread::scope(|s| {
        let mut helpers = Vec::with_capacity(threads);
        let start = |_| {
            let stands = stands.clone();
            let named = thread_named("supdb-open");
            let helps = move || on_an_opens_thread(|| help(stands));
            named.spawn_scoped(s, helps).ok()
        };
        helpers.extend((1..threads).map_while(start));
        for _ in &helpers {
            let _ = stood.recv();
        }
        drop(held);
        turn.take(jobs, &answers.each, &f);
        for h in helpers {
            if let Err(p) = h.join() {
                std::panic::resume_unwind(p);
            }
        }
    });
    answers.in_order()
}

#[cfg(test)]
thread_local! {
    /// The helpers of this thread's next `in_order` are counted here as they
    /// stand.
    static STANDING: std::cell::Cell<Option<std::sync::Arc<AtomicUsize>>> =
        const { std::cell::Cell::new(None) };
}

/// `in_order` on this thread alone, for a job that reads what only this
/// thread may.
pub(super) fn in_order_here<J: Default, T>(
    jobs: &[std::sync::Mutex<J>],
    f: impl Fn(J) -> Result<T>,
) -> Vec<Result<T>> {
    let answers = Answers::of(jobs.len());
    OpenTurn::default().take(jobs, &answers.each, f);
    answers.in_order()
}

/// The answers of `in_order`'s jobs, each at its job's place, and the list
/// they are handed back in: room for every one, made before the first job.
/// The jobs map files, and a list that grew among them would ask for memory
/// where the kernel may have no mapping left to give (`vm.max_map_count`),
/// which ends the process.
struct Answers<T> {
    each: Vec<std::sync::Mutex<Option<Result<T>>>>,
    list: Vec<Result<T>>,
}

impl<T> Answers<T> {
    fn of(jobs: usize) -> Answers<T> {
        let mut each = Vec::with_capacity(jobs);
        each.resize_with(jobs, Default::default);
        Answers {
            each,
            list: Vec::with_capacity(jobs),
        }
    }

    /// Those of the jobs begun, which are the first ones.
    fn in_order(mut self) -> Vec<Result<T>> {
        let each = self.each.into_iter();
        let begun = each.map_while(|r| r.into_inner().unwrap_or_else(|e| e.into_inner()));
        self.list.extend(begun);
        self.list
    }
}

/// Which of `in_order`'s jobs is next, and whether one has failed.
#[derive(Default)]
pub(super) struct OpenTurn {
    pub(super) next: std::sync::atomic::AtomicUsize,
    pub(super) failed: std::sync::atomic::AtomicBool,
}

impl OpenTurn {
    fn take<J: Default, T>(
        &self,
        jobs: &[std::sync::Mutex<J>],
        answers: &[std::sync::Mutex<Option<Result<T>>>],
        f: impl Fn(J) -> Result<T>,
    ) {
        while !self.failed.load(AtomicOrdering::Relaxed) {
            let at = self.next.fetch_add(1, AtomicOrdering::Relaxed);
            let Some(job) = jobs.get(at) else { break };
            let job = std::mem::take(&mut *job.lock().unwrap_or_else(|e| e.into_inner()));
            let r = f(job);
            if r.is_err() {
                self.failed.store(true, AtomicOrdering::Relaxed);
            }
            *answers[at].lock().unwrap_or_else(|e| e.into_inner()) = Some(r);
        }
    }
}

/// The options refused before anything of a store is touched: a
/// number out of its bounds (`bounds::check`), and options that do not
/// stand beside each other.
pub(super) fn check_options(opts: &mut Options) -> Result<()> {
    bounds::check(opts)?;
    opts.respell()?;
    // A record no output can hold alone, its key the longest and its run
    // inline, which no cut ahead of a key can help (`Emitter::cut`): the
    // limit is the flat index's, or one a test lowered.
    let cap = opts.segment.max_recs().min(flatindex::MAX_RECS);
    match record_most(opts.inline_bytes) {
        Some(most) if most <= cap => {}
        most => {
            return Err(unsupported(&format!(
                "inline_bytes {} makes a record of a key of {MAX_KEY_LEN} bytes take {} bytes, \
                 past the key section's limit of {cap} bytes",
                opts.inline_bytes,
                most.map_or_else(|| "more".to_string(), |m| m.to_string())
            )));
        }
    }
    if opts.sync == SyncPolicy::EveryN(0) {
        return Err(unsupported(
            "SyncPolicy::EveryN(0) names no commit to sync at: SyncPolicy::Always syncs at \
             each, and SyncPolicy::Explicit at none",
        ));
    }
    if opts.atomicity == Atomicity::Write && opts.sync != SyncPolicy::Unlogged {
        return Err(unsupported(
            "Atomicity::Write takes each write by itself, from any thread, and logs none: it \
             needs SyncPolicy::Unlogged",
        ));
    }
    if opts.atomicity == Atomicity::Write && opts.adaptive_shape {
        return Err(unsupported(
            "adaptive_shape reads the live table beside its one writer: it needs \
             Atomicity::Batch",
        ));
    }
    if opts.shared_writers
        && (opts.atomicity != Atomicity::Write
            || opts.scan_block_cache
            || opts.direct_ingest
            || opts.upkeep != Upkeep::Inline)
    {
        return Err(unsupported(
            "shared_writers writes the live table from every thread with nothing logged: \
             it needs Atomicity::Write, Upkeep::Inline, and scan_block_cache and \
             direct_ingest off",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod open_in_order {
    use super::*;

    fn jobs(n: usize) -> Vec<std::sync::Mutex<usize>> {
        (0..n).map(std::sync::Mutex::new).collect()
    }

    /// The answers stand in the jobs' order whichever thread made each, and
    /// each job is done once. The first job waits for a job another thread
    /// begins, so more than one thread is at work.
    #[test]
    fn the_answers_are_in_the_jobs_order_from_several_threads() {
        let begun = std::sync::Barrier::new(2);
        let me = std::thread::current().id();
        let got = in_order(4, &jobs(100), |i| {
            if i < 2 {
                begun.wait();
            }
            Ok((i, std::thread::current().id()))
        });
        let got: Vec<_> = got.into_iter().map(|r| r.unwrap()).collect();
        assert_eq!(
            got.iter().map(|g| g.0).collect::<Vec<_>>(),
            (0..100).collect::<Vec<_>>()
        );
        assert!(got.iter().any(|g| g.1 != me), "the premise: a helper");
    }

    /// No job is begun before every helper stands.
    #[test]
    fn no_job_is_begun_before_every_thread_stands() {
        for _ in 0..200 {
            let stood = std::sync::Arc::new(AtomicUsize::new(0));
            STANDING.set(Some(stood.clone()));
            let got = in_order(8, &jobs(8), |_| Ok(stood.load(AtomicOrdering::SeqCst)));
            let got: Vec<_> = got.into_iter().map(|r| r.unwrap()).collect();
            assert_eq!(got, [7; 8]);
        }
    }

    /// Of two jobs that fail, the earlier is the first failure answered
    /// though the later fails first, and no job after them all is begun.
    #[test]
    fn the_first_failure_is_the_earliest_jobs() {
        let late = std::sync::Barrier::new(2);
        let got = in_order(2, &jobs(1000), |i| match i {
            0 => {
                late.wait();
                Err(err("the earlier"))
            }
            1 => {
                late.wait();
                Err(err("the later"))
            }
            _ => Ok(i),
        });
        let first = got.iter().find_map(|r| r.as_ref().err()).unwrap();
        assert!(first.to_string().contains("the earlier"), "{first}");
        assert!(got.len() < 1000, "every job was begun past a failure");
        let got = in_order_here(&jobs(5), |i| if i == 3 { Err(err("3")) } else { Ok(i) });
        assert_eq!(got.len(), 4);
        assert!(got[3].is_err());
    }

    /// The list handed back has room for every job, however few were begun:
    /// it was made before any of them. Every job from the fourth on fails,
    /// so that each thread ends at its first of them, however late it runs.
    #[test]
    fn the_answers_have_their_room_before_the_first_job() {
        let fails = |i| if i >= 3 { Err(err("3")) } else { Ok(i) };
        for threads in [0, 1, 4] {
            let got = match threads {
                0 => in_order_here(&jobs(1000), fails),
                n => in_order(n, &jobs(1000), fails),
            };
            assert!(got.len() <= 3 + 4, "the premise: jobs not begun");
            assert!(got.capacity() >= 1000, "{threads}: {}", got.capacity());
        }
    }
}

/// The live segment set, named atomically.
///
/// A compaction writes new files and retires old ones, and a crash between
/// those two acts would otherwise leave both on disk -- every merged record
/// readable twice. The manifest is the swap point: a publish writes one of
/// two slot files in place and fsyncs it, each publish a sequence past the
/// last and never into the slot that holds the newest manifest known
/// durable, the last whose fdatasync returned (`SlotChoice`); an open takes
/// the newest valid slot and fdatasyncs both slots before it removes a file
/// or writes over either, so a reopen sees exactly one of the two sets and
/// a publish torn by a crash is the slot it ignores. Segment files not
/// named by the manifest are orphans from an interrupted job and are
/// deleted at open. The slot's layouts 1 and 2, of a store of format
/// version 1, are refused (`MANIFEST_VERSIONS_OF_1`); `docs/layout.md`
/// gives the layouts this release writes.
///
/// `SUPDBMAN\x03 | u64 publish_seq | u32 body_len | u32 crc | body`, body
/// being the covered WAL sequence and then each live segment's name, and
/// the CRC over the sequence and the body. A version-3 body ends in the store's format version
/// (`STORE_FORMAT`), the four bytes behind the names: a reader from before
/// it stops at the names and never reads the word, and a body without it
/// was written before versions were recorded, which is version 1. Behind
/// the version, eight bytes name the oldest log file the slot needs
/// (`Manifest::needs_log`), which a reader from before them never reads
/// and a body without them reads as nothing known: a release that does not
/// read them opens the store as it did, without the check they allow.
/// Behind those, four bytes of checks (`MANIFEST_CLEAN`), read and written
/// the same way: a reader from before them stops at the word before, and a
/// body without them says nothing, which is what such a release writes.
///
/// A version-4 body is a version-3 body whose names are written by their
/// fields (`manifest_names_v4`): a partition's or a piece's name as its
/// kind, its id, its sequence and its two fences, each fence the bytes it
/// shares with the fence written before it and the rest, so a boundary two
/// partitions share is written once and a fence's bytes once, not twice in
/// hex; any other name whole, under a four-byte length. A version-3 reader
/// would take a version-4 body's first bytes for a name's length and read
/// on, so the magic moves and it refuses the slot as a newer release's.
pub(super) const MANIFEST_MAGIC: &[u8; 9] = b"SUPDBMAN\x04";
/// A version-3 manifest's magic, which this release reads and a test
/// writes as the release before it did (`manifest_encode_as`).
pub(super) const MANIFEST_MAGIC_V3: &[u8; 9] = b"SUPDBMAN\x03";
/// The magic's bytes before the version byte: a manifest that carries them
/// with a version past this one's is a newer release's, refused as one.
pub(super) const MANIFEST_HEAD: &[u8; 8] = b"SUPDBMAN";

/// The bit of a version-3 body's checks word, behind the log file it needs,
/// that says no partition the slot names holds a record with no value
/// (`Seg::bare`). A release from before the word reads no further than the
/// word before it and writes none, so a slot it writes over a store says
/// nothing of the store's partitions, and the next open walks them to find
/// out: a partition it promoted may hold such a record.
pub(super) const MANIFEST_CLEAN: u32 = 1;

/// The bit of the same word that says the store keeps a log: its live
/// file's name was made before the slot's, and from then on the directory
/// always holds a log file. A creation makes its log file and then renames its
/// slot into place, and one sync of the directory covers both: the bit rests
/// there on a filesystem that keeps a directory's changes in the order they
/// were made, as a journal does. A creation's slot says so and so does every
/// slot the segment work writes (`Maint::write_slot`); a checkpoint's, which
/// holds no log, does not. A store whose slot says it and whose directory
/// holds no log file has lost what the log held (`Db::log_refusal`). A
/// release from before the bit neither reads nor writes it, and a slot
/// without it says nothing.
pub(super) const MANIFEST_HAS_LOG: u32 = 2;

/// The store's format version: one number for the files a store's
/// directory holds, recorded in every manifest the store writes and
/// checked when the store opens, before anything in its directory is
/// swept, replayed or written.
///
/// Version 1 is the first one recorded, and it names the files as they
/// stand at it: the segment's superblock (version 0007, `format::MAGIC_FNV`),
/// the manifest (`SUPDBMAN\x03`), the WAL (`SUPDBWL\x04`), the ordered
/// index (`SUPDORD1`) and the compact form's file (`SUPDZPG2`). A change
/// that moves any of those moves this, and
/// `store_format_names_the_files_magics` is the test that holds the two
/// together.
///
/// Version 2 puts a run of ordered ingest in the store's sequence: its
/// records take one number each, as a WAL record does, where they took
/// none; its file says where it starts (`run_note`); and a WAL file may
/// begin on a boundary a run left unsynced (`SUPDBWL\x06`,
/// `WAL_LOOSE_RUN`). A release from before it replays a version-2 log as
/// one with records missing wherever a run stood, and refuses the new
/// kind as no WAL at all, so the version says it first. This release
/// does not read version 1 (`STORE_FORMAT_OLDEST`).
///
/// Version 4 has a run's commit markers name what a returned sync had
/// covered of the run's file (`DIRECT_MARK_NAMED`), each under a CRC
/// xored with that of a seed the run's note carries (`RUN_NOTE_SEEDED`),
/// the note standing twice in the superblock page, so that an open
/// refuses a run with a durable commit missing where it cut the file at
/// the damage, and finds no marker of the run's inside a value; has a
/// manifest name a partition by its fields, each fence front-coded and
/// under a length a key's own fits (`MANIFEST_MAGIC`, `manifest_names_v4`),
/// where version 2 wrote a name whole in hex under a two-byte length; and
/// has a segment's key index hash its keys under a seed its header carries
/// (`format::MAGIC`, version 0008; `flatindex::Seed`). A release of version
/// 2 refuses the slot's magic as a newer release's, and such a segment at
/// its magic. A store of version 2 reads as it did -- its segments
/// of 0007 by FNV-1a until a merge writes them again, and a run it left,
/// its note and markers of the kinds before, walked unseeded to its last
/// good marker with nothing named -- and is a version-4 store from the
/// open on, both slots rewritten.
///
/// What a release promises: it opens a store of any version from
/// `STORE_FORMAT_OLDEST` to its own, and refuses any other with an error
/// that names the store's version and the ones it reads, so it never opens
/// a store it would misread. A store whose manifests record no version,
/// or that has no manifest, was written before versions were, and is
/// version 1.
pub const STORE_FORMAT: u32 = 4;

/// The format version of a store kept in one file (`Options::one_file`):
/// version 4's log, its runs, its segments' bytes and its manifests, with
/// the segments, their ordered indexes and their form files extents of the
/// store's data file, which each manifest lists the places of behind its
/// own bytes, each name under a four-byte length (`onefile::One::image`).
/// A release from before it finds none of the files such a manifest names,
/// so the version says it first.
#[doc(hidden)]
pub const STORE_FORMAT_ONE: u32 = 5;

/// A store kept in one file as it was beside version 2, its runs of the
/// markers before version 4's and its table's names under two-byte
/// lengths: read, and `STORE_FORMAT_ONE` from the open on, as a version-2
/// store of files is version 4.
pub(super) const STORE_FORMAT_ONE_BEFORE: u32 = 3;

/// Whether `format` is of a store kept in one file.
pub(super) fn store_format_in_one(format: u32) -> bool {
    matches!(format, STORE_FORMAT_ONE | STORE_FORMAT_ONE_BEFORE)
}

/// The oldest store format version this release opens: 2, the version
/// the release v0.1.0 wrote (`tests/data/v0.1.0`).
pub const STORE_FORMAT_OLDEST: u32 = 2;
const _: () = assert!(STORE_FORMAT_OLDEST <= STORE_FORMAT);

/// The refusal for a store of format `format` where this release reads
/// another; `Ok` where it reads it.
pub(super) fn check_store_format(dir: &Path, format: u32) -> Result<()> {
    if (STORE_FORMAT_OLDEST..=STORE_FORMAT).contains(&format) || store_format_in_one(format) {
        return Ok(());
    }
    let reads = if STORE_FORMAT_OLDEST == STORE_FORMAT {
        format!("version {STORE_FORMAT}")
    } else {
        format!("versions {STORE_FORMAT_OLDEST} to {STORE_FORMAT}")
    };
    let whose = if format > STORE_FORMAT {
        "a newer release's"
    } else {
        "an older release's"
    };
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        format!(
            "the store at {} is format version {format}, {whose}; this release reads {reads}, \
             and {STORE_FORMAT_ONE_BEFORE} and {STORE_FORMAT_ONE}, stores kept in one file",
            dir.display()
        ),
    ))
}
/// The slot layouts of a store of format version 1 alone, before the
/// store's format was recorded: their magics' version bytes. Such a slot
/// is refused by the store's version (`manifest_of_version_1`).
pub(super) const MANIFEST_VERSIONS_OF_1: [u8; 2] = [1, 2];

/// A slot of a layout only a store of format version 1 wrote
/// (`MANIFEST_VERSIONS_OF_1`), refused as that store's version is, with
/// the words of `check_store_format`: this release does not read it.
pub(super) fn manifest_of_version_1(dir: &Path, buf: &[u8]) -> Result<()> {
    if buf.len() > MANIFEST_HEAD.len()
        && &buf[..MANIFEST_HEAD.len()] == MANIFEST_HEAD
        && MANIFEST_VERSIONS_OF_1.contains(&buf[MANIFEST_HEAD.len()])
    {
        return check_store_format(dir, 1);
    }
    Ok(())
}
/// A bit of the flag byte behind each name in a version-3 body: the segment
/// was named before it was durable, as an option of 0.1.0's, off there, had
/// it. No slot this release writes marks a name, and an open refuses where the
/// newest one does (`Manifest::pending`).
pub(super) const MANIFEST_PENDING: u8 = 1;
/// The two slot files a publish writes in place. Which one a publish
/// writes is chosen by durability, not by its sequence: never the slot
/// holding the newest manifest known durable -- the last whose fdatasync
/// returned -- so that slot stands whole on the device under any write in
/// flight, and a slot written and not yet synced is written over again by
/// the next publish rather than left as the only newer one (`Maint::slot`).
pub(super) const MANIFEST_SLOTS: [&str; 2] = ["manifest", "manifest.alt"];

/// The name a creation writes its first slot under (`Db::create`): made
/// empty and behind a barrier before anything else of the store, and
/// renamed to the first slot once everything the slot says is made. Its
/// name is a slot's prefix, so under a cipher it is a file of the
/// directory's own as the slots are (`vault`).
pub(super) const CREATE_TEMP: &str = "manifest.tmp";

/// Whether a directory's `names` are ones a creation a crash ended before
/// its first slot landed leaves, and nothing else: no slot, its temp name or
/// a cipher's marker, and only names a creation writes before its slot --
/// the lock, the temp name, the first log file and its spare, the first
/// run's file made ahead, the data file of a store in one file, and a
/// cipher's marker under its own temp name or its own. A store's marker
/// stands for its whole life, so where it alone says a creation was begun
/// the bytes are asked as well (`dir_verdict_at`).
pub(super) fn unfinished_create(names: &[String]) -> bool {
    names.iter().any(|n| begins_create(n))
        && names.iter().all(|n| before_slot(n) || begins_create(n))
}

/// Whether `n` is a name a creation leaves ahead of its first slot, but one
/// that says it was begun (`begins_create`): the mark of a failed sync of the
/// directory among them.
fn before_slot(n: &str) -> bool {
    n == StoreLock::NAME
        || n == "wal-00000000"
        || n == "spare-00000000"
        || n == "direct-00000000.tmp"
        || n == onefile::NAME
        || n == vault::DIR_LOST_MARK
}

/// Whether `n` is a name that says a creation was begun and no slot of it
/// landed: the slot's temp name, or a cipher's marker under either name.
fn begins_create(n: &str) -> bool {
    n == CREATE_TEMP || n.strip_suffix(".tmp").unwrap_or(n) == vault::MARKER
}

/// What a directory's listing holds, for a creation and an open alike
/// (`dir_verdict`).
#[derive(Debug, PartialEq, Eq)]
pub(super) enum DirVerdict {
    /// No name but the store's lock: a creation makes a store here, and
    /// an open finds none.
    Empty,
    /// What a creation a crash ended left (`unfinished_create`): a creation
    /// takes it again, under the lock and by that listing's names, and an
    /// open finds no store.
    Unfinished,
    /// A store of any form: a slot, whole or damaged -- a store under a
    /// cipher names its slots in the clear beside its marker -- a store
    /// kept in one file, its partitions, or what a store from before
    /// manifests holds, segments and a log. A creation refuses it; an open
    /// opens it, and answers damage itself.
    Store,
    /// Files of another: refused by both, left as found.
    Other,
}

/// The verdict on a directory by its `names`, one rule for `Db::create`
/// and `Db::open`.
pub(super) fn dir_verdict(names: &[String]) -> DirVerdict {
    if names.iter().all(|n| n == StoreLock::NAME) {
        return DirVerdict::Empty;
    }
    if unfinished_create(names) {
        return DirVerdict::Unfinished;
    }
    let store = |n: &str| {
        MANIFEST_SLOTS.contains(&n)
            || n == onefile::NAME
            || (["seg-", "par-", "pcs-"].iter().any(|p| n.starts_with(p)) && n.ends_with(".sup"))
            || Db::wal_id_of(Path::new(n)).is_some()
    };
    if names.iter().any(|n| store(n)) {
        DirVerdict::Store
    } else {
        DirVerdict::Other
    }
}

/// The verdict on the directory `dir` of `names`: by the names
/// (`dir_verdict`), and by the bytes where the names are ones a creation
/// writes and its temp name is not among them (`bare_create`): the release
/// v0.1.0 made none ahead of its first slot, and a store whose slots are gone
/// has the rest. This release's creation makes the temp name behind the
/// marker and ahead of all else.
pub(super) fn dir_verdict_at(dir: &Path, names: &[String]) -> DirVerdict {
    match dir_verdict(names) {
        DirVerdict::Store | DirVerdict::Unfinished if !names.iter().any(|n| n == CREATE_TEMP) => {
            // Files that cannot be read are taken for a store's.
            match bare_create(dir, names) {
                Ok(true) => DirVerdict::Unfinished,
                _ => DirVerdict::Store,
            }
        }
        v => v,
    }
}

/// Whether `dir` holds what a creation by the release v0.1.0 left that was
/// killed before its first slot was written, and nothing a store ever wrote
/// into: the lock, a cipher's marker, the mark of a failed sync of the
/// directory, the first log file and its spare with no frame, the first run's
/// file and the first slot empty, and a data file that ends at its head.
/// Any byte past those is a store's, whose loss a creation over it would be.
fn bare_create(dir: &Path, names: &[String]) -> Result<bool> {
    for n in names {
        let p = dir.join(n);
        let bare = match n.as_str() {
            StoreLock::NAME | vault::DIR_LOST_MARK => true,
            "wal-00000000" | "spare-00000000" => Wal::holds_nothing(&p)?,
            onefile::NAME => vault::len(&p)? <= onefile::HEAD,
            "direct-00000000.tmp" => vault::len(&p)? == 0,
            n if n == MANIFEST_SLOTS[0] => vault::len(&p)? == 0,
            n => begins_create(n),
        };
        if !bare {
            return Ok(false);
        }
    }
    Ok(true)
}

/// What a refusal says was found: the names, a few of them.
pub(super) fn dir_found(names: &[String]) -> String {
    let shown: Vec<&str> = names.iter().take(8).map(String::as_str).collect();
    if names.len() > shown.len() {
        format!(
            "{}, and {} more",
            shown.join(", "),
            names.len() - shown.len()
        )
    } else {
        shown.join(", ")
    }
}

/// What a creation found that it did not make: the directory, and a
/// `LOCK` in it (an unfinished creation's).
#[derive(Clone, Copy)]
pub(super) struct Found {
    pub(super) dir: bool,
    pub(super) lock: bool,
}

/// What a refused creation's put back leaves where it fails part way.
pub(super) const NOT_PUT_BACK: &str =
    "the directory may hold an empty store, which an open reads as empty \
                            and a creation refuses";

/// The `names` of a creation in `dir` removed, under its lock: one a crash
/// ended, or one refused. A name no creation writes is another program's, made
/// there since the creation read the directory as empty, and stays. Stopped at
/// any step, by a failure or a power cut, it leaves an unfinished creation
/// (`unfinished_create`), or the empty store it found. So the slots go first,
/// the first of them back to the temp name it was written under, which with a
/// cipher's marker says what the others are and goes last; each behind a
/// barrier.
pub(super) fn unmake(
    dir: &Path,
    names: &[String],
    synced: impl Fn(&Path) -> Result<()>,
) -> Result<()> {
    let slot = |i: usize| names.iter().any(|n| n == MANIFEST_SLOTS[i]);
    if slot(1) {
        vault::remove_file(dir.join(MANIFEST_SLOTS[1]))?;
    }
    if slot(0) {
        vault::rename(dir.join(MANIFEST_SLOTS[0]), dir.join(CREATE_TEMP))?;
    }
    if slot(0) || slot(1) {
        synced(dir)?;
    }
    for n in names {
        if n != StoreLock::NAME && before_slot(n) {
            vault::remove_file(dir.join(n))?;
        }
    }
    synced(dir)?;
    for n in names
        .iter()
        .filter(|n| begins_create(n) && *n != CREATE_TEMP)
    {
        vault::remove_file(dir.join(n))?;
    }
    if slot(0) || names.iter().any(|n| n == CREATE_TEMP) {
        vault::remove_file(dir.join(CREATE_TEMP))?;
    }
    Ok(())
}

/// What a creation made from its lock to its return, put back where a step of
/// it failed with `e`, its vault and its store let go: the names it made
/// removed (`unmake`), the `LOCK` unlinked while it is still held where the
/// creation made it (`StoreLock::unlink`), the directory synced, and the
/// directory itself removed and its parent synced where the creation made it.
/// Under the kernel's key the directory's policy stays: the kernel sets one on
/// an empty directory and takes none back. With no lock, nothing was decided
/// under one and nothing of the store's was made but the directory and, where
/// the lock itself was refused, its file, which stands in no creation's way
/// and is not unlinked by a process that does not hold it. `e` is answered; a
/// put back that fails is said beside it, but for a directory's sync where the
/// slot had no name yet: what a power cut can bring back of the names removed
/// is then an unfinished creation, which the next one takes.
///
/// The directory is removed with the lock still held, by a call that takes an
/// empty one alone: one another creation has made its `LOCK` in since is that
/// creation's. One that found the directory and has yet to make its `LOCK`
/// finds it gone and makes it again (`Db::create`).
pub(super) fn put_back(
    dir: &Path,
    found: Found,
    lock: Option<StoreLock>,
    e: std::io::Error,
) -> std::io::Error {
    let synced = |d: &Path, slot: bool| match vault::sync_dir_alone(d) {
        Err(b) if slot => Err(b),
        _ => Ok(()),
    };
    let mut slot = false;
    let back = (|| -> Result<()> {
        if let Some(lock) = &lock {
            let names = vault::names(dir)?;
            slot = names.iter().any(|n| MANIFEST_SLOTS.contains(&n.as_str()));
            unmake(dir, &names, |d| synced(d, slot))?;
            if !found.lock {
                lock.unlink(dir)?;
            }
            synced(dir, slot)?;
        }
        if !found.dir {
            remove_empty(dir, |p| synced(p, slot))?;
        }
        Ok(())
    })();
    match back {
        Ok(()) => e,
        Err(b) => {
            // The store that may stand is opened in the same boot, over names
            // a sync that failed here was for.
            if vault::exists(dir.join(MANIFEST_SLOTS[0])) {
                vault::mark_dir_lost(dir);
            }
            vault::reworded(
                &e,
                format!(
                    "{e}; and what the creation made was not all put back: {b}: {NOT_PUT_BACK}"
                ),
            )
        }
    }
}

/// `dir` removed and its parent synced, by `synced`, where `dir` is empty,
/// and left where it is not: a name in it is another's, made since.
fn remove_empty(dir: &Path, synced: impl Fn(&Path) -> Result<()>) -> Result<()> {
    match vault::remove_dir(dir) {
        Ok(()) => synced(parent_of(dir)),
        Err(_) if !vault::names(dir)?.is_empty() => Ok(()),
        Err(e) => Err(e),
    }
}

/// The directory `path`'s own name is in.
pub(super) fn parent_of(path: &Path) -> &Path {
    match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    }
}

/// The directory `dir`'s own name made durable, for a creation, which `made`
/// it or found it standing. One found standing is its caller's to have made
/// durable, where the one it is in is not this process's to read or is of a
/// filesystem that syncs no directory. One made here in a directory this
/// process may not read is synced through itself (`vault::sync_made`).
#[cold]
#[inline(never)]
pub(super) fn sync_name(dir: &Path, made: bool) -> std::io::Result<()> {
    use std::io::ErrorKind::{InvalidInput, PermissionDenied};
    let over = parent_of(dir);
    match vault::sync_dir_alone(over) {
        Err(e) if !made && matches!(e.kind(), PermissionDenied | InvalidInput) => Ok(()),
        Err(e) if e.kind() == PermissionDenied => vault::sync_made(dir, e).map_err(|e| {
            let what = format!(
                "the name {} is in a directory that cannot be read, and was not synced: {e}",
                dir.display()
            );
            vault::reworded(&e, what)
        }),
        r => r.map_err(|e| {
            let what = format!("{} could not be synced: {e}", over.display());
            vault::reworded(&e, format!("the name {} in {what}", dir.display()))
        }),
    }
}

/// A creation's refusal of a directory that is not empty and holds no
/// creation a crash ended: nothing was removed.
pub(super) fn create_refused(dir: &Path, names: &[String], verdict: &DirVerdict) -> std::io::Error {
    let what = match verdict {
        DirVerdict::Store => "a store",
        _ => "files of another",
    };
    std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        format!(
            "refused: {} holds {what} ({}): a store is created only in an empty directory \
             or over a creation that never finished; nothing was removed{}",
            dir.display(),
            dir_found(names),
            match verdict {
                DirVerdict::Store => "; Db::open opens it",
                _ => "",
            }
        ),
    )
}

/// An open's answer where no directory is at `dir`, the system's, `e`,
/// under it.
#[cold]
pub(super) fn no_directory(dir: &Path, e: std::io::Error) -> std::io::Error {
    let what = format!("no store at {}: there is no directory there", dir.display());
    crate::error::marked(crate::ErrorKind::NoStore, vault::context(e, &what))
}

/// An open's answer where there is no store: nothing was made.
pub(super) fn no_store(dir: &Path, names: &[String], verdict: &DirVerdict) -> std::io::Error {
    let found = match verdict {
        DirVerdict::Empty => "an empty directory".to_string(),
        DirVerdict::Unfinished => {
            format!("a creation that never finished left {}", dir_found(names))
        }
        _ => format!("files of another, {}", dir_found(names)),
    };
    crate::error::marked(
        crate::ErrorKind::NoStore,
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!(
                "no store at {}: {found}; Db::create makes the store there",
                dir.display()
            ),
        ),
    )
}

/// What an open's own manifest writes go through, taken together for the
/// steps of the open that write one beside the open itself -- the runs it
/// recovers (`Db::finish_run`): the slot choice, the record of the slot
/// files' synced sequences, and a test's tear of the first write.
pub(super) struct OpenSlots {
    pub(super) slot: SlotChoice,
    pub(super) synced: [u64; 2],
    pub(super) tear: bool,
    /// The log file the slot taken needs (`Manifest::needs_log`), which
    /// every slot the open writes carries on.
    pub(super) needs_log: u64,
    /// What the slot taken said of the store (`Manifest::says`),
    /// which every slot the open writes says again.
    pub(super) says: u32,
}

/// Which manifest slot a publish writes: never the one holding the newest
/// manifest known durable, so that one stands whole under the write. A
/// slot is known durable when an fdatasync covering its last write has
/// returned -- never when the write or the sync is issued -- and from then
/// the other slot is the one written. So two publishes with no sync
/// between them write the same slot, the second over the first, which
/// never was the store's only manifest on the device.
#[derive(Clone, Copy, Debug)]
pub(super) struct SlotChoice {
    /// The slot holding the newest manifest whose fdatasync returned.
    pub(super) durable: usize,
}

impl SlotChoice {
    /// None known durable: the first publish writes the first slot.
    pub(super) const NONE: SlotChoice = SlotChoice { durable: 1 };

    /// The slot the next publish writes.
    pub(super) fn next(&self) -> usize {
        1 - self.durable
    }

    /// An fdatasync covering `slot`'s last write has returned.
    pub(super) fn landed(&mut self, slot: usize) {
        self.durable = slot;
    }

    /// The open's publish of `seq` into the next slot, which is the
    /// durable one once the write has returned, its fsync with it. The
    /// slot written.
    pub(super) fn write_shape(
        &mut self,
        dir: &Path,
        seq: u64,
        covered_seq: u64,
        (needs_log, says): (u64, u32),
        names: &[String],
        tear: bool,
    ) -> Result<usize> {
        let slot = self.next();
        manifest_write_slot(dir, slot, seq, covered_seq, needs_log, says, names, tear)?;
        self.landed(slot);
        // On the device: what no manifest from this one on lists is
        // room a store in one file may write over. A plain store's
        // table, which an open that names a recovered run's piece
        // tells here; under a cipher a run is no file an open
        // recovers, so its open publishes over a table nothing waits
        // in, and the segment work tells the vault's
        // (`Maint::slot_told`).
        if let Some(one) = vault::one_under(dir) {
            one.durable(seq);
        }
        Ok(slot)
    }
}

#[cfg(feature = "testing")]
/// A test's view of one manifest slot write the segment work is about to
/// make (`Db::watch_slot_writes`).
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub struct SlotWrite {
    /// The publish sequence being written.
    pub seq: u64,
    /// The log sequence the slot says its segments cover: every commit
    /// below it is in a segment it names.
    pub covered: u64,
    /// The slot file it goes to: an index into `["manifest", "manifest.alt"]`.
    pub slot: usize,
    /// Written without its fdatasync, the sync owed: a drain's
    /// (`publish_unsynced`).
    pub deferred: bool,
    /// Per slot file, the sequence whose write the last fdatasync of that
    /// file this process saw return covered -- the open's included -- since
    /// the watch was set; zero for none.
    pub synced: [u64; 2],
}

/// A test's: the segment work paused while this lives
/// (`Db::pause_segment_work`); dropped, it goes on.
#[cfg(feature = "testing")]
#[doc(hidden)]
pub struct SegmentWorkPaused {
    pub(super) _until: std::sync::mpsc::Sender<()>,
}

#[cfg(feature = "testing")]
/// A test's: run on the segment work's thread before each slot write.
#[doc(hidden)]
pub type SlotWatch = std::sync::Arc<dyn Fn(&SlotWrite) + Send + Sync>;

/// A test's: run on the writer's thread before each fdatasync of the live
/// log file a sync by policy makes (`Db::watch_log_sync`).
#[cfg(feature = "testing")]
#[doc(hidden)]
pub type LogSyncWatch = std::sync::Arc<dyn Fn(&Db) + Send + Sync>;

/// Every spare in `dir` removed, at open: the shape before the slots
/// linked the manifest a publish replaced under a spare name,
/// `manifest.prev-` and a number, for its segment work to unlink when
/// idle, and a store it left closed or crashed before that may hold one.
pub(super) fn sweep_manifest_spares(dir: &Path) -> Result<()> {
    for name in vault::names(dir)? {
        let spare = name.strip_prefix("manifest.prev-");
        if spare.is_some_and(|n| numbered(n, 1).is_some()) {
            let _ = vault::remove_file(dir.join(name));
        }
    }
    Ok(())
}

/// A manifest's bytes: the header, then the covered sequence, the names and
/// the store's format version.
pub(super) fn manifest_encode(
    seq: u64,
    covered_seq: u64,
    needs_log: u64,
    says: u32,
    names: &[String],
) -> Vec<u8> {
    manifest_encode_with(seq, covered_seq, names, Some(STORE_FORMAT), needs_log, says)
}

/// `manifest_encode` recording `format`, or no version where it is `None`,
/// as a release before versions wrote: the tests' way to make the stores
/// another release would leave.
#[cfg(test)]
pub(super) fn manifest_encode_as(
    seq: u64,
    covered_seq: u64,
    names: &[String],
    format: Option<u32>,
) -> Vec<u8> {
    manifest_encode_body(seq, covered_seq, names, format, 0, 0, false)
}

/// docs/layout.md 3.2 gives the bits of a slot's `checks` their numbers, and
/// a reader written from it takes them by those.
#[cfg(test)]
#[test]
fn the_document_numbers_the_bits_of_checks() {
    let doc = concat!(env!("CARGO_MANIFEST_DIR"), "/docs/layout.md");
    let doc = std::fs::read_to_string(doc).unwrap();
    for (name, bit) in [
        ("MANIFEST_CLEAN", MANIFEST_CLEAN),
        ("MANIFEST_HAS_LOG", MANIFEST_HAS_LOG),
    ] {
        let said = format!("Bit {} (`{name}`):", bit.trailing_zeros());
        assert!(bit.is_power_of_two() && doc.contains(&said), "no {said}");
    }
}

/// `manifest_encode_as` with the log file the slot needs behind the format
/// word (`Manifest::needs_log`), where a format is recorded: zero is
/// the store's first. A reader from before the word stops at the
/// format and never reads it. Behind it what the slot says of the store
/// (`MANIFEST_CLEAN`, `MANIFEST_HAS_LOG`), which a reader from before them never
/// reads and a release from before them never writes.
pub(super) fn manifest_encode_with(
    seq: u64,
    covered_seq: u64,
    names: &[String],
    format: Option<u32>,
    needs_log: u64,
    says: u32,
) -> Vec<u8> {
    manifest_encode_body(seq, covered_seq, names, format, needs_log, says, true)
}

/// `manifest_encode_with` in a version-4 body where `v4`, else in the
/// version-3 body a release before it wrote, every name whole under a
/// two-byte length -- which a name past 65,535 bytes does not fit, and a
/// test's store of the release before never holds.
pub(super) fn manifest_encode_body(
    seq: u64,
    covered_seq: u64,
    names: &[String],
    format: Option<u32>,
    needs_log: u64,
    says: u32,
    v4: bool,
) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&covered_seq.to_le_bytes());
    body.extend_from_slice(&(names.len() as u32).to_le_bytes());
    if v4 {
        // A partition's fields and the few bytes its fences do not share
        // with the fences before them: once, where the body grew a step at
        // a time.
        body.reserve(names.len() * 40 + 32);
        manifest_names_v4(&mut body, names);
    } else {
        for n in names {
            body.extend_from_slice(&(n.len() as u16).to_le_bytes());
            body.extend_from_slice(n.as_bytes());
            body.push(0);
        }
    }
    if let Some(f) = format {
        body.extend_from_slice(&f.to_le_bytes());
        body.extend_from_slice(&needs_log.to_le_bytes());
        body.extend_from_slice(&says.to_le_bytes());
    }
    let crc = block::crc32_resume(crc32(&seq.to_le_bytes()), &body);
    let mut out = Vec::with_capacity(body.len() + 25);
    out.extend_from_slice(if v4 {
        MANIFEST_MAGIC
    } else {
        MANIFEST_MAGIC_V3
    });
    out.extend_from_slice(&seq.to_le_bytes());
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&body);
    out
}

/// A version-4 name's kind (`manifest_names_v4`): written whole, a
/// partition's (`par-`) or an aligned piece's (`pcs-`); the high bit is
/// `MANIFEST_PENDING`'s.
pub(super) const NAME_WHOLE: u8 = 0;
pub(super) const NAME_PAR: u8 = 1;
pub(super) const NAME_PCS: u8 = 2;
pub(super) const NAME_PENDING_BIT: u8 = 0x80;

/// The number `text` is where it is as the store writes one of `width` digits
/// or as many as it takes: digits alone, and no zero ahead of a longer one.
pub(super) fn numbered(text: &str, width: usize) -> Option<u64> {
    let whole = text.len() == width || text.len() > width && !text.starts_with('0');
    (whole && text.bytes().all(|b| b.is_ascii_digit()))
        .then(|| text.parse().ok())
        .flatten()
}

/// A file of the store's that a manifest does or does not name, by its name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Named {
    /// A segment (`Db::seg_name`, `fenced_name`), under its whole name or the
    /// short form a directory takes of it (`vault::fitted`).
    Segment,
    /// A segment's ordered index (`Db::ord_name`).
    Index,
    /// A segment's form file (`zfile::zpg_name`), or one retired
    /// (`zfile::zpg_dead_name`).
    Form,
    /// A seal's or a merge's output under its temp name, or a held file's
    /// copy (`vault::HELD`).
    Temp,
}

/// What `name` is of the files an open or a failed merge removes, and the id
/// it carries, where it is a name the store writes to the letter. Any other
/// name, whatever it begins with, is a stranger's: it is passed over and
/// left (`Db::log_id` is the same of a log's).
pub(super) fn name_kind(name: &str) -> Option<(Named, Option<u64>)> {
    if name == vault::HELD {
        return Some((Named::Temp, None));
    }
    let temp = |prefix| Db::id_named(name, prefix, ".tmp");
    if let Some(id) = temp("seal-").or_else(|| temp("compact-")) {
        return Some((Named::Temp, Some(id)));
    }
    let two = |rest: &str| {
        let (id, end) = rest.split_once('-')?;
        numbered(end, 16)?;
        numbered(id, 8)
    };
    // An index and a form file are written under their name with `.tmp`
    // behind it.
    let whole = name.strip_suffix(".tmp").unwrap_or(name);
    if let Some(rest) = whole.strip_prefix("ord-") {
        return Some((Named::Index, Some(two(rest.strip_suffix(".oidx")?)?)));
    }
    if let Some(rest) = whole.strip_prefix("zpg-") {
        let rest = rest.strip_suffix(".zpg")?;
        return match rest.strip_prefix("dead-") {
            Some(n) => numbered(n, 8).map(|_| (Named::Form, None)),
            None => Some((Named::Form, Some(two(rest)?))),
        };
    }
    let rest = name.strip_suffix(".sup")?;
    if let Some(rest) = rest.strip_prefix("seg-") {
        return Some((Named::Segment, Some(two(rest)?)));
    }
    let rest = rest
        .strip_prefix("par-")
        .or_else(|| rest.strip_prefix("pcs-"))?;
    let hex = |t: &str| {
        t.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    };
    let mut f = rest.splitn(3, '-');
    let (id, end, fences) = (f.next()?, f.next()?, f.next()?);
    let fenced = match fences.strip_prefix('=') {
        Some(short) => short.len() == 16 && hex(short),
        None => {
            let (lo, hi) = fences.split_once('-')?;
            lo.len().is_multiple_of(2) && hi.len().is_multiple_of(2) && hex(lo) && hex(hi)
        }
    };
    numbered(end, 16)?;
    fenced.then_some((Named::Segment, Some(numbered(id, 8)?)))
}

/// The id of the segment's file `name` is, where the store writes such a
/// name (`name_kind`).
pub(super) fn segment_id(name: &str) -> Option<u64> {
    match name_kind(name) {
        Some((Named::Segment, id)) => id,
        _ => None,
    }
}

/// The fields of a partition's or a piece's name: its kind, id, sequence
/// and fences, each fence as the name holds it, in hex, where the name's
/// numbers are as the writer makes them. Its fences are as `hex` writes
/// them -- lower-case pairs -- where `fence_shared` takes each in turn;
/// then writing the fields back (`fenced_name`) gives the name byte for
/// byte. Anything else -- another kind, a field the writer would not have
/// made, an upper-case digit -- is a name written whole.
pub(super) fn fenced_fields(name: &str) -> Option<(u8, u64, u64, &str, Option<&str>)> {
    let (kind, rest) = match name.strip_prefix("par-") {
        Some(r) => (NAME_PAR, r),
        None => (NAME_PCS, name.strip_prefix("pcs-")?),
    };
    let mut f = rest.strip_suffix(".sup")?.split('-');
    let (id, seq, lo, hi) = (f.next()?, f.next()?, f.next()?, f.next()?);
    if f.next().is_some() {
        return None;
    }
    // A number as `{:0w}` writes it: digits alone, `w` of them at least,
    // and no zero ahead of a longer one.
    // Read in one pass.
    let number = |t: &str, w: usize| -> Option<u64> {
        if t.len() < w || (t.len() > w && t.starts_with('0')) {
            return None;
        }
        t.bytes().try_fold(0u64, |v, b| {
            b.is_ascii_digit()
                .then(|| v.checked_mul(10)?.checked_add(u64::from(b - b'0')))
                .flatten()
        })
    };
    let (id, seq) = (number(id, 8)?, number(seq, 16)?);
    Some((kind, id, seq, lo, (!hi.is_empty()).then_some(hi)))
}

/// How many bytes the fence `f`, in hex, shares with `prev`, a fence in
/// hex already checked so: the characters the two share, eight at a time,
/// and the rest of `f` checked as `hex` writes it. Nothing where `f` is
/// not. A partition's lower fence is the upper fence before it, and is
/// one compare.
pub(super) fn fence_shared(prev: &str, f: &str) -> Option<usize> {
    let (a, b) = (prev.as_bytes(), f.as_bytes());
    let mut n = 0;
    while n + 8 <= a.len().min(b.len()) && a[n..n + 8] == b[n..n + 8] {
        n += 8;
    }
    while n < a.len().min(b.len()) && a[n] == b[n] {
        n += 1;
    }
    let n = n & !1;
    let ok = b.len().is_multiple_of(2)
        && b[n..]
            .iter()
            .all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'));
    ok.then_some(n / 2)
}

/// The bytes of `hex`, lower-case pairs `fenced_fields` has checked, onto
/// `out`.
pub(super) fn unhex_onto(out: &mut Vec<u8>, hex: &str) {
    let nibble = |b: u8| if b <= b'9' { b - b'0' } else { b - b'a' + 10 };
    out.extend(
        hex.as_bytes()
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&[h, l]| nibble(h) << 4 | nibble(l)),
    );
}

/// The name of a partition or a piece of `kind` from its fields
/// (`fenced_fields`).
pub(super) fn fenced_name(kind: u8, id: u64, seq: u64, lo: &[u8], hi: Option<&[u8]>) -> String {
    let head = if kind == NAME_PCS { "pcs" } else { "par" };
    format!(
        "{head}-{id:08}-{seq:016}-{}-{}.sup",
        fence_hex(lo),
        hi.map(fence_hex).unwrap_or_default()
    )
}

/// `names` into a version-4 body: each a kind byte, then a partition's or a
/// piece's id, sequence and fences, each fence the length it shares with the
/// fence written before it and the rest of its bytes (`fenced_fields`), or
/// any other name whole.
pub(super) fn manifest_names_v4(body: &mut Vec<u8>, names: &[String]) {
    // Fences front-coded on their hex, so that only the bytes past what a
    // fence shares with the one before it are decoded: a partition's lower
    // fence is the upper fence written just before it, and decodes to
    // nothing.
    fn fence(body: &mut Vec<u8>, f: &str, shared: usize) {
        let shared = shared.min(u16::MAX as usize);
        body.extend_from_slice(&(shared as u16).to_le_bytes());
        body.extend_from_slice(&((f.len() / 2 - shared) as u32).to_le_bytes());
        unhex_onto(body, &f[2 * shared..]);
    }
    let mut prev: &str = "";
    for n in names {
        // Each fence checked against the one before it, before anything of
        // the name is written.
        let fields = fenced_fields(n).and_then(|(kind, id, seq, lo, hi)| {
            let lo_shared = fence_shared(prev, lo)?;
            let hi_shared = match hi {
                Some(h) => Some(fence_shared(lo, h)?),
                None => None,
            };
            Some((kind, id, seq, (lo, lo_shared), hi.zip(hi_shared)))
        });
        match fields {
            Some((kind, id, seq, (lo, lo_shared), hi)) => {
                body.push(kind);
                body.extend_from_slice(&id.to_le_bytes());
                body.extend_from_slice(&seq.to_le_bytes());
                fence(body, lo, lo_shared);
                prev = lo;
                match hi {
                    Some((h, h_shared)) => {
                        body.push(1);
                        fence(body, h, h_shared);
                        prev = h;
                    }
                    None => body.push(0),
                }
            }
            None => {
                body.push(NAME_WHOLE);
                body.extend_from_slice(&(n.len() as u32).to_le_bytes());
                body.extend_from_slice(n.as_bytes());
            }
        }
    }
}

/// The bytes a slot's fences may come to before each further name has to
/// be a file of the store. A fence is written as what it shares with the
/// one before it, so a few bytes of a slot can stand for a name of a
/// quarter of a megabyte: a store whose keys are that long holds a file for
/// each such name, and a slot made up to exhaust the open does not.
const FENCES_FREE: usize = 16 << 20;

/// The `n` names of a version-4 body from `at` (`manifest_names_v4`), whether
/// one is marked pending, and where the names end. `there` says whether
/// a name is a file of the store, asked past `FENCES_FREE`.
pub(super) fn manifest_names_v4_parse(
    body: &[u8],
    mut at: usize,
    n: usize,
    there: &mut dyn FnMut(&str) -> bool,
) -> Result<(Vec<String>, bool, usize)> {
    let short = || err("manifest is truncated");
    let take = |at: &mut usize, k: usize| -> Result<&[u8]> {
        let b = body
            .get(*at..at.checked_add(k).ok_or_else(short)?)
            .ok_or_else(short)?;
        *at += k;
        Ok(b)
    };
    let mut names = names_for(n, body.len());
    // A name is five bytes at the least, a kind and a length: a count past
    // what the rest of the body holds is a slot cut short.
    if n > body.len().saturating_sub(at) / 5 {
        return Err(short());
    }
    let mut pending = false;
    let mut prev: Vec<u8> = Vec::new();
    let mut fences = 0usize;
    for _ in 0..n {
        let k = take(&mut at, 1)?[0];
        let name = match k & !NAME_PENDING_BIT {
            NAME_WHOLE => {
                let l = u32::from_le_bytes(take(&mut at, 4)?.try_into().unwrap()) as usize;
                String::from_utf8(take(&mut at, l)?.to_vec())
                    .map_err(|_| err("manifest name is not utf8"))?
            }
            kind @ (NAME_PAR | NAME_PCS) => {
                let id = u64::from_le_bytes(take(&mut at, 8)?.try_into().unwrap());
                let seq = u64::from_le_bytes(take(&mut at, 8)?.try_into().unwrap());
                let mut fence = |at: &mut usize| -> Result<Vec<u8>> {
                    let shared = u16::from_le_bytes(take(at, 2)?.try_into().unwrap()) as usize;
                    let rest = u32::from_le_bytes(take(at, 4)?.try_into().unwrap()) as usize;
                    let mut f = prev
                        .get(..shared)
                        .ok_or_else(|| err("manifest fence shares more than the fence before it"))?
                        .to_vec();
                    f.extend_from_slice(take(at, rest)?);
                    prev.clone_from(&f);
                    Ok(f)
                };
                let lo = fence(&mut at)?;
                let hi = match take(&mut at, 1)?[0] {
                    0 => None,
                    1 => Some(fence(&mut at)?),
                    _ => return Err(err("manifest fence's tag is neither none nor one")),
                };
                fences += lo.len() + hi.as_ref().map_or(0, Vec::len);
                let name = fenced_name(kind, id, seq, &lo, hi.as_deref());
                if fences > FENCES_FREE && !there(&name) {
                    return Err(err(&format!(
                        "manifest names {name:.60}.., which is missing from the directory"
                    )));
                }
                name
            }
            _ => return Err(err("manifest name's kind is unknown")),
        };
        pending |= k & NAME_PENDING_BIT != 0;
        names.push(name);
    }
    Ok((names, pending, at))
}

/// The bytes a manifest's file holds: the manifest's own, or, for a store
/// under a cipher (`Encryption::Cipher`), those sealed under the store's key
/// with each named segment's envelope and wrapped key behind them
/// (`vault::Vault::seal_manifest`).
///
/// Under a cipher this is where a segment reaches the directory. A plain
/// store's segment is durable by the fsync its seal or its merge issues,
/// and the manifest is written after; a segment under a cipher is a memory
/// file until its envelope is written, so every segment the manifest names
/// has its envelope written and synced here, before the manifest that
/// names it exists in any form, and the order a crash is survived by is
/// the plain store's: a manifest names only what is durable.
///
/// Every slot covers to the end of every segment it names, which an open
/// holds it to (`Db::ends_refusal`).
pub(super) fn manifest_image(
    dir: &Path,
    seq: u64,
    covered_seq: u64,
    needs_log: u64,
    says: u32,
    names: &[String],
) -> Result<Vec<u8>> {
    // What a seal's or a run's landing raises the covered sequence to, a
    // merge's output takes as its end, a promotion keeps, and an open names
    // the run it takes by.
    debug_assert!(
        names
            .iter()
            .all(|n| Db::name_end_seq(n).is_none_or(|end| end <= covered_seq)),
        "a slot that covers to {covered_seq} names a segment that ends past it: {names:?}"
    );
    match vault::stored(dir) {
        vault::Stored::Files => Ok(manifest_encode(seq, covered_seq, needs_log, says, names)),
        #[cfg(feature = "cipher")]
        vault::Stored::Vault(v) => {
            // Every segment's envelope first. Where the store is kept in
            // one file the manifest is a store in one file's, with the
            // place of each envelope behind it under the name its token
            // gives it (`Vault::places`); and either way the whole is
            // sealed as a slot under a cipher is.
            let files = v.persist(&Db::with_ords(names), true)?;
            let places = v.places(seq, &files)?;
            let format = match places {
                Some(_) => STORE_FORMAT_ONE,
                None => STORE_FORMAT,
            };
            let mut out =
                manifest_encode_with(seq, covered_seq, names, Some(format), needs_log, says);
            if let Some(places) = &places {
                out.extend_from_slice(places);
            }
            v.seal_manifest(seq, &out, &files, covered_seq, needs_log)
        }
        // A store kept in one file: its own format version, and behind
        // the manifest the place of each segment it names and of the
        // files beside them that a sync has covered.
        vault::Stored::One(one) => {
            let mut out = manifest_encode_with(
                seq,
                covered_seq,
                names,
                Some(STORE_FORMAT_ONE),
                needs_log,
                says,
            );
            let with: Vec<String> = names
                .iter()
                .flat_map(|n| [Db::ord_name_for(n), zfile::zpg_name_for(n)])
                .flatten()
                .collect();
            out.extend_from_slice(&one.image(seq, names, &with)?);
            Ok(out)
        }
    }
}

/// One slot's bytes as the manifest they hold: parsed as they are, or,
/// under a cipher, unsealed first, and the segments the manifest names
/// then known to the store by the envelopes the slot lists for them.
pub(super) fn manifest_open(dir: &Path, buf: &[u8]) -> Result<Manifest> {
    let Some(v) = vault::under(dir) else {
        manifest_of_version_1(dir, buf)?;
        // A name of the directory, or of the table behind the manifest.
        let mut table: Option<std::collections::HashSet<String>> = None;
        return manifest_parse_with(buf, &mut |name| {
            vault::exists(dir.join(name))
                || table
                    .get_or_insert_with(|| manifest_table_names(buf))
                    .contains(name)
        });
    };
    #[cfg(not(feature = "cipher"))]
    match v {}
    #[cfg(feature = "cipher")]
    return {
        let (plain, files, place) = v.open_manifest(buf)?;
        manifest_of_version_1(dir, &plain)?;
        let mut m = manifest_parse(&plain)?;
        if !place.is_none_or(|p| wal_place_may_be(p.id, p.own.is_some(), p.at)) {
            return Err(err("manifest's place in the log is none a log has"));
        }
        v.adopt_all(&Db::with_ords(&m.names), files)?;
        m.place = place;
        Ok(m)
    };
}

/// The manifest of sequence `seq` written into its slot in place and
/// fsynced: one device round trip, no rename and no directory fsync, since
/// both slots exist from the store's birth or its first open under them.
/// The slot is never truncated -- a truncate frees blocks, and a freed
/// block is a discard round trip here -- so a shorter manifest leaves the
/// old one's tail behind it, past the length the header names.
#[allow(clippy::too_many_arguments)]
pub(super) fn manifest_write_slot(
    dir: &Path,
    slot: usize,
    seq: u64,
    covered_seq: u64,
    needs_log: u64,
    says: u32,
    names: &[String],
    tear: bool,
) -> Result<()> {
    manifest_write_slot_unsynced(dir, slot, seq, covered_seq, needs_log, says, names, tear)?
        .sync_data()?;
    Ok(())
}

/// `manifest_write_slot` without its fdatasync, the slot's file returned
/// for the caller to sync where it will: a drain's stands until the writer
/// has its answer (`Maint::sync_owed_slot`). `tear` is a
/// test's (`Db::tear_next_slot_write`): the first half of the image
/// written and the write failed, as a device out of space part way would.
#[allow(clippy::too_many_arguments)]
pub(super) fn manifest_write_slot_unsynced(
    dir: &Path,
    slot: usize,
    seq: u64,
    covered_seq: u64,
    needs_log: u64,
    says: u32,
    names: &[String],
    tear: bool,
) -> Result<vault::File> {
    let out = manifest_image(dir, seq, covered_seq, needs_log, says, names)?;
    let f = vault::open_slot(dir.join(MANIFEST_SLOTS[slot]))?;
    if tear {
        f.write_all_at(&out[..out.len() / 2], 0)?;
        return Err(err("a test tore this manifest slot write"));
    }
    // A slot is a file of the directory's own, whatever the store keeps in
    // its data file: written with no look at its kind.
    f.plain().write_all_at(&out, 0)?;
    Ok(f)
}

/// The slot files a store needs, made where missing -- a store that last
/// ran under the shape before the slots, which renamed one manifest into
/// place, has one -- and the directory fsynced once for them, so no
/// publish after creates an entry. Where `settle` says so (an open's
/// call), the directory is fsynced before the first file is made as well:
/// every rename a life under that shape made is durable before a slot
/// file is there to say the crossing is done, since an open that finds
/// both files makes nothing and fsyncs no directory before it removes
/// what the manifest renamed into place stopped naming, and an open
/// killed between the make and the fsync after it leaves both.
///
/// `fail` is a test's (`Options::fail_open_dir_sync`): the fsync after the
/// make fails, where one is made.
pub(super) fn manifest_make_slots(dir: &Path, fail: bool, settle: bool) -> Result<()> {
    let mut made = false;
    for slot in MANIFEST_SLOTS {
        let path = dir.join(slot);
        if !vault::exists(&path) {
            if settle {
                if !made {
                    vault::sync_dir(dir)?;
                }
                // Made as a slot is opened, which a test's trace records.
                vault::open_slot(&path)?;
            } else {
                vault::create(&path)?;
            }
            made = true;
        }
    }
    if made {
        if fail {
            vault::mark_dir_lost(dir);
            return Err(err("a test failed the open's directory fsync"));
        }
        if settle {
            vault::sync_dir(dir)?;
        } else {
            vault::sync_dir_alone(dir)?;
        }
    }
    Ok(())
}

impl Manifest {
    /// What the slot says of the store, as a slot written after it says it
    /// (`MANIFEST_CLEAN`, `MANIFEST_HAS_LOG`).
    pub(super) fn says(&self) -> u32 {
        (if self.clean { MANIFEST_CLEAN } else { 0 })
            | (if self.has_log { MANIFEST_HAS_LOG } else { 0 })
    }
}

/// What a manifest names: its publish sequence, the WAL sequence it
/// covers, and the live segments.
pub(super) struct Manifest {
    /// Under a cipher, where in the log what the slot covers ends, where
    /// the slot says (`vault::Vault::seal_manifest`): the open reads the
    /// log from there.
    pub(super) place: Option<vault::Place>,
    /// The layout the slot was read in, its magic's version byte: 3 or 4.
    /// A test's: the open asks the store's format, not the slot's layout.
    #[cfg(test)]
    pub(super) version: u8,
    /// The slot file it was read from, an index into `MANIFEST_SLOTS`.
    pub(super) slot: usize,
    pub(super) seq: u64,
    pub(super) covered: u64,
    pub(super) names: Vec<String>,
    /// Whether the slot marks a name `MANIFEST_PENDING`; none below version 3
    /// does.
    pub(super) pending: bool,
    /// The store's format version the slot records (`STORE_FORMAT`): 1
    /// where it records none.
    pub(super) format: u32,
    /// The id of the oldest log file the slot needs to replay what it does
    /// not cover: one past every log file a publish up to it has retired
    /// (`Maint::needs_log`). A log file retires only behind a slot known
    /// durable that covers it, so where the slot an open takes needs a
    /// log file the directory lacks, a newer slot had retired it and the
    /// open has fallen back past that slot's writes (`Db::open_refusals`).
    /// Zero where none has retired: the slot needs the store's first log
    /// file, 0, which a checkpoint's slot is written before.
    /// In a slot of a format before this release's (`STORE_FORMAT`), zero
    /// may be of a store that had retired some, and says nothing.
    pub(super) needs_log: u64,
    /// Whether the slot says that no partition it names holds a record with
    /// no value (`MANIFEST_CLEAN`): what a release that keeps the rule
    /// writes where it knows it of every partition (`Seg::bare`). False
    /// for a slot from before the word, which a release from before it
    /// writes, whose partitions an open walks to find out.
    pub(super) clean: bool,
    /// Whether the slot says the store keeps a log (`MANIFEST_HAS_LOG`).
    pub(super) has_log: bool,
    /// The places of the store's files in its data file, where the store
    /// is kept in one (`STORE_FORMAT_ONE`): the table the slot carries
    /// behind its manifest (`onefile::One::parse`). Empty for a store of
    /// files.
    pub(super) extents: Vec<onefile::Row>,
}

/// Room for the names a manifest's count gives, held to what a body of
/// `body` bytes could hold, a name being its two bytes of length at the
/// least: a count that outruns its body, which a checksum made over it
/// does not refuse, sizes nothing, and the walk refuses it at the name the
/// body lacks.
pub(super) fn names_for(count: usize, body: usize) -> Vec<String> {
    #[cfg(test)]
    NAMES_SIZED.with(|n| n.set(n.get() + 1));
    Vec::with_capacity(count.min(body / 2))
}

#[cfg(test)]
thread_local! {
    /// A test's: the times this thread sized a manifest's names by its
    /// body (`names_for`), which is how a parse is seen to have sized them
    /// so on a machine that would have given the count its room.
    pub(super) static NAMES_SIZED: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// The names the table of extents behind the manifest in `buf` lists; none
/// where there is no whole one.
#[cold]
fn manifest_table_names(buf: &[u8]) -> std::collections::HashSet<String> {
    let rows = (|| {
        let seq = u64::from_le_bytes(buf.get(9..17)?.try_into().ok()?);
        let len = u32::from_le_bytes(buf.get(17..21)?.try_into().ok()?) as usize;
        let rest = buf.get(25 + len..)?;
        let n = onefile::One::section_len(rest)?;
        onefile::One::parse(seq, &rest[..n]).ok()
    })();
    rows.into_iter().flatten().map(|r| r.0).collect()
}

/// One manifest parsed whose names are asked of nothing: a sealed slot's,
/// which its cipher's tag says the store wrote, and a test's.
#[cfg(any(test, feature = "cipher"))]
pub(super) fn manifest_parse(buf: &[u8]) -> Result<Manifest> {
    manifest_parse_with(buf, &mut |_| true)
}

/// One manifest file parsed, of version 4 or 3. A file that fails its CRC
/// is a torn write and is refused. Out of line: in a build without the
/// `cipher` feature its sealed caller is gone, and the parse was inlined
/// into `Db::open`, where the count by function holds it apart (`cost`,
/// the `merge` probe).
#[inline(never)]
pub(super) fn manifest_parse_with(
    buf: &[u8],
    there: &mut dyn FnMut(&str) -> bool,
) -> Result<Manifest> {
    let version = if buf.len() >= 25 && &buf[..9] == MANIFEST_MAGIC {
        4u8
    } else if buf.len() >= 25 && &buf[..9] == MANIFEST_MAGIC_V3 {
        3u8
    } else if buf.len() >= 9 && &buf[..8] == MANIFEST_HEAD && buf[8] > MANIFEST_MAGIC[8] {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            format!(
                "manifest version {} is a newer release's; this release reads up to {}",
                buf[8], MANIFEST_MAGIC[8]
            ),
        ));
    } else {
        return Err(err("manifest magic is wrong"));
    };
    let seq = u64::from_le_bytes(buf[9..17].try_into().unwrap());
    let at = 17usize;
    let len = u32::from_le_bytes(buf[at..at + 4].try_into().unwrap()) as usize;
    let crc = u32::from_le_bytes(buf[at + 4..at + 8].try_into().unwrap());
    let body = buf
        .get(at + 8..at + 8 + len)
        .ok_or_else(|| err("manifest is truncated"))?;
    let want = block::crc32_resume(crc32(&seq.to_le_bytes()), body);
    if want != crc {
        return Err(err("manifest failed its checksum"));
    }
    if body.len() < 12 {
        return Err(err("manifest is truncated"));
    }
    let covered = u64::from_le_bytes(body[..8].try_into().unwrap());
    let n = u32::from_le_bytes(body[8..12].try_into().unwrap()) as usize;
    let (mut names, mut pending, mut p) = if version >= 4 {
        manifest_names_v4_parse(body, 12, n, there)?
    } else {
        (names_for(n, body.len()), false, 12usize)
    };
    for _ in 0..if version >= 4 { 0 } else { n } {
        let l = u16::from_le_bytes(
            body.get(p..p + 2)
                .ok_or_else(|| err("manifest is truncated"))?
                .try_into()
                .unwrap(),
        ) as usize;
        p += 2;
        let raw = body
            .get(p..p + l)
            .ok_or_else(|| err("manifest is truncated"))?;
        let name = String::from_utf8(raw.to_vec()).map_err(|_| err("manifest name is not utf8"))?;
        p += l;
        let flags = *body.get(p).ok_or_else(|| err("manifest is truncated"))?;
        p += 1;
        pending |= flags & MANIFEST_PENDING != 0;
        names.push(name);
    }
    // Every name the manifest hands back is joined to the store's directory
    // and opened, mapped, unlinked (`Seg::open_full`, `retire_seg`, the
    // open's orphan sweep). The names the writer makes are each one plain
    // file of the directory, but the body is bytes under a CRC anyone who
    // has the directory can recompute, and a v4 slot writes an arbitrary
    // name whole (`NAME_WHOLE`); a name with a separator or a `..` in it
    // would reach a file above or beside the store, read as the store's or
    // removed with it. One that is not a plain file of a directory
    // (`vault::plain_name`) is damage, and refuses the slot here, before it
    // is joined to any path, as a torn CRC does.
    if let Some(bad) = names.iter().find(|n| !vault::plain_name(n)) {
        return Err(err(&format!(
            "manifest names {bad:?}, which is not a plain file of the store's directory"
        )));
    }
    let format = match body.get(p..p + 4) {
        Some(w) => u32::from_le_bytes(w.try_into().unwrap()),
        _ => 1,
    };
    let needs_log = match body.get(p + 4..p + 12) {
        Some(w) => u64::from_le_bytes(w.try_into().unwrap()),
        _ => 0,
    };
    let checks = match body.get(p + 12..p + 16) {
        Some(w) => u32::from_le_bytes(w.try_into().unwrap()),
        _ => 0,
    };
    // A log file with no number after it is none the store can have
    // (`Db::log_refusal`).
    if seq >= NUMBER_END || covered >= NUMBER_END {
        return Err(err("manifest holds a number no store counts to"));
    }
    // A store kept in one file: the table of its files' places, behind the
    // manifest and under the manifest's sequence, so a slot whose write was
    // torn between the two is a torn slot.
    let extents = if store_format_in_one(format) {
        let rest = &buf[at + 8 + len..];
        let n = onefile::One::section_len(rest)
            .ok_or_else(|| err("manifest is truncated: its table of extents is cut"))?;
        onefile::One::parse(seq, &rest[..n])?
    } else {
        Vec::new()
    };
    Ok(Manifest {
        place: None,
        #[cfg(test)]
        version,
        slot: 0,
        seq,
        covered,
        names,
        pending,
        format,
        needs_log,
        clean: checks & MANIFEST_CLEAN != 0,
        has_log: checks & MANIFEST_HAS_LOG != 0,
        extents,
    })
}

/// Where a store's own numbers -- a commit's sequence, a slot's, a log
/// file's id -- end: each counts one at a time from zero, so one at or past
/// it in a file is damage, and the number after any below it does not wrap.
pub(super) const NUMBER_END: u64 = 1 << 62;

/// A slot's bytes read from `f` into `buf`: as many as its own words say it
/// holds, the manifest's and then the table of extents behind it, and not
/// what stands past them, which is an older manifest's tail or anything at
/// all. The lengths are not checked here: a slot cut short is read to its
/// end, and refused by its parse.
fn manifest_read(f: &mut vault::File, buf: &mut Vec<u8>) -> Result<()> {
    let mut upto = |buf: &mut Vec<u8>, n: usize| -> Result<bool> {
        let more = n.saturating_sub(buf.len()) as u64;
        Read::by_ref(f).take(more).read_to_end(buf)?;
        Ok(buf.len() >= n)
    };
    let word = |b: &[u8]| u32::from_le_bytes(b.try_into().unwrap()) as usize;
    // Magic, sequence and length, as a manifest's own head and a sealed
    // slot's both begin; a manifest's own has its checksum behind them.
    if !upto(buf, 21)? {
        return Ok(());
    }
    let own = &buf[..MANIFEST_HEAD.len()] == MANIFEST_HEAD;
    let end = if own { 25 } else { 21 } + word(&buf[17..21]);
    if upto(buf, end + 16)? && onefile::One::is_section(&buf[end..]) {
        let n = word(&buf[end + 8..end + 12]);
        upto(buf, end + 16 + n)?;
    }
    Ok(())
}

/// Every valid slot, newest first by publish sequence; empty when neither
/// exists -- a store that has never sealed, or one written before
/// manifests. An empty slot is one made and never written. A slot that
/// fails its CRC is a torn write: ignored where another slot is valid,
/// since the torn one is the publish the crash interrupted and the other
/// is the store, and refused where no slot is valid rather than guessed at.
/// A slot of a newer release's layout is no torn write, and is refused
/// whatever the other slot holds.
/// The open holds the slot it takes to the directory before it believes
/// that (`Db::open_refusals`, `Db::unnamed_refusals`). Beside them, each
/// slot file found, by its index, as it was opened to be read: the open
/// makes the slot files durable through these descriptors, whatever they
/// read as.
pub(super) fn manifest_read_all(dir: &Path) -> Result<(Vec<Manifest>, [Option<vault::File>; 2])> {
    let mut read: Vec<(u64, usize, Vec<u8>)> = Vec::new();
    let mut files: [Option<vault::File>; 2] = [None, None];
    for (i, slot) in MANIFEST_SLOTS.iter().enumerate() {
        let mut buf = Vec::new();
        match vault::open(dir.join(slot)) {
            Ok(mut f) => {
                manifest_read(&mut f, &mut buf)?;
                vault::note_file("read_slot", dir.join(slot), &f);
                files[i] = Some(f);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        if !buf.is_empty() {
            let seq = buf.get(9..17).map_or([0; 8], |b| b.try_into().unwrap());
            read.push((u64::from_le_bytes(seq), i, buf));
        }
    }
    // The newest first, by the sequence its head says and its check covers:
    // under a cipher a name is known by the file the first slot opened lists
    // for it, and the slot an open takes is the newest that checks. In the
    // order of the two files, a slot of another history of the store, put
    // beside the newest, gave the names both hold its own files.
    read.sort_by_key(|(seq, ..)| std::cmp::Reverse(*seq));
    let mut valid: Vec<Manifest> = Vec::new();
    let mut torn: Option<std::io::Error> = None;
    for (_, i, buf) in read {
        match manifest_open(dir, &buf) {
            Ok(m) => valid.push(Manifest { slot: i, ..m }),
            // Torn only by what its bytes say, each such refusal of kind
            // `InvalidData`. A newer release's slot beside an older one is
            // not a torn write: the older slot is the state before the newer
            // release's publish, and taking it would be a misread. Nor is one
            // whose cipher gave no answer.
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => torn = Some(e),
            Err(e) => return Err(e),
        }
    }
    valid.sort_by_key(|m| std::cmp::Reverse(m.seq));
    match (valid.is_empty(), torn) {
        (true, Some(e)) => Err(e),
        _ => Ok((valid, files)),
    }
}

/// The slot `bytes` with its first name marked pending
/// (`MANIFEST_PENDING`), as no slot this release writes marks one.
#[cfg(test)]
fn marked(mut bytes: Vec<u8>) -> Vec<u8> {
    let at = 25 + 12;
    if bytes[..9] == *MANIFEST_MAGIC {
        bytes[at] |= NAME_PENDING_BIT;
    } else {
        let len = u16::from_le_bytes([bytes[at], bytes[at + 1]]) as usize;
        bytes[at + 2 + len] |= MANIFEST_PENDING;
    }
    let end = 25 + u32::from_le_bytes(bytes[17..21].try_into().unwrap()) as usize;
    let crc = block::crc32_resume(crc32(&bytes[9..17]), &bytes[25..end]);
    bytes[21..25].copy_from_slice(&crc.to_le_bytes());
    bytes
}

#[cfg(test)]
mod manifest_names {
    use super::*;

    /// A name of each kind and shape a manifest can hold: partitions that
    /// tile the key space, their boundaries shared; a piece with no upper
    /// fence; fences of a key's whole length and none; and names written
    /// whole -- another kind's, and partitions' names their fields would
    /// not give back, by an upper-case digit, a zero ahead of a long id or
    /// a field too many.
    fn names() -> Vec<String> {
        let long_a: Vec<u8> = (0..MAX_KEY_LEN).map(|i| (i % 251) as u8).collect();
        let mut long_b = long_a.clone();
        *long_b.last_mut().unwrap() ^= 0xff;
        let fences: Vec<Vec<u8>> = vec![
            b"".to_vec(),
            b"tenants/acme/0000000000000001".to_vec(),
            b"tenants/acme/0000000000000002".to_vec(),
            b"tenants/acme/00000000000000020".to_vec(),
            long_a.clone(),
            long_b.clone(),
        ];
        let mut out = Vec::new();
        for (i, w) in fences.windows(2).enumerate() {
            out.push(fenced_name(NAME_PAR, 10 + i as u64, 77, &w[0], Some(&w[1])));
        }
        out.push(fenced_name(NAME_PAR, 99, 78, &long_b, None));
        out.push(fenced_name(
            NAME_PCS,
            123_456_789,
            u64::MAX,
            &fences[2],
            None,
        ));
        out.push(fenced_name(NAME_PCS, 7, 0, &[], Some(&[0xff; 3])));
        out.push("seg-00000001-0000000000000005.sup".to_string());
        out.push("par-00000001-0000000000000005-AB-.sup".to_string());
        out.push("par-00000001-0000000000000005-abc-.sup".to_string());
        out.push("par-1-0000000000000005-ab-.sup".to_string());
        out.push("par-012345678-0000000000000005-ab-.sup".to_string());
        out.push("par-00000001-0000000000000005-ab-cd-ef.sup".to_string());
        out.push("pcs-1-2-3.sup".to_string());
        out
    }

    /// Every name comes back from a version-4 body as it went in, and a name
    /// the fields would not give back is written whole.
    #[test]
    fn a_version_4_body_gives_back_every_name_it_was_given() {
        let names = names();
        for (i, n) in names.iter().enumerate() {
            let fields = fenced_fields(n).filter(|&(_, _, _, lo, hi)| {
                fence_shared("", lo).is_some() && hi.is_none_or(|h| fence_shared("", h).is_some())
            });
            let whole = i >= 8;
            assert_eq!(fields.is_none(), whole, "{n:.80}");
            if let Some((k, id, seq, lo, hi)) = fields {
                let (lo, hi) = (unhex(lo).unwrap(), hi.map(|h| unhex(h).unwrap()));
                assert_eq!(&fenced_name(k, id, seq, &lo, hi.as_deref()), n);
            }
        }
        let bytes = manifest_encode_with(5, 4, &names, Some(STORE_FORMAT), 3, MANIFEST_CLEAN);
        assert_eq!(&bytes[..9], MANIFEST_MAGIC);
        let m = manifest_parse(&bytes).unwrap();
        assert_eq!(
            (m.version, m.seq, m.covered, m.format),
            (4, 5, 4, STORE_FORMAT)
        );
        assert_eq!((m.needs_log, m.clean), (3, true));
        assert_eq!((&m.names, m.pending), (&names, false));
        let m = manifest_parse(&marked(bytes)).unwrap();
        assert_eq!((&m.names, m.pending), (&names, true));
        // A name past what a two-byte length holds, which a version-3 body
        // could not write.
        assert!(names.iter().any(|n| n.len() > u16::MAX as usize));
    }

    /// A version-3 body, the release before's, reads as it did.
    #[test]
    fn a_version_3_body_reads_as_it_did() {
        let names: Vec<String> = names()
            .into_iter()
            .filter(|n| n.len() <= u16::MAX as usize)
            .collect();
        let bytes = manifest_encode_as(5, 4, &names, Some(4));
        assert_eq!(&bytes[..9], MANIFEST_MAGIC_V3);
        let m = manifest_parse(&bytes).unwrap();
        assert_eq!((m.version, m.format), (3, 4));
        assert_eq!((&m.names, m.pending), (&names, false));
        let m = manifest_parse(&marked(bytes)).unwrap();
        assert_eq!((&m.names, m.pending), (&names, true));
    }

    /// The boundaries partitions share are written once and a fence's
    /// bytes not again in hex: a store's names of fences of sixty-odd
    /// bytes, a few thousand of them, take tens of bytes a partition where
    /// a version-3 body took three hundred.
    #[test]
    fn a_partition_of_long_fences_takes_tens_of_bytes() {
        let fence = |i: u64| {
            format!("tenants/acme-corporation/regions/eu-west/orders/{i:016}").into_bytes()
        };
        let n = 3000u64;
        let names: Vec<String> = (0..n)
            .map(|i| {
                let lo = if i == 0 { Vec::new() } else { fence(i * 997) };
                let hi = (i + 1 < n).then(|| fence((i + 1) * 997));
                fenced_name(NAME_PAR, 100 + i, 5_000, &lo, hi.as_deref())
            })
            .collect();
        let v4 = manifest_encode_with(1, 1, &names, Some(STORE_FORMAT), 0, 0).len();
        let v3 = manifest_encode_as(1, 1, &names, Some(STORE_FORMAT)).len();
        let (a, b) = (v4 as f64 / n as f64, v3 as f64 / n as f64);
        assert!(a < 40.0 && b > 250.0, "{a:.1} and {b:.1} bytes a partition");
        assert_eq!(
            manifest_parse(&manifest_encode_with(1, 1, &names, None, 0, 0))
                .unwrap()
                .names,
            names
        );
    }

    /// A body whose words name what it cannot hold, its checksum made over
    /// it, is refused by those words and never read past: a fence that
    /// shares more than the fence before it has, a kind no release writes,
    /// a tag that is neither, and a length past the body.
    #[test]
    fn a_forged_body_is_refused_by_its_words() {
        let names = vec![
            fenced_name(NAME_PAR, 1, 2, b"", Some(b"m")),
            fenced_name(NAME_PAR, 3, 2, b"m", None),
        ];
        let good = manifest_encode_with(5, 4, &names, Some(STORE_FORMAT), 0, 0);
        assert_eq!(manifest_parse(&good).unwrap().names, names);
        let forge = |at: usize, put: &[u8]| {
            let mut b = good.clone();
            b[25 + at..25 + at + put.len()].copy_from_slice(put);
            let crc = block::crc32_resume(crc32(&b[9..17]), &b[25..]);
            b[21..25].copy_from_slice(&crc.to_le_bytes());
            manifest_parse(&b).map(|m| m.names)
        };
        // Body: covered (8), count (4), then the first name: kind (1), id
        // (8), seq (8), its lower fence's shared length (2).
        let lo_shared = 12 + 1 + 16;
        let said = |r: Result<Vec<String>>| r.unwrap_err().to_string();
        assert!(said(forge(lo_shared, &1u16.to_le_bytes())).contains("shares more"));
        assert!(said(forge(12, &[9])).contains("kind is unknown"));
        // The first name's upper-fence tag, past its lower fence of none.
        let tag = lo_shared + 2 + 4;
        assert!(said(forge(tag, &[2])).contains("neither"));
        assert!(said(forge(lo_shared + 2, &u32::MAX.to_le_bytes())).contains("truncated"));
    }
}

#[cfg(test)]
mod store_format {
    use super::*;

    fn fresh(name: &str) -> PathBuf {
        let dir = crate::scratch::path(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Every file in `dir` by name, with its bytes.
    fn the_directory(dir: &Path) -> std::collections::BTreeMap<String, Vec<u8>> {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|e| {
                let e = e.unwrap();
                let name = e.file_name().to_string_lossy().into_owned();
                (name, std::fs::read(e.path()).unwrap())
            })
            .collect()
    }

    /// The slot file a manifest of `seq` goes to beside `m`, the store's
    /// newest, as publishes after it would alternate: `m`'s own for a
    /// sequence of `m`'s parity, the other for the next.
    fn slot_after(m: &Manifest, seq: u64) -> &'static str {
        MANIFEST_SLOTS[(m.slot + (seq.wrapping_sub(m.seq) % 2) as usize) % 2]
    }

    /// In a store whose runs take numbers -- version 2, the first, its runs
    /// of the markers and note before -- a run whose note is lost held
    /// nothing a returned sync covered, and none of it is served.
    #[test]
    fn a_run_with_no_note_in_a_version_two_store_holds_nothing() {
        let d = fresh("format-noteless-v2");
        let opts = Options {
            sync: SyncPolicy::EveryN(u32::MAX),
            seal_bytes: 1 << 20,
            zpages: ZPages::Off,
            ..Options::default()
        };
        let mut db = Db::create(&d, opts.clone()).unwrap();
        db.hold_seal_landing(true);
        for i in 0..300u64 {
            db.append(format!("{i:016}").as_bytes(), b"v");
            if i % 100 == 99 {
                db.commit().unwrap();
            }
        }
        db.crash();
        let run = d.join("direct-00000000.tmp");
        assert!(markers_as_before(&run) > 0, "premise: markers");
        {
            use std::os::unix::fs::FileExt;
            let f = std::fs::OpenOptions::new().write(true).open(&run).unwrap();
            f.write_all_at(&[0u8; RUN_NOTE_BYTES], RUN_NOTE_OFF as u64)
                .unwrap();
        }
        slots_as(&d, 2);
        assert_eq!(manifest_read_all(&d).unwrap().0[0].format, 2);
        let db = Db::open(&d, opts).unwrap();
        for i in [0u64, 150, 299] {
            let mut got = 0;
            db.read_all(format!("{i:016}").as_bytes(), |_| got += 1)
                .unwrap();
            assert_eq!(got, 0, "key {i} of a run with no note");
        }
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A closed store of a thousand keys sealed into a segment, with the
    /// newest of its manifests.
    fn a_store(name: &str) -> (PathBuf, Manifest) {
        let d = fresh(name);
        let mut db = Db::create(&d, Options::default()).unwrap();
        for i in 0..1000u32 {
            db.append(format!("k{i:05}").as_bytes(), b"v");
        }
        db.commit().unwrap();
        db.close().unwrap();
        let m = manifest_read_all(&d).unwrap().0.remove(0);
        assert!(!m.names.is_empty(), "a store with a segment");
        (d, m)
    }

    /// The files a format version names, by their magics: a change that
    /// moves one of them makes a new store format, so it moves
    /// `STORE_FORMAT` and this table with it, and says by
    /// `STORE_FORMAT_OLDEST` whether the release still reads the version
    /// before. Version 1 had the WAL's kinds 4 and 5; version 2 adds the
    /// kind for a boundary a run of ordered ingest left unsynced, and the
    /// run's place in the sequence with it: the note in a run's file, in
    /// its two kinds. Version 4 moves the tag of a run's commit marker,
    /// which names what a sync had covered, the manifest's, whose body
    /// writes a partition's name by its fields, and the segment's, whose
    /// key index is keyed, and adds the note's two seeded kinds, whose
    /// seed's CRC every marker's is xored with; version 3 is a version-2
    /// store kept in one file, and 5 a version-4 one.
    ///
    /// The form file's two magics are a pair because a form file holds one
    /// of two bodies, and the stride form's magic joined version 2 without
    /// moving it: it is a new kind's magic, not a moved one, in a file no
    /// manifest names, and an engine from before it takes such a file's
    /// trailer at the block form's length, refuses it at the magic as
    /// damage and builds the form again, which a derived file is for -- a
    /// refusal, never a misread, so nothing a release reads changed. The
    /// ordered index's magic moved with version 4 on the same ground
    /// (`ordindex::MAGIC`, "SUPDORD1" to "SUPDORD2", which binds the index
    /// to its segment's key section): a derived file no manifest names,
    /// which each release refuses at the other's magic and rebuilds from
    /// its segment's keys, once.
    #[test]
    fn store_format_names_the_files_magics() {
        let version_2 = (
            0x5355_5044_4200_0007u64,
            *b"SUPDBMAN\x03",
            (*b"SUPDBWL", 4u8, 5u8, 6u8),
            0x3144_524f_4450_5553u64,
            (*b"SUPDZPG2", *b"SUPDZST1"),
            (0x5355_5044_5255_4e31u64, 0x5355_5044_5255_4e32u64),
            *b"SUPD",
        );
        let version_4 = (
            0x5355_5044_4200_0008u64,
            *b"SUPDBMAN\x04",
            version_2.2,
            0x3244_524f_4450_5553u64,
            version_2.4,
            (
                version_2.5,
                (0x5355_5044_5255_4e33u64, 0x5355_5044_5255_4e34u64),
            ),
            *b"SUPE",
        );
        let now = (
            crate::format::MAGIC,
            *MANIFEST_MAGIC,
            (*WAL_HEAD, WAL_CHAINED, WAL_LOOSE, WAL_LOOSE_RUN),
            crate::ordindex::MAGIC,
            (zpages::ZMAGIC, zpages::STRIDE_MAGIC),
            (
                (RUN_NOTE_MAGIC, RUN_NOTE_CHAINED),
                (RUN_NOTE_SEEDED, RUN_NOTE_SEEDED_CHAINED),
            ),
            DIRECT_MARK_NAMED,
        );
        // What a version-2 store's files carry is still read by its magic,
        // but for the ordered index, which is rebuilt.
        assert_eq!(
            (crate::format::MAGIC_FNV, *MANIFEST_MAGIC_V3, DIRECT_MARK),
            (version_2.0, version_2.1, version_2.6)
        );
        assert_eq!((STORE_FORMAT_ONE_BEFORE, STORE_FORMAT_ONE), (3, 5));
        assert_eq!(
            (STORE_FORMAT, now),
            (4, version_4),
            "a file's magic moved without the store's format version: \
             move STORE_FORMAT, this table and STORE_FORMAT_OLDEST together"
        );
    }

    /// Every manifest a store writes records its version, from the slot
    /// `create` writes on.
    #[test]
    fn every_manifest_records_the_format() {
        let (d, m) = a_store("format-recorded");
        assert_eq!(m.format, STORE_FORMAT);
        // By its bytes, since a slot without the word reads as version 1
        // too: the slot is the encoding with the word, not without it.
        let slot = std::fs::read(d.join(slot_after(&m, m.seq))).unwrap();
        // And it says no partition it names holds a record with no value.
        assert!(m.clean, "this release's slot says its partitions clean");
        let with = manifest_encode_with(
            m.seq,
            m.covered,
            &m.names,
            Some(STORE_FORMAT),
            m.needs_log,
            m.says(),
        );
        let without = manifest_encode_as(m.seq, m.covered, &m.names, None);
        assert_eq!(&slot[..with.len()], &with[..]);
        assert_ne!(&slot[..without.len()], &without[..]);
        let born = fresh("format-born");
        drop(Db::create(&born, Options::default()).unwrap());
        let slots = manifest_read_all(&born).unwrap().0;
        assert!(!slots.is_empty() && slots.iter().all(|m| m.format == STORE_FORMAT));
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_dir_all(&born);
    }

    /// A store of the format before this one's is this one's from its
    /// first open, in both slots, before anything of this format's kind is
    /// written into it: a release from before is then refused by the
    /// manifest, where it would have taken a run's sequence numbers for
    /// records the log had lost.
    #[test]
    fn a_store_of_the_format_before_is_this_formats_from_its_open() {
        let (d, m) = a_store("format-upgrade");
        for seq in [m.seq + 1, m.seq + 2] {
            let before = manifest_encode_as(seq, m.covered, &m.names, Some(STORE_FORMAT_OLDEST));
            std::fs::write(d.join(slot_after(&m, seq)), before).unwrap();
        }
        let slots = manifest_read_all(&d).unwrap().0;
        assert!(
            STORE_FORMAT_OLDEST < STORE_FORMAT
                && slots.len() == 2
                && slots.iter().all(|m| m.format == STORE_FORMAT_OLDEST),
            "the premise: both slots of the format before"
        );
        let db = Db::open(&d, Options::default()).unwrap();
        let slots = manifest_read_all(&d).unwrap().0;
        assert!(
            slots.len() == 2 && slots.iter().all(|m| m.format == STORE_FORMAT),
            "a slot of the format before outlived the open: {:?}",
            slots.iter().map(|m| m.format).collect::<Vec<_>>()
        );
        assert_eq!(
            slots[0].names, m.names,
            "the upgrade names what the store held"
        );
        assert_eq!(slots[0].covered, m.covered);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Forty commits of fifty keys in key order under a policy that syncs
    /// each, left by a crash as a run under its temp name: the store's
    /// directory and the run's file.
    fn a_run_left(name: &str, opts: &Options) -> (PathBuf, PathBuf) {
        a_run_left_by(name, opts, Db::crash)
    }

    /// `a_run_left`, the life after its commits ended by `end`.
    fn a_run_left_by(name: &str, opts: &Options, end: fn(Db)) -> (PathBuf, PathBuf) {
        let d = fresh(name);
        let mut db = Db::create(&d, opts.clone()).unwrap();
        for b in 0..40u32 {
            for j in 0..50u32 {
                db.append(
                    format!("key-{:08}", b * 50 + j).as_bytes(),
                    b"value-of-sixteen",
                );
            }
            db.commit().unwrap();
        }
        end(db);
        let run = std::fs::read_dir(&d)
            .unwrap()
            .map(|e| e.unwrap())
            .find(|e| {
                e.file_name().to_string_lossy().starts_with("direct-")
                    && e.metadata().unwrap().len() > 0
            })
            .expect("premise: a run under its temp name")
            .path();
        (d, run)
    }

    /// How many of `a_run_left`'s commits the store holds, each whole and
    /// the ones held a prefix.
    fn commits_of(db: &Db) -> u32 {
        let mut held = 0;
        for b in 0..40u32 {
            let n = (0..50u32)
                .filter(|j| {
                    let mut got = 0;
                    db.read_all(format!("key-{:08}", b * 50 + j).as_bytes(), |v| {
                        assert_eq!(v, b"value-of-sixteen");
                        got += 1;
                    })
                    .unwrap();
                    got == 1
                })
                .count();
            assert!(n == 0 || n == 50, "commit {b} in part");
            assert!(n == 0 || held == b, "commit {b} past one missing");
            held += u32::from(n == 50);
        }
        held
    }

    /// The run's file with every marker as a store before version 4 wrote
    /// it: the tag before, the CRC of the batch alone, the count in eight
    /// bytes and nothing named; and its note of the kinds before, unseeded.
    /// How many markers it rewrote.
    fn markers_as_before(run: &Path) -> usize {
        let mut f = std::fs::read(run).unwrap();
        let mut head = [0u8; 8];
        head[4..].copy_from_slice(&DIRECT_MARK_NAMED);
        let at: Vec<usize> = (RunWalk::BASE..f.len() - DIRECT_MARK_LEN + 1)
            .filter(|&q| f[q..q + 8] == head)
            .collect();
        for &q in &at {
            let len = u32::from_le_bytes(f[q + 12..q + 16].try_into().unwrap()) as usize;
            let count = u32::from_le_bytes(f[q + 16..q + 20].try_into().unwrap());
            let crc = crc32(&f[q - len..q]);
            f[q + 4..q + 8].copy_from_slice(&DIRECT_MARK);
            f[q + 8..q + 12].copy_from_slice(&crc.to_le_bytes());
            f[q + 16..q + 24].copy_from_slice(&(count as u64).to_le_bytes());
        }
        // And its note of the kinds before, with no seed and no copy, as a
        // store of that version wrote it.
        if let Some((start, chained, _)) = seeded_note_of(&f) {
            f[RUN_NOTE_OFF..RUN_NOTE_OFF + RUN_NOTE_BYTES]
                .copy_from_slice(&run_note(start, chained, None));
            f[RUN_NOTE_COPY..RUN_NOTE_COPY + RUN_NOTE_BYTES].fill(0);
        }
        std::fs::write(run, &f).unwrap();
        at.len()
    }

    /// Both slots of the store at `d` as a store of files of `format`
    /// wrote them.
    fn slots_as(d: &Path, format: u32) {
        let m = manifest_read_all(d).unwrap().0.remove(0);
        for seq in [m.seq + 1, m.seq + 2] {
            let before = manifest_encode_as(seq, m.covered, &m.names, Some(format));
            std::fs::write(d.join(slot_after(&m, seq)), before).unwrap();
        }
    }

    /// A run a store of the format before left is of the markers before
    /// (`DIRECT_MARK`), and is read as that store read it: walked to its
    /// last good marker, every commit taken where the file is whole, and
    /// cut at damage with nothing to name what stood past it, which is
    /// what those markers can say. The store is this version's from the
    /// open on.
    #[test]
    fn a_run_of_the_markers_before_reads_as_it_did() {
        let opts = Options::default();
        let (d, run) = a_run_left("format-run-before", &opts);
        assert_eq!(
            SegmentWriter::walk_run(&run).unwrap().len(),
            2000,
            "premise: the run as this version wrote it"
        );
        assert_eq!(markers_as_before(&run), 40, "premise: a marker a commit");
        slots_as(&d, 2);
        let walk = SegmentWriter::walk_run(&run).unwrap();
        assert_eq!((walk.len(), walk.named), (2000, 0));
        drop(walk);
        // Damaged, in a copy: the walk ends there and names nothing.
        let cut = fresh("format-run-before-cut");
        for (n, b) in the_directory(&d) {
            std::fs::write(cut.join(n), b).unwrap();
        }
        let cut_run = cut.join(run.file_name().unwrap());
        let mut bad = std::fs::read(&cut_run).unwrap();
        let at = bad.len() / 2;
        bad[at] ^= 0x40;
        std::fs::write(&cut_run, &bad).unwrap();
        let walk = SegmentWriter::walk_run(&cut_run).unwrap();
        assert!(walk.len() < 2000 && walk.len() >= 500 && walk.named == 0);
        let part = walk.len() as u32 / 50;
        drop(walk);
        let db = Db::open(&cut, opts.clone()).expect("a run of the markers before, cut");
        assert_eq!(commits_of(&db), part);
        db.crash();

        let db = Db::open(&d, opts).expect("a run of the markers before");
        assert_eq!(commits_of(&db), 40);
        let slots = manifest_read_all(&d).unwrap().0;
        assert!(
            slots.len() == 2 && slots.iter().all(|m| m.format == STORE_FORMAT),
            "a slot of the format before outlived the open"
        );
        db.crash();
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_dir_all(&cut);
    }

    /// A run of the format before whose note does not read is placed by the
    /// piece name its close linked, which no slot names: that name stands
    /// until the open has written the run a note of its own. An open that
    /// ends between the sweep and the finish leaves it, and the next takes
    /// every commit.
    #[test]
    fn a_run_placed_by_its_pieces_name_keeps_it_until_it_is_finished() {
        let opts = Options::default();
        // Closed, its piece linked, and killed before a slot named it.
        let (d, run) = a_run_left_by("format-run-named-piece", &opts, |mut db| {
            db.hold_seal_durable(true);
            db.seal().unwrap();
            let linked = |db: &Db| {
                let names = vault::names(&db.dir).unwrap();
                names.iter().any(|n| n.starts_with("seg-"))
            };
            let t = std::time::Instant::now();
            while !linked(&db) {
                assert!(t.elapsed().as_secs() < 60, "premise: the piece linked");
                std::thread::yield_now();
            }
            db.crash();
        });
        assert_eq!(markers_as_before(&run), 40, "premise: a marker a commit");
        slots_as(&d, 2);
        let mut f = std::fs::read(&run).unwrap();
        f[RUN_NOTE_OFF..RUN_NOTE_OFF + RUN_NOTE_BYTES].fill(0);
        std::fs::write(&run, &f).unwrap();
        assert!(
            SegmentWriter::run_start_of(&run).unwrap().is_none(),
            "premise: no note"
        );
        let id = Db::run_id(&run.file_name().unwrap().to_string_lossy()).unwrap();
        let piece = d.join(Db::seg_name(id, 2000));
        assert!(piece.exists(), "premise: {:?}", vault::names(&d));
        let torn = Options {
            tear_open_slot_write: true,
            ..opts.clone()
        };
        assert!(
            Db::open(&d, torn).is_err(),
            "premise: the open's slot write"
        );
        assert!(piece.exists(), "the name that places the run stands");
        let db = Db::open(&d, opts).expect("the run by its piece's name");
        assert_eq!(commits_of(&db), 40);
        assert!(!piece.exists(), "the name goes once the run has its note");
        db.crash();
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A marker's words are under its CRC, what it names among them, and
    /// a marker standing whole past a walk's end is found whatever lies
    /// between: the walk's own answer for a run whole, for one damaged
    /// behind a sync, and for one cut.
    #[test]
    fn a_walk_says_what_the_markers_past_its_end_name() {
        let (d, run) = a_run_left("format-run-named", &Options::default());
        let file = std::fs::read(&run).unwrap();
        let walk = SegmentWriter::walk_run(&run).unwrap();
        assert_eq!((walk.len(), walk.named), (2000, 0));
        assert!(walk.whole(&run).is_ok());
        let end = walk.end as usize;
        drop(walk);
        // One bit a quarter in: the walk ends before it, and the last
        // marker names the end of the one before it.
        let mut bad = file.clone();
        bad[file.len() / 4] ^= 0x40;
        std::fs::write(&run, &bad).unwrap();
        let walk = SegmentWriter::walk_run(&run).unwrap();
        let last = u32::from_le_bytes(file[end - 4..end].try_into().unwrap());
        assert!(walk.len() < 2000 && (walk.end as usize) < file.len() / 4);
        assert_eq!(walk.named, RunWalk::BASE as u64 + last as u64);
        assert!(walk.named > walk.end && (walk.named as usize) < end);
        let e = walk.whole(&run).unwrap_err().to_string();
        assert!(
            e.contains("a durable commit is missing; nothing was removed"),
            "{e}"
        );
        // Not resumed, which is where the file is cut.
        let resumed = SegmentWriter::resume_run(
            &run,
            None,
            &Db::segment_opts(&Options::default()),
            &walk,
            None,
        );
        assert!(resumed.is_err(), "a run with a commit missing was resumed");
        drop(walk);
        assert_eq!(
            std::fs::read(&run).unwrap(),
            bad,
            "the refusal cut the file"
        );
        // Cut inside the last commit: nothing stands past the walk's end.
        std::fs::write(&run, &file[..end - 100]).unwrap();
        let walk = SegmentWriter::walk_run(&run).unwrap();
        assert_eq!((walk.len(), walk.named), (1950, 0));
        drop(walk);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A value may hold a whole marker whose CRC holds over the bytes its
    /// length names -- eight bytes of the same value before it, which its
    /// writer chose -- and over its own words, unseeded: past where the
    /// walk ends it names nothing still, since a seeded run's markers take
    /// their CRCs from its seed (`RUN_NOTE_SEEDED`), which no value's
    /// writer knows.
    #[test]
    fn a_value_that_holds_a_marker_with_its_crc_names_nothing() {
        let d = fresh("format-run-forged-crc");
        let opts = Options {
            sync: SyncPolicy::EveryN(u32::MAX),
            ..Options::default()
        };
        let mut value = b"eightbyt".to_vec();
        let mut forged = [0u8; DIRECT_MARK_LEN];
        forged[4..8].copy_from_slice(&DIRECT_MARK_NAMED);
        forged[12..16].copy_from_slice(&8u32.to_le_bytes());
        forged[16..20].copy_from_slice(&1u32.to_le_bytes());
        forged[20..24].copy_from_slice(&(u32::MAX / 2).to_le_bytes());
        let crc = block::crc32_resume(crc32(&value), &forged[12..24]);
        forged[8..12].copy_from_slice(&crc.to_le_bytes());
        value.extend_from_slice(&forged);
        let key = |i: u32| format!("key-{i:08}");
        let mut db = Db::create(&d, opts.clone()).unwrap();
        for b in 0..8u32 {
            for j in 0..200u32 {
                let v: &[u8] = if b >= 4 { &value } else { b"value-of-sixteen" };
                db.append(key(b * 200 + j).as_bytes(), v);
            }
            db.commit().unwrap();
        }
        db.crash();
        let run = std::fs::read_dir(&d)
            .unwrap()
            .map(|e| e.unwrap())
            .find(|e| {
                e.file_name().to_string_lossy().starts_with("direct-")
                    && e.metadata().unwrap().len() > 0
            })
            .expect("premise: a run under its temp name")
            .path();
        let mut file = std::fs::read(&run).unwrap();
        let walk = SegmentWriter::walk_run(&run).unwrap();
        assert_eq!(
            (walk.len(), walk.named),
            (1600, 0),
            "premise: the run whole"
        );
        let end = walk.end as usize;
        drop(walk);
        assert!(seeded_note_of(&file).is_some(), "premise: a seeded run");
        // Premise: unseeded, each forged marker holds where it lies.
        let forged_at: Vec<usize> = (8..file.len() - DIRECT_MARK_LEN)
            .filter(|&q| file[q..q + DIRECT_MARK_LEN] == forged)
            .collect();
        assert_eq!(
            forged_at.len(),
            800,
            "premise: the values lie in the file as written"
        );
        assert!(forged_at.iter().all(|&q| {
            block::crc32_resume(crc32(&file[q - 8..q]), &file[q + 12..q + 24])
                == u32::from_le_bytes(file[q + 8..q + 12].try_into().unwrap())
        }));
        // Nor where a cut before any sync of the file took its first page,
        // and with it the note that says the seed.
        let bare = fresh("format-run-forged-no-note");
        for (n, b) in the_directory(&d) {
            std::fs::write(bare.join(n), b).unwrap();
        }
        let bare_run = bare.join(run.file_name().unwrap());
        let mut torn = file.clone();
        torn[..crate::format::SUPER as usize].fill(0);
        std::fs::write(&bare_run, &torn).unwrap();
        let walk = SegmentWriter::walk_run(&bare_run).unwrap();
        assert_eq!((walk.len(), walk.named, walk.seed), (0, 0, None));
        drop(walk);
        let db = Db::open(&bare, opts.clone()).expect("a run no sync had covered");
        let mut held = 0;
        db.scan(b"", usize::MAX, |_, _| held += 1).unwrap();
        assert_eq!(held, 0);
        drop(db);
        let _ = std::fs::remove_dir_all(&bare);
        let hole = RunWalk::BASE + (end - RunWalk::BASE) / 5;
        file[hole..hole + 512].fill(0);
        std::fs::write(&run, &file).unwrap();
        let walk = SegmentWriter::walk_run(&run).unwrap();
        assert_eq!((walk.len(), walk.named), (200, RunWalk::BASE as u64));
        assert!(walk.whole(&run).is_ok());
        drop(walk);
        let db = Db::open(&d, opts).expect("a tail with a value that holds a whole marker");
        let held = (0..1600u32)
            .filter(|&i| {
                let mut got = 0;
                db.read_all(key(i).as_bytes(), |_| got += 1).unwrap();
                got == 1
            })
            .count();
        assert_eq!(held, 200);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A value may hold a marker's bytes, and a crash may leave one past
    /// where the walk ends: it names nothing, since what a marker names
    /// is believed only under the CRC of the batch its length says lies
    /// before it and of its own words.
    #[test]
    fn a_value_that_holds_a_markers_bytes_names_nothing() {
        let d = fresh("format-run-forged");
        let opts = Options {
            sync: SyncPolicy::EveryN(u32::MAX),
            ..Options::default()
        };
        // A marker's head and tag, a CRC, a length that lies inside the
        // file, a count, and half the section named.
        let mut forged = [0u8; DIRECT_MARK_LEN];
        forged[4..8].copy_from_slice(&DIRECT_MARK_NAMED);
        forged[8..12].copy_from_slice(&0x5eed_5eedu32.to_le_bytes());
        forged[12..16].copy_from_slice(&8u32.to_le_bytes());
        forged[16..20].copy_from_slice(&1u32.to_le_bytes());
        forged[20..24].copy_from_slice(&(u32::MAX / 2).to_le_bytes());
        let key = |i: u32| format!("key-{i:08}");
        let mut db = Db::create(&d, opts.clone()).unwrap();
        for b in 0..8u32 {
            for j in 0..200u32 {
                let v: &[u8] = if b >= 4 { &forged } else { b"value-of-sixteen" };
                db.append(key(b * 200 + j).as_bytes(), v);
            }
            db.commit().unwrap();
        }
        db.crash();
        let run = std::fs::read_dir(&d)
            .unwrap()
            .map(|e| e.unwrap())
            .find(|e| {
                e.file_name().to_string_lossy().starts_with("direct-")
                    && e.metadata().unwrap().len() > 0
            })
            .expect("premise: a run under its temp name")
            .path();
        let mut file = std::fs::read(&run).unwrap();
        let walk = SegmentWriter::walk_run(&run).unwrap();
        assert_eq!(
            (walk.len(), walk.named),
            (1600, 0),
            "premise: the run whole"
        );
        let end = walk.end as usize;
        drop(walk);
        assert!(
            file.windows(DIRECT_MARK_LEN)
                .filter(|w| *w == forged)
                .count()
                == 800,
            "premise: the values lie in the file as written"
        );
        // A sector that never reached the device, in the second commit;
        // nothing was synced, so it is a tail.
        let hole = RunWalk::BASE + (end - RunWalk::BASE) / 5;
        file[hole..hole + 512].fill(0);
        std::fs::write(&run, &file).unwrap();
        let walk = SegmentWriter::walk_run(&run).unwrap();
        // The markers past the hole stand and name nothing, which is the
        // section's start; no value is taken for one.
        assert_eq!((walk.len(), walk.named), (200, RunWalk::BASE as u64));
        assert!(walk.whole(&run).is_ok());
        drop(walk);
        let db = Db::open(&d, opts).expect("a tail with a value that holds a marker's bytes");
        let held = (0..1600u32)
            .filter(|&i| {
                let mut got = 0;
                db.read_all(key(i).as_bytes(), |_| got += 1).unwrap();
                got == 1
            })
            .count();
        assert_eq!(held, 200);
        db.crash();
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A store kept in one file as version 2's was (`STORE_FORMAT_ONE_BEFORE`)
    /// -- version-3 slots, each with its table's names under two-byte
    /// lengths -- is read, and is `STORE_FORMAT_ONE` from its open on, in
    /// both slots, with the wide table, as a store of files of the version
    /// before is this one's.
    #[test]
    fn a_store_in_one_file_of_the_format_before_is_this_formats_from_its_open() {
        let d = fresh("format-one-upgrade");
        let opts = Options {
            one_file: true,
            ..Options::default()
        };
        let mut db = Db::create(&d, opts.clone()).unwrap();
        for i in 0..1000u32 {
            db.append(format!("k{i:05}").as_bytes(), b"v");
        }
        db.commit().unwrap();
        db.close().unwrap();
        let mut moved = 0;
        for name in MANIFEST_SLOTS {
            let Ok(b) = std::fs::read(d.join(name)) else {
                continue;
            };
            let Ok(m) = manifest_parse(&b) else {
                continue;
            };
            let len = u32::from_le_bytes(b[17..21].try_into().unwrap()) as usize;
            let section = &b[25 + len..];
            let section = &section[..onefile::One::section_len(section).unwrap()];
            let mut old =
                manifest_encode_as(m.seq, m.covered, &m.names, Some(STORE_FORMAT_ONE_BEFORE));
            old.extend_from_slice(&onefile::One::narrowed(m.seq, section));
            std::fs::write(d.join(name), old).unwrap();
            moved += 1;
        }
        let before = manifest_read_all(&d).unwrap().0;
        assert!(
            moved > 0
                && before
                    .iter()
                    .all(|m| (m.version, m.format) == (3, STORE_FORMAT_ONE_BEFORE))
                && before.iter().any(|m| !m.extents.is_empty()),
            "the premise: every slot of the format before, its table read: {:?}",
            before
                .iter()
                .map(|m| (m.version, m.format, m.extents.len()))
                .collect::<Vec<_>>()
        );
        let names = before[0].names.clone();
        assert!(!names.is_empty());
        let db = Db::open(&d, opts.clone()).expect("a store in one file of the format before");
        let slots = manifest_read_all(&d).unwrap().0;
        assert!(
            slots.len() == 2
                && slots
                    .iter()
                    .all(|m| (m.version, m.format) == (4, STORE_FORMAT_ONE)),
            "a slot of the format before outlived the open: {:?}",
            slots
                .iter()
                .map(|m| (m.version, m.format))
                .collect::<Vec<_>>()
        );
        assert_eq!(slots[0].names, names);
        let held = |db: &Db| {
            (0..1000u32)
                .filter(|i| {
                    let mut got = 0;
                    db.read_all(format!("k{i:05}").as_bytes(), |v| got += v.len())
                        .unwrap();
                    got == 1
                })
                .count()
        };
        assert_eq!(held(&db), 1000);
        db.close().unwrap();
        // The wide tables the open wrote, read back: the files they name
        // are the files the narrow ones named, and the store reopens.
        let rows = |ms: &[Manifest]| {
            let mut v: Vec<String> = ms
                .iter()
                .flat_map(|m| m.extents.iter().map(|r| r.0.clone()))
                .collect();
            v.sort();
            v.dedup();
            v
        };
        let after = manifest_read_all(&d).unwrap().0;
        assert_eq!(rows(&after), rows(&before), "the files the tables name");
        let db = Db::open(&d, opts).expect("the store reopens");
        assert_eq!(held(&db), 1000);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The refusal names the store's version and the ones the release
    /// reads, on either side of them.
    #[test]
    fn the_refusal_names_both_versions() {
        let d = Path::new("/store");
        assert!(check_store_format(d, STORE_FORMAT).is_ok());
        assert!(check_store_format(d, STORE_FORMAT_OLDEST).is_ok());
        // The version of a store kept in one file is read too, and the
        // first this release does not read is the one past it.
        assert!(check_store_format(d, STORE_FORMAT_ONE).is_ok());
        let newer = check_store_format(d, STORE_FORMAT_ONE + 1).unwrap_err();
        assert_eq!(newer.kind(), std::io::ErrorKind::Unsupported);
        assert_eq!(
            newer.to_string(),
            format!(
                "the store at /store is format version {}, a newer release's; \
                 this release reads versions 2 to 4, and 3 and 5, stores kept in one file",
                STORE_FORMAT_ONE + 1
            )
        );
        let older = check_store_format(d, STORE_FORMAT_OLDEST - 1).unwrap_err();
        assert!(older.to_string().contains("an older release's"), "{older}");
    }

    /// A store whose newest manifest a newer release wrote is refused at
    /// open, before the open sweeps, replays or rewrites anything: an
    /// orphan the open would sweep is still there after it, and every
    /// file's bytes with it.
    #[test]
    fn a_store_of_a_newer_format_is_refused_before_its_directory_changes() {
        let (d, m) = a_store("format-newer");
        let newer = manifest_encode_as(m.seq + 1, m.covered, &m.names, Some(STORE_FORMAT_ONE + 1));
        std::fs::write(d.join(slot_after(&m, m.seq + 1)), newer).unwrap();
        std::fs::write(d.join("seg-00000000-0000000000000000.sup"), b"an orphan").unwrap();
        let before = the_directory(&d);
        let e = Db::open(&d, Options::default())
            .err()
            .expect("a newer store refused");
        assert_eq!(e.kind(), crate::ErrorKind::Unsupported, "{e}");
        assert!(e.to_string().contains("a newer release's"), "{e}");
        assert_eq!(
            the_directory(&d),
            before,
            "the refused open changed the directory"
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A store killed in its first seal's window -- the seal's segment
    /// renamed into place and published, its fsync and the slot that
    /// names it not yet written -- holds the slot its creation wrote, which
    /// names nothing: the open takes it, sweeps the segment and replays the log to every acknowledged commit. No store
    /// a creation made stands with segments and no slot.
    #[test]
    fn a_store_killed_in_its_first_seals_window_opens_by_a_slot() {
        let d = fresh("first-seal");
        let c = fresh("first-seal-kill");
        let opts = Options {
            direct_ingest: false,
            // A machine short of memory writes the segment's ordered index
            // before the seal lands, under a name that goes.
            seal_room: false,
            ..Options::default()
        };
        let mut db = Db::create(&d, opts.clone()).unwrap();
        for i in 0..1000u32 {
            db.append(format!("k{i:05}").as_bytes(), b"v");
        }
        db.commit().unwrap();
        db.hold_seal_durable(true);
        db.seal().unwrap();
        // The seal's segment renamed into place, its ordered index in
        // memory until the seal has landed (`Options::ords_behind`). The name
        // it had is waited out too: a file system may list both while it
        // renames, and the copy below opens what is listed.
        let renamed = |d: &Path| {
            let names: Vec<String> = std::fs::read_dir(d)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.iter().any(|n| n.ends_with(".sup"))
                && !names
                    .iter()
                    .any(|n| n.starts_with("seal-") && n.ends_with(".tmp"))
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while !renamed(&d) {
            assert!(std::time::Instant::now() < deadline, "the seal's rename");
            std::thread::yield_now();
        }
        for e in std::fs::read_dir(&d).unwrap() {
            let e = e.unwrap();
            std::fs::copy(e.path(), c.join(e.file_name())).unwrap();
        }
        db.hold_seal_durable(false);
        drop(db);
        let slots = manifest_read_all(&c).unwrap().0;
        let creation = slots.iter().find(|m| m.seq == 0);
        assert!(
            creation.is_some_and(|m| m.names.is_empty()),
            "premise: the creation's slot, naming nothing, beside the segment"
        );
        assert!(renamed(&c), "premise: the segment renamed into place");
        assert_eq!(slots.len(), 1, "premise: no slot names the segment");
        let db = Db::open(&c, opts).expect("the killed store opens");
        for i in 0..1000u32 {
            assert_eq!(
                db.count(format!("k{i:05}").as_bytes()).unwrap(),
                1,
                "k{i:05}"
            );
        }
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_dir_all(&c);
    }

    /// Where the newest slot marks a name pending the open is refused in
    /// words and leaves every file, whether the other marks none, marks one
    /// too or is empty.
    #[test]
    fn a_newest_slot_that_marks_a_name_pending_is_refused() {
        let (d, m) = a_store("format-pending");
        let mut db = Db::open(&d, Options::default()).unwrap();
        db.append(b"in the log", b"v");
        db.commit().unwrap();
        db.crash();
        let slots = manifest_read_all(&d).unwrap().0;
        assert!(slots[0].seq >= m.seq, "premise: the newest");
        let taken = &slots[0];
        assert!(
            !taken.names.is_empty(),
            "premise: a slot that names a segment"
        );
        // The slot a seal of the log's commit would have written.
        let mut names = taken.names.clone();
        names.push("seg-00009999-0000000000009999.sup".to_string());
        let image = |seq: u64| {
            marked(manifest_encode(
                seq,
                taken.covered + 1,
                taken.needs_log,
                taken.says(),
                &names,
            ))
        };
        let [this, other] = [taken.slot, 1 - taken.slot].map(|s| d.join(MANIFEST_SLOTS[s]));
        std::fs::write(&other, image(taken.seq + 1)).unwrap();
        for older in [None, Some(image(taken.seq)), Some(Vec::new())] {
            if let Some(b) = older {
                std::fs::write(&this, b).unwrap();
            }
            let read = manifest_read_all(&d).unwrap().0;
            assert!(
                read[0].pending && read[0].seq == taken.seq + 1,
                "premise: the newest marks one"
            );
            let before = the_directory(&d);
            let e = Db::open(&d, Options::default()).err().expect("refused");
            assert_eq!(e.kind(), crate::ErrorKind::Unsupported, "{e}");
            assert!(
                e.to_string().contains("names a segment not yet durable"),
                "{e}"
            );
            assert_eq!(
                the_directory(&d),
                before,
                "the refused open changed the directory"
            );
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    /// An open that would write over a slot of an older version walks the
    /// log first: a log it cannot take is refused with that slot and every
    /// other file as found.
    #[test]
    fn a_log_no_open_can_take_is_refused_with_an_older_versions_slot_left() {
        let (d, _) = a_store("format-older-log");
        let mut db = Db::open(&d, Options::default()).unwrap();
        for i in 0..100u32 {
            db.append(format!("in the log {i}").as_bytes(), &[7; 200]);
            db.commit().unwrap();
        }
        db.crash();
        let taken = manifest_read_all(&d).unwrap().0.swap_remove(0);
        let slot = manifest_encode_as(taken.seq + 1, taken.covered, &taken.names, Some(2));
        std::fs::write(d.join(MANIFEST_SLOTS[1 - taken.slot]), slot).unwrap();
        // The first page of frames, whose commits the later pages' headers
        // name.
        let logs: Vec<String> = the_directory(&d)
            .into_keys()
            .filter(|n| n.starts_with("wal-"))
            .collect();
        assert_eq!(logs.len(), 1, "premise: one log file");
        let mut log = std::fs::read(d.join(&logs[0])).unwrap();
        log[1000] ^= 0x40;
        std::fs::write(d.join(&logs[0]), log).unwrap();
        let before = the_directory(&d);
        let e = Db::open(&d, Options::default()).err().expect("refused");
        assert!(e.to_string().contains("a durable commit is missing"), "{e}");
        assert_eq!(
            the_directory(&d),
            before,
            "the refused open changed the directory"
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A slot body of the layouts before the format was recorded: the
    /// covered sequence, the count of names and each under a two-byte
    /// length, with no word behind them.
    fn body_of_version_1(covered: u64, names: &[String]) -> Vec<u8> {
        let mut body = covered.to_le_bytes().to_vec();
        body.extend_from_slice(&(names.len() as u32).to_le_bytes());
        for n in names {
            body.extend_from_slice(&(n.len() as u16).to_le_bytes());
            body.extend_from_slice(n.as_bytes());
        }
        body
    }

    /// The words a store of format version 1 is refused in, whatever
    /// shows its version: the store's version and the ones this release
    /// reads.
    fn refused_as_version_1(d: &Path, e: &crate::Error) {
        assert_eq!(e.kind(), crate::ErrorKind::Unsupported, "{e}");
        assert_eq!(e.as_io().kind(), std::io::ErrorKind::Unsupported, "{e}");
        assert_eq!(
            e.to_string(),
            format!(
                "the store at {} is format version 1, an older release's; this release \
                 reads versions 2 to 4, and 3 and 5, stores kept in one file",
                d.display()
            )
        );
    }

    /// A store of format version 1, by each thing that shows the version --
    /// a slot of the manifest's first layout or its second, a slot of the
    /// third with no format word behind its names, and no slot at all
    /// beside a `seg-` segment and a log -- is refused at open in the
    /// version's words, and every file of the directory is left as found:
    /// this release does not read version 1 (`STORE_FORMAT_OLDEST`).
    #[test]
    fn a_store_of_version_1_is_refused_by_its_version_and_left_as_found() {
        assert_eq!(STORE_FORMAT_OLDEST, 2);
        let (d, m) = a_store("format-v1");
        let seg = d.join("seg-0000000000000001.sup");
        std::fs::copy(d.join(&m.names[0]), &seg).unwrap();
        let names = vec!["seg-0000000000000001.sup".to_string()];
        let body = body_of_version_1(m.covered, &names);
        let mut v1 = MANIFEST_HEAD.to_vec();
        v1.push(1);
        v1.extend_from_slice(&(body.len() as u32).to_le_bytes());
        v1.extend_from_slice(&crc32(&body).to_le_bytes());
        v1.extend_from_slice(&body);
        let seq = m.seq + 1;
        let mut v2 = MANIFEST_HEAD.to_vec();
        v2.push(2);
        v2.extend_from_slice(&seq.to_le_bytes());
        v2.extend_from_slice(&(body.len() as u32).to_le_bytes());
        let crc = block::crc32_resume(crc32(&seq.to_le_bytes()), &body);
        v2.extend_from_slice(&crc.to_le_bytes());
        v2.extend_from_slice(&body);
        let unversioned = manifest_encode_as(seq, m.covered, &names, None);
        assert_eq!(
            &unversioned[..9],
            MANIFEST_MAGIC_V3,
            "premise: a third layout"
        );
        let kept: std::collections::BTreeMap<String, Vec<u8>> = MANIFEST_SLOTS
            .iter()
            .map(|s| (s.to_string(), std::fs::read(d.join(s)).unwrap()))
            .collect();
        for (what, slot) in [
            ("the first layout", Some(v1)),
            ("the second layout", Some(v2)),
            ("no format word", Some(unversioned)),
            ("no slot", None),
        ] {
            for s in MANIFEST_SLOTS {
                let _ = std::fs::remove_file(d.join(s));
            }
            if let Some(b) = &slot {
                // The slot the store's other is: both of the version.
                for s in MANIFEST_SLOTS {
                    std::fs::write(d.join(s), b).unwrap();
                }
            }
            // No `par-` or `pcs-` file beside no slot: those are a store
            // with a manifest's, and refused as one whose slot is gone.
            if slot.is_none() {
                for n in &m.names {
                    let _ = std::fs::remove_file(d.join(n));
                }
                // Nor a log laid in pages, which is one's too.
                for n in vault::names(&d).unwrap() {
                    if Db::log_id(&n).is_some() {
                        std::fs::write(d.join(n), WAL_MAGIC).unwrap();
                    }
                }
            }
            let before = the_directory(&d);
            let e = Db::open(&d, Options::default())
                .err()
                .unwrap_or_else(|| panic!("{what}: a store of version 1 opened"));
            refused_as_version_1(&d, &e);
            assert_eq!(the_directory(&d), before, "{what}: the directory changed");
        }
        for (s, b) in kept {
            std::fs::write(d.join(s), b).unwrap();
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The older slot counts as much as the newest: a store a newer
    /// release published into, then a release of version 2 published
    /// over, is the newer release's store.
    #[test]
    fn a_newer_format_in_the_older_slot_is_refused() {
        let (d, m) = a_store("format-older-slot");
        let newer = manifest_encode_as(m.seq + 1, m.covered, &m.names, Some(STORE_FORMAT_ONE + 1));
        std::fs::write(d.join(slot_after(&m, m.seq + 1)), newer).unwrap();
        let older = manifest_encode_as(m.seq + 2, m.covered, &m.names, Some(2));
        std::fs::write(d.join(slot_after(&m, m.seq + 2)), older).unwrap();
        let slots = manifest_read_all(&d).unwrap().0;
        assert_eq!((slots[0].seq, slots[0].format), (m.seq + 2, 2));
        let e = Db::open(&d, Options::default()).err().expect("refused");
        assert!(e.to_string().contains("a newer release's"), "{e}");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A manifest of a newer layout, its magic's version past this one's,
    /// is a newer release's and not a torn write: the slot beside it is
    /// the state before that release's publish, and is not taken for the
    /// store.
    #[test]
    fn a_newer_manifest_layout_is_refused_and_not_taken_for_torn() {
        let (d, m) = a_store("format-newer-layout");
        let mut newer = manifest_encode(m.seq + 1, m.covered, 0, m.says(), &m.names);
        newer[8] = MANIFEST_MAGIC[8] + 1;
        std::fs::write(d.join(slot_after(&m, m.seq + 1)), newer).unwrap();
        let before = the_directory(&d);
        let e = Db::open(&d, Options::default()).err().expect("refused");
        assert_eq!(e.kind(), crate::ErrorKind::Unsupported, "{e}");
        let version = format!("manifest version {}", MANIFEST_MAGIC[8] + 1);
        assert!(e.to_string().contains(&version), "{e}");
        assert_eq!(the_directory(&d), before);
        // A slot of garbage beside a valid one is still a torn write.
        std::fs::write(d.join(slot_after(&m, m.seq + 1)), b"SUPDBMXN torn").unwrap();
        let db = Db::open(&d, Options::default()).unwrap();
        assert_eq!(db.count(b"k00999").unwrap(), 1);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The checks word behind the log file a slot needs: `MANIFEST_CLEAN`
    /// written and read back, a body that ends before the word -- what a
    /// release from before it writes -- read as saying nothing of the
    /// partitions, and every field before the word read the same with it
    /// and without it, as a reader from before it reads them.
    #[test]
    fn the_checks_word_says_the_partitions_clean_and_its_absence_nothing() {
        let names = vec![
            "par-00000001-0000000000000009--.sup".to_string(),
            "pcs-00000002-0000000000000010-6b-.sup".to_string(),
        ];
        let clean = manifest_encode_with(9, 7, &names, Some(STORE_FORMAT), 31, MANIFEST_CLEAN);
        let silent = manifest_encode_with(9, 7, &names, Some(STORE_FORMAT), 31, 0);
        // The body as a release from before the word wrote it: the word
        // cut, the length and the checksum made again over what is left.
        let mut before = clean.clone();
        before.truncate(before.len() - 4);
        let body_len = (before.len() - 25) as u32;
        before[17..21].copy_from_slice(&body_len.to_le_bytes());
        let crc = block::crc32_resume(crc32(&9u64.to_le_bytes()), &before[25..]);
        before[21..25].copy_from_slice(&crc.to_le_bytes());
        let read = |b: &[u8]| {
            let m = manifest_parse(b).unwrap();
            (
                (m.seq, m.covered, m.names, m.pending, m.format, m.needs_log),
                m.clean,
            )
        };
        let (fields, said) = read(&clean);
        assert!(said, "the word says the partitions clean");
        assert_eq!(
            read(&silent),
            (fields.clone(), false),
            "the word says nothing"
        );
        assert_eq!(read(&before), (fields, false), "no word says nothing");
    }

    /// A count of names its body cannot hold, behind a checksum made over
    /// it: refused as a slot cut short, and nothing sized from the count,
    /// which is four thousand million names where the word is all ones.
    #[test]
    fn a_manifest_whose_count_outruns_its_body_is_refused_and_sizes_nothing() {
        let names = vec!["par-00000001-0000000000000009--.sup".to_string()];
        let mut m = manifest_encode_with(9, 7, &names, Some(STORE_FORMAT), 31, 0);
        assert_eq!(manifest_parse(&m).unwrap().names, names, "as written");
        // The count, behind the header's 25 bytes and the covered sequence.
        assert_eq!(m[33..37], 1u32.to_le_bytes());
        m[33..37].copy_from_slice(&u32::MAX.to_le_bytes());
        let body = m.len() - 25;
        assert!(
            names_for(u32::MAX as usize, body).capacity() <= body,
            "room for no more names than the body's bytes"
        );
        let refused = |b: &[u8]| manifest_parse(b).err().map(|e| e.to_string());
        assert_eq!(
            refused(&m).as_deref(),
            Some("manifest failed its checksum"),
            "the premise: the count is under the checksum"
        );
        let crc = block::crc32_resume(crc32(&9u64.to_le_bytes()), &m[25..]);
        m[21..25].copy_from_slice(&crc.to_le_bytes());
        let sized = NAMES_SIZED.with(|n| n.get());
        assert_eq!(refused(&m).as_deref(), Some("manifest is truncated"));
        assert_eq!(
            NAMES_SIZED.with(|n| n.get()),
            sized + 1,
            "the parse sized its names by the body"
        );
    }

    /// A name the manifest hands back is joined to the store's directory
    /// and opened, mapped and unlinked; the body is bytes under a CRC
    /// anyone with the directory can recompute, and a v4 slot writes a
    /// name whole, so a name with a separator or a `..` would reach a file
    /// above or beside the store. Every such name is refused by the parse,
    /// before it is joined to a path; a plain name, however long, is not.
    #[test]
    fn a_manifest_name_that_is_not_a_plain_file_is_refused() {
        let encode =
            |n: &str| manifest_encode_with(9, 7, &[n.to_string()], Some(STORE_FORMAT), 0, 0);
        let good = "par-00000001-0000000000000009--.sup";
        assert_eq!(
            manifest_parse(&encode(good)).unwrap().names,
            vec![good],
            "a plain name"
        );
        // A name past what a directory takes, with no separator in it: the
        // fitted case the open reads a slot's name for, and no traversal.
        let long = format!("seg-00000001-0000000000000009-{}.sup", "x".repeat(240));
        assert!(
            long.len() > 200,
            "a name a directory holds by its short form"
        );
        assert_eq!(
            manifest_parse(&encode(&long)).unwrap().names,
            vec![long],
            "a long plain name"
        );
        for bad in [
            "../escape.sup",
            "a/b.sup",
            "seg-00000001-0000000000000001-x/../../escape.sup",
            "/abs.sup",
            "..",
            ".",
            "",
        ] {
            let e = manifest_parse(&encode(bad))
                .err()
                .unwrap_or_else(|| panic!("{bad:?} was taken for a file"))
                .to_string();
            assert!(e.contains("not a plain file"), "{bad:?} -> {e}");
        }
    }

    /// A slot that names a file outside the store's directory -- a
    /// traversal in a slot an attacker who can write the directory writes
    /// under a CRC they compute -- refuses the open, which takes no slot
    /// and reaches no file by the name, and leaves the directory as found.
    /// Both slots, since one good slot beside it would simply be preferred.
    #[test]
    fn a_manifest_naming_a_file_outside_the_directory_is_refused_and_left_as_found() {
        let (d, m) = a_store("manifest-traversal");
        let name = "seg-00000001-0000000000000001-x/../../escape.sup".to_string();
        let forged = manifest_encode_with(
            m.seq + 1,
            m.covered,
            &[name],
            Some(m.format),
            m.needs_log,
            m.says(),
        );
        for slot in MANIFEST_SLOTS {
            std::fs::write(d.join(slot), &forged).unwrap();
        }
        let before = the_directory(&d);
        let e = Db::open(&d, Options::default())
            .err()
            .expect("the open refuses a slot that names a file outside the store")
            .to_string();
        assert!(e.contains("not a plain file"), "{e}");
        assert_eq!(the_directory(&d), before, "the directory is left as found");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A number no store counts to, in a slot under a checksum made for it
    /// or in the name of a file, is damage: the next one after it would wrap
    /// to the first. Each open answers an error that says so, and leaves
    /// the directory as found.
    #[test]
    fn a_sequence_or_an_id_with_none_after_it_is_refused_and_left_as_found() {
        let (d, m) = a_store("manifest-last-number");
        let slot = |seq, covered, needs| {
            manifest_encode_with(seq, covered, &m.names, Some(m.format), needs, m.says())
        };
        let was: Vec<_> = MANIFEST_SLOTS
            .iter()
            .map(|s| std::fs::read(d.join(s)).ok())
            .collect();
        for (what, forged) in [
            ("the slot's own", slot(u64::MAX, m.covered, m.needs_log)),
            ("covered", slot(m.seq + 2, u64::MAX, m.needs_log)),
            ("the log's", slot(m.seq + 2, m.covered, u64::MAX)),
            ("a segment's", {
                let name = format!("seg-{}-{:016}.sup", u64::MAX, m.covered);
                std::fs::write(d.join(&name), b"").unwrap();
                let names = [name];
                manifest_encode_with(m.seq + 2, m.covered, &names, Some(m.format), 0, 0)
            }),
        ] {
            for s in MANIFEST_SLOTS {
                std::fs::write(d.join(s), &forged).unwrap();
            }
            let before = the_directory(&d);
            let e = Db::open(&d, Options::default()).err().expect(what);
            assert_eq!(e.kind(), crate::ErrorKind::Damaged, "{what}: {e}");
            assert_eq!(the_directory(&d), before, "{what}: left as found");
        }
        std::fs::remove_file(d.join(format!("seg-{}-{:016}.sup", u64::MAX, m.covered))).unwrap();
        for (s, was) in MANIFEST_SLOTS.iter().zip(was) {
            match was {
                Some(b) => std::fs::write(d.join(s), b).unwrap(),
                None => std::fs::remove_file(d.join(s)).unwrap(),
            }
        }
        for name in [
            format!("wal-{}", u64::MAX),
            format!("direct-{}.tmp", u64::MAX),
            format!("cov-{:016}-{}", 1, u64::MAX),
        ] {
            std::fs::write(d.join(&name), b"").unwrap();
            let before = the_directory(&d);
            let e = Db::open(&d, Options::default()).err().expect(&name);
            assert_eq!(e.kind(), crate::ErrorKind::Damaged, "{name}: {e}");
            assert!(e.to_string().contains("no store counts to"), "{name}: {e}");
            assert_eq!(the_directory(&d), before, "{name}: left as found");
            std::fs::remove_file(d.join(&name)).unwrap();
        }
        Db::open(&d, Options::default()).unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The partitions a slot names tile the key space, each beginning where
    /// the one below it ends, and a read goes by that to the one that holds
    /// its key. A slot whose partitions leave a key to none, or to two, under
    /// a checksum made for it, is refused with the directory as found; one
    /// whose partitions tile, in whatever order it names them and with
    /// pieces beside them, is not refused for that.
    #[test]
    fn a_slot_whose_partitions_do_not_tile_is_refused_and_left_as_found() {
        type Range<'a> = (u8, &'a str, Option<&'a str>);
        let par = |lo, hi| (NAME_PAR, lo, hi);
        let pcs = |lo, hi| (NAME_PCS, lo, hi);
        let open = |ranges: &[Range<'_>]| -> String {
            let (d, m) = a_store("manifest-tiles");
            let names: Vec<String> = (900u64..)
                .zip(ranges)
                .map(|(id, (kind, lo, hi))| {
                    fenced_name(*kind, id, m.covered, lo.as_bytes(), hi.map(str::as_bytes))
                })
                .collect();
            for n in &names {
                std::fs::write(d.join(n), b"").unwrap();
            }
            let (format, says) = (Some(m.format), m.says());
            let forged =
                manifest_encode_with(m.seq + 2, m.covered, &names, format, m.needs_log, says);
            for s in MANIFEST_SLOTS {
                std::fs::write(d.join(s), &forged).unwrap();
            }
            let before = the_directory(&d);
            let e = Db::open(&d, Options::default());
            let e = e.err().expect("no file of them is a segment");
            assert_eq!(e.kind(), crate::ErrorKind::Damaged, "{ranges:?}: {e}");
            let e = e.to_string();
            if e.contains("nothing was removed") {
                assert_eq!(the_directory(&d), before, "{ranges:?}: left as found");
            }
            let _ = std::fs::remove_dir_all(&d);
            e
        };
        let words = "partitions that leave a key to none or to two";
        let bad: [&[Range<'_>]; 9] = [
            // The low fence of the second lost: the two overlap.
            &[par("", Some("k")), par("", None)],
            &[par("", Some("m")), par("k", None)],
            &[par("", Some("k")), par("m", None)],
            &[par("k", None)],
            &[par("", Some("k"))],
            &[par("", None), par("", None)],
            &[par("", None), par("k", None)],
            // One of no width, and one that ends below where it begins.
            &[
                par("", Some("k")),
                par("k", Some("k")),
                par("k", Some("m")),
                par("m", None),
            ],
            &[par("", Some("m")), par("m", Some("k")), par("k", None)],
        ];
        for ranges in bad {
            let e = open(ranges);
            assert!(
                e.contains(words) && e.contains("nothing was removed"),
                "{ranges:?}: {e}"
            );
        }
        let good: [&[Range<'_>]; 5] = [
            &[par("", None)],
            &[par("", Some("k")), par("k", Some("k0")), par("k0", None)],
            &[par("m", None), par("", Some("k")), par("k", Some("m"))],
            &[par("", Some("k")), par("k", None), pcs("a", Some("z"))],
            &[pcs("k", None)],
        ];
        for ranges in good {
            let e = open(ranges);
            assert!(!e.contains(words), "{ranges:?}: {e}");
        }
    }

    /// What a slot covers is held to the end of each segment it names, to
    /// the sequence: at the end is the seal's own slot, and one below it is
    /// refused, wherever the name stands among the others.
    #[test]
    fn a_slot_covers_to_the_end_of_every_segment_it_names() {
        let par = |id, end| fenced_name(NAME_PAR, id, end, b"", None);
        let asked = |names: &[String]| Db::ends_refusal(Path::new("."), "manifest", 9, names);
        asked(&[]).unwrap();
        asked(&[par(1, 9), Db::seg_name(2, 8), par(3, 9)]).unwrap();
        for past in [par(4, 10), Db::seg_name(4, 10)] {
            let e = asked(&[par(1, 9), past, par(3, 9)]).unwrap_err();
            assert!(e.to_string().contains("which ends past it"), "{e}");
        }
    }

    /// A slot written before versions were recorded -- a body without the
    /// word -- reads as version 1, which the open refuses
    /// (`a_store_of_version_1_is_refused_by_its_version_and_left_as_found`);
    /// and the word behind the names leaves what a reader from before it
    /// parses as it was.
    #[test]
    fn a_slot_from_before_versions_reads_as_version_one() {
        let (d, m) = a_store("format-before");
        let old = manifest_parse(&manifest_encode_as(m.seq, m.covered, &m.names, None)).unwrap();
        assert_eq!((old.format, &old.names), (1, &m.names));
        // The log file a slot needs, behind the format word, written and
        // read back.
        let needs = manifest_parse(&manifest_encode_with(9, 7, &m.names, Some(42), 31, 0)).unwrap();
        assert_eq!((needs.format, needs.needs_log), (42, 31));
        let with = manifest_parse(&manifest_encode_as(9, 7, &m.names, Some(42))).unwrap();
        let without = manifest_parse(&manifest_encode_as(9, 7, &m.names, None)).unwrap();
        assert_eq!(
            (
                with.seq,
                with.covered,
                &with.names,
                &with.pending,
                with.format
            ),
            (
                without.seq,
                without.covered,
                &without.names,
                &without.pending,
                42
            )
        );
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// The words a writer refuses a key section past its limit in
/// (`SegmentWriter`'s `recs_cap`).
pub(super) const RECS_REFUSED: &str = "segment writer: key section exceeds the flat index's limits";
