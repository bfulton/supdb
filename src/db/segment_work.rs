//! The segment work's parts: its jobs, what wakes it, and the state it keeps
//! (`Maint`).

use super::*;

/// Where the store's segment work runs: inline, driven by the writer's
/// commits, seals and flushes, or on a thread of its own
/// (`Options::publish_in_background`).
pub(super) enum MaintHome {
    Here(Box<Maint>),
    Away(MaintAway),
}

/// The segment work's own thread, and the channel its jobs go down.
pub(super) struct MaintAway {
    pub(super) tx: Option<std::sync::mpsc::Sender<MaintJob>>,
    pub(super) thread: Option<crate::bytes::ThreadWaker>,
    pub(super) handle: Option<crate::bytes::ThreadHandle<()>>,
}

impl MaintAway {
    /// `job` handed to the thread, and the thread woken for it after, as its
    /// look before a sleep with no deadline takes for granted
    /// (`Maint::second_look`). Whether there was one to hand it to.
    pub(super) fn hand(&self, job: MaintJob) -> bool {
        let sent = self.tx.as_ref().is_some_and(|tx| tx.send(job).is_ok());
        if let Some(t) = &self.thread {
            t.unpark();
        }
        sent
    }
}

/// What a seal's thread says of its segments as it goes: their names once
/// every one is written whole and in place, which the segment work opens
/// and shows nobody, then that every sync of them has returned `Ok`, which
/// is when it lands them for readers. Each said once, read by polling,
/// with the segment work's thread woken at each; no lock, since the
/// seal thread never waits on the segment work and the segment work never
/// waits on it.
pub(super) struct SealReadable {
    pub(super) names: std::sync::OnceLock<Vec<String>>,
    /// For each name, what the writer knows of it that the landing's open
    /// would otherwise walk the records for: the Bloom and the tombstone
    /// flag (`PieceWriter::landing_facts`). Set before the names.
    pub(super) facts: std::sync::OnceLock<Vec<Option<(BlockedBloom, Tombs)>>>,
    /// Of the one segment a flush may be answered over, where the store
    /// keeps no checksums of its blocks, the writer's own of them
    /// (`PieceWriter::sum_blocks`). Set before the names.
    pub(super) blocks_sum: std::sync::Arc<std::sync::OnceLock<u32>>,
    /// Every sync of the named segments has returned `Ok`.
    pub(super) synced: std::sync::atomic::AtomicBool,
    pub(super) wake: Option<crate::bytes::ThreadWaker>,
    /// The seal's job has returned or unwound: set on its thread, then
    /// the waits woken (`SealEnd`). Its handle reads finished only after
    /// the thread's exit, which a wake made from the thread precedes, so
    /// a wait reads this and joins.
    pub(super) ended: std::sync::atomic::AtomicBool,
}

impl SealReadable {
    /// The names of the segments in place, once they are.
    pub(super) fn placed(&self) -> Option<&Vec<String>> {
        self.names.get()
    }

    /// Whether every sync of the segments has returned `Ok`.
    pub(super) fn synced(&self) -> bool {
        self.synced.load(AtomicOrdering::Acquire)
    }

    /// Whoever waits for the seal's phase woken, after the phase is set:
    /// the segment work's thread, and whoever holds the segment work in a
    /// wait for it (`Shared::seal_wakers`).
    fn wake(&self, shared: &Shared) {
        // The waits first: the segment work's thread unparked first can
        // read the phase and leave its wait before the wake reads its
        // slot, and the wake is then counted for nobody.
        shared.seal_wakers.wake();
        if let Some(t) = &self.wake {
            t.unpark();
        }
    }

    pub(super) fn ended(&self) -> bool {
        self.ended.load(AtomicOrdering::Acquire)
    }
}

/// A seal's job as its thread runs it (`Db::spawn_seal`).
pub(super) type SealThread = Box<dyn FnOnce() -> Result<Vec<String>> + Send + 'static>;

/// A seal's thread, as `Db::spawn_seal` starts it and the landing joins it.
pub(super) type SealHandle = crate::bytes::ThreadHandle<Result<Vec<String>>>;

/// A merge's job, boxed where it is built, for `Db::spawn_merge`.
pub(super) type MergeThread = Box<dyn FnOnce() -> Result<MergeOut> + Send + 'static>;

/// A merge's thread, as `Db::spawn_merge` starts it and its landing joins it.
pub(super) type MergeHandle = crate::bytes::ThreadHandle<Result<MergeOut>>;

/// A seal thread's end, returned or unwound, said where it is dropped:
/// `SealReadable::ended` set, then the segment work's thread and the
/// seal's waiters woken.
pub(super) struct SealEnd {
    pub(super) readable: std::sync::Arc<SealReadable>,
    pub(super) shared: std::sync::Arc<Shared>,
}

impl Drop for SealEnd {
    fn drop(&mut self) {
        self.readable.ended.store(true, AtomicOrdering::Release);
        self.shared.seal_wakers.wake();
        if let Some(t) = &self.readable.wake {
            t.unpark();
        }
    }
}

/// `Shared::presync_seam`: the next presync fails (`Reader::fail_next_presync`).
pub(super) const PRESYNC_FAIL: u8 = 1;
/// `Shared::presync_seam`: the writer's presync waits (`Reader::hold_presync`).
pub(super) const PRESYNC_HOLD: u8 = 2;
/// `Shared::presync_seam`: the writer's presync is waiting at the hold now
/// (`Reader::presync_hold_state`); set and cleared by the held presync alone.
pub(super) const PRESYNC_WAITING: u8 = 4;

/// The bits of `Shared::seal_hold`.
pub(super) const SEAL_HOLD_LANDING: u16 = 1;
pub(super) const SEAL_HOLD_DURABLE: u16 = 2;
/// The fdatasync of a slot a drain left owed (`Db::hold_owed_slot`).
pub(super) const SEAL_HOLD_OWED_SLOT: u16 = 4;
/// The segment work's poll landing nothing while a seal's readable phase
/// is due (`Db::hold_readable_landing`).
pub(super) const SEAL_HOLD_READABLE: u16 = 8;
/// The writer held between handing a loose run to its seal and noting it
/// loose (`Reader::hold_loose_note`).
pub(super) const SEAL_HOLD_LOOSE: u16 = 32;
/// The segment work's turn held past a landing that failed, the seal
/// counted out and the rest of the turn to come
/// (`Db::hold_failed_seal_collect`).
pub(super) const SEAL_HOLD_FAILED: u16 = 16;
/// The segment work's turn held before its look at the table of a store
/// kept in one file, with nothing of the look read yet
/// (`Db::hold_one_look`).
pub(super) const SEAL_HOLD_LOOK: u16 = 64;
/// The segment work's look that would sleep held before it looks
/// (`Db::hold_idle_sleep`).
pub(super) const SEAL_HOLD_IDLE: u16 = 128;
/// A seal's thread held with its segments in place under their names and
/// none of them synced or told of (`Db::hold_seal_sync`).
pub(super) const SEAL_HOLD_SYNC: u16 = 256;
/// The segment work held ahead of the slot that names a seal's segments, its
/// thread returned (`Db::hold_landing_slot`).
#[cfg(feature = "testing")]
pub(super) const SEAL_HOLD_SLOT: u16 = 512;
/// The segment work held with indexes to write behind their landings and
/// none of them begun (`Db::hold_ords_behind`).
pub(super) const SEAL_HOLD_ORDS: u16 = 1024;

/// A test's holds on the merge (`Shared::merge_hold`): the merge thread
/// held before it returns its outputs; a planned merge made to wait for the
/// one running and join it before it plans; the bit the planner sets
/// while it waits in that join, for the test to release the first against;
/// the merge thread held before it reads anything; and the merge thread
/// held before its fsync of the directory that names its outputs, with the
/// bit it sets while it waits there.
pub(super) const MERGE_HOLD_LANDING: u8 = 1;
pub(super) const MERGE_HOLD_JOINS: u8 = 2;
pub(super) const MERGE_HOLD_JOINING: u8 = 4;
pub(super) const MERGE_HOLD_WAITING: u8 = 8;
pub(super) const MERGE_HOLD_START: u8 = 16;
pub(super) const MERGE_HOLD_SYNC: u8 = 32;
pub(super) const MERGE_HOLD_AT_SYNC: u8 = 64;

/// A test's hold on the segment work before it plans the merges
/// (`Shared::plan_hold`, `Db::hold_merge_plan`): whatever landed before
/// the plan is published and counted out, and nothing the plan starts is
/// started. Beside it the bit the segment work sets while it waits there.
pub(super) const PLAN_HOLD: u8 = 1;
pub(super) const PLAN_HOLD_WAITING: u8 = 2;

/// The wait at `PLAN_HOLD`. One load where no test holds it.
#[inline]
pub(super) fn plan_hold_wait(sh: &Shared) {
    if sh.plan_hold.load(AtomicOrdering::Relaxed) & PLAN_HOLD != 0 {
        plan_hold_held(sh);
    }
}

#[cold]
#[inline(never)]
pub(super) fn plan_hold_held(sh: &Shared) {
    sh.plan_hold
        .fetch_or(PLAN_HOLD_WAITING, AtomicOrdering::AcqRel);
    cond_hold_wait(&sh.plan_hold, PLAN_HOLD);
    sh.plan_hold
        .fetch_and(!PLAN_HOLD_WAITING, AtomicOrdering::AcqRel);
}

/// A test's hold on a merge's thread before its fsync of the directory
/// (`Db::hold_merge_sync`): the outputs written and named, the fsync that
/// makes their names durable not made. One load where no test holds it.
pub(super) fn merge_sync_hold(counts: Option<&Shared>) {
    let Some(sh) = counts else {
        return;
    };
    if sh.merge_hold.load(AtomicOrdering::Acquire) & MERGE_HOLD_SYNC == 0 {
        return;
    }
    sh.merge_hold
        .fetch_or(MERGE_HOLD_AT_SYNC, AtomicOrdering::AcqRel);
    cond_hold_wait(&sh.merge_hold, MERGE_HOLD_SYNC);
    sh.merge_hold
        .fetch_and(!MERGE_HOLD_AT_SYNC, AtomicOrdering::AcqRel);
}

/// The bits of `Shared::zbuild_hold`: a test's holds on the form file
/// builder's thread, before its first write and before its rename, and
/// beside each the bit the thread sets while it waits at that hold, its
/// hold bit shifted by `ZHOLD_WAITING`. A test that lands something under
/// a hold reads the waiting bit first (`Db::zpage_build_waiting`): a build
/// that has started is in its pages until it reaches the rename, and a
/// merge landed before then cancels it.
pub(super) const ZHOLD_START: u8 = 1;
pub(super) const ZHOLD_RENAME: u8 = 2;
pub(super) const ZHOLD_WAITING: u8 = 2;
/// A test's hold on a warm of an attached form file before it reads
/// anything (`Reader::hold_zpage_warm`), its waiting bit beside it as the
/// build's are.
pub(super) const ZHOLD_WARM: u8 = 16;
/// A test's hold on the builder's thread once its build has ended, before
/// the segment work can take it in (`Db::hold_zpage_end`): a failure is
/// kept there, and what the store does before it is kept is the test's.
pub(super) const ZHOLD_END: u8 = 32;

/// A thread of the controller's that a test can hold before it does
/// anything (`Reader::hold_zpage_thread`): the sampler's before it reads a
/// partition, the rewarm's before it trims or asks. Held on a word of
/// their own (`Shared::zthread_hold`), each thread's bit and its waiting
/// bit beside it as the builder's are.
#[cfg(feature = "testing")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZThread {
    Sample,
    Rewarm,
}

/// The sampler's bit on `Shared::zthread_hold` (`ZThread::Sample`).
pub(super) const ZTHREAD_SAMPLE: u8 = 1;
/// The rewarm's bit there (`ZThread::Rewarm`).
pub(super) const ZTHREAD_REWARM: u8 = 2;

#[cfg(feature = "testing")]
impl ZThread {
    pub(super) fn bit(self) -> u8 {
        match self {
            ZThread::Sample => ZTHREAD_SAMPLE,
            ZThread::Rewarm => ZTHREAD_REWARM,
        }
    }
}

/// The holds a store opens with (`Options::zpages_hold_build`,
/// `Options::zpages_hold_rename`).
pub(super) fn zhold_of(opts: &Options) -> u8 {
    (if opts.zpages_hold_build() {
        ZHOLD_START
    } else {
        0
    }) | (if opts.zpages_hold_rename() {
        ZHOLD_RENAME
    } else {
        0
    })
}

/// What the tests' crash (`Db::crash`) leaves a store's threads to read:
/// whether the store is dead, and the count of its threads that write its
/// files or read them through a mapping -- the segment work's own, a
/// seal's, a merge's, a form file's builder and its warm, the sampler, the
/// rewarm, the upkeep thread, the builder ahead, the keeper and the trim
/// thread -- each counted by whoever spawns it, before it exists, to its
/// end. A crash marks the
/// store dead and returns once the count is nothing, so that nothing of
/// the store moves in the directory under whoever opens it next, and
/// nothing of it reads a file a test then cuts back, as nothing of a dead
/// process does either.
///
/// The seam said so of the log's helper alone and left the rest running
/// "until the process ends". The segment work's thread ran on as it had,
/// landing, retiring and starting builds, and where every store builds a
/// form file (`SUPDB_TEST_STRIDE`) a builder of the dead store wrote
/// `<name>.zpg.tmp` while the reopened store's builder, for the same
/// partition under the same name, opened it to truncate: whichever was
/// reading its own pages back through a mapping took a bus error, one run
/// of the run log's tests in sixty to a hundred beside three busy loops,
/// and once on a hosted runner.
#[derive(Debug)]
pub(crate) struct Life {
    pub(super) dead: std::sync::atomic::AtomicBool,
    pub(super) jobs: std::sync::atomic::AtomicUsize,
}

/// One counted thread of a store (`Life::job`), uncounted at its drop, and
/// what the thread does run under it (`LifeJob::run`).
pub(crate) struct LifeJob(pub(super) std::sync::Arc<Life>);

impl Drop for LifeJob {
    fn drop(&mut self) {
        self.0.jobs.fetch_sub(1, AtomicOrdering::SeqCst);
    }
}

impl LifeJob {
    /// The count on the thread it is of, said at the thread's start and
    /// held to its end: the door asks every thread of a store's that
    /// touches a file for this (`vault::counted`), so a count dropped
    /// early, or never taken, is an assertion in whatever test runs the
    /// thread.
    fn on_thread(self) -> (LifeJob, vault::Counted) {
        (self, vault::counted("a thread `Db::crash` waits for"))
    }

    /// `body` on this thread under the count, given up only once `body` is
    /// gone with everything it captured, returned or unwound: what a
    /// thread holds of a store may be the last of it, and is then the
    /// store's teardown, which reads its files. A count kept as a local of
    /// the thread's own closure goes first, since a closure's captures
    /// outlive its locals.
    pub(super) fn run<R>(self, body: impl FnOnce() -> R) -> R {
        let _live = self.on_thread();
        spent(body)
    }
}

/// A thread of the store's to be made, under its name: `supdb-` and what it
/// does, by which the door (`vault::counted`) and a test run that watches
/// for panics (`src/db/tests/panics.rs`) know it for a store's.
pub(super) fn thread_named(name: &'static str) -> StoreThread {
    debug_assert!(name.starts_with("supdb-"), "a store's thread named {name}");
    StoreThread {
        name,
        stack: crate::bytes::THREAD_STACK,
    }
}

/// `thread_named`'s. A refusal names the thread.
pub(super) struct StoreThread {
    name: &'static str,
    stack: usize,
}

impl StoreThread {
    /// A test's: a stack no address space holds, so that the kernel refuses
    /// the start.
    #[cfg(test)]
    pub(super) fn stack_size(mut self, bytes: usize) -> StoreThread {
        self.stack = bytes;
        self
    }

    /// The thread, running `body` (`bytes::start_thread`).
    pub(super) fn spawn<T: Send + 'static>(
        self,
        body: impl FnOnce() -> T + Send + 'static,
    ) -> std::io::Result<crate::bytes::ThreadHandle<T>> {
        crate::bytes::start_thread(self.name, self.stack, body)
            .map_err(|e| not_started(self.name, &e))
    }

    /// The thread in a scope, which is the standard library's to make.
    pub(super) fn spawn_scoped<'s, T: Send + 's>(
        self,
        s: &'s std::thread::Scope<'s, '_>,
        body: impl FnOnce() -> T + Send + 's,
    ) -> std::io::Result<std::thread::ScopedJoinHandle<'s, T>> {
        let b = std::thread::Builder::new().name(self.name.into());
        let b = b.stack_size(self.stack);
        crate::bytes::room_for_a_thread()
            .and_then(|room| b.spawn_scoped(s, room.then(body)))
            .map_err(|e| not_started(self.name, &e))
    }
}

/// The refusal of a thread's start, by the thread's name and, where the
/// system's code says one was met and not which, the limits there are.
#[cold]
#[inline(never)]
fn not_started(name: &str, e: &std::io::Error) -> std::io::Error {
    let limits = match e.kind() {
        std::io::ErrorKind::WouldBlock => {
            "; the limits are the user's (`ulimit -u`), the container's (`pids.max`), the memory \
             for its stack and the process's mappings (`vm.max_map_count`)"
        }
        _ => "",
    };
    vault::reworded(
        e,
        format!("the system starts no thread {name}: {e}{limits}"),
    )
}

impl Life {
    pub(super) fn new() -> std::sync::Arc<Life> {
        std::sync::Arc::new(Life {
            dead: std::sync::atomic::AtomicBool::new(false),
            jobs: std::sync::atomic::AtomicUsize::new(0),
        })
    }

    /// One more thread of the store's that touches its files, counted
    /// here, on the thread that spawns it: counted on the thread itself, a
    /// crash could read nothing between the spawn and the count. Whoever
    /// spawns one is counted itself or is the writer, the thread a crash
    /// is called on, so the count a crash reads as nothing stays nothing.
    pub(super) fn job(self: &std::sync::Arc<Life>) -> LifeJob {
        self.jobs.fetch_add(1, AtomicOrdering::SeqCst);
        LifeJob(self.clone())
    }

    /// A counted thread of the store's, made by `builder`: `body` run
    /// under the count (`LifeJob::run`). Every thread that holds the
    /// store's state or touches its files is made here
    /// (`tests/source.rs`).
    pub(super) fn thread<R: Send + 'static>(
        self: &std::sync::Arc<Life>,
        builder: StoreThread,
        body: impl FnOnce() -> R + Send + 'static,
    ) -> std::io::Result<crate::bytes::ThreadHandle<R>> {
        let live = self.job();
        builder.spawn(move || live.run(body))
    }

    /// Whether the store was crashed. A counted thread that reads it so
    /// starts nothing more and ends where it can.
    pub(crate) fn dead(&self) -> bool {
        self.dead.load(AtomicOrdering::SeqCst)
    }

    /// A counted thread's, each turn of its wait under a test's hold:
    /// where the store is dead the hold stands for good, as it did while
    /// the forgotten store was all that could lift it, so the thread
    /// leaves the count and parks for the process's life, and the work the
    /// hold kept it from is never done. Only a counted thread calls this.
    pub(crate) fn held(&self) {
        self.held_while(|| true);
    }

    /// `held` for a wait on a hold `holds` reads: the hold is read again
    /// once the store is found dead, and a hold lifted before the crash is
    /// honoured -- the thread goes on, and the crash waits for it as for
    /// any thread at work. Read once before the store's death, a hold the
    /// test lifted in the moment before its crash parked the thread for
    /// good with its work undone: a merge let go as the crash was called
    /// wrote no outputs, once beside a gate under the stride switch. Only
    /// tests set the holds, through `#[doc(hidden)]` seams, and a store's
    /// drop clears them.
    pub(crate) fn held_while(&self, holds: impl Fn() -> bool) {
        if !self.dead() || !holds() {
            return;
        }
        self.jobs.fetch_sub(1, AtomicOrdering::SeqCst);
        loop {
            std::thread::park();
        }
    }

    /// `Db::crash`'s: the store marked dead, its threads that park
    /// between turns woken to find it so, and every counted thread waited
    /// out. One that never ends is stuck, or waits on something only the
    /// store's writer would have given it, and is named rather than
    /// waited for without end.
    pub(super) fn end(&self, wake: impl FnOnce()) {
        self.dead.store(true, AtomicOrdering::SeqCst);
        wake();
        let began = std::time::Instant::now();
        loop {
            let n = self.jobs.load(AtomicOrdering::SeqCst);
            if n == 0 {
                return;
            }
            assert!(
                began.elapsed() < LIFE_END_WALL,
                "a crashed store's threads did not end: {n} still counted, \
                 parked under a hold the crash does not know or stuck"
            );
            std::thread::park_timeout(MAINT_LAND_POLL);
        }
    }
}

/// How long a crash waits for the store's counted threads before it says
/// they did not end: a build at the idle CPU class beside a loaded host
/// has taken tens of seconds of wall for milliseconds of work.
pub(super) const LIFE_END_WALL: std::time::Duration = std::time::Duration::from_secs(300);

/// A held thread's stay after a crash has ended its hold, where a test
/// asked for one (`Reader::hold_zpage_thread`).
pub(super) fn zthread_leave(shared: &Shared) {
    let us = shared.zthread_leave.load(AtomicOrdering::Acquire);
    if us > 0 {
        std::thread::sleep(std::time::Duration::from_micros(us));
    }
}

/// The builder thread's wait under a test's hold bit, if it is set. In a
/// store that was crashed the hold stands for good (`Life`): answered
/// `true`, and the builder ends without the work it was held from, a
/// build's every step past a hold being one it can leave undone.
pub(super) fn zbuild_hold_wait(
    hold: &std::sync::atomic::AtomicU8,
    bit: u8,
    life: Option<&Life>,
) -> bool {
    zbuild_hold_wait_unless(hold, bit, life, None)
}

/// `zbuild_hold_wait`, which a build cancelled under the hold leaves: it
/// ends at its first look at the flag, and one parked beyond its cancel
/// kept a test from holding the build after it.
pub(super) fn zbuild_hold_wait_unless(
    hold: &std::sync::atomic::AtomicU8,
    bit: u8,
    life: Option<&Life>,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> bool {
    if hold.load(AtomicOrdering::Acquire) & bit == 0 {
        return false;
    }
    hold.fetch_or(bit << ZHOLD_WAITING, AtomicOrdering::AcqRel);
    let mut died = false;
    while hold.load(AtomicOrdering::Acquire) & bit != 0
        && !cancel.is_some_and(|c| c.load(AtomicOrdering::Acquire))
    {
        if life.is_some_and(Life::dead) {
            died = true;
            break;
        }
        std::thread::park_timeout(MAINT_LAND_POLL);
    }
    hold.fetch_and(!(bit << ZHOLD_WAITING), AtomicOrdering::AcqRel);
    died
}

/// A seal thread's wait under a test's hold bit, if it is set; under one
/// in a store that was crashed it stays (`Life::held`).
pub(super) fn seal_hold_wait(shared: &Shared, bit: u16) {
    #[cfg(feature = "testing")]
    let mut at = None;
    while shared.seal_hold.load(AtomicOrdering::Acquire) & bit != 0 {
        #[cfg(feature = "testing")]
        if bit & (SEAL_HOLD_LANDING | SEAL_HOLD_SYNC | SEAL_HOLD_ORDS) != 0 {
            at.get_or_insert_with(|| AtLandingHold::new(shared));
            if bit == SEAL_HOLD_LANDING && landing_hold_expired(shared) {
                break;
            }
        }
        shared
            .life
            .held_while(|| shared.seal_hold.load(AtomicOrdering::Acquire) & bit != 0);
        std::thread::park_timeout(MAINT_LAND_POLL);
    }
}

/// A test's: a thread counted as waiting at a hold of `SEAL_HOLD_LANDING`,
/// `SEAL_HOLD_SYNC` or `SEAL_HOLD_ORDS` for as long as it is
/// (`Reader::seals_at_landing_hold`).
#[cfg(feature = "testing")]
pub(super) struct AtLandingHold<'a>(pub(super) &'a Shared);

#[cfg(feature = "testing")]
impl<'a> AtLandingHold<'a> {
    pub(super) fn new(shared: &'a Shared) -> Self {
        shared.seals_at_landing.fetch_add(1, AtomicOrdering::AcqRel);
        AtLandingHold(shared)
    }
}

#[cfg(feature = "testing")]
impl Drop for AtLandingHold<'_> {
    fn drop(&mut self) {
        self.0.seals_at_landing.fetch_sub(1, AtomicOrdering::AcqRel);
    }
}

/// A test's: whether the bound of a hold of `SEAL_HOLD_LANDING`
/// (`Db::hold_seal_landing_until`) has passed, the hold let go and its
/// expiry recorded where it has.
#[cfg(feature = "testing")]
pub(super) fn landing_hold_expired(shared: &Shared) -> bool {
    let mut b = shared
        .seal_landing_bound
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match b.0 {
        Some(d) if std::time::Instant::now() >= d => {
            *b = (None, true);
            shared
                .seal_hold
                .fetch_and(!SEAL_HOLD_LANDING, AtomicOrdering::AcqRel);
            true
        }
        _ => false,
    }
}

/// A seal's segments in place: every one written whole under its name and
/// none of them synced yet. The segment work opens them and syncs the
/// directory beside the syncs the job goes on to
/// (`Maint::open_front`), and shows them to no reader; a flush whose
/// writes were durable before it is answered here
/// (`Maint::drain_early`). Then the hold a test may have set
/// (`Db::hold_seal_sync`).
pub(super) fn seal_placed(
    shared: &Shared,
    phase: &SealReadable,
    names: &[String],
    facts: Vec<Option<(BlockedBloom, Tombs)>>,
) {
    debug_assert_eq!(facts.len(), names.len(), "a fact a name");
    let _ = phase.facts.set(facts);
    let _ = phase.names.set(names.to_vec());
    phase.wake(shared);
    seal_hold_wait(shared, SEAL_HOLD_SYNC);
}

/// Phase R of a seal's job: every sync of its segments has returned `Ok`,
/// and the segment work may give them to readers. Never before: the
/// kernel drops the pages of a write it could not make, and a read of a
/// segment published over them has what the device holds. Then the hold a
/// test may have set (`Db::hold_seal_durable`) waited out, so the job's
/// end, which the durable landing -- phase D -- waits for, comes only
/// after it lifts.
pub(super) fn seal_readable(shared: &Shared, phase: &SealReadable) {
    debug_assert!(phase.names.get().is_some(), "synced before it was in place");
    phase.synced.store(true, AtomicOrdering::Release);
    phase.wake(shared);
    seal_hold_wait(shared, SEAL_HOLD_DURABLE);
}

/// What the writer hands the segment work.
pub(super) enum MaintJob {
    /// A seal, to land in its two phases.
    Seal(SealJob),
    /// Something the writer waits for, answered down the sender.
    Ask(MaintAsk, std::sync::mpsc::Sender<Result<()>>),
    /// A plan of the merges, for a writer that waits for the pieces with one
    /// due and none in flight (`Db::plan_asked`), answered in the room.
    Plan,
    /// A test's (`Db::pause_segment_work`): the thread says it is here and
    /// waits, holding nothing, until the second channel's sender drops.
    #[cfg(feature = "testing")]
    Pause(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>),
    /// A test's (`Db::panic_segment_work`): the thread panics where it
    /// takes the job, as a bug on it would.
    #[cfg(feature = "testing")]
    Panic,
}

impl MaintJob {
    /// The job, or nothing where it was a test's pause, which this answers
    /// here: the thread says it is here and waits until the test lets it go.
    #[cfg(feature = "testing")]
    pub(super) fn unless_paused(self) -> Option<MaintJob> {
        match self {
            MaintJob::Pause(here, until) => {
                let _ = here.send(());
                let _ = until.recv();
                None
            }
            job => Some(job),
        }
    }

    /// The job: no build but the tests' has a pause.
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(super) fn unless_paused(self) -> Option<MaintJob> {
        Some(self)
    }
}

/// A seal in flight, as the segment work holds it: its thread; the names
/// it signals when its segments are readable, and whether the segment
/// work has landed those -- the seal is then between its phases, its
/// segments published and named by no manifest until the thread returns;
/// the table it writes out -- the frozen one, or the live one a `sync`
/// handed without a freeze (`Db::hand_tail`) -- which the readable
/// landing retires from the front of the frozen list or from the live
/// slot, whichever holds it, and lets go of; and the WAL and the temp
/// name the durable landing retires. `draining` books the wait as a flush's.
pub(super) struct SealJob {
    pub(super) handle: SealHandle,
    pub(super) readable: std::sync::Arc<SealReadable>,
    /// The segments opened once they were in place (`Maint::open_front`),
    /// their names behind the directory's sync, and given to no reader
    /// before `landed`. Dropped where a sync of theirs fails before that.
    pub(super) opened: Option<Vec<std::sync::Arc<Seg>>>,
    /// The opened segments lent from copies in memory (`Seg::open_copied`),
    /// for their files to be put back once every sync has answered `Ok`
    /// (`Maint::land_front_whole`). Where one fails they are let go as they
    /// are, and a reader keeps the copy for as long as it keeps the segment.
    pub(super) copied: Vec<std::sync::Arc<Seg>>,
    pub(super) landed: bool,
    pub(super) table: Option<std::sync::Arc<MemTable>>,
    pub(super) wal: Vec<PathBuf>,
    pub(super) tmp: Option<PathBuf>,
    pub(super) draining: bool,
    /// A direct run's close whose records the writer syncs on its own
    /// thread after the hand-over (off the inline upkeep): the job's fsync of the same description reports nothing
    /// of a failure the writer's sync met, so the segment work lands it
    /// readable as it comes and durable only from the writer's own ask
    /// (`join_seal`, or `drain_early`, which leaves it to the loop), which
    /// follows the presync, whose failure stops the queue first.
    pub(super) awaits_writer: bool,
    /// A drain answered once this seal's segments were in place
    /// (`Options::drain_answers_readable`), its landings left to
    /// the loop: landed whole at the stop where the loop has not come to
    /// it (`Maint::stop`), as a strict drain's is before its answer.
    pub(super) early: bool,
    /// A drain's seal whose segments the writer puts in place before the
    /// drain's request is sent (`Options::close_readable_inline`), or whose
    /// records' sync the writer makes before it (`awaits_writer`), with
    /// the request to ask its answer there: the loop leaves the seal's
    /// phases to the request (`Maint::drain_early`), where opened by the
    /// loop first they cost the drain the directory's fsync, 0.3 ms of a
    /// 1.1 ms drain at ten thousand keys, one drain in three. A request
    /// that never comes leaves them to the seal's whole landing at its
    /// thread's return, as a strict drain's is.
    pub(super) early_hint: bool,
    /// The seal of a drain that is to be answered ahead of the segments'
    /// syncs (`Db::answers_unsynced`), a table's and never a run's, said at
    /// the hand-over: the drain asks for its answer only once it has synced
    /// what it owes the log, and on a device slow to that the loop has opened
    /// the segments before.
    pub(super) early_due: bool,
    /// The log held frames not yet synced when the seal was handed over:
    /// a drain of such a seal is answered only behind a durable slot,
    /// since nothing else covers them.
    pub(super) wal_unsynced: bool,
}

/// What the writer waits for.
pub(super) enum MaintAsk {
    /// A flush's: the seal landed, then the store left partitioned or its
    /// partitioning scheduled (`Maint::drain`). `early` where the flush
    /// may be answered once its seal's segments are in place
    /// (`Options::drain_answers_readable`, `Maint::drain_early`).
    Drain { early: bool },
    /// Every seal in flight landed (`Db::close_cut_run`).
    Seals,
    /// A settle's: the seal and every merge in flight landed.
    Settle,
    /// A settle of the second form's (`Db::zpages_settle`): every live
    /// partition given its form file or its reason, the landings meanwhile
    /// collected.
    ZSettle,
    /// A checkpoint's (`Db::checkpoint`): the live segments linked into a
    /// directory that is then this path.
    Checkpoint(PathBuf),
}

/// How long the segment work's thread sleeps between turns, and how long
/// the writer sleeps between looks while it waits for a landing. Both are
/// woken early -- the thread by a job, a seal's or a merge's end, the
/// writer by whatever changes what it waits on (`Wakers`) -- and the
/// timeouts are the floor under a missed wake. A store at rest sleeps with
/// no timeout (`Maint::second_look`).
pub(super) const MAINT_POLL: std::time::Duration = std::time::Duration::from_millis(10);

/// The sync of a seal's names in the directory on a thread of its own
/// (`Maint::names_begin`), and what it answered once it is joined. Joined
/// where it is dropped, so that no path leaves it behind.
pub(super) struct NamesSync {
    pub(super) thread: Option<crate::bytes::ThreadHandle<Result<()>>>,
    pub(super) answer: Result<()>,
    /// The spare run file made ahead of it (`Maint::run_spare_make`).
    pub(super) spare: Option<u64>,
}

impl NamesSync {
    /// Joined, and its answer, the same to each that asks: the kernel
    /// reported a failure to this sync alone, so who syncs the directory
    /// after it through the same description would hear nothing of it.
    pub(super) fn wait(&mut self) -> Result<()> {
        if let Some(t) = self.thread.take() {
            self.answer = thread_joined("joins the sync of a seal's names", t)
                .unwrap_or_else(|_| Err(err("the sync of a seal's names panicked")));
        }
        self.answer
            .as_ref()
            .map_err(|e| vault::reworded(e, e.to_string()))
            .copied()
    }
}

impl Drop for NamesSync {
    fn drop(&mut self) {
        let _ = self.wait();
    }
}

/// The segment work's sleep with no deadline (`Maint::fall_asleep`), as a
/// timeout: one call for both of its sleeps.
pub(super) const IDLE_FOREVER: std::time::Duration = std::time::Duration::from_secs(1 << 40);

/// How often the segment work looks at itself (`Maint::second_look`): at
/// whether the store is short of memory (`Maint::short_look`), and at
/// whether it is at rest, which two looks in a row must find before it
/// sleeps, so that a store under reads wakes it about once a period,
/// through the read that finds it asleep, and not once a read.
pub(super) const SHORT_LOOK_PERIOD: std::time::Duration = std::time::Duration::from_secs(1);

#[cfg(test)]
thread_local! {
    /// A test's: how long the seconds of the segment work's clock are --
    /// its looks', an open's before its first plan, the first wait of an
    /// unlink that failed -- in every store this thread opens from here on.
    pub(super) static SECOND: std::cell::Cell<Option<std::time::Duration>> =
        const { std::cell::Cell::new(None) };
}

/// The longest the segment work sleeps while the controller watches the
/// store (`Maint::fall_asleep`): how late a store at rest may take the
/// first reading that finds it no longer short, the readings that confirm
/// it coming the shortest rest apart (`ZSelect::calming`).
pub(super) const WATCH_REST_MAX: std::time::Duration = std::time::Duration::from_secs(64);

/// Such a sleep after one of `last` that no read ended: twice as long, so
/// that what the selector waits a time for comes late by no more than
/// about the time it waited.
pub(super) fn watch_rest_after(last: std::time::Duration) -> std::time::Duration {
    (last * 2).clamp(SHORT_LOOK_PERIOD, WATCH_REST_MAX)
}

/// Who `Shared::slot_watching` tells of a slot's fdatasync
/// (`Maint::slot_synced`): a test (`Db::watch_slot_writes`), and a store
/// kept in one file.
pub(super) const SLOT_TOLD_TEST: u8 = 1;
pub(super) const SLOT_TOLD_ONE: u8 = 2;

/// How long a file that rode waits for a sync of the store's data file
/// before the segment work makes one for it (`Maint::one_look`).
pub(super) const ONE_RIDE_WAIT: std::time::Duration = std::time::Duration::from_secs(1);
/// The poll of what no wake ends: the tests' holds, a crash's wait for the
/// store's threads, and the segment work's loop in the moment between a
/// seal's or a merge's thread saying its end and its exit
/// (`Maint::poll_floor`).
pub(super) const MAINT_LAND_POLL: std::time::Duration = std::time::Duration::from_micros(100);

/// The threads waiting for one condition another thread changes: a seal's
/// phase, room in the frozen list, a merge's end, a slot for a build at a
/// merge's finish. Whoever changes the condition wakes them
/// (`Wakers::wake`), so that a wait's turns follow the events it waits
/// for, and its timeout, `MAINT_POLL`, is the floor under a missed wake
/// and nothing more. Without it a wait polled on a tenth of a millisecond
/// (`MAINT_LAND_POLL`) for as long as the thread it waited for took: the
/// segment work's join of a seal turned 368 times over one seal of the
/// loads, where its count was a few.
///
/// A waiter takes a slot of its own for the length of its wait
/// (`Wakers::enter`), and at each turn names its thread in the slot and
/// then reads its condition (`Waiting::arm`); whoever changes the
/// condition writes it and then reads the slots, and takes and unparks
/// each thread named there. Each side writes and then reads what the
/// other wrote, the store-buffering shape: under release and acquire
/// alone each can miss the other's write, the waiter reading the
/// condition unchanged and the changer reading no waiter, and the wait
/// sleeps to its floor. A sequentially consistent fence on each side,
/// between its write and its read, orders the two fences one before the
/// other, and the second reads what the first wrote
/// (`a_wake_reaches_a_waiter_whose_condition_it_changed`). The name is
/// a plain store, not an exchange, so that the fence is all that orders
/// it before the read, on x86 as in the model, and the test can tell a
/// missing fence.
///
/// No lock: the writer waits here and the segment work, its upkeep lent
/// to a niced thread, wakes it, and a lock the writer took is one that
/// thread could be preempted holding. A slot holds a counted handle of
/// its thread (`WAKE_ME`), put there by the waiter alone and taken out by
/// whichever comes first, a wake or the waiter's leave, so each count is
/// dropped once. A waiter that finds no slot free polls on the floor.
pub(super) struct Wakers<const N: usize> {
    pub(super) slots: [WakeSlot; N],
    /// Waiters' turns parked, and threads a wake unparked: what says a
    /// wait followed its events (`Db::wake_counts`).
    pub(super) parks: AtomicU64,
    pub(super) woken: AtomicU64,
    /// The floor its waits park on, nanoseconds: `MAINT_POLL`, or past a
    /// test's deadline where a test asks whether the wake fires
    /// (`Reader::set_wait_floor`). With the floor there, a parked wait's
    /// one way out is its wake, and a timeout that lands between the
    /// change and the wake's read of the slot cannot end it unwoken.
    pub(super) floor_ns: AtomicU64,
}

pub(super) struct WakeSlot {
    pub(super) held: std::sync::atomic::AtomicBool,
    pub(super) thread: AtomicPtr<std::thread::Thread>,
}

std::thread_local! {
    /// This thread's handle, counted, for a slot of `Wakers` to name.
    static WAKE_ME: std::sync::Arc<std::thread::Thread> =
        std::sync::Arc::new(std::thread::current());
}

impl<const N: usize> Wakers<N> {
    pub(super) fn new() -> Wakers<N> {
        Wakers {
            slots: std::array::from_fn(|_| WakeSlot {
                held: std::sync::atomic::AtomicBool::new(false),
                thread: AtomicPtr::new(std::ptr::null_mut()),
            }),
            parks: AtomicU64::new(0),
            woken: AtomicU64::new(0),
            floor_ns: AtomicU64::new(MAINT_POLL.as_nanos() as u64),
        }
    }

    /// A wait on the condition begun: a slot taken for this thread, or
    /// none where every slot is held, and the wait polls on its floor.
    pub(super) fn enter(&self) -> Waiting<'_, N> {
        let slot = self.slots.iter().find(|s| {
            !s.held.load(AtomicOrdering::Relaxed)
                && s.held
                    .compare_exchange(
                        false,
                        true,
                        AtomicOrdering::Acquire,
                        AtomicOrdering::Relaxed,
                    )
                    .is_ok()
        });
        Waiting { of: self, slot }
    }

    /// Every waiter woken, by whoever has just changed the condition they
    /// wait on: the fence, then each slot read and the thread it names
    /// taken and unparked. Where nobody waits, the fence and a load a slot,
    /// inline at the change; the take out of line.
    #[inline]
    pub(super) fn wake(&self) {
        self.wake_in::<true>()
    }

    /// `wake`, with its fence where `FENCED`, and without it in the bare
    /// copy its litmus runs to show what the fence is for.
    #[inline(always)]
    pub(super) fn wake_in<const FENCED: bool>(&self) {
        if FENCED {
            std::sync::atomic::fence(AtomicOrdering::SeqCst);
        }
        for s in &self.slots {
            if !s.thread.load(AtomicOrdering::Relaxed).is_null() {
                self.take(s);
            }
        }
    }

    /// The thread `s` names taken and unparked, where a waiter's leave
    /// has not taken it first.
    #[cold]
    #[inline(never)]
    pub(super) fn take(&self, s: &WakeSlot) {
        let p = s.thread.swap(std::ptr::null_mut(), AtomicOrdering::Acquire);
        if !p.is_null() {
            // SAFETY: put by `Waiting::arm` from `Arc::into_raw`, and the
            // swap made its count this call's.
            let t = unsafe { std::sync::Arc::from_raw(p) };
            // Counted before the unpark, so that a waiter that reads the
            // counts once it is awake reads the wake that woke it.
            self.woken.fetch_add(1, AtomicOrdering::Relaxed);
            t.unpark();
        }
    }

    /// The floor its waits park on (`floor_ns`).
    #[inline(always)]
    pub(super) fn floor(&self) -> std::time::Duration {
        std::time::Duration::from_nanos(self.floor_ns.load(AtomicOrdering::Relaxed))
    }

    #[cfg(feature = "testing")]
    pub(super) fn set_floor(&self, floor: std::time::Duration) {
        self.floor_ns
            .store(floor.as_nanos() as u64, AtomicOrdering::Relaxed);
    }

    /// `(parks, woken)` so far.
    #[cfg(feature = "testing")]
    pub(super) fn counts(&self) -> (u64, u64) {
        (
            self.parks.load(AtomicOrdering::Relaxed),
            self.woken.load(AtomicOrdering::Relaxed),
        )
    }
}

/// A sleep of `d` of the store's own, to a wake where one comes: `what`
/// waits, holding nothing of a cipher's cache (`pager::holds_nothing`).
#[inline(always)]
pub(super) fn parked(what: &'static str, d: std::time::Duration) {
    pager::holds_nothing(what);
    std::thread::park_timeout(d);
}

/// `parked`, of a sleep nothing ends early.
#[inline(always)]
pub(super) fn slept(what: &'static str, d: std::time::Duration) {
    pager::holds_nothing(what);
    std::thread::sleep(d);
}

/// The join of a thread of the store's, the wait held to what `parked`
/// holds its own to.
#[inline(always)]
pub(super) fn thread_joined<T>(
    what: &'static str,
    h: crate::bytes::ThreadHandle<T>,
) -> std::thread::Result<T> {
    pager::holds_nothing(what);
    h.join()
}

/// One thread's wait on a `Wakers`' condition, from `enter` to its drop.
pub(super) struct Waiting<'a, const N: usize> {
    pub(super) of: &'a Wakers<N>,
    pub(super) slot: Option<&'a WakeSlot>,
}

impl<const N: usize> Waiting<'_, N> {
    /// Before each read of the condition: this thread named in its slot,
    /// where a wake has not left it named, then the fence.
    #[inline(always)]
    pub(super) fn arm(&self) {
        self.arm_in::<true>()
    }

    /// `arm`, with its fence where `FENCED`, and without it in the bare
    /// copy its litmus runs to show what the fence is for.
    #[inline(always)]
    pub(super) fn arm_in<const FENCED: bool>(&self) {
        if let Some(s) = self.slot {
            if s.thread.load(AtomicOrdering::Relaxed).is_null() {
                if let Ok(p) = WAKE_ME.try_with(|me| std::sync::Arc::into_raw(me.clone())) {
                    s.thread.store(p.cast_mut(), AtomicOrdering::Release);
                }
            }
        }
        if FENCED {
            std::sync::atomic::fence(AtomicOrdering::SeqCst);
        }
    }

    /// A turn's sleep, to a wake or the floor.
    #[inline(always)]
    pub(super) fn park(&self) {
        self.park_for(self.of.floor());
    }

    /// `park`, to a wake or `floor`.
    #[inline(always)]
    pub(super) fn park_for(&self, floor: std::time::Duration) {
        self.count_park();
        parked("waits to be woken", floor);
    }

    /// The floor this wait parks on (`Wakers::floor`).
    #[inline(always)]
    pub(super) fn floor(&self) -> std::time::Duration {
        self.of.floor()
    }

    /// A turn's sleep counted as this wait's, for a wait that sleeps on
    /// its own: under `Reader::unlent`, its park in the closure the poll
    /// it replaced had there, so that the two compile alike.
    #[inline(always)]
    pub(super) fn count_park(&self) {
        self.of.parks.fetch_add(1, AtomicOrdering::Relaxed);
    }
}

impl<const N: usize> Drop for Waiting<'_, N> {
    fn drop(&mut self) {
        if let Some(s) = self.slot {
            let p = s.thread.swap(std::ptr::null_mut(), AtomicOrdering::Acquire);
            if !p.is_null() {
                // SAFETY: as in `Wakers::wake`.
                drop(unsafe { std::sync::Arc::from_raw(p) });
            }
            s.held.store(false, AtomicOrdering::Release);
        }
    }
}

/// The heat the hot-raw policy reads (`Options::zpages_hot_raw`): the
/// decode time a second below which a partition is not hot, two
/// milliseconds, a fifth of a percent of a core; the time its decay takes a
/// partition's heat down by e; how much hotter a partition has to be than
/// the coldest raw one to take its room; and the decode's price a raw
/// partition's reads are read at before any form file has counted one.
pub(super) const RECODE_FLOOR_NS: f64 = 2.0e6;
pub(super) const RECODE_TAU: std::time::Duration = std::time::Duration::from_secs(10);
pub(super) const RECODE_SWAP: f64 = 2.0;
pub(super) const RECODE_DECODE_NS: f64 = 1000.0;
/// The conversion between the block and the stride forms
/// (`Options::zpages_stride_convert`): its period; what a build costs a
/// byte of the form it writes before any build has been timed, seconds --
/// the device's 150 MB/s here read once and written once; the wall between
/// two looks over the wall a look's pricing took, at least; and the decodes
/// a look
/// has to have seen timed in its period to take the period's mean as what
/// a decode costs.
pub(super) const CONVERT_PERIOD: std::time::Duration = std::time::Duration::from_millis(250);
pub(super) const CONVERT_BUILD_S_PER_BYTE: f64 = 13e-9;
pub(super) const CONVERT_DUTY: u32 = 100;
pub(super) const CONVERT_DECODES: u64 = 256;
/// The hot-raw policy (`Options::zpages_hot_raw`): its period, the census
/// interval, since a release is a take and an ask for the raw pages with no
/// build, and a divided mix at the suite's bounded rung is half a second;
/// the share of the budget the form files and the raw partitions may fill
/// together for a release, under `zselect::FORM_FILL`, the line the way
/// back is taken at, so that the budget's fall through a write mix -- a
/// tenth, as the process's memory grows -- does not take back at one look
/// what the look before released; how long the decay takes a partition's
/// heat down by e, a second, so that a shift in the workload shows within
/// a mix of the suite's divided shape and a partition read a second ago
/// does not hold its room against one read now; how far a partition's
/// reads a key in the look's window have to stand over the median
/// partition's to be hot at all, so that a uniform pass, under which every
/// partition reads at the median, releases nothing -- a release is for
/// skew -- while the Zipfian's second to fourth partitions, at 1.2x their
/// share of the keys and two to four times the median, are; and the
/// sampled events a candidate's window has to hold, since the shares of a
/// thin window are noise: the first window after the install, under the
/// read pass, had a partition at 1.3x its share of twenty-four, and at
/// thirty-two samples the most-read of twenty-eight uniform partitions
/// crossed half again over the median once a sitting (sixty-nine samples
/// against a median of forty); at a hundred and twenty-eight the Poisson
/// spread is a tenth and the line is five of them away, while the
/// Zipfian's third partition reads a hundred and fifty a window.
pub(super) const HOT_RAW_PERIOD: std::time::Duration = zselect::CENSUS_INTERVAL;
pub(super) const HOT_RAW_FILL: f64 = 0.75;
/// With `Options::zpages_hot_raw_slack`, the share of the budget a release
/// leaves of the group's unused memory for the process's growth through a
/// write mix -- a tenth, what the budget fell by through the suite's write
/// mixes at ten million keys under 1.25 GiB -- so that the anonymous memory
/// the mixes add finds room and not the limit, where every page the writer
/// takes is a reclaim.
#[cfg(feature = "testing")]
#[doc(hidden)]
pub const HOT_RAW_GROWTH: f64 = 0.10;
/// The pages an attach of a form file of `n` pages checks at its attach,
/// ascending (`zfile::sample_pages`, the one choice both bodies make): what
/// a test that forges or flips a page outside the sample names, so that it
/// restates no arithmetic of the engine's.
#[cfg(feature = "testing")]
#[doc(hidden)]
pub fn zpage_samples(n: usize) -> Vec<usize> {
    zfile::sample_pages(n)
}
#[cfg(test)]
mod hot_growth_tests {
    #[test]
    fn the_shipped_growth_share_is_the_constant() {
        let o = super::Options::default();
        assert_eq!(
            f64::from(o.zpages_hot_growth_pct) / 100.0,
            super::HOT_RAW_GROWTH
        );
    }
}
pub(super) const HOT_RAW_TAU: std::time::Duration = std::time::Duration::from_secs(1);
pub(super) const HOT_RAW_SKEW: f64 = 1.5;
#[cfg(feature = "testing")]
#[doc(hidden)]
pub const HOT_RAW_MIN_SAMPLES: u64 = 128;
#[cfg(not(feature = "testing"))]
pub(super) const HOT_RAW_MIN_SAMPLES: u64 = 128;
/// With `Options::zpages_hot_raw_slack`, the looks whose sampled events a
/// partition's skew is read over: eight, about a second, the heat's own
/// decay, so that a partition the point-read mixes read forty samples a
/// look is rated on three hundred and the floor keeps its meaning against
/// a thin look.
#[cfg(feature = "testing")]
#[doc(hidden)]
pub const HOT_RAW_WINDOW: usize = 8;
#[cfg(not(feature = "testing"))]
pub(super) const HOT_RAW_WINDOW: usize = 8;
/// A release's two steps: the raw pages are asked of the kernel at one look
/// and the form file taken out of its cell at a later one, once this share
/// of the record region is resident, so the reads sent raw find their pages
/// and not the device; an ask whose pages have not come within this wait is
/// dropped where under half of them are there -- the device is busy, and
/// raw reads would queue behind it -- and no ask is made again for this
/// long.
pub(super) const HOT_RAW_RESIDENT: f64 = 0.9;
/// `Seg::z_hot_asked`: the raw records asked for ahead of a release, and
/// the form file asked for ahead of the way back.
pub(super) const HOT_ASKED_RAW: u8 = 1;
pub(super) const HOT_ASKED_FILE: u8 = 2;
/// A settle's wait for the form files the store asked the kernel for: how often it looks at their
/// residency, how many looks in a row with no page more end it once it has
/// no ask left to make again, and the longest it waits whatever the looks
/// find.
pub(super) const ASK_JOIN_POLL: std::time::Duration = std::time::Duration::from_millis(20);
pub(super) const ASK_JOIN_STALLS: u32 = 10;
/// The looks in a row with no page more after which the wait asks again
/// for the files still short, and how many times it does.
pub(super) const ASK_JOIN_REASK_AT: u32 = 2;
pub(super) const ASK_JOIN_REASKS: u32 = 3;
pub(super) const ASK_JOIN_CAP: std::time::Duration = std::time::Duration::from_secs(20);
/// The stretch without a scan after which the scans that come back have
/// the cold form files asked for (`Maint::z_rewarm_look`): a quarter of a
/// second. It was a second, and the ten-percent burst at ten million keys
/// under a gibibyte lasts 1.0-1.1 s, so the pass after it found the second
/// passed or not by a few milliseconds and the rewarm fired there in two
/// reps of eight; a pass's scans and a mix's scans come microseconds apart,
/// so a quarter of a second is a stretch with no reader all the same.
pub(super) const REWARM_QUIET: std::time::Duration = std::time::Duration::from_millis(250);
pub(super) const HOT_RAW_ASK_WAIT: std::time::Duration = std::time::Duration::from_secs(2);
/// How long after a served partition's drop its ordered index is dropped
/// again (`Options::zpages_drop_again`): time for the writeback the first
/// advice started to end, a few megabytes a file.
pub(super) const REDROP_AFTER: std::time::Duration = std::time::Duration::from_secs(1);
/// The second drops an ordered index is asked at the most: the first, and
/// one again, after twice the last wait, each time the kernel's count after
/// finds the index's pages dirty or under writeback (`Seg::redrop_ord_pages`),
/// which the advice skips. Under another process's writes the device's queue
/// can hold the first advice's writeback past a second. The bound is drawn
/// from the kernel's writeback clock: a dirty page is started by the
/// flusher once it is `dirty_expire_centisecs` old, at a flusher's wake
/// every `dirty_writeback_centisecs`, 30 s and 5 s by default, so the sixth
/// ask, 1 + 2 + 4 + 8 + 16 + 32 = 63 s after the first drop, comes past
/// every page's start whatever the advice did, and a page still so held
/// then waits for nothing the store can outwait. A page held for another
/// reason -- mapped, or locked by a read -- owes nothing.
pub(super) const REDROP_ASKS: u32 = 6;
pub(super) const HOT_RAW_HOLD: std::time::Duration = std::time::Duration::from_secs(10);

/// The share of a partition's records the page cache must hold for a build
/// ahead at landing to take it (`Options::zpages_land_pct`): the build
/// reads them back, and one that reads them all from the device beside the
/// readers' faults is the build after the load the builds ahead were
/// refuted as, so it reads at most half from
/// there. Nine tenths left four partitions of nineteen to the controller at
/// five million keys under 640 MiB, read under the bar while the load's
/// eviction front passed them, and the controller built them after its buy
/// from pages colder still; one of them took 47 faults then.
pub(super) const LAND_RESIDENT: f64 = 0.5;

/// The reading from the form files on disk (`Maint::z_reading_from_files`)
/// times the decodes of this many pages of each of this many files: forty
/// pages of a few microseconds each, where the fill sample filled and
/// decoded ninety-six pages of every partition.
pub(super) const READING_TIMED_FILES: usize = 4;
pub(super) const READING_TIMED_PAGES: usize = 10;

/// The fill's price a record where no build has run and no sample has
/// read one: the fill sample's own figure at ten million keys of the
/// suite's shape, 7.1 s of CPU over the keys (`zsample ... build_cpu`),
/// used until a build or a sample measures it.
pub(super) const READING_PRIOR_FILL_PER_RECORD: f64 = 7e-7;

/// Whether the partitions that stand in for their form files
/// (`Options::zpages_cover_resident`: resident, or built ahead in flight)
/// count beside a form `have` of `of` there, by footprint bytes or keys:
/// at least half. The early install bridges the last partitions of a form
/// built ahead, and a store whose records all fit has every partition
/// resident: counted with no form there, it installed with no form file
/// attached and its reads all raw, the census in COMPACT reading them as
/// the form's.
pub(super) fn stands_in(have: u64, of: u64) -> bool {
    have.saturating_mul(2) >= of
}

/// A log file waiting to retire (`Maint::retiring_wals`).
pub(super) struct RetiringWal {
    pub(super) path: PathBuf,
    /// The log file after it, which a slot needs once this one has retired:
    /// the next id for a file this life closed, and for one the open found
    /// the next it found. A power cut can keep the name of a file and lose
    /// the one before it, where no sync had covered either, and a slot that
    /// needed the lost one was refused at every open.
    pub(super) next: u64,
    /// The sequence its records end below: zero for a seal's, which the
    /// slot its landing writes covers, and for a file the open left, where
    /// the open's walk ended it.
    pub(super) end: u64,
    /// Whether the open found it, before the live file: removed at its
    /// retirement, never kept as the spare. Past where the open's walk of
    /// such a file ended, its bytes are no history this open read, and
    /// they can be a life's that a power cut took back: that life retired
    /// the file, rotated the log into it under the next id and wrote
    /// frames there, and the cut lost the renames and kept the bytes,
    /// under the file's old name. This life gives out the same ids, and a
    /// rotation into the file as the spare made those frames this log's,
    /// under that id's seed, which a cut that lost the rotation's header
    /// then read as history: commits no returned call made, or a run's
    /// numbers taken twice. The live file is cut at its walk's end and
    /// synced at the open, and a file this life rotated into holds this
    /// life's frames and the ones of the file's own id before them, which
    /// no later id's seed verifies.
    pub(super) found: bool,
}

/// What came of a promotion asked for (`Maint::promote`).
#[derive(PartialEq)]
pub(super) enum Promotion {
    Made,
    /// Not made, for a reason of these segments' own.
    Left,
    /// Not made, a link refused as the filesystem refuses every one
    /// (`vault::takes_no_link`).
    NoLinks,
}

/// A promotion linked and not yet published (`Maint::link_promoted`).
pub(super) struct Linked {
    /// The live set with each promoted segment in its place.
    pub(super) segs: Vec<std::sync::Arc<Seg>>,
    /// Each segment replaced, and the one in its place.
    pub(super) replaced: Vec<(std::sync::Arc<Seg>, std::sync::Arc<Seg>)>,
}

/// A merge, or a promotion, that failed and may be made yet: its inputs,
/// a promotion's the partition and the pieces it renames, none planned
/// again before `until`, and the span that was waited, doubled at each
/// failure that meets one of them (`Maint::merge_failed`). A flush, which
/// is asked for the merge, waits for none, nor does a settle.
pub(super) struct FailedMerge {
    pub(super) inputs: Vec<String>,
    /// A join of small partitions, or a fold of empty ones: optional work,
    /// which no settle makes again (`Maint::settle_failed`).
    pub(super) join: bool,
    pub(super) until: std::time::Instant,
    pub(super) span: std::time::Duration,
}

/// How long a store has been open before the merges it was opened with are
/// begun (`Maint::plan_at_open`). A store dropped with no `close` throws its
/// merges in flight away, so one that is opened for a moment, again and
/// again, wrote the same merges at each of its lives and landed none.
pub(super) const OPEN_PLAN_AFTER: std::time::Duration = std::time::Duration::from_secs(1);

/// A retired file whose unlink failed (`Maint::unlink_retired`): when it is
/// tried again, and the wait before that, doubled at each failure from the
/// failed merges' first wait to their most.
pub(super) struct UnlinkOwed {
    pub(super) path: PathBuf,
    pub(super) at: std::time::Instant,
    pub(super) wait: std::time::Duration,
}

/// The unlinks owed that one turn of the segment work tries again.
pub(super) const UNLINKS_A_TURN: usize = 4;

/// The unlinks owed that are kept to be tried again. The names past it are
/// counted (`Stats::unlinks_failed`) and left to the next open, which
/// removes every file no manifest names.
pub(super) const UNLINKS_OWED_MOST: usize = 1024;

/// The wait before a merge that failed is planned again, at its first
/// failure and at most.
pub(super) const MERGE_RETRY_FIRST: std::time::Duration = std::time::Duration::from_secs(1);
pub(super) const MERGE_RETRY_MOST: std::time::Duration = std::time::Duration::from_secs(64);

/// The room the store's ask for form files was held to.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum AskedInto {
    /// The budget (`Maint::z_rewarm_look`).
    Budget,
    /// The budget and its margin (`Maint::z_cross`).
    ColdRoom,
}

/// The store's segment work: a seal's landing, a merge's and a piece
/// merge's, a promotion, the manifest that names what is live, and the WAL
/// files and temp names retired once the manifest covers what they held.
/// Every change it makes to the live set is published by a
/// compare-and-swap of the state pointer against whatever is current,
/// made again over a state another thread published first -- the
/// writer's publishes change the memtables and nothing this holds -- and
/// its own handle pins what it reads, so the writer need not be the thread
/// that runs it.
pub(super) struct Maint {
    /// Its view of the store: a slot of the engine's own, pinned for each
    /// of its operations as the writer's is, and tables of its own it
    /// never fills.
    pub(super) r: Reader,
    pub(super) dir: PathBuf,
    /// Direct segments' temp names, unlinked once the manifest names the
    /// segment; until then the temp name is what recovery reads.
    pub(super) retiring_tmps: Vec<PathBuf>,
    /// Files retired for the idle tick to unlink, off the path of whoever
    /// waits for the landing that retired them.
    pub(super) spares: Vec<PathBuf>,
    /// Retired files whose unlink failed, in the order they were retired.
    pub(super) unlinks_owed: Vec<UnlinkOwed>,
    /// A merge a flush that does not partition started in the background:
    /// collected at the first commit after it finishes, where a merge the
    /// seals start waits for the next seal, since a store that has stopped
    /// sealing would otherwise never see it.
    pub(super) flush_merge: bool,
    /// The partitioning a flush that does not partition schedules
    /// (`Options::flush_schedules`), owed where the drain found a merge in
    /// flight: the drain answers without joining it, since what it
    /// promises is its seal's landing and not the merge, and the merge's
    /// landing schedules what the drain left (`Maint::join_merge`).
    pub(super) flush_owed: bool,
    /// The seal queue stopped (`Shared::wedge`): a seal this work landed
    /// or joined failed, a slot's write or sync or another sync of this
    /// work's failed (`stop_seals_as`), or, seen at this work's next look
    /// at the queue (`seal_phases_due`), the writer's presync of a closing
    /// run's records did, or a sync the writer heard. A seal that failed at
    /// its landing may have its segments published under names no fsync of
    /// the directory covers, so the work holds every manifest from here as
    /// it holds one while a seal is between its phases
    /// (`seal_between_phases`).
    pub(super) seals_stopped: bool,
    /// The segment work's own description of the store's directory, held
    /// from its making for every fsync of the directory it makes: the
    /// landings' and a promotion's, and the spare run file's
    /// (`vault::HeldDir`). A failure
    /// another party's fsync reported first -- the writer's barrier, a
    /// merge's -- is reported here at the next, and the seal that meets
    /// it fails, since its segments' names may be what that fsync lost.
    /// Shared with the thread of a seal's names' sync (`names`) alone, and
    /// taken here only once that has ended (`Maint::dir_held`).
    pub(super) dir_held: std::sync::Arc<std::sync::Mutex<vault::HeldDir>>,
    /// The front seal's names' sync, from its beginning until the seal's
    /// slot may be written (`Maint::names_begin`, `Maint::names_end`).
    pub(super) names: Option<NamesSync>,
    /// A failure this description reported to a fsync that was no seal's
    /// own -- a promotion's, the spare run file's -- while a seal was in
    /// flight: kept for that seal's sync of the directory, which answers
    /// it. The kernel reports a recorded error to a description once, so
    /// the seal's own fsync after it answered `Ok`, the seal was named,
    /// and what held its records was retired over names that the failed
    /// fsync was to make durable and no fsync writes again
    /// (`dir_failed_beside`).
    pub(super) dir_unheard: Option<std::io::Error>,
    /// Inside the segment work's own turn (`collect`), whose failures reach
    /// the writer only as an error posted for its next commit.
    pub(super) collecting: bool,
    /// The failure `stop_seals` posted in this turn, which the turn's end
    /// posts again for no one.
    pub(super) stop_posted: bool,
    /// The store's scan life at the last landing's plan (`Shared::scans_life`
    /// and `scans_merged`): a merge's landing plans the next merge only
    /// where the life has moved since, reads around now
    /// (`Options::merge_chains`).
    pub(super) chain_life: u64,
    /// The store's scan count at the loop's last idle look
    /// (`Options::merge_plan_idle`).
    pub(super) idle_life: u64,
    /// The generation the last idle plan looked at and when, where it
    /// started nothing: the next would find the same until the generation
    /// moves, a merge is started or joined, which clears this, or a failed
    /// one's inputs are due again (`Maint::idle_settled`).
    pub(super) idle_none: Option<(u64, std::time::Instant)>,
    /// WAL files whose records no segment has been *named* as covering
    /// yet. One rule governs every one of them: a WAL may be deleted only
    /// after the manifest names a segment that covers its records. The
    /// model oracle found this twice in one afternoon -- the seal thread
    /// deleting the rotated WAL on rename, before the publish that made its
    /// segment reachable, and `open` deleting older WALs once it had
    /// replayed them into a memtable that lives only in memory. Both were
    /// the same mistake: treating "the data is somewhere" as "the data is
    /// durable somewhere a reopen can find".
    ///
    /// Each with the sequence its records end below, and whether the
    /// open found it (`RetiringWal`). A slot says a file is not needed
    /// only once it covers that sequence (`slot_needs_log`).
    pub(super) retiring_wals: Vec<RetiringWal>,
    /// The log file the next slot needs (`Manifest::needs_log`): the one
    /// after (`RetiringWal::next`) every log file that has retired or waits
    /// to behind a slot that covers its records, raised at each slot's
    /// write before the retirement that slot licenses (`slot_needs_log`).
    /// Left below one a slot licenses, an open after the retirement would
    /// refuse the store that slot is. Raised past a file whose records the
    /// slot does not cover -- one the open left, its replayed table not yet
    /// sealed -- the slot hands the walk on to a file after it, and
    /// the file is held
    /// to the history walked before it, which a lost removal and a spare
    /// taken leave as another file's: the open refused a store the engine
    /// wrote (seed 20010071 under a cipher).
    pub(super) needs_log: u64,
    /// Whether the store's slots say a log stands (`MANIFEST_HAS_LOG`): the
    /// live file's name is behind a directory barrier.
    pub(super) has_log: bool,
    /// The WAL sequence every live segment covers between them: the live
    /// set's bound, raised when a seal's segments are published to readers
    /// and persisted by the manifest once they are durable, so for the
    /// width of a seal's window it stands above what the manifest says.
    /// Kept as a monotone field rather than derived from segment names: a
    /// compaction renames the whole live set, and deriving the bound from
    /// the names it happens to produce let it move BACKWARDS -- caught by
    /// the model oracle as "wal sequence gap: a durable record is missing"
    /// on the reopen after a merge. A durability bound may only ever rise.
    pub(super) covered_seq: u64,
    /// The sequence the last slot written covers up to: what may retire once
    /// it is durable (`Maint::retire_covered`), where `covered_seq` can
    /// already stand past it.
    pub(super) slot_covers: u64,
    /// The sequence of the last manifest written, every publish one past
    /// it; the open reads it from the manifest it took and hands it here
    /// with the manifests it wrote itself counted.
    pub(super) manifest_seq: u64,
    /// The store's table of the files it keeps in its data file, where it is
    /// kept in one (`Options::one_file`): told each manifest the device
    /// holds, which is what frees the room no manifest from it on lists.
    pub(super) one: Option<std::sync::Arc<onefile::One>>,
    /// What the last look that found nothing left to do had read
    /// (`one_look`): the table's count of what could give it a file to
    /// list (`onefile::One::news`), and the generation of the state whose
    /// segments it asked the table after (`State::gen`). And since when a
    /// file that rode has waited for a sync nothing else made.
    pub(super) one_seen: (u64, u64),
    pub(super) one_wait: Option<std::time::Instant>,
    /// Which slot a publish writes: never the one holding the newest
    /// manifest known durable (`SlotChoice`), which moves only once a
    /// publish's fdatasync has returned -- its own, or that
    /// of the one a drain left owed (`sync_owed_slot`).
    pub(super) slot: SlotChoice,
    /// A drain's manifest slot written and not yet durable: synced once the drain is
    /// answered, and the WAL and temp names it covers retired behind it.
    /// While it is owed it is `slot.next()` and of `manifest_seq`, since
    /// every write of a slot or bump of the sequence takes it first
    /// (`write_slot`) and every move of `slot` follows such a write; a
    /// publish before that sync writes the same slot, over it.
    pub(super) slot_sync_due: Option<vault::File>,
    /// When a flush was last answered: the ordered indexes owed then are
    /// written a while behind it (`Maint::ords_look`).
    pub(super) flush_answered: Option<std::time::Instant>,
    /// Until when none is looked for, those due having no live segment.
    pub(super) ords_again: Option<std::time::Instant>,
    /// Whether the newest slot written is not known durable: written and
    /// its fdatasync owed (`slot_sync_due`), failed, or not reached. Set at
    /// every slot's write and cleared where `slot` lands, so that a merge
    /// starts only over inputs a slot on the device names
    /// (`inputs_named_durable`).
    pub(super) slot_unsynced: bool,
    /// The partition merges in flight, oldest first, at most
    /// `Options::merge_parallel` of them and over disjoint inputs and
    /// ranges. Each one's inputs stay live and readable until the manifest
    /// names its outputs instead, which is what makes the swap atomic
    /// across a crash.
    pub(super) compacting: Vec<Merging>,
    /// The inputs of each merge whose job refused its output (a key
    /// section past the flat index's limit, `SegmentOptions::max_recs`),
    /// each sorted: a merge over the same inputs would meet the same
    /// refusal, so none is planned again until its inputs change. Pruned
    /// of a set an input of which is no longer live.
    pub(super) merges_refused: Vec<Vec<String>>,
    /// The system's refusal of the last merge's thread
    /// (`start_compact`): nothing was started or marked, so the ranges
    /// stay due for the next plan, and nobody is told, since the merge is
    /// owed to nobody yet -- but a drain, whose round promised it
    /// (`drain_rounds`).
    pub(super) merge_unstarted: Option<std::io::Error>,
    /// The merges that failed for what may pass, a full device or a
    /// limit of the system's, and when each is planned again
    /// (`FailedMerge`).
    pub(super) failing: Vec<FailedMerge>,
    /// The kept refusal of the last plan that found a range due over a
    /// refused input (`past_kept_out`), or a store with no partitions due
    /// over one (`plan_once`), and nothing it could start:
    /// answered by the seal's landing that planned it
    /// (`landed_decisions`).
    pub(super) refused_due: Option<std::io::Error>,
    /// The failure of a promotion that may be made yet
    /// (`Maint::promotion_failed`), until a seal's landing or a flush
    /// answers it, once. The first, where several failed since.
    pub(super) promotion_due: Option<std::io::Error>,
    /// The inputs a merge refused as damaged, at its open or as it read
    /// their records or values, or a promotion at its open, with the
    /// refusal's words (`InputDamage`): the failure is kept, the store's
    /// damage (`StoreChecks::keep`), and a merge planned over one of them
    /// answers it without reading the input again (`start_compact`).
    pub(super) refused: Vec<(String, String)>,
    /// The seals in flight, landed in the order they were handed: a seal's
    /// WAL is retired only after its own manifest, and the manifest's
    /// covered sequence is a maximum, so a later seal landed first would
    /// have named the earlier one's records covered. The front is the
    /// oldest, and the only one whose phases land (`seal_phases_due`): a
    /// seal behind it waits until it is durable, so one seal at most is
    /// between its phases, and while the front's `landed` is set no
    /// manifest is written, since it would name segments whose names may
    /// not be durable yet.
    pub(super) sealing: std::collections::VecDeque<SealJob>,
    /// The thread this work runs on, when it has one of its own: the seal
    /// and merge threads wake it when they finish, so a finished one is
    /// landed at once rather than at the next seal.
    pub(super) wake: Option<std::thread::Thread>,
    /// The reads over an unshaped store counted when the store was last
    /// shaped (`Options::adaptive_shape`).
    pub(super) shaped_at: u64,
    /// The form file build in flight, if one is (`Options::zpages`), one at a
    /// time, collected by polling and never joined on this thread.
    pub(super) zbuild: Option<ZBuild>,
    /// A second build ahead in flight beside the builder's job
    /// (`Options::zpages_ahead_builders`): only builds ahead take it, and
    /// nothing picks the partition it holds.
    pub(super) zahead: Option<ZBuild>,
    /// The controller's last decision, for the builder's turn between two
    /// steps (`Options::zpages_drive_at_job_end`): its levels hold until
    /// the next, and its pulses were that step's alone.
    pub(super) z_last_d: Option<zselect::Decision>,
    /// Inside a `ZSettle` answer: every kind of build is due, where the
    /// loop's own turns start only the builds of partitions with none.
    pub(super) z_settling: bool,
    /// The controller (`ZPages::Auto`): the selector, whether it runs under
    /// these options, whether its decisions are traced
    /// (`SUPDB_ZPAGES_TRACE`), the epoch its clock counts from, when it
    /// last stepped and last read the model, and the group's refault count
    /// at the last model reading, for the rate.
    pub(super) zsel: zselect::ZSelect,
    pub(super) z_auto: bool,
    /// When a store with no controller last read its memory limit, the
    /// open's own reading the first (`Maint::limit_look`).
    pub(super) limit_looked: std::time::Instant,
    pub(super) z_trace: bool,
    /// A line on stderr at every merge's start and landing, on the
    /// monotonic clock the suite's lag marks print (`SUPDB_MERGE_TRACE`):
    /// which merges a pass ran beside, who planned them and what they
    /// rewrote.
    pub(super) merge_trace: bool,
    /// The trace's marks of a plan in the making (`plan_mark`): its start,
    /// the due list made, the promotion look done, the capped run taken.
    pub(super) plan_marks: [f64; 4],
    /// The planner a merge starts from, for `merge_trace`: the trigger it
    /// was due at and whether a landing's chain asked; each merge in flight
    /// keeps its own (`Merging::why`).
    pub(super) merge_why: (usize, bool),
    /// The merges started now are the open's (`Maint::plan_at_open`) or
    /// chained from one of them (`Maint::collect`): nobody asked for them,
    /// so their failure is posted for no commit, which would refuse it for
    /// a range it has nothing to do with. The settle or the flush that
    /// meets the range answers.
    pub(super) unasked: bool,
    /// A flush or a settle waits for the merges joined now: one that fails
    /// for want of room is its answer. Joined by anything else, such a merge
    /// is made again after a while (`failing`) and nobody is told: the commit
    /// that would hear of it has lost nothing and can do nothing about it.
    pub(super) waited_for: bool,
    /// Of `waited_for`, a flush, which does not wait for the merges' ordered
    /// indexes (`MergePlan::waited`) where a settle does.
    pub(super) flush_waits: bool,
    /// Whether every merge joined in this turn of `collect` was one of
    /// those: what is chained from another may hold ranges that writes made
    /// due, and is asked for.
    pub(super) landed_unasked: bool,
    /// Whether a seal has landed since the open. From then on every chained
    /// merge is asked for: its ranges may hold that seal's pieces, whose own
    /// plan begins one merge and leaves the rest to the chain, in this turn
    /// or a later one.
    pub(super) seal_landed: bool,
    /// A plan that gave up owes another (`Maint::start_compact`): it read
    /// its due ranges before a landing it then collected, so what it would
    /// have started was planned against a store that landing rewrote. Paid
    /// where it was left, by `maybe_compact_at`, with a plan of the
    /// landed store.
    pub(super) replan_owed: bool,
    /// When the store's shortness of memory was last looked at
    /// (`Maint::short_look`).
    pub(super) short_last: Option<std::time::Instant>,
    /// When the merges the store was opened with are begun, until they are
    /// (`Maint::plan_at_open`): `None` in a store opened with none due.
    pub(super) open_plan: Option<std::time::Instant>,
    /// How many of the loop's looks at itself in a row have found nothing
    /// in flight and nothing owed (`Maint::second_look`).
    pub(super) quiet_looks: u32,
    /// The length of the last sleep of a store watched, nothing where a
    /// read or having nothing to watch has ended the run of them
    /// (`watch_rest_after`).
    pub(super) watch_rest: std::time::Duration,
    /// The state's generation, its log's committed length and the caches'
    /// bytes at the last look at what is resident (`trim_ask`), and whether
    /// that look found them moved with a trim's worth resident: the clock's
    /// to look at again (`clock_due`).
    pub(super) trim_stands: Option<(u64, usize, usize)>,
    pub(super) trim_clock: bool,
    /// When `trim_ask` last looked.
    pub(super) trim_last: Option<std::time::Instant>,
    /// The last quiet sweep left something a read in flight holds, and
    /// the park it asked for is a look again at the floor, no sleep
    /// (`fall_asleep`).
    pub(super) floor_look: bool,
    /// When the last build was collected, for the trace's gap between one
    /// build and the next (`SUPDB_ZPAGES_TRACE`).
    pub(super) z_last_collect: Option<std::time::Instant>,
    pub(super) z_epoch: std::time::Instant,
    pub(super) z_last_step: Option<std::time::Duration>,
    pub(super) z_last_s1: Option<std::time::Duration>,
    pub(super) z_refaults: Option<(u64, std::time::Duration)>,
    /// Whether the last decision had the handles run the census; the sums
    /// of the slots' census words as the tick last read them, and the
    /// group's refault count at the last tick that read it, both
    /// differenced; and each slot's windows count at the last tick, for
    /// the threads that contributed since.
    pub(super) z_census_on: bool,
    pub(super) z_census_last: ZCensusSums,
    pub(super) z_census_refaults: Option<u64>,
    /// The pages of forms given up whose room the page cache has yet to
    /// fill (`Maint::z_refilling`).
    pub(super) z_refill: u64,
    /// Whether the misfit was those forms' own bytes when they were given
    /// up (`z_misfit_caches`; `zselect::Input::cures`).
    pub(super) z_refill_cures: bool,
    /// The step that last had a page of them come, none until the next one.
    pub(super) z_refill_came: Option<std::time::Duration>,
    /// The upkeep's passes and the first step that read the count there,
    /// and the store's scans at the last step
    /// (`Maint::z_faults_are_the_caches`).
    pub(super) z_kept: (u64, std::time::Duration),
    /// What point reads waited on the block cache's faults against what
    /// scans paid back, and the blocks walked at the last step.
    pub(super) z_lately: Lately,
    pub(super) z_walked: u64,
    /// `ZEvents::read_waits` then.
    pub(super) z_waited: u64,
    pub(super) z_census_slots: Vec<u64>,
    /// Whether the last decision wanted builds (`Decision::build`); the
    /// sample job in flight, with the generation it was started at and
    /// when; the reading it left, fed to the selector once; what the
    /// sampler said of the store, kept for the model's compact-form
    /// prediction at each S1 tick (the form's bytes, its resident part,
    /// the pages a key); the builds collected since the last tick, by
    /// fate; and the mean scan length the census last saw, keys.
    pub(super) z_want_build: bool,
    pub(super) z_sampling: Option<ZSampling>,
    pub(super) z_sample_ready: Option<zselect::Sampler>,
    pub(super) z_sample_size: Option<(u64, u64, f64)>,
    /// What the last sample read, for a reading refreshed in place of a
    /// sample; the generation the selector was last handed; and whether a
    /// landing asked for a refresh under one generation
    /// (`z_sample_refresh`).
    pub(super) z_sample_last: Option<ZReading>,
    pub(super) z_handed_gen: u64,
    pub(super) z_refresh_due: bool,
    /// Whether the controller leaves the store raw at the census by its
    /// last steps (`heads_left_raw`): what `z_heads_look` copies heads on.
    pub(super) z_leaves_raw: bool,
    /// The look at the page cache's unused room (`Maint::fill_look`):
    /// whether the platform counts the cache against a limit, the steps the
    /// next count of the files' pages is put off by and the bytes the last
    /// one found held, and the process's major faults as the last look read
    /// them.
    pub(super) fill_bounded: bool,
    pub(super) fill_wait: u32,
    pub(super) fill_refused: u64,
    pub(super) fill_faults: u64,
    /// Whether the writer committed since the step before, by the live
    /// table's log as that step found it, and nobody read in it: no commit
    /// of it found a read since the one before (`Shared::commits_read`, as
    /// that step found it), none came since the last
    /// (`Shared::write_quiet`), and no handle holds a snapshot, whose reads
    /// no commit finds. A load, beside which one build ahead runs and not
    /// two while the one keeps up (`z_ahead_queue`).
    pub(super) z_loading: bool,
    /// The partitions the last look for a build ahead left waiting for the
    /// next, and whether the builds fall behind the landings: partitions
    /// landed while others waited, and the queue has not been empty since
    /// (`z_prebuild_next`).
    pub(super) z_ahead_queue: std::cell::Cell<(usize, bool)>,
    pub(super) z_commits_read: u64,
    /// The segments left the kernel's advice for a stretch of commits with
    /// no read between, and where the next step of it begins
    /// (`Maint::quiet_look`).
    pub(super) quiet: Vec<std::sync::Weak<Seg>>,
    pub(super) quiet_at: usize,
    pub(super) z_log_mark: usize,
    /// Whether the misfit the model last read is the block cache's own
    /// bytes (`z_misfit_is_the_caches`): with no point read near, the
    /// store reads as left raw for `z_heads_look` all the same.
    pub(super) z_misfit_caches: bool,
    /// Whether the store's files whole have stood past the fill share of
    /// its budget at a reading of the model (`z_model`): what
    /// `z_heads_look` copies heads on under the raw gate.
    pub(super) z_past_fill: bool,
    /// The coding the selector chose at its last reading
    /// (`zselect::choose_coding`), which the
    /// builds after it are planned in; none until a reading with both
    /// codings sized.
    pub(super) z_coding_pick: Option<zselect::Coding>,
    /// What the pick was made against: the counted partitions' records'
    /// bytes, the raw-tail form's bytes and resident part as the reading
    /// sized them, and the budget (`Maint::z_repick`).
    pub(super) z_pick_size: Option<(u64, u64, u64, u64)>,
    /// The census's operations, reads and scans, counted over the store's
    /// life: a raw-tail pick waits for a reader (`Maint::z_pick_raw_ok`).
    pub(super) z_ops_life: u64,
    pub(super) z_report: zselect::Build,
    pub(super) z_scan_len: f64,
    /// Whether the store's raw populations were past its budget at the
    /// model's last reading or, under the builds at landing, the last tick
    /// (`Maint::z_cross`), and
    /// past the percent of it the builds at landing start at at the last
    /// tick (`Options::zpages_land_pct`, `z_land_look`).
    pub(super) z_past_budget: bool,
    pub(super) z_land_due: bool,
    /// The partitions the land look last read the platform's budget for,
    /// by their names (`Maint::z_land_look`), and when on the tick's
    /// clock: a population that did not move is read again a model's
    /// period after, and not at every tick.
    pub(super) z_land_names: Option<u64>,
    pub(super) z_land_read: Option<std::time::Duration>,
    /// Whether the raw form's faults a read, by the model at the last tick,
    /// reach the selector's line to enter (`zselect::ZSelect::theta_enter`)
    /// under the builds at landing: the bet on the form is the
    /// controller's to win from there, and the builds ahead stop sparing
    /// the raw form's cache.
    pub(super) z_land_past: bool,
    /// Whether the raw prediction stood at the selector's line to suspect
    /// at the last look (`Options::zpages_suspect_at_crossing`), so that the
    /// look takes the model's reading at the tick it first crosses.
    pub(super) z_land_sus: bool,
    /// What held the builds ahead at the last look, for the trace
    /// (`z_prebuild_next`).
    pub(super) z_land_reason: std::cell::Cell<u8>,
    /// Whether the store's look past that line has swapped the partitions
    /// built ahead under it (`Maint::z_cross`): once a store.
    pub(super) z_crossed: bool,
    /// The form files have been retired at a retention's end, once or more
    /// (`Maint::z_prebuild_next`, `Maint::z_finish_plan`).
    pub(super) z_retired: bool,
    /// The store has asked the kernel for form files since a settle last
    /// waited for them: the next settle's to wait out, and no work that
    /// keeps the thread awake (`Maint::idle_now`). With it the widest room
    /// an ask of them was made into.
    pub(super) z_ask_pending: Option<AskedInto>,
    /// The block builds collected: their form files' and ordered indexes'
    /// bytes, and what their partitions would take in the stride form. What
    /// `Maint::z_block_no_smaller` reads.
    pub(super) z_block_built: (u64, u64),
    /// The coding each build ahead wrote, by its form file's name, whether
    /// raw-tailed: a build ahead at landing comes before the sampler's
    /// pick and takes the options' coding,
    /// and a file in the coding the pick refused is given back and built
    /// again in the picked one where the controller buys, never attached.
    /// The builds at a merge's output finish are entered here too
    /// (`Shared::z_finish_coded`), since their plan carries the pick as the
    /// merge started and the pick may be taken back after it
    /// (`Maint::z_repick`).
    pub(super) z_ahead_coding: std::collections::HashMap<String, bool>,
    /// What the builds at a merge's output finish said of the stride form,
    /// by their form files' names (`Shared::z_finish_coded`), until the
    /// attach that installs each file gives it to the output's segment
    /// (`Seg::z_stride_no`), which was not live while it was built. Held to
    /// the live partitions' names as the codings' record is.
    pub(super) z_finish_stride: std::collections::HashMap<String, u8>,
    /// The conversion between the two forms' (`Options::zpages_stride_convert`):
    /// when it last looked; each form file's decodes and opens then, with
    /// its decode time and its decodes, by its attach's identity; each
    /// partition's decayed touches a second, by its
    /// name; and the balance of what each partition's move to its other
    /// form would have saved over the looks that priced it, seconds, by
    /// its partition's name, from the partition's last move on
    /// (`z_convert` clears it) and for as long as a form file serves it.
    pub(super) z_conv_last: Option<std::time::Duration>,
    pub(super) z_conv_seen: std::collections::HashMap<u64, (u64, u64, u64)>,
    pub(super) z_conv_heat: std::collections::HashMap<String, f64>,
    pub(super) z_conv_rent: std::collections::HashMap<String, f64>,
    /// The conversion's last look left a move due that it did not start:
    /// the builder was at something else, or the look started another. The
    /// first turn that finds the builder free with nothing due it looks at
    /// once, without waiting out the period, so that a move that has paid
    /// for its build waits for the builder and for nothing after it.
    pub(super) z_conv_waits: bool,
    /// A form file has served a read in the store's life, by the counts a
    /// conversion's look reads of the files (`z_convert_look`): a reader
    /// has come, whatever the census counted (`z_sparse_now`).
    pub(super) z_form_read: bool,
    /// The partitions owed a second drop of their ordered index
    /// (`Options::zpages_drop_again`), by name, when each is due on the
    /// controller's clock, and the second drops it has been asked
    /// (`z_redrop_look`, `REDROP_ASKS`).
    pub(super) z_redrop: Vec<(String, std::time::Duration, u32)>,
    /// When the conversion's last look ended and how long it took, by the
    /// wall: the next waits a hundred times that, so that a look, which
    /// solves the model once for each move it prices, is a hundredth of a
    /// core at most however many partitions the model is over.
    pub(super) z_conv_done: Option<(std::time::Instant, std::time::Duration)>,
    /// The most anonymous memory the platform's budget has read the process
    /// holding over the last one to two of the selector's retention floors
    /// (`zselect::WindowMax`, `zselect::RETAIN_FLOOR`), which the
    /// conversion's room is held at (`z_budget_grown`): taken at the
    /// model's every reading, a second apart, and at every look that asks
    /// for the room. A window and not the process's life, so that one spike
    /// does not hold the room down for good.
    pub(super) z_anon_peak: std::cell::Cell<zselect::WindowMax>,
    /// The least a decode has cost over a look's period, seconds
    /// (`z_convert_look`): a period's mean holds the faults its decodes
    /// took on pages not yet in, and the least of the means is the decode.
    pub(super) z_conv_decode: Option<f64>,
    /// The key ranges the stride form held at the last plan for a merge's
    /// outputs (`z_stride_ask_finish`): an output that plan asked the form
    /// of is no partition a form file serves until a tick attaches its
    /// file, and the next merge's plan, made at the landing, takes it for
    /// the form its range had.
    pub(super) z_stride_spans: Vec<(Vec<u8>, Vec<u8>)>,
    /// The builds at a merge's output finish counted at the last tick
    /// (`Options::zpages_build_at_finish`): a tick that finds more asks
    /// the selector for a fresh reading where their files cover the keys.
    pub(super) z_finish_seen: u64,
    /// The hot-raw policy's (`Options::zpages_hot_raw`): when it last
    /// looked; each served form file's decodes and opens then, by its
    /// attach's identity, and each raw partition's counted reads, by its
    /// lower fence; each partition's heat, by its lower fence, which a
    /// merge's output over the same range inherits; the partition whose raw
    /// pages a look asked for, by its lower fence, with when, for the take
    /// at a later look (`HOT_RAW_RESIDENT`); and until when no ask is made
    /// after one was dropped (`HOT_RAW_HOLD`).
    pub(super) z_hot_last: Option<std::time::Duration>,
    pub(super) z_hot_seen: std::collections::HashMap<u64, (u64, u64)>,
    pub(super) z_hot_raw_seen: std::collections::HashMap<Vec<u8>, u64>,
    pub(super) z_hot_heat: std::collections::HashMap<Vec<u8>, f64>,
    /// Each partition's sampled events over the last `HOT_RAW_WINDOW`
    /// looks (`Options::zpages_hot_raw_slack`), by its lower fence.
    pub(super) z_hot_win: std::collections::HashMap<Vec<u8>, std::collections::VecDeque<u64>>,
    pub(super) z_hot_ask: Option<(Vec<u8>, std::time::Duration)>,
    /// The partitions whose raw pages a look asked for under
    /// `Options::zpages_hot_fill`, by their lower fences, with when; and the
    /// live table's count and committed length at the last look, which a
    /// write moves.
    pub(super) z_hot_fill_asks: Vec<(Vec<u8>, std::time::Duration)>,
    pub(super) z_hot_fill_writes: Option<(u64, usize)>,
    /// The way back asked at a look before (`Maint::z_hot_back_or_ask`):
    /// the raw partition by its lower fence, when, and a mapping of its form
    /// file on disk for the residency of its pages.
    pub(super) z_hot_back_ask: Option<(Vec<u8>, std::time::Duration, MmapBytes)>,
    pub(super) z_hot_hold: Option<std::time::Duration>,
    /// The scans counted at the rewarm's last look (`z_rewarm_look`),
    /// since when none has come, and the thread asking for the form files.
    pub(super) z_rewarm_life: u64,
    pub(super) z_rewarm_quiet: Option<std::time::Duration>,
    pub(super) z_rewarm_due: bool,
    pub(super) z_rewarm: Option<crate::bytes::ThreadHandle<()>>,
}

/// A sample job in flight (`zfile::sample` over the live partitions, on a
/// thread of its own).
pub(super) struct ZSampling {
    pub(super) handle: crate::bytes::ThreadHandle<Vec<ZSampled>>,
    pub(super) generation: u64,
    pub(super) started: std::time::Instant,
}

/// One partition's readings from a sample job: the options' coding, and the
/// raw-tail record coding beside it where the selector chooses the coding
/// (`zselect::choose_coding`).
pub(super) type ZSampled = (
    std::sync::Arc<Seg>,
    Result<zfile::Sample>,
    Option<Result<zfile::Sample>>,
);

/// A sample job's readings summed over the partitions it counted, one sum a
/// coding (`Db::z_sample_collect`).
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct ZSums {
    pub(super) counted: usize,
    pub(super) w_z: u64,
    pub(super) resident: u64,
    pub(super) nkeys: u64,
    pub(super) recs_len: u64,
    pub(super) pages: u64,
    pub(super) fill_ns: u64,
    pub(super) records: u64,
    pub(super) decode_ns: u64,
    pub(super) zgroups: u64,
    pub(super) wait_ns: u64,
    pub(super) faults: u64,
}

impl ZSums {
    pub(super) fn add(&mut self, s: &zfile::Sample) {
        self.counted += 1;
        self.w_z = self.w_z.saturating_add(s.w_z);
        self.resident = self.resident.saturating_add(s.resident_est);
        self.nkeys = self.nkeys.saturating_add(s.nkeys);
        self.recs_len = self.recs_len.saturating_add(s.recs_len);
        self.pages = self.pages.saturating_add(s.pages_est);
        self.fill_ns = self.fill_ns.saturating_add(s.fill_ns);
        self.records = self.records.saturating_add(s.records);
        self.decode_ns = self.decode_ns.saturating_add(s.decode_ns);
        self.zgroups = self.zgroups.saturating_add(s.zgroups);
        self.wait_ns = self.wait_ns.saturating_add(s.wait_ns);
        self.faults = self.faults.saturating_add(s.faults);
    }
}

/// The slots' census words, summed: see `Slot`.
#[derive(Clone, Copy, Default)]
pub(super) struct ZCensusSums {
    pub(super) reads: u64,
    pub(super) rflt: u64,
    pub(super) scans: u64,
    pub(super) sflt: u64,
    pub(super) fwall: u64,
    pub(super) fcpu: u64,
    pub(super) fflt: u64,
    pub(super) mixed: u64,
    pub(super) skeys: u64,
}

impl std::ops::Deref for Maint {
    type Target = Reader;
    fn deref(&self) -> &Reader {
        &self.r
    }
}

/// `old`, replaced in the state pointer by its caller, retired at an epoch
/// the bump makes and freed once no pin reaches it (`Pins::holds`). Forms it
/// holds with the store's given up are memory a trim is owed for, once the
/// state is freed (`Shared::trim_swept`): the look that drops what a landing
/// carried (`Reader::give_up_carried`) reads the state that stands.
pub(super) fn retire_state(shared: &Shared, old: *mut State) {
    // SAFETY: the caller's until it is retired below.
    let bytes = unsafe { &*old }.forms_bytes.load(AtomicOrdering::Relaxed);
    // SAFETY: the caller swapped it out of the state pointer and owns it.
    let old = unsafe { Box::from_raw(old) };
    retire_in(&shared.readers, &shared.retired, old.born, old);
    // Owed once the state is on the list, where a look finds it, and looked
    // at then: its reader may have left before the bytes were owed.
    if bytes > 0 && shared.outran() {
        shared.owe_trim(bytes);
        #[cfg(test)]
        AT_TRIM_OWED.with_borrow(|f| f.iter().for_each(|f| f(shared)));
        shared.trim_swept();
    }
    shared.owe();
}

impl Shared {
    /// Every retire list, as the quiet sweep sleeps on them and a
    /// snapshot's release sweeps them: one list of lists, so that the
    /// release sweeps whatever the sleep slept on.
    pub(super) fn quiet_lists(&self) -> [&dyn QuietList; 5] {
        [
            &self.retired,
            &self.retired_z,
            &self.retired_forms,
            &self.retired_snaps,
            &self.retired_heads,
        ]
    }

    /// A retirement's end, after its push and its sweep: where the segment
    /// work has gone quiet (`Maint::fall_asleep`), it is woken to turn once
    /// and go quiet again through `sweep_quiet`, since a reader whose pin
    /// held what was just retired may have read the list as empty at its
    /// leave (`Readers::unpin`) and swept nothing. The push's count and
    /// this read, against the flag's store and `sweep_quiet`'s read of the
    /// counts, are a store-buffering pair, sequentially consistent: either
    /// the flag is seen here, or the push is seen there.
    pub(super) fn owe(&self) {
        if asleep_seen(&self.idle_asleep.0) {
            IdleCounts::add(&self.idle.owed);
            if let Some(t) = self.maint_thread.get() {
                t.unpark();
            }
        }
    }

    /// What a thread about to go quiet does once, after it has raised the
    /// flag a retirement reads (`owe`): the quiet sweep over every retire
    /// list (`sweep_quiet_lists`), which says how the thread may sleep.
    /// `seam` where the segment work calls it, whose sweep a test may hold
    /// (`Reader::hold_quiet_sweep`).
    pub(super) fn sweep_quiet(&self, seam: bool) -> QuietEnd {
        let end = sweep_quiet_lists(
            &self.readers,
            &self.quiet_lists(),
            |slot| {
                self.write_counts[slot]
                    .snapshot
                    .load(AtomicOrdering::SeqCst)
            },
            || {
                if seam {
                    Db::kept_held(self, KEPT_HOLD_QUIET)
                }
            },
        );
        if end != QuietEnd::Nothing {
            IdleCounts::add(&self.idle.quiet_sweeps);
        }
        self.trim_swept();
        end
    }
}

/// How a quiet sweep ends (`sweep_quiet_lists`), and so how its thread
/// sleeps.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum QuietEnd {
    /// Nothing waited in any list.
    Nothing,
    /// Swept, and nothing is left but what a snapshot's pin holds, which
    /// its release sweeps: asleep with no deadline.
    Sleep,
    /// Swept, and a read in flight -- a pin that is no snapshot's --
    /// holds what is left: the thread looks again at the floor
    /// (`MAINT_POLL`) until none does.
    Floor,
}

/// A retire list as a quiet sweep reads and sweeps it.
pub(super) trait QuietList {
    fn len_quiet(&self) -> usize;
    fn sweep_past(&self, rd: &Readers);
    /// `sweep_past`, and whether what is left is held by pins alone, none of
    /// it in another sweep's hands.
    fn sweep_whole(&self, rd: &Readers) -> bool;
    /// Whether everything handed over to be freed is (`RetireList::given_len`).
    fn given_gone(&self) -> bool;
}

impl<T> QuietList for RetireList<T> {
    fn len_quiet(&self) -> usize {
        RetireList::len_quiet(self)
    }
    fn sweep_past(&self, rd: &Readers) {
        self.sweep(rd);
    }
    fn sweep_whole(&self, rd: &Readers) -> bool {
        !self.sweep_holding(rd, |_| false)
    }
    fn given_gone(&self) -> bool {
        self.given_len.load(AtomicOrdering::Acquire) == 0
    }
}

/// The quiet sweep over `lists` (`Shared::sweep_quiet`), its flag raised
/// by its caller: where anything waits, every list swept. What is left is
/// held by pins the sweep read standing. A handle's read sweeps nothing at
/// its leave (`Reader::leave_by`), and its unpin and its read of a list
/// cannot be trusted to see one another (`quiet_litmus`), so where a pin
/// older than the epoch at the sweep's start stands that is no
/// snapshot's, which `snapshot` says of a slot, the thread looks again at
/// the floor. A snapshot's pin is swept by its release
/// (`release_and_sweep`), whose unpin and read of the lists and this
/// look's push-then-read of the pins are a store-buffering pair, each side
/// sequentially consistent (`Readers::unpin_snapshot`,
/// `Readers::read_in_flight`). Where no read stands, every list is swept
/// once more: a read whose pin held something at the first sweep and has
/// ended since is past it now, and a pin taken since is at an epoch past
/// everything that waits, a look of a snapshot's handle among them
/// (`Reader::reach`). `hold` is a test's seam between the first sweep
/// and the look at the pins.
pub(super) fn sweep_quiet_lists(
    rd: &Readers,
    lists: &[&dyn QuietList],
    snapshot: impl Fn(usize) -> bool,
    hold: impl Fn(),
) -> QuietEnd {
    let waiting = || lists.iter().any(|l| l.len_quiet() > 0);
    if !waiting() {
        return QuietEnd::Nothing;
    }
    let below = rd.epoch.load(AtomicOrdering::SeqCst);
    for l in lists {
        l.sweep_past(rd);
    }
    if !waiting() {
        return QuietEnd::Sleep;
    }
    hold();
    // Under fenced pins (`asym`) a pin is a plain store the sweeper's
    // barrier makes seen, and the sweeps above may have issued none (a
    // remembered pin, or one seen below every tag, answers without it):
    // the look issues its own, so that a read's pin it would miss is no
    // sleep on what that read holds. Nothing without `asym`.
    rd.sync_pins();
    if rd.read_in_flight(below, snapshot) {
        return QuietEnd::Floor;
    }
    for l in lists {
        l.sweep_past(rd);
    }
    QuietEnd::Sleep
}

/// A run cut as the writer leaves it (`Db::close_direct_under`): the word
/// that says so set (`MemTable::leaving`), and then `cut`, which stores the
/// shorter length. A read that loads the length and then the word
/// (`unless_leaving`) so meets a length that is cut with the word set: the
/// length's store is a release and its load an acquire, and the word's store
/// is before the one (`loom_models::a_read_beside_a_runs_cut_is_not_short`,
/// `scripts/loom.sh`'s red inputs `leaving` and `leaving-read`).
#[inline]
pub(super) fn cut_leaving(leaving: &crate::sync::AtomicBool, cut: impl FnOnce()) {
    leaving.store(true, AtomicOrdering::Release);
    cut();
}

/// What `read` finds of a run, unless the writer is leaving it: the other
/// half of `cut_leaving`'s pair, the length read before the word.
#[inline]
pub(super) fn unless_leaving<T>(
    leaving: &crate::sync::AtomicBool,
    read: impl FnOnce() -> T,
) -> Option<T> {
    let at = read();
    (!leaving.load(AtomicOrdering::Acquire)).then_some(at)
}

/// A batch dropped from the table it is staged in where it lies
/// (`Db::drop_where_it_lies`), unless a read that began before may hold it
/// (`held`): the word that says so set (`MemTable::dropping`), then the
/// readers asked, each of which is pinned and says it takes a position in
/// the batch before it reads the word (`takes_staged`). A store-buffering
/// pair: one of the two sees the other, so a read whose batch is dropped
/// under it began under the word and is of the last commit. `None` where one
/// may hold it, or `drop` could not: nothing was dropped, and the word stands
/// with the batch, which goes with its table or is kept with the failure. A
/// read begun under the word was of the commit, and none after it is of the
/// batch again
/// (`loom_models::a_batch_a_read_holds_is_not_dropped_under_it`).
#[inline]
pub(super) fn drop_unread<T>(
    dropping: &crate::sync::AtomicBool,
    held: impl FnOnce() -> bool,
    drop: impl FnOnce() -> Option<T>,
) -> Option<T> {
    dropping.store(true, AtomicOrdering::SeqCst);
    if held() {
        return None;
    }
    let dropped = drop()?;
    dropping.store(false, AtomicOrdering::Release);
    Some(dropped)
}

/// Whether a read that is pinned may take a position in the staged batch at
/// the epoch `now`: said first (`Readers::staged`), where no read at it or a
/// later one has said it, then the writer's word read. The other half of
/// `drop_unread`'s pair.
#[inline]
pub(super) fn takes_staged(
    staged: &crate::sync::AtomicU64,
    now: u64,
    dropping: &crate::sync::AtomicBool,
) -> bool {
    if staged.load(AtomicOrdering::SeqCst) < now {
        staged.fetch_max(now, AtomicOrdering::SeqCst);
    }
    !dropping.load(AtomicOrdering::SeqCst)
}

/// The writer's upkeep's look stands at `lives` (`Reader::note_over`): the
/// position stored, `between` run (the look's own list dropped), then the
/// state read, whose list the caller trims where it is another's. A
/// publish swaps its state in and then reads the position
/// (`Db::swap_state`, `look_lives`) to trim the list it copied before the
/// swap: the store-buffering shape, each side's two accesses sequentially
/// consistent, so whichever of the two came second sees the other. The
/// list's lock in `between` is no part of the order
/// (`loom_models::a_look_beside_a_publish_trims_what_it_read`,
/// `scripts/loom.sh`'s red input `look`).
pub(super) fn look_stands<T>(
    at: &crate::sync::AtomicU64,
    lives: u64,
    between: impl FnOnce(),
    state: &crate::sync::AtomicPtr<T>,
) -> *mut T {
    at.store(lives, AtomicOrdering::SeqCst);
    between();
    state.load(AtomicOrdering::SeqCst)
}

/// A publish's read of where the upkeep's look stands, after its swap: the
/// other half of `look_stands`'s pair.
#[inline]
pub(super) fn look_lives(at: &crate::sync::AtomicU64) -> u64 {
    at.load(AtomicOrdering::SeqCst)
}

/// The segment work's stop, told to the writer (`Shared::wedge`): the flag,
/// then `answer`, made past it, swapped into the slot the writer takes an
/// error from, over whatever waits there. What waited is returned.
///
/// Swapped in, not put where the slot is empty (`put_where_empty`), and the
/// order is the reason. The writer reads the flag only after it takes an
/// error from the slot (`Db::heard`), and what makes the flag's store
/// visible to that read is the take reading a store this thread made after
/// the flag. A put that finds a merge's error waiting fails and stores
/// nothing: the writer's take then reads the merge's store, made before the
/// flag, and under the language's model -- and on ARM, which the crate
/// ships for -- may read the flag unset. It answers the merge's error once,
/// the slot is empty behind it, and every commit after it answers `Ok`
/// behind a stopped queue. The swap is the store the take reads, whatever
/// was waiting: a take after it reads it, acquires the flag and keeps the
/// failure; a take before it reads the merge's error, answers it once, and
/// leaves the slot to the swap, which the next commit takes. A commit whose
/// look came before the swap is one ordered before the failure. x86-64
/// orders the flag before the failed put's locked instruction, so no test
/// that runs there tells the two apart, and the model does
/// (`loom_models::a_stop_beside_an_error_that_waits_is_heard`,
/// `scripts/loom.sh`'s red input `stop`).
pub(super) fn stop_over<T>(
    stopped: &crate::sync::AtomicBool,
    slot: &crate::sync::AtomicPtr<T>,
    answer: impl FnOnce() -> *mut T,
) -> *mut T {
    stopped.store(true, AtomicOrdering::Release);
    slot.swap(answer(), AtomicOrdering::AcqRel)
}

/// `p` put in the slot the writer takes an error from, where nothing waits
/// there (`Shared::put_maint_err`): whether it was.
pub(super) fn put_where_empty<T>(slot: &crate::sync::AtomicPtr<T>, p: *mut T) -> bool {
    let empty = std::ptr::null_mut();
    slot.compare_exchange(empty, p, AtomicOrdering::AcqRel, AtomicOrdering::Acquire)
        .is_ok()
}

/// What waits in that slot, taken, and null where nothing does
/// (`Shared::take_maint_err`). Read before it is swapped: every commit asks,
/// and almost none finds one, so the common ask is a load and not a locked
/// exchange.
#[inline(always)]
pub(super) fn take_waiting<T>(slot: &crate::sync::AtomicPtr<T>) -> *mut T {
    let empty = std::ptr::null_mut();
    if slot.load(AtomicOrdering::Acquire).is_null() {
        return empty;
    }
    slot.swap(empty, AtomicOrdering::AcqRel)
}

/// A shared table closed to writes by a scan (`Reader::leave_idle`): the
/// flag, then the epoch bumped and the pins' barrier, before the caller
/// reads the writers' pins against the tag returned. A write pins and then
/// reads the flag (`write_reads_closed`), so one that read the table open
/// pinned below the tag, and one pinned at or past it reads it closed: the
/// store-buffering shape. What orders this side's flag before its reads of
/// the pins is the bump's sequentially consistent read-modify-write, a
/// full barrier on x86-64 and a fence under loom's mapping; the write's
/// side, the pin's own sequentially consistent store and its read of the
/// epoch again (`Readers::pin_at`). The flag's ordering alone is no fence
/// of either side (`loom_models::a_write_beside_a_close_reads_it_closed_or_is_waited_for`,
/// `scripts/loom.sh`'s red input `close`). A freeze's close
/// (`Db::close_shared`) is the same flag and the same bump, with the
/// writers' list read between under its lock, and waits for the writes in
/// flight and not for the pins (`write_begins`).
pub(super) fn close_to_writes(closed: &crate::sync::AtomicBool, rd: &Readers) -> u64 {
    closed.store(true, AtomicOrdering::SeqCst);
    let tag = rd.bump();
    rd.sync_pins();
    tag
}

/// A write's read of whether its shared table is closed, after its pin:
/// the other half of `close_to_writes`'s pair.
#[inline(always)]
pub(super) fn write_reads_closed(closed: &crate::sync::AtomicBool) -> bool {
    closed.load(AtomicOrdering::SeqCst)
}

/// A handle's write of a shared table in flight, from before its pin to
/// its end, an unwind's included, in its slot's word (`WriteCount`). No
/// write of a handle's begins inside another: a read-modify-write's closure
/// runs once its write has ended.
pub(super) struct WriteInFlight<'a> {
    word: &'a crate::sync::AtomicBool,
}

/// A handle's write begins: its word set, and then the caller pins and
/// reads whether the table is closed (`write_reads_closed`). The freeze's
/// side is the flag and `write_is_out`. The word is ordered by the pin
/// after it: a write that read the table open pinned before the freeze's
/// bump, and the freeze reads the pin, and with it the word, before it
/// reads the word. A write inside an operation pins nothing, and fences
/// for itself (`write_nests`): the model is
/// `loom_models::a_write_beside_a_freeze_reads_it_closed_or_is_waited_for`.
#[inline(always)]
pub(super) fn write_begins(word: &crate::sync::AtomicBool) -> WriteInFlight<'_> {
    // The handle's own word: no other thread writes it.
    debug_assert!(
        !word.load(AtomicOrdering::Relaxed),
        "a write begun inside another of its handle's"
    );
    word.store(true, AtomicOrdering::Release);
    WriteInFlight { word }
}

/// `write_begins` for the writer's own write of a shared table, which its
/// operation pinned before the write knew the table was one: the word is set
/// after the pin, and nothing the pin did orders it before the write's read of
/// whether the table is closed. The one who closes the table for a snapshot
/// (`Reader::still`) fences for both where the kernel lets it
/// (`Readers::asym`): its barrier runs on this thread too, so either the word
/// is seen by its read after, or the flag by this write's. Where the kernel
/// does not, the store is sequentially consistent as the flag's and the reads
/// are (`loom_models::the_writers_own_write_beside_a_snapshots_close`).
#[inline(always)]
pub(super) fn own_write_begins<'a>(
    word: &'a crate::sync::AtomicBool,
    rd: &Readers,
) -> WriteInFlight<'a> {
    if rd.asym {
        word.store(true, AtomicOrdering::Release);
        std::sync::atomic::compiler_fence(AtomicOrdering::SeqCst);
    } else {
        word.store(true, AtomicOrdering::SeqCst);
    }
    WriteInFlight { word }
}

/// The order a write made inside an operation of its handle's puts between
/// its word and its read of whether the table is closed, where the pin that
/// orders the two of any other write is older than either.
pub(super) fn write_nests() {
    crate::sync::fence(AtomicOrdering::SeqCst);
}

impl Drop for WriteInFlight<'_> {
    #[inline(always)]
    fn drop(&mut self) {
        // A release: what the write stored is seen by a freeze that finds
        // it out.
        self.word.store(false, AtomicOrdering::Release);
    }
}

/// Whether no write that may have read the table open is in flight in the
/// slot `s` with the word `word`, asked after the close's flag, bump and
/// barrier.
pub(super) fn write_is_out(s: &Slot, word: &crate::sync::AtomicBool) -> bool {
    // For its order alone (`write_begins`).
    s.epoch.load(AtomicOrdering::SeqCst);
    !word.load(AtomicOrdering::SeqCst)
}

/// A snapshot's end (`Reader::release`), past its flag: the unpin and the
/// lists' lengths read after it, each sequentially consistent, and what
/// waits swept -- the holder's own sweep, which a quiet sweep that found
/// only snapshots' pins sleeps on (`sweep_quiet_lists`).
pub(super) fn release_and_sweep(rd: &Readers, s: &Slot, lists: &[&dyn QuietList]) {
    rd.unpin_snapshot(s);
    sweep_waiting(rd, lists);
}

/// What waits swept by a handle behind an unpin of its own that is no
/// snapshot's, and so no more than a release store (`Reader::sweep_behind`):
/// the fence that makes of the two the half of a pair a snapshot's release is,
/// and the look.
pub(super) fn fence_and_sweep(rd: &Readers, lists: &[&dyn QuietList]) {
    rd.fence_unpin();
    sweep_waiting(rd, lists);
}

/// A snapshot taken inside an operation, at that operation's end
/// (`Reader::snapshot_ends`): its slot moved to what the snapshot holds
/// alone, and what waited for the operation's pin past that swept, as a
/// release sweeps, since a quiet sweep that found it held sleeps on it.
pub(super) fn move_and_sweep(rd: &Readers, s: &Slot, to: (u64, u64), lists: &[&dyn QuietList]) {
    rd.move_up_at(s, to);
    sweep_waiting(rd, lists);
}

/// Each list with anything in it swept, its length read sequentially
/// consistent after its caller's store of a pin.
pub(super) fn sweep_waiting(rd: &Readers, lists: &[&dyn QuietList]) {
    for l in lists {
        if l.len_quiet() > 0 {
            l.sweep_past(rd);
        }
    }
}

/// The flag a thread going quiet raises before its quiet sweep
/// (`Maint::fall_asleep`, `Shared::sweep_quiet`), and a retirement's read
/// of it after its push (`Shared::owe`): with the push's count and the
/// sweep's read of the counts, a store-buffering pair, so both sequentially
/// consistent.
#[inline]
pub(super) fn raise_asleep(flag: &crate::sync::AtomicBool) {
    flag.store(true, AtomicOrdering::SeqCst);
}

/// Both sequentially consistent, as the language model needs; a read
/// weakened to relaxed is a mutant the loom group cannot fail, nor the
/// processors show, for the push's reason (`RetireList::push`): the
/// retirement's own sweep before it fences.
#[inline]
pub(super) fn asleep_seen(flag: &crate::sync::AtomicBool) -> bool {
    flag.load(AtomicOrdering::SeqCst)
}

/// `item`, which its caller has just replaced in what readers follow,
/// retired at an epoch the bump makes before the push, with no sweep of its
/// own: a list its keeper or the quiet sweep sweeps (the forms, the
/// snapshots). Bumped first, as `retire_in` is, since a quiet sweep counts
/// a pin as holding what waits by its being below the epoch the sweep began
/// at (`Readers::read_in_flight`): an item pushed at the epoch past the
/// current one before its bump is held by a pin at the current one, which
/// that count passes over, and the thread slept on it.
/// `born` is the epoch the item was published at, or one before it, or
/// `REACHED_OPEN`, or `IN_PLACE`.
pub(super) fn retire_bumped<T>(readers: &Readers, list: &RetireList<T>, born: u64, item: T) {
    let tag = readers.bump();
    list.push(born, tag, item);
}

/// `item`, which its caller has just replaced in what readers follow,
/// retired at an epoch the bump makes -- one no reader that pins from here
/// on is below -- and the list swept past every pin.
/// `born` is `retire_bumped`'s.
pub(super) fn retire_in<T>(readers: &Readers, list: &RetireList<T>, born: u64, item: T) {
    let tag = readers.bump();
    list.push(born, tag, item);
    list.sweep(readers);
}

/// `p` published over `cur` in what readers follow, or nothing where
/// another publisher moved it first: one compare-and-swap, sequentially
/// consistent, which the replaced pointer's retirement (`retire_in`) bumps
/// the epoch after.
#[inline]
pub(super) fn publish_over<T>(at: &crate::sync::AtomicPtr<T>, cur: *mut T, p: *mut T) -> bool {
    at.compare_exchange(cur, p, AtomicOrdering::SeqCst, AtomicOrdering::Acquire)
        .is_ok()
}
