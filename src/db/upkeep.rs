//! The upkeep thread: the writer's upkeep lent to it and taken back.

// A temporary of a block's last expression outlives the block's locals in
// this edition, and a guard of a lock inside a published state that
// outlives the pin is given back into memory already freed.
#![deny(tail_expr_drop_order)]

use super::*;
use crate::bytes::misread;

/// A commit the writer's upkeep is to be brought to, named by the writer
/// at the commit: the state's generation, the log's length, the live
/// memtable's entries and the watermark, all of that one commit. A
/// structure filed to a log position under a watermark past it holds
/// writes no reader at that position may see.
#[derive(Clone, Copy)]
pub(super) struct UpkeepTo {
    pub(super) gen: u64,
    pub(super) log: usize,
    pub(super) len: usize,
    pub(super) wm: u64,
    /// File everything whatever the commit's own rules say.
    pub(super) force: bool,
    /// The writes lent up to this commit, over the store's life: the
    /// thread publishes it as filed once its pass is done.
    pub(super) lent: u64,
    /// The writes of the largest commit lent since the thread was last
    /// seen caught up, this one included: what tells a burst's batch,
    /// a commit of a thousand writes, from a mix's hundred, for the thread
    /// to file a burst's at once. The sum of the commits lent would
    /// not, since three of a mix's commits unfiled sum past any burst's
    /// one.
    pub(super) big: u64,
    /// `State::lives` at the commit: the live table the three bounds are
    /// of. A pass runs against whatever state holds that table, since a
    /// landing from the segment thread moves the generation and not the
    /// table; one that finds another table live leaves the work to the
    /// next pass, whose bounds are that table's.
    pub(super) lives: u64,
}

/// The writer's upkeep while it is away from the writer, and the thread
/// it is lent to. The writer lends it at a commit and names later commits
/// while it is away; the thread takes it out, brings it to the last
/// commit named, and puts it back; the writer takes it back whenever
/// something of its own needs it, waiting only while a pass is in
/// flight, and whatever the thread has not begun is the writer's again,
/// untouched.
#[derive(Default)]
pub(super) struct Lend {
    /// Who holds the upkeep, in the `LEND_*` bits: the writer while none
    /// is set; the cell while `LEND_LENT` is and `LEND_BUSY` is not; the
    /// thread while `LEND_BUSY` is. Every hand-over is one operation on
    /// this word, so nothing waits on anything but a pass in flight: the
    /// thread is niced, and a lock the writer took at every commit was a
    /// lock the thread could be preempted holding.
    pub(super) state: crate::sync::AtomicU32,
    /// The upkeep while it is lent and not out: filled by the writer
    /// before it sets `LEND_LENT` and by the thread before it clears
    /// `LEND_BUSY`, emptied by whoever the word hands it to.
    pub(super) cell: std::cell::UnsafeCell<Option<FormsState>>,
    /// The commit named last; only the writer writes it.
    pub(super) to: SeqTo,
    pub(super) thread: std::sync::OnceLock<std::thread::Thread>,
    /// Whoever waits for the end of a pass, woken by the thread when it
    /// puts the upkeep back.
    pub(super) waiter: crate::sync::AtomicPtr<std::thread::Thread>,
    /// How many of the writes lent a commit held to the pace waits to see
    /// filed (`Db::hold_within`), and zero where none waits: for the
    /// thread's fill, which stops for it while fewer are
    /// (`Reader::commit_waits`), and not for one it has told, which may be
    /// long in waking. A waiter of any other kind waits for a pass's end,
    /// its fill with it.
    pub(super) paced: AtomicU64,
    /// A pass that panicked -- a debug assertion in the maintenance, in
    /// the checked profile -- for the writer to raise when it takes the
    /// upkeep back, rather than wait on a thread that has none to give.
    pub(super) panic: AtomicPtr<Box<dyn std::any::Any + Send>>,
    /// For a measurement: passes the thread made, the times the writer
    /// took the upkeep back, the times it waited for a pass in flight,
    /// and the nanoseconds it waited.
    pub(super) passes: AtomicU64,
    /// A test's: the passes the thread has begun, counted as each takes the
    /// upkeep out and before it walks anything; with `passes`, whether a
    /// pass is in flight. Only the thread writes it.
    pub(super) begun: AtomicU64,
    pub(super) takes: AtomicU64,
    pub(super) waits: AtomicU64,
    pub(super) wait_ns: AtomicU64,
    /// Commits that held for their pass, and the nanoseconds they held.
    pub(super) holds: AtomicU64,
    pub(super) hold_ns: AtomicU64,
    /// A test's: of the commits held to the pace, those that found the thread
    /// further behind than that and waited.
    #[cfg(any(test, feature = "testing"))]
    pub(super) held_back: AtomicU64,
    /// A test's: such a wait has no end but the thread's word
    /// (`Db::pace_waits_on`).
    #[cfg(any(test, feature = "testing"))]
    pub(super) waits_on: std::sync::atomic::AtomicBool,
    /// A test's: the waits counted are the test's alone
    /// (`Db::add_upkeep_wait`).
    #[cfg(feature = "testing")]
    pub(super) holds_told: std::sync::atomic::AtomicBool,
    /// For a measurement: the nanoseconds the thread spent in its passes,
    /// which over the writes it filed is what the upkeep costs a write.
    pub(super) busy_ns: AtomicU64,
    /// For a measurement: the nanoseconds of those the thread was on a
    /// core for. The thread runs in the idle class, so the gap to
    /// `busy_ns` is time the machine had something else to run.
    pub(super) cpu_ns: AtomicU64,
    /// `UpkeepTo::lent` of the last commit the thread has filed whole: told
    /// inside its pass, once the commit's writes are in the forms and these
    /// published, and at the pass's end; for the pace's hold
    /// (`Db::hold_within`).
    pub(super) filed: crate::sync::AtomicU64,
    /// For a measurement: passes that found another table live than the
    /// one their commit named, and filed nothing.
    pub(super) skipped: AtomicU64,
    /// The thread's parks, its sleeps with no deadline, and the commits
    /// that woke it from one (`Db::idle_counts`).
    pub(super) parks: AtomicU64,
    pub(super) sleeps: AtomicU64,
    pub(super) wakes: AtomicU64,
    /// The thread's park timeout in microseconds while it is parked
    /// between polls, zero while it is awake: what a commit reads to
    /// wake a thread parked past its alert poll (`Options::upkeep_alert`).
    pub(super) parked_us: std::sync::atomic::AtomicU32,
    /// Whether reads were around at the last hand-over: what the thread
    /// stays alert for (`Options::upkeep_alert`), since a pass beside a
    /// write-only stretch builds forms nobody reads and costs the writer
    /// the lines they share.
    pub(super) alert_hint: std::sync::atomic::AtomicBool,
}

/// The upkeep is away from the writer: in the cell, or out with the
/// thread.
pub(super) const LEND_LENT: u32 = 1;
/// The thread has it out for a pass.
pub(super) const LEND_BUSY: u32 = 2;
/// The writer waits for it back: the thread begins nothing new.
pub(super) const LEND_WANT: u32 = 4;
/// A commit is named that no pass has begun on.
pub(super) const LEND_POSTED: u32 = 8;
/// The thread sleeps with no deadline (`Reader::keep_upkeep`), set by it
/// alone and only over a word with nothing posted, out or wanted: the
/// writer's lend or post that finds it unparks the thread, and the take
/// back keeps it, so that the lend after still finds it. One word for both
/// sides, so neither can miss the other's write: the thread's set fails
/// over a post made first, and a post made after reads the bit.
pub(super) const LEND_ASLEEP: u32 = 16;

// The operations on the word, each a hand-over or an ask, and on the slot of
// whoever waits: functions of their own, for the models of
// `db::loom_models` to run (`a_lent_upkeep_*`) with a cell and a thread of
// the model's.

/// The writer's: the upkeep in the cell, lent with a commit named. Whether
/// the thread sleeps with no deadline, whose bit this takes down.
#[inline(always)]
pub(super) fn lend_out(word: &crate::sync::AtomicU32) -> bool {
    word.swap(LEND_LENT | LEND_POSTED, AtomicOrdering::AcqRel) & LEND_ASLEEP != 0
}

/// The writer's: a later commit named. Whether the thread sleeps, read after
/// the post on the same word: a sleep the thread began before the post shows
/// here, and one after it was refused (`lend_sleeps`).
#[inline(always)]
pub(super) fn lend_posts(word: &crate::sync::AtomicU32) -> bool {
    word.fetch_or(LEND_POSTED, AtomicOrdering::Release);
    word.load(AtomicOrdering::Relaxed) & LEND_ASLEEP != 0
}

/// The sleep's bit taken down, by the writer who wakes the thread and by the
/// thread awake. Whether it was up.
#[inline(always)]
pub(super) fn lend_rouses(word: &crate::sync::AtomicU32) -> bool {
    word.fetch_and(!LEND_ASLEEP, AtomicOrdering::AcqRel) & LEND_ASLEEP != 0
}

/// The writer's: the upkeep taken out of the cell, over the word `s` that
/// named no pass in flight; or not, where the word has moved. The sleep's
/// bit stays for the lend after to find, and a commit no pass has begun on
/// is dropped.
#[inline(always)]
pub(super) fn lend_home(word: &crate::sync::AtomicU32, s: u32) -> bool {
    word.compare_exchange(
        s,
        s & LEND_ASLEEP,
        AtomicOrdering::Acquire,
        AtomicOrdering::Relaxed,
    )
    .is_ok()
}

/// The writer's: the upkeep asked back of the pass in flight, by a waiter
/// already named (`waiter_named`). Whether the pass is still in flight, and
/// will find the waiter as it ends.
#[inline(always)]
pub(super) fn lend_wants(word: &crate::sync::AtomicU32) -> bool {
    word.fetch_or(LEND_WANT, AtomicOrdering::AcqRel) & LEND_BUSY != 0
}

/// The thread's: the upkeep taken out of the cell for a pass, where a commit
/// is named, nothing is out, and the writer is not waiting for it.
#[inline(always)]
pub(super) fn lend_taken(word: &crate::sync::AtomicU32) -> bool {
    let s = word.load(AtomicOrdering::Acquire);
    s == LEND_LENT | LEND_POSTED
        && word
            .compare_exchange(
                s,
                LEND_LENT | LEND_BUSY,
                AtomicOrdering::Acquire,
                AtomicOrdering::Relaxed,
            )
            .is_ok()
}

/// The thread's: the upkeep in the cell again, handed on. Whoever waits is
/// read after it (`waiter_out`).
#[inline(always)]
pub(super) fn lend_back(word: &crate::sync::AtomicU32) {
    word.fetch_and(!LEND_BUSY, AtomicOrdering::AcqRel);
}

/// The thread's: its sleep with no deadline begun, refused over a word that
/// names something to do.
#[inline(always)]
pub(super) fn lend_sleeps(word: &crate::sync::AtomicU32) -> bool {
    let s = word.load(AtomicOrdering::Acquire);
    s & (LEND_POSTED | LEND_BUSY | LEND_WANT | LEND_ASLEEP) == 0
        && word
            .compare_exchange(
                s,
                s | LEND_ASLEEP,
                AtomicOrdering::AcqRel,
                AtomicOrdering::Relaxed,
            )
            .is_ok()
}

/// `t` named as who waits for the end of a pass, in place of one named
/// before.
#[inline(always)]
pub(super) fn waiter_named<T>(slot: &crate::sync::AtomicPtr<T>, t: T) {
    let old = slot.swap(Box::into_raw(Box::new(t)), AtomicOrdering::AcqRel);
    if !old.is_null() {
        // SAFETY: made by `Box::into_raw` here, and swapped out once.
        drop(unsafe { Box::from_raw(old) });
    }
}

/// Whoever waits, taken out of the slot.
#[inline(always)]
pub(super) fn waiter_out<T>(slot: &crate::sync::AtomicPtr<T>) -> Option<T> {
    let p = slot.swap(std::ptr::null_mut(), AtomicOrdering::AcqRel);
    // SAFETY: as in `waiter_named`.
    (!p.is_null()).then(|| *unsafe { Box::from_raw(p) })
}

// SAFETY: the cell is reached only by the holder the state word names,
// and each hand-over is a release by the one side and an acquire by the
// other on that word; `FormsState` is `Send`, which is all a hand-over
// between threads asks of it.
unsafe impl Sync for Lend {}

impl Drop for Lend {
    fn drop(&mut self) {
        drop(self.take_waiter());
        drop(self.take_panic());
    }
}

/// A commit named for the upkeep, as a sequence lock: the writer, its
/// only writer, makes the count odd, stores the fields and makes it even
/// again; the thread takes the fields only between two equal even
/// counts. The writer never waits, and the thread retries only across
/// the few stores of a commit's naming.
#[derive(Default)]
pub(super) struct SeqTo {
    pub(super) seq: AtomicU64,
    pub(super) gen: AtomicU64,
    pub(super) log: AtomicUsize,
    pub(super) len: AtomicUsize,
    pub(super) wm: AtomicU64,
    pub(super) force: std::sync::atomic::AtomicBool,
    pub(super) lent: AtomicU64,
    pub(super) lives: AtomicU64,
    pub(super) big: AtomicU64,
}

impl SeqTo {
    /// The writer's alone.
    pub(super) fn store(&self, to: UpkeepTo) {
        let n = self.seq.load(AtomicOrdering::Relaxed);
        self.seq.store(n + 1, AtomicOrdering::Relaxed);
        std::sync::atomic::fence(AtomicOrdering::Release);
        self.gen.store(to.gen, AtomicOrdering::Relaxed);
        self.log.store(to.log, AtomicOrdering::Relaxed);
        self.len.store(to.len, AtomicOrdering::Relaxed);
        self.wm.store(to.wm, AtomicOrdering::Relaxed);
        self.force.store(to.force, AtomicOrdering::Relaxed);
        self.lent.store(to.lent, AtomicOrdering::Relaxed);
        self.lives.store(to.lives, AtomicOrdering::Relaxed);
        self.big.store(to.big, AtomicOrdering::Relaxed);
        self.seq.store(n + 2, AtomicOrdering::Release);
    }

    pub(super) fn load(&self) -> UpkeepTo {
        let mut spins = 0u32;
        loop {
            let n = self.seq.load(AtomicOrdering::Acquire);
            if n & 1 == 0 {
                let to = UpkeepTo {
                    gen: self.gen.load(AtomicOrdering::Relaxed),
                    log: self.log.load(AtomicOrdering::Relaxed),
                    len: self.len.load(AtomicOrdering::Relaxed),
                    wm: self.wm.load(AtomicOrdering::Relaxed),
                    force: self.force.load(AtomicOrdering::Relaxed),
                    lent: self.lent.load(AtomicOrdering::Relaxed),
                    lives: self.lives.load(AtomicOrdering::Relaxed),
                    big: self.big.load(AtomicOrdering::Relaxed),
                };
                std::sync::atomic::fence(AtomicOrdering::Acquire);
                if self.seq.load(AtomicOrdering::Relaxed) == n {
                    return to;
                }
            }
            // The writer is between its stores; preempted there, it is
            // given the core rather than spun against.
            spins += 1;
            if spins.is_multiple_of(64) {
                std::thread::yield_now();
            } else {
                std::hint::spin_loop();
            }
        }
    }
}

/// How long the upkeep thread sleeps between looks, from the shortest
/// after a pass to the longest, doubling while nothing is lent. A commit
/// wakes it only for a batch of `UPKEEP_WAKE_WRITES` or more: a wake is
/// a futex call and an interrupt to an idle core, on this guest a VM exit
/// paid by the waking thread, and the keeper's commits paid 12-23% of
/// ycsb-A for one each. A batch smaller than that waits for the poll, or
/// for the read that takes the upkeep back and files it itself.
pub(super) const UPKEEP_POLL_MIN: std::time::Duration = std::time::Duration::from_micros(100);
pub(super) const UPKEEP_POLL_MAX: std::time::Duration = std::time::Duration::from_millis(20);
/// How long after its last pass or hand-over the upkeep thread stays alert
/// (`Options::upkeep_alert`); the longest it parks for while it is, is
/// `UPKEEP_ALERT_POLL_US`.
pub(super) const UPKEEP_ALERT: std::time::Duration = std::time::Duration::from_millis(100);
/// The longest the alert thread parks for, in microseconds: how soon
/// after a lent batch it files and builds, against how often its passes
/// re-read the entries the writer is rewriting, each re-read an ownership
/// the writer's next update pays for.
pub(super) const UPKEEP_ALERT_POLL_US: u32 = 200;
pub(super) const UPKEEP_WAKE_WRITES: usize = 256;
/// How long a commit waits for the thread to come within the backlog it is
/// held to, where the thread trails by no more than `PACE_SHARES` of it: the
/// commit then goes on, and the next one waits in its turn.
pub(super) const PACE_WAIT_MOST: std::time::Duration = std::time::Duration::from_millis(50);
/// How many times over the backlog a commit is held to the thread may trail
/// for the commit to go on after `PACE_WAIT_MOST`. Past it a commit waits
/// for the thread for as long as the pace may hold the writer (`PaceLeft`).
pub(super) const PACE_SHARES: u64 = 4;
/// How long the upkeep thread finds nothing lent to file before it sleeps
/// until a lend or a post wakes it (`LEND_ASLEEP`).
pub(super) const UPKEEP_IDLE_AFTER: std::time::Duration = std::time::Duration::from_secs(1);

/// The share of a partition's pages, in percent, the page cache holds for
/// the builder ahead to build its blocks out of core
/// (`Reader::ahead_partition_resident`): without the gate the builder read
/// every dirtied block from pages the bound had pushed out, 69,000-83,000
/// major faults a sweep against 31,000.
pub(super) const AHEAD_RESIDENT_PCT: u32 = 90;

/// The weight the syncing pace's model (`PaceRuns`) gives the scan's wait
/// against the commit's: the suite's `weighted_ms`, which trades a burst
/// against the pass after it, counts the pass twice.
pub(super) const PACE_READ_WEIGHT: u64 = 2;

/// The counts `PaceRuns` keeps of the runs between scans, by their commits:
/// the last is shared by the runs of this many and more.
pub(super) const PACE_RUN_HIST: usize = 64;

/// The runs of syncing commits between scans, for the syncing pace's
/// hold (`Options::upkeep_pace_syncs_bp`): the run in progress, whether reads
/// were around at its first commit, and how many of the runs that were
/// ended after each count of commits.
pub(super) struct PaceRuns {
    pub(super) len: u32,
    pub(super) live: bool,
    pub(super) ended: [u32; PACE_RUN_HIST],
}

impl Default for PaceRuns {
    fn default() -> Self {
        PaceRuns {
            len: 0,
            live: false,
            ended: [0; PACE_RUN_HIST],
        }
    }
}

impl PaceRuns {
    /// A commit: the first of a run where a scan came since the commit
    /// before, which ends the run before it, or the run's next.
    pub(super) fn note(&mut self, scanned: bool, around: bool) {
        if scanned || self.len == 0 {
            if self.live && self.len > 0 {
                let at = (self.len as usize).min(PACE_RUN_HIST) - 1;
                self.ended[at] = self.ended[at].saturating_add(1);
            }
            self.len = 1;
            self.live = around;
        } else {
            self.len = self.len.saturating_add(1);
        }
    }

    /// The odds that the run ends at the commit just noted, as the
    /// runs that ended there and the runs that reached it, each with the
    /// uniform prior's one and two added; from the last count, which the
    /// longer runs share, none is known to have ended there.
    pub(super) fn ends_here(&self) -> (u64, u64) {
        let k = self.len.max(1) as usize;
        let at = k.min(PACE_RUN_HIST) - 1;
        let reached: u64 = self.ended[at..].iter().map(|&n| u64::from(n)).sum();
        let ended = if k >= PACE_RUN_HIST {
            0
        } else {
            u64::from(self.ended[at])
        };
        (ended + 1, reached + 2)
    }

    /// Whether holding the commit just noted for its batch's filing pays:
    /// the weighted probability that a scan comes next passes one.
    pub(super) fn hold_pays(&self) -> bool {
        let (ended, reached) = self.ends_here();
        PACE_READ_WEIGHT * ended > reached
    }
}

/// How long the pace may hold the writer in all before it lets it be. With
/// `PACE_HELD_PART` of the time coming back, the most that a burst over a
/// hundredth, a tenth or all of three million keys took ahead of it at any of
/// its commits was 0.54 s (`docs/measurements.md`, "A syncing commit paced in
/// core"): near twice that, so that none is let go before its end.
pub(super) const PACE_HELD_MOST: std::time::Duration = std::time::Duration::from_secs(1);
/// The part of the time gone by that the pace is given back to hold the
/// writer for, one in this many: a burst over every key is held for an eighth
/// to a third of its time.
pub(super) const PACE_HELD_PART: u32 = 4;

/// What the pace may still hold the writer (`Db::hold_within`).
///
/// A burst is held so that the scan after it finds its writes filed. Beside a
/// handle that scans without a pause no burst ends, and the writer would be
/// held for as long as the thread files (`docs/measurements.md`, "A syncing
/// commit paced in core"). So the waits are paid for out of `PACE_HELD_MOST`,
/// which the time gone by fills again at one part in `PACE_HELD_PART`. Spent,
/// the writer is held for nothing until it is full and the thread is near
/// again, since a wait for a thread far behind is as long as all it has to
/// file.
pub(super) struct PaceLeft {
    left: std::time::Duration,
    at: Option<std::time::Instant>,
    pub(super) spent: bool,
}

impl Default for PaceLeft {
    fn default() -> Self {
        PaceLeft {
            left: PACE_HELD_MOST,
            at: None,
            spent: false,
        }
    }
}

impl PaceLeft {
    /// How long a commit may be held at `now`, with the thread `near` or not.
    pub(super) fn at(&mut self, now: std::time::Instant, near: bool) -> std::time::Duration {
        let gone = now.saturating_duration_since(self.at.replace(now).unwrap_or(now));
        self.left = (self.left + gone / PACE_HELD_PART).min(PACE_HELD_MOST);
        if self.spent && near && self.left == PACE_HELD_MOST {
            self.spent = false;
        }
        if self.spent {
            return std::time::Duration::ZERO;
        }
        self.left
    }

    /// The time gone by counted from `at`, for a test.
    #[cfg(test)]
    pub(super) fn since(&mut self, at: std::time::Instant) {
        self.at = Some(at);
    }

    /// A commit was held for `held`.
    pub(super) fn held(&mut self, held: std::time::Duration) {
        self.left = self.left.saturating_sub(held);
        self.spent |= self.left.is_zero();
    }
}

#[cfg(test)]
mod merge_join_tests {
    use super::{merge_keys, merge_ranks, MergeRest, NoRest, Result};
    use crate::blob::Blob;
    use crate::bytes::MmapBytes;
    use crate::db::merge::{ORDERED, ORDERED_HERE};
    use std::path::Path;

    /// A rest every `self.0` steps, so the walk asks again for the keys it
    /// holds as a store under a cipher's does.
    #[derive(Clone, Copy)]
    struct Every(usize);

    impl MergeRest for Every {
        fn step(self, steps: usize) -> bool {
            steps.is_multiple_of(self.0)
        }
        fn unheld<T>(self, wait: impl FnOnce() -> T) -> T {
            wait()
        }
        fn open_input(self, _path: &Path) -> Result<MmapBytes> {
            unreachable!("the walk opens nothing")
        }
    }

    /// A merge's window ahead is split among the inputs the walk is in
    /// (`MergeAhead::share`): two ranges of two inputs each, the second
    /// range's inputs not yet reached while the first's are read, so each
    /// of the first two asks half the window and not a quarter; the
    /// second range's asks half again once the first's have left.
    #[test]
    fn a_merges_window_is_split_among_the_inputs_the_walk_is_in() {
        let len = 64u64 << 20;
        let window = 4u64 << 20;
        let region = |i: u64| super::AheadRegion {
            at: i * len,
            asked_to: i * len,
            end: (i + 1) * len,
            window: 0,
        };
        let mut a = super::MergeAhead {
            recs: (0..4).map(region).collect(),
            dirs: (0..4).map(region).collect(),
            ranks: vec![1024; 4],
            window,
            shares: true,
            lens: vec![len; 4],
            live: vec![0; 4],
            live_total: 0,
            asks: 0,
            bytes: 0,
            counts: None,
        };
        a.share(0, 0);
        a.share(1, 0);
        assert_eq!((a.recs[0].window, a.recs[1].window), (window, window / 2));
        a.share(0, 64);
        assert_eq!(
            a.recs[0].window,
            window / 2,
            "half, beside the other one in"
        );
        assert_eq!(a.live_total, 2 * len, "both in, past their first look");
        a.share(0, 1024 - 64);
        assert_eq!(a.live_total, len, "the first left at its last look");
        a.share(1, 1024 - 64);
        assert_eq!(a.live_total, 0, "both left at their last look");
        a.share(2, 0);
        a.share(3, 0);
        assert_eq!(a.recs[3].window, window / 2, "the second range's half");
        assert_eq!(a.dirs[3].window, window / 2);
    }

    type Walk = Vec<(Vec<u8>, Vec<(usize, usize)>)>;

    /// The walk as it was before inputs joined at their first key: every
    /// input's key compared at every step, the minimum's inputs in input
    /// order.
    fn linear(inputs: &[Vec<Vec<u8>>]) -> Walk {
        let mut rank = vec![0usize; inputs.len()];
        let mut out = Vec::new();
        loop {
            let mut min: Option<&[u8]> = None;
            let mut tied: Vec<(usize, usize)> = Vec::new();
            for (i, keys) in inputs.iter().enumerate() {
                let Some(k) = keys.get(rank[i]).map(Vec::as_slice) else {
                    continue;
                };
                match min.map(|m| k.cmp(m)) {
                    None | Some(std::cmp::Ordering::Less) => {
                        min = Some(k);
                        tied.clear();
                        tied.push((i, rank[i]));
                    }
                    Some(std::cmp::Ordering::Equal) => tied.push((i, rank[i])),
                    Some(std::cmp::Ordering::Greater) => {}
                }
            }
            let Some(k) = min else {
                return out;
            };
            out.push((k.to_vec(), tied.clone()));
            for &(i, _) in &tied {
                rank[i] += 1;
            }
        }
    }

    fn rng(state: &mut u64) -> u64 {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        *state
    }

    /// Inputs of one of four shapes: disjoint ranges in a shuffled input
    /// order, the shape a flush's compaction over many ranges has; random
    /// keys overlapping everywhere; ranges that overlap their neighbours;
    /// and runs of one key many inputs hold. Keys from the whole of the
    /// type: the empty key and keys of 0xff among them.
    fn inputs(seed: u64) -> Vec<Vec<Vec<u8>>> {
        let mut st = seed | 1;
        let n = (rng(&mut st) % 24) as usize + 1;
        let shape = rng(&mut st) % 4;
        let mut ins: Vec<std::collections::BTreeSet<Vec<u8>>> = vec![Default::default(); n];
        let span = 40u64;
        for (i, set) in ins.iter_mut().enumerate() {
            let count = rng(&mut st) % 30;
            for _ in 0..count {
                let x = match shape {
                    0 => (i as u64 * 7 % n as u64) * span + rng(&mut st) % span,
                    1 => rng(&mut st) % (span * 4),
                    2 => i as u64 * span / 2 + rng(&mut st) % span,
                    _ => rng(&mut st) % 3,
                };
                let k = match x % 11 {
                    0 if x < span => Vec::new(),
                    1 => vec![0xff; 1 + (x % 5) as usize],
                    _ => format!("k{x:06}").into_bytes(),
                };
                set.insert(k);
            }
        }
        ins.into_iter().map(|s| s.into_iter().collect()).collect()
    }

    /// The inputs written as segments under `dir`, each open.
    fn written(dir: &Path, ins: &[Vec<Vec<u8>>]) -> Vec<Blob<MmapBytes>> {
        let mut maps = Vec::new();
        for (i, keys) in ins.iter().enumerate() {
            let path = dir.join(format!("in-{i}.sup"));
            let mut w = crate::db::SegmentWriter::create(&path, &Default::default()).unwrap();
            for k in keys {
                w.begin(k).unwrap();
                w.value(b"v");
                w.end().unwrap();
            }
            w.finish(1).unwrap();
            // SAFETY: the test's own file, written whole above and left
            // as it is while the walks read it.
            maps.push(Blob::open(unsafe { MmapBytes::open(&path) }.unwrap()).unwrap());
        }
        maps
    }

    fn walk_both(maps: &[Blob<MmapBytes>], rest: Option<usize>) -> (Walk, Walk) {
        let blobs: Vec<&Blob<MmapBytes>> = maps.iter().collect();
        let ords = vec![None; blobs.len()];
        let mut by_ranks = Walk::new();
        let mut by_keys = Walk::new();
        let mut ranks = |k: &[u8], t: &[(usize, usize)]| {
            by_ranks.push((k.to_vec(), t.to_vec()));
            Ok(())
        };
        let mut keys = |k: &[u8], t: &[(usize, usize)]| {
            by_keys.push((k.to_vec(), t.to_vec()));
            Ok(())
        };
        match rest {
            None => {
                merge_ranks(&blobs, NoRest, &mut ranks).unwrap();
                merge_keys(&blobs, &ords, NoRest, &mut keys).unwrap();
            }
            Some(every) => {
                merge_ranks(&blobs, Every(every), &mut ranks).unwrap();
                merge_keys(&blobs, &ords, Every(every), &mut keys).unwrap();
            }
        }
        (by_ranks, by_keys)
    }

    /// The walks that join inputs at their first key give every key, with
    /// the same inputs at the same ranks in the same order, as the walk
    /// that compared every input at every key, over inputs of every shape,
    /// with and without rests, and wherever the ordered walk takes them over.
    #[test]
    fn a_walk_that_joins_inputs_at_their_first_key_is_the_walk_over_every_input() {
        let dir = crate::scratch::path("merge-joins");
        let _ = std::fs::remove_dir_all(&dir);
        crate::db::vault::leave_unsynced(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut shapes = [0usize; 4];
        let mut handed = [0usize; 3];
        for seed in 1..=400u64 {
            let ins = inputs(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
            let want = linear(&ins);
            let maps = written(&dir, &ins);
            // Handed to the ordered walk as the first input joins, as the
            // fifth does, and at none.
            for from in [1, 5, usize::MAX] {
                for rest in [None, Some(1), Some(3)] {
                    ORDERED_HERE.set((from, 0));
                    let (ranks, keys) = walk_both(&maps, rest);
                    handed[usize::from(from > 1) + usize::from(from > 5)] += ORDERED_HERE.get().1;
                    let at = format!("seed {seed}, rest {rest:?}, ordered from {from}");
                    assert_eq!(ranks, want, "{at}: merge_ranks");
                    assert_eq!(keys, want, "{at}: merge_keys");
                }
            }
            ORDERED_HERE.set((ORDERED, 0));
            let mut st = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
            rng(&mut st);
            shapes[(rng(&mut st) % 4) as usize] += 1;
        }
        assert!(
            shapes.iter().all(|&c| c > 0),
            "every shape drawn: {shapes:?}"
        );
        assert!(
            handed[0] > handed[1] && handed[1] > 0 && handed[2] == 0,
            "walks handed on, by where: {handed:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The rest of a merge under a cipher whose cache is made to give back
    /// all it can each time the hold is let go: at every `every`th step, and
    /// where the walk's callback asks.
    #[cfg(all(target_os = "linux", feature = "cipher", feature = "testing"))]
    #[derive(Clone, Copy)]
    struct GivesBack<'a> {
        hold: &'a crate::db::pager::Hold,
        pager: &'a crate::db::pager::Pager,
        room: &'a std::sync::atomic::AtomicU64,
        most: u64,
        every: usize,
    }

    #[cfg(all(target_os = "linux", feature = "cipher", feature = "testing"))]
    impl MergeRest for GivesBack<'_> {
        fn step(self, steps: usize) -> bool {
            if steps.is_multiple_of(self.every) {
                self.unheld(|| ());
            }
            self.hold.step(steps)
        }
        fn unheld<T>(self, wait: impl FnOnce() -> T) -> T {
            use std::sync::atomic::Ordering::SeqCst;
            self.hold.idle(|| {
                self.room.store(0, SeqCst);
                crate::bytes::wait_for("the cache given back", || self.pager.held() == 0);
                self.room.store(self.most, SeqCst);
                wait()
            })
        }
        fn open_input(self, path: &Path) -> Result<MmapBytes> {
            self.hold.open_input(path)
        }
    }

    /// `n` segments of `keys` keys in all in the store at `dir`, each key in
    /// the inputs `of` says, with values of `value` bytes, and their
    /// envelopes made where the store is under a cipher.
    #[cfg(all(target_os = "linux", feature = "cipher", feature = "testing"))]
    fn segments(
        dir: &Path,
        n: usize,
        keys: usize,
        value: usize,
        of: impl Fn(usize, usize) -> bool,
    ) -> Vec<std::path::PathBuf> {
        let make = |i: usize| {
            let name = format!("par-{:08}-{:016}--.sup", 900 + i, 1);
            let path = dir.join(&name);
            let mut w = crate::db::SegmentWriter::create(&path, &Default::default()).unwrap();
            for k in (0..keys).filter(|&k| of(i, k)) {
                w.begin(&numbered(k)).unwrap();
                w.value(&vec![k as u8; value]);
                w.end().unwrap();
            }
            w.finish(1).unwrap();
            crate::db::vault::persist(dir, || vec![(name, None)]).unwrap();
            path
        };
        (0..n).map(make).collect()
    }

    #[cfg(all(target_os = "linux", feature = "cipher", feature = "testing"))]
    fn numbered(k: usize) -> Vec<u8> {
        format!("key-{k:012}").into_bytes()
    }

    /// A number of `k`'s own, for the input that holds it: an input's next
    /// key is among the others' at no one place.
    #[cfg(all(target_os = "linux", feature = "cipher", feature = "testing"))]
    fn mixed(k: usize) -> usize {
        ((k as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 33) as usize
    }

    /// A merge under a cipher asks again for every key it holds across a
    /// rest, and for those it holds across its callback, which lets go of the
    /// merge's hold as an output ends: the cache gives back all of it there,
    /// and the walk goes on at the right key with its inputs in order. With
    /// all the inputs read through the cache, and with most beside it.
    #[test]
    #[cfg(all(target_os = "linux", feature = "cipher", feature = "testing"))]
    fn a_walk_goes_on_past_what_its_hold_let_go_of() {
        use crate::db::{vault, Db, Encryption, Options, Upkeep};
        const INPUTS: usize = 24;
        const KEYS: usize = 60_000;
        // One key in 97 is in every input.
        let all = |k: usize| k.is_multiple_of(97);
        for most in [32u64 << 20, 1 << 20] {
            let dir = crate::scratch::path(&format!("merge-let-{most}"));
            let _ = std::fs::remove_dir_all(&dir);
            let room = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(most));
            let said = room.clone();
            let cipher = vault::tests::cipher(3)
                .cache_room(move |_| Some(said.load(std::sync::atomic::Ordering::SeqCst)));
            let opts = Options {
                encryption: Encryption::Cipher(cipher),
                upkeep: Upkeep::Inline,
                ..Options::default()
            };
            let db = Db::create(&dir, opts).unwrap();
            let pager = db.shared.pager.clone().unwrap();
            let paths = segments(&db.dir, INPUTS, KEYS, 90, |i, k| {
                mixed(k) % INPUTS == i || all(k)
            });
            for from in [1, ORDERED, usize::MAX] {
                ORDERED_HERE.set((from, 0));
                // Not the budget the walk before left to be read again.
                crate::bytes::wait_for("the room read", || pager.budget() == most);
                let hold = pager.hold();
                let rest = GivesBack {
                    hold: &hold,
                    pager: &pager,
                    room: &room,
                    most,
                    every: 7_001,
                };
                let open =
                    |p: &std::path::PathBuf| Blob::open(rest.open_input(p).unwrap()).unwrap();
                let maps: Vec<_> = paths.iter().map(open).collect();
                let blobs: Vec<&Blob<MmapBytes>> = maps.iter().collect();
                let mut at = 0;
                merge_ranks(&blobs, rest, |k, tied| {
                    assert_eq!(k, numbered(at), "ordered from {from}");
                    let of = if all(at) { INPUTS } else { 1 };
                    assert_eq!(tied.len(), of, "ordered from {from}, key {at}");
                    assert!(tied.is_sorted(), "ordered from {from}, key {at}");
                    if at.is_multiple_of(4_999) {
                        rest.unheld(|| ());
                    }
                    at += 1;
                    Ok(())
                })
                .unwrap();
                assert_eq!(at, KEYS);
                assert_eq!(ORDERED_HERE.get().1, usize::from(from <= INPUTS));
            }
            ORDERED_HERE.set((ORDERED, 0));
            let streamed = pager.counts().streamed > 0;
            assert_eq!(streamed, most < 32 << 20, "premise: read beside the cache");
            drop(db);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// The nanoseconds a key of the walk that compares every input and of
    /// the ordered one, over real segments past the processor's caches, in
    /// the clear and under a cipher, the keys spread evenly over the inputs
    /// and seven of eight in one: what `ORDERED` is read from.
    #[test]
    #[cfg(all(target_os = "linux", feature = "cipher", feature = "testing"))]
    #[ignore = "a measurement: run it by name with --release --ignored --nocapture"]
    fn the_two_walks_by_the_clock() {
        use crate::db::{vault, Db, Encryption, Options, Upkeep};
        const KEYS: usize = 1_500_000;
        for (enc, thin) in [(false, false), (false, true), (true, false), (true, true)] {
            for n in [2usize, 4, 6, 8, 12, 16, 64] {
                let dir = crate::scratch::path("walks");
                let _ = std::fs::remove_dir_all(&dir);
                let mut opts = Options {
                    upkeep: Upkeep::Inline,
                    ..Options::default()
                };
                if enc {
                    let cipher = vault::tests::cipher(3).cache_bytes(2 << 30);
                    opts.encryption = Encryption::Cipher(cipher);
                }
                let db = Db::create(&dir, opts).unwrap();
                let paths = segments(&db.dir, n, KEYS, 100, |i, k| {
                    let r = mixed(k);
                    let input = match thin {
                        false => r % n,
                        true if !r.is_multiple_of(8) => 0,
                        true => 1 + (r >> 4) % (n - 1),
                    };
                    input == i
                });
                let _hold = db.shared.pager.as_ref().map(|p| p.hold());
                let open = |p: &std::path::PathBuf| Blob::open(vault::map(p).unwrap()).unwrap();
                let maps: Vec<_> = paths.iter().map(open).collect();
                let blobs: Vec<&Blob<MmapBytes>> = maps.iter().collect();
                let mut took = [vec![], vec![]];
                for _ in 0..7 {
                    for (from, took) in [usize::MAX, 1].into_iter().zip(&mut took) {
                        ORDERED_HERE.set((from, 0));
                        let began = std::time::Instant::now();
                        let mut sum = 0;
                        merge_ranks(&blobs, NoRest, |k, tied| {
                            sum += usize::from(k[k.len() - 1]) + tied.len();
                            Ok(())
                        })
                        .unwrap();
                        std::hint::black_box(sum);
                        took.push(began.elapsed().as_nanos() as f64 / KEYS as f64);
                    }
                }
                let [all, ordered] = took.map(|mut t| {
                    t.sort_by(f64::total_cmp);
                    t[3]
                });
                println!("cipher {enc} thin {thin} inputs {n}: all {all:.0} ordered {ordered:.0} ns a key");
                drop(maps);
                drop(_hold);
                drop(db);
                let _ = std::fs::remove_dir_all(&dir);
            }
        }
        ORDERED_HERE.set((ORDERED, 0));
    }
}

#[cfg(test)]
mod frozen_bytes_tests {
    use super::Db;

    /// `Options::frozen_bytes` resolved: zero is an eighth of the memory
    /// available and no bound where that cannot be read, and anything
    /// else is itself whatever the memory, `usize::MAX` among them.
    #[test]
    fn the_frozen_tables_bound_is_an_eighth_of_the_memory_available() {
        assert_eq!(Db::frozen_bytes_of(0, Some(1 << 30)), 128 << 20);
        assert_eq!(Db::frozen_bytes_of(0, Some(1342177280)), 167772160);
        assert_eq!(Db::frozen_bytes_of(0, None), u64::MAX);
        assert_eq!(
            Db::frozen_bytes_of(usize::MAX, Some(1 << 30)),
            usize::MAX as u64
        );
        assert_eq!(Db::frozen_bytes_of(usize::MAX, None), usize::MAX as u64);
        assert_eq!(Db::frozen_bytes_of(1, Some(1 << 30)), 1);
        assert_eq!(Db::frozen_bytes_of(7 << 20, None), 7 << 20);
    }
}

#[cfg(test)]
mod copy_build_tests {
    use super::{CachedBlock, CopyBuild};

    /// A build fed `entries`, each a key with its values, as the builders
    /// feed one: an entry opened at a key, its values pushed, and closed at
    /// the next key or the end.
    fn build(entries: &[(&[u8], &[&[u8]])], packed: bool) -> CachedBlock {
        let mut b = CopyBuild::new(super::KeySeq(7), (64, 256, 8), packed, usize::MAX);
        let mut open = false;
        for (k, vals) in entries {
            if open {
                b.end();
            }
            b.begin(k);
            open = true;
            for v in vals.iter() {
                b.push(v);
            }
        }
        if open {
            b.end();
        }
        b.finish().expect("no bound to pass")
    }

    /// What a copy holds, read through the accessors either shape answers.
    fn read(c: &CachedBlock) -> Vec<(Vec<u8>, Vec<Vec<u8>>)> {
        (0..c.len())
            .map(|i| {
                let mut vals = Vec::new();
                c.values_i(i, |v| vals.push(v.to_vec()));
                (c.key_i(i).to_vec(), vals)
            })
            .collect()
    }

    fn held(entries: &[(&[u8], &[&[u8]])], packs: bool) {
        let want: Vec<(Vec<u8>, Vec<Vec<u8>>)> = entries
            .iter()
            .map(|(k, vs)| (k.to_vec(), vs.iter().map(|v| v.to_vec()).collect()))
            .collect();
        let plain = build(entries, false);
        assert!(plain.fixed.is_none());
        assert_eq!(read(&plain), want, "the three buffers");
        let packed = build(entries, true);
        assert_eq!(packed.fixed.is_some(), packs, "packed: {entries:?}");
        assert_eq!(read(&packed), want, "the build under the stream");
        if packs {
            assert!(packed.keys.is_empty() && packed.ents.is_empty());
            let stride: usize = entries[0].0.len() + entries[0].1[0].len();
            assert_eq!(packed.vals.len(), entries.len() * stride);
        }
        // Walked from every entry on, for every count: what the accessors
        // read there, an entry with no value no key of the count.
        for c in [&plain, &packed] {
            for i in 0..=want.len() {
                for most in (0..=want.len() + 1).chain([usize::MAX]) {
                    let (mut keys, mut pairs) = (0, Vec::new());
                    for (k, vs) in &want[i..] {
                        if keys >= most {
                            break;
                        }
                        pairs.extend(vs.iter().map(|v| (k.clone(), v.clone())));
                        keys += usize::from(!vs.is_empty());
                    }
                    let mut got = Vec::new();
                    let n = c.walk(i, most, &mut |k: &[u8], v: &[u8]| {
                        got.push((k.to_vec(), v.to_vec()));
                    });
                    assert_eq!((n, got), (keys, pairs), "from {i}, {most} at the most");
                }
            }
        }
        // Unpacked, the stream is the three buffers the plain build made,
        // byte for byte; and a search answers alike in either shape.
        let mut un = packed.clone();
        un.unpack();
        assert!(un.fixed.is_none());
        assert_eq!(
            (&un.keys, &un.vals, &un.ents),
            (&plain.keys, &plain.vals, &plain.ents)
        );
        for (k, _) in entries {
            assert_eq!(packed.lower_bound(k), plain.lower_bound(k));
            let mut past = k.to_vec();
            past.push(0);
            assert_eq!(packed.lower_bound(&past), plain.lower_bound(&past));
        }
        assert_eq!(packed.lower_bound(b""), 0);
    }

    #[test]
    fn records_of_one_shape_are_one_stream() {
        held(
            &[
                (b"k01", &[b"aaaa"]),
                (b"k02", &[b"bbbb"]),
                (b"k03", &[b"cccc"]),
            ],
            true,
        );
        held(&[(b"k01", &[b"aaaa"])], true);
        // A key of no bytes with a value, and keys with a value of none.
        held(&[(b"", &[b"aaaa"])], true);
        held(&[(b"k1", &[b""]), (b"k2", &[b""])], true);
    }

    #[test]
    fn an_entry_of_another_shape_makes_the_three_buffers() {
        let a: &[u8] = b"aaaa";
        // A key of another length: the first, one inside, the last.
        held(&[(b"k1", &[a]), (b"k02", &[a]), (b"k03", &[a])], false);
        held(&[(b"k01", &[a]), (b"k2", &[a]), (b"k03", &[a])], false);
        held(&[(b"k01", &[a]), (b"k02", &[a]), (b"k3", &[a])], false);
        // A value of another length.
        held(
            &[(b"k01", &[b"aaa"]), (b"k02", &[a]), (b"k03", &[a])],
            false,
        );
        held(
            &[(b"k01", &[a]), (b"k02", &[b"aaaaa"]), (b"k03", &[a])],
            false,
        );
        held(&[(b"k01", &[a]), (b"k02", &[a]), (b"k03", &[b""])], false);
        // Two values, of the records' length and of half of it each less
        // the length word, which is as many bytes of run as one value's.
        held(&[(b"k01", &[a, a]), (b"k02", &[a]), (b"k03", &[a])], false);
        held(&[(b"k01", &[a]), (b"k02", &[a, a]), (b"k03", &[a])], false);
        held(&[(b"k01", &[a]), (b"k02", &[a]), (b"k03", &[a, a])], false);
        held(
            &[(b"k01", &[b"12345678"]), (b"k02", &[b"12", b"34"])],
            false,
        );
        // A key with no value: the first, one inside, the last, the only.
        held(&[(b"k01", &[]), (b"k02", &[a]), (b"k03", &[a])], false);
        held(&[(b"k01", &[a]), (b"k02", &[]), (b"k03", &[a])], false);
        held(&[(b"k01", &[a]), (b"k02", &[a]), (b"k03", &[])], false);
        held(&[(b"k01", &[])], false);
        // A record of no bytes has no stride to count the entries by.
        held(&[(b"", &[b""])], false);
        // And no entry at all.
        held(&[], false);
    }
}

#[cfg(test)]
mod pace_runs_tests {
    use super::*;

    /// The writer is held for `PACE_HELD_MOST` and a quarter of the time that
    /// goes by, and spent, for nothing until all of it is there and the thread
    /// is near.
    #[test]
    fn the_pace_holds_the_writer_for_a_part_of_the_time() {
        let ms = std::time::Duration::from_millis;
        let t = std::time::Instant::now();
        let mut p = PaceLeft::default();
        assert_eq!(p.at(t, false), ms(1000), "whole at first, near or not");
        p.held(ms(600));
        assert_eq!(p.at(t + ms(400), false), ms(500));
        p.held(ms(499));
        assert_eq!(p.at(t + ms(400), true), ms(1), "not spent yet");
        p.held(ms(30));
        assert_eq!(p.at(t + ms(400), true), ms(0));
        assert_eq!(p.at(t + ms(4396), true), ms(0), "not all of it is back");
        assert_eq!(p.at(t + ms(4400), false), ms(0), "the thread is far");
        assert_eq!(p.at(t + ms(9000), true), ms(1000), "and no more than all");
        p.held(ms(1));
        assert_eq!(p.at(t + ms(9000), false), ms(999), "far, and not spent");
    }

    /// With nothing on record the odds are the prior's even ones, and an
    /// even chance weighted twice does not pass one: no hold. One run of a
    /// single commit between scans makes the next first commit a hold; its
    /// run's second commit, at a count no run has reached, is not. A run
    /// begun with reads away is not counted, and a run longer than the
    /// counts kept apart is known to have reached every one of them.
    #[test]
    fn the_odds_a_run_ends_at_a_commit_come_from_the_runs_before() {
        let mut r = PaceRuns::default();
        r.note(true, true);
        assert_eq!(r.ends_here(), (1, 2));
        assert!(!r.hold_pays(), "no history: even odds do not pay");
        r.note(true, true);
        assert_eq!(r.ends_here(), (2, 3), "one run of one commit on record");
        assert!(r.hold_pays());
        r.note(false, true);
        assert_eq!(r.ends_here(), (1, 2), "no run on record reached two");
        assert!(!r.hold_pays());
        // That run of two ends at the next scan; a run begun with reads
        // away is not recorded when it ends.
        r.note(true, false);
        assert_eq!(r.ended[1], 1);
        r.note(true, true);
        assert_eq!(
            r.ended[0], 1,
            "the run begun with reads away is not counted"
        );
        assert_eq!(
            r.ends_here(),
            (2, 4),
            "of two runs that reached one, one ended there"
        );
        assert!(
            !r.hold_pays(),
            "a half chance weighted twice is not more than one"
        );
        for _ in 0..PACE_RUN_HIST + 3 {
            r.note(false, true);
        }
        r.note(true, true);
        assert_eq!(
            r.ended[PACE_RUN_HIST - 1],
            1,
            "a long run shares the last count"
        );
        for _ in 0..PACE_RUN_HIST + 3 {
            r.note(false, true);
        }
        assert_eq!(
            r.ends_here(),
            (1, 3),
            "past the counts kept apart, none ended here"
        );
    }

    /// Runs longer than the counts kept apart share the last count and
    /// ended at none known: the commit that comes to it is held no more
    /// than the ones before and after. A run that ended one short of it is
    /// known to have.
    #[test]
    fn long_runs_are_not_expected_to_end_at_the_last_count() {
        let after = |runs: [usize; 2], at: usize| {
            let mut r = PaceRuns::default();
            for n in runs.into_iter().chain([at]) {
                for k in 0..n {
                    r.note(k == 0, true);
                }
            }
            r.hold_pays()
        };
        for at in PACE_RUN_HIST - 1..=PACE_RUN_HIST + 1 {
            assert!(!after([PACE_RUN_HIST + 6; 2], at), "at {at}");
        }
        assert!(after([PACE_RUN_HIST - 1; 2], PACE_RUN_HIST - 1));
    }

    /// The same of a store's syncing commits: after two runs of eighty
    /// between scans, none of the next eighty waits with the thread's pass
    /// held, since each holds for no more than the batches that may stand
    /// unfiled, which are more than the eighty.
    #[test]
    fn a_stores_long_runs_hold_no_commit_for_the_whole_backlog() {
        let d = crate::scratch::path("pace-long-runs");
        let _ = std::fs::remove_dir_all(&d);
        let mut db = Db::create(
            &d,
            Options {
                upkeep: Upkeep::Background(1),
                sync: SyncPolicy::Always,
                upkeep_pace_syncs_bp: 10_000,
                ..Options::default()
            },
        )
        .unwrap();
        for i in 0..2_000u32 {
            db.put(&i.to_be_bytes(), b"v");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        // The flush is answered before its landing, and a scan before the
        // landing ends no run.
        db.settle().unwrap();
        let held_back = |db: &Db| db.shared.upkeep.held_back.load(AtomicOrdering::Relaxed);
        let mut held = Vec::new();
        for run in 0..3 {
            db.scan(b"", 1, |_, _| ()).unwrap();
            db.hold_upkeep_pass(run == 2);
            let waited = held_back(&db);
            for k in 1..=80u32 {
                db.put(&k.to_be_bytes(), b"w");
                let holds = |db: &Db| db.shared.upkeep.holds.load(AtomicOrdering::Relaxed);
                let before = holds(&db);
                db.commit().unwrap();
                assert_eq!(db.pace_runs.len, k, "premise: one run a scan");
                assert_eq!(holds(&db) - before, 1, "commit {k} is paced");
                if db.pace_runs.hold_pays() {
                    held.push(k);
                }
            }
            if run == 2 {
                assert_eq!(held_back(&db), waited, "a commit waited for the pass");
            }
        }
        assert!(db.upkeep_behind() >= 80, "premise: the pass was held");
        db.hold_upkeep_pass(false);
        assert_eq!(db.pace_runs.ended[PACE_RUN_HIST - 1], 2, "premise");
        assert_eq!(held, []);
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}
/// The panic of a pass that unwound raised on this thread: not beside one
/// it is unwinding with, where a second aborts.
pub(super) fn raise_pass(unwound: Option<ThreadPanic>) {
    if let Some(p) = unwound {
        if !std::thread::panicking() {
            std::panic::resume_unwind(p);
        }
    }
}

/// What a thread of the store's that panicked unwound with, kept by
/// whoever joins it until everything else is joined.
pub(super) type ThreadPanic = Box<dyn std::any::Any + Send>;

/// The thread's side of the pace's hold: how far it has filed, and then
/// the waiter taken, null where none is named. The waiter's side names
/// itself and then reads how far (`name_and_read`). Each takes the waiter's
/// word by a swap, so whichever swap comes second reads the other's: either
/// the thread takes the waiter and wakes it, or the waiter reads what was
/// told before it waits.
pub(super) fn tell_and_take<T>(
    filed: &crate::sync::AtomicU64,
    lent: u64,
    waiter: &crate::sync::AtomicPtr<T>,
) -> *mut T {
    filed.store(lent, AtomicOrdering::Release);
    waiter.swap(std::ptr::null_mut(), AtomicOrdering::AcqRel)
}

/// The waiter's side of `tell_and_take`: `me` named in the place of whoever
/// was before, and how far the thread has filed.
pub(super) fn name_and_read<T>(
    filed: &crate::sync::AtomicU64,
    waiter: &crate::sync::AtomicPtr<T>,
    me: T,
) -> u64 {
    waiter_named(waiter, me);
    filed.load(AtomicOrdering::Acquire)
}

impl Lend {
    /// What the writer waited for the upkeep since `t`, for the balance of
    /// what unscanned forms cost (`Unscanned`).
    pub(super) fn say_held(&self, t: std::time::Instant) {
        #[cfg(feature = "testing")]
        if self.holds_told.load(AtomicOrdering::Relaxed) {
            return;
        }
        self.hold_ns
            .fetch_add(t.elapsed().as_nanos() as u64, AtomicOrdering::Relaxed);
    }

    /// `fs` handed over, to be brought to `to`.
    pub(super) fn lend(&self, fs: FormsState, to: UpkeepTo) {
        debug_assert_eq!(
            self.state.load(AtomicOrdering::Relaxed) & !LEND_ASLEEP,
            0,
            "the upkeep is lent once"
        );
        // SAFETY: the state is clear, so the cell is the writer's.
        unsafe { *self.cell.get() = Some(fs) };
        self.to.store(to);
        if lend_out(&self.state) {
            self.wake_asleep(true);
        }
    }

    /// A later commit to bring the lent upkeep to.
    pub(super) fn post(&self, to: UpkeepTo) {
        self.to.store(to);
        if lend_posts(&self.state) {
            self.wake_asleep(false);
        }
    }

    /// The thread unparked from its sleep with no deadline, by the commit
    /// that took the bit down -- a lend's swap took it already (`taken`) --
    /// so the commits after it pay nothing.
    #[cold]
    #[inline(never)]
    pub(super) fn wake_asleep(&self, taken: bool) {
        if taken || lend_rouses(&self.state) {
            self.wakes.fetch_add(1, AtomicOrdering::Relaxed);
            self.wake();
        }
    }

    pub(super) fn wake(&self) {
        if let Some(t) = self.thread.get() {
            t.unpark();
        }
    }

    pub(super) fn set_waiter(&self, t: std::thread::Thread) {
        name_and_read(&self.filed, &self.waiter, t);
    }

    pub(super) fn take_waiter(&self) -> Option<std::thread::Thread> {
        waiter_out(&self.waiter)
    }

    pub(super) fn take_panic(&self) -> Option<ThreadPanic> {
        let p = self
            .panic
            .swap(std::ptr::null_mut(), AtomicOrdering::AcqRel);
        // SAFETY: made by `Box::into_raw` in `put_back`, swapped out once.
        (!p.is_null()).then(|| *unsafe { Box::from_raw(p) })
    }

    /// The upkeep back from the thread, after the pass in flight if one
    /// is, with the panic of a pass that unwound, whose upkeep is as the
    /// pass left it (`Reader::upkeep_unwound`). Called only while it is
    /// lent.
    ///
    /// The wait is for that thread alone, and has no end of its own, since
    /// what is waited for is in the thread's hands and half changed: nothing
    /// the writer could go on with. It is as long as what is left of the
    /// pass's settle, every write the pass was lent, since a settle asks
    /// nobody whether the writer wants the upkeep; the fill after it does,
    /// at each block (`Reader::fill_wanted`), and leaves the rest. A caller
    /// that drops the forms has the settle stopped too, at its next block
    /// (`Reader::bring_fs_home_to_drop`). The pass waits for
    /// what the writer holds nowhere but at a crowded cache of plaintext, for
    /// a breath (`Pager::breathe`), and puts the upkeep back where it unwinds
    /// too.
    pub(super) fn take_back(&self) -> (FormsState, Option<ThreadPanic>) {
        self.takes.fetch_add(1, AtomicOrdering::Relaxed);
        let mut waited: Option<std::time::Instant> = None;
        loop {
            let s = self.state.load(AtomicOrdering::Acquire);
            // A test's: the thread's move between the writer's read of the
            // word and its swap (`race_held`).
            #[cfg(test)]
            race_held::lend_seam(self, race_held::TakeAt::Read);
            debug_assert!(s & LEND_LENT != 0, "the writer's upkeep is lent");
            if s & LEND_BUSY == 0 {
                // In the cell: taken by clearing the word, which also
                // drops whatever commit no pass has begun on, and keeps
                // the thread's sleep for the lend after to find.
                if !lend_home(&self.state, s) {
                    continue;
                }
                drop(self.take_waiter());
                // SAFETY: the word is clear, so the cell is the writer's.
                let fs = unsafe { (*self.cell.get()).take() }.expect("the writer's upkeep is lent");
                if let Some(t) = waited {
                    self.waits.fetch_add(1, AtomicOrdering::Relaxed);
                    self.wait_ns
                        .fetch_add(t.elapsed().as_nanos() as u64, AtomicOrdering::Relaxed);
                }
                return (fs, self.take_panic());
            }
            // A pass in flight: the thread begins nothing after it, and
            // wakes whoever waits when it puts the upkeep back. The waiter
            // is named before the ask, so a pass that ends after the ask
            // finds it; one that ended before shows here as no pass.
            waited.get_or_insert_with(std::time::Instant::now);
            self.set_waiter(std::thread::current());
            #[cfg(test)]
            race_held::lend_seam(self, race_held::TakeAt::Ask);
            if !lend_wants(&self.state) {
                continue;
            }
            #[cfg(test)]
            race_held::lend_seam(self, race_held::TakeAt::Park);
            std::thread::park_timeout(std::time::Duration::from_millis(1));
        }
    }

    /// The thread's: the upkeep out of the cell and the commit to bring
    /// it to, when a commit is named, nothing is out, and the writer is
    /// not waiting for it.
    pub(super) fn take_out(&self) -> Option<(FormsState, UpkeepTo)> {
        if !lend_taken(&self.state) {
            return None;
        }
        // SAFETY: the word names the thread as the holder.
        let fs = unsafe { (*self.cell.get()).take() }.expect("a lent upkeep is in the cell");
        // Taken after the post was consumed, so it is that commit or one
        // the writer named since: a named commit either way.
        Some((fs, self.to.load()))
    }

    /// The thread's: the upkeep put back after a pass, with what the pass
    /// ended in, and whoever waits woken.
    pub(super) fn put_back(
        &self,
        fs: Option<FormsState>,
        panic: Option<Box<dyn std::any::Any + Send>>,
    ) {
        // SAFETY: the word names the thread as the holder until the
        // release below hands the cell on.
        unsafe { *self.cell.get() = fs };
        if let Some(p) = panic {
            let old = self
                .panic
                .swap(Box::into_raw(Box::new(p)), AtomicOrdering::AcqRel);
            if !old.is_null() {
                // SAFETY: made by `Box::into_raw` here, swapped out once.
                drop(unsafe { Box::from_raw(old) });
            }
        }
        lend_back(&self.state);
        if let Some(w) = self.take_waiter() {
            w.unpark();
        }
    }

    /// Everything lent up to `lent` is filed and published, told to a commit
    /// that waits for it (`Db::hold_within`) while the pass goes on.
    pub(super) fn tell_filed(&self, lent: u64) {
        let w = tell_and_take(&self.filed, lent, &self.waiter);
        if !w.is_null() {
            // SAFETY: as in `set_waiter`.
            unsafe { Box::from_raw(w) }.unpark();
        }
    }

    /// Whether the thread has brought the upkeep to the last commit
    /// named.
    pub(super) fn caught_up(&self) -> bool {
        self.state.load(AtomicOrdering::Acquire) & (LEND_BUSY | LEND_POSTED) == 0
    }

    /// Whether the thread has brought the upkeep to the last commit
    /// named, or does not have it; if neither, `waiter` is woken at the
    /// end of the pass.
    pub(super) fn caught_up_or_home(&self, waiter: std::thread::Thread) -> bool {
        let done = |s: u32| s & LEND_BUSY == 0 && (s & LEND_POSTED == 0 || s & LEND_LENT == 0);
        if done(self.state.load(AtomicOrdering::Acquire)) {
            return true;
        }
        self.set_waiter(waiter);
        // A pass that ended before the waiter was named woke nobody.
        done(self.state.load(AtomicOrdering::Acquire))
    }
}

impl Reader {
    /// A handle with the writer's view and none of its own upkeep, for the
    /// upkeep thread to run the writer's through: the writer's reads and
    /// publishes, bounded at each pass to the commit the writer named.
    /// It pins an engine slot of its own for each pass, so what a pass
    /// walks is not freed under it whoever publishes meanwhile.
    pub(super) fn understudy(&self) -> Reader {
        // A slot of its own for the passes, which pin it as the writer's
        // operations pin the writer's.
        let pin_slot = self.shared.readers.claim_engine();
        Reader {
            shared: self.shared.clone(),
            counted: false,
            understudy: true,
            looks: LOOKS_UNDERSTUDY,
            scan_ns: std::cell::Cell::new([0; 6]),
            forms_off_now: std::cell::Cell::new(false),
            ord_served: std::cell::Cell::new(0),
            lone_reads: std::cell::Cell::new(0),
            lean_ops: std::cell::Cell::new(0),
            cond_again: std::cell::Cell::new(0),
            marked_out: std::cell::Cell::new(0),
            rmw_below: std::cell::Cell::new(0),
            placed_live_probes: std::cell::Cell::new(0),
            copy_reads: std::cell::Cell::new(0),
            layer_reads: std::cell::Cell::new(0),
            placed_reads: std::cell::Cell::new(0),
            live_ended: std::cell::Cell::new(0),
            ord_declined: std::cell::Cell::new(0),
            zmemo: self.opts.handle_memo(&self.shared.table_pool.3),
            zwin: std::cell::Cell::new(ZWindow::closed()),
            attn_open: std::cell::Cell::new(0),
            lists_at: std::cell::Cell::new(LISTS_LOOK),
            attn: std::cell::Cell::new(0),
            slot: None,
            pin_slot,
            line: SlotLine::of(&self.shared.readers, None, pin_slot),
            depth: std::cell::Cell::new(0),
            isolation: std::cell::Cell::new(Isolation::Dirty),
            asked: std::cell::Cell::new(Isolation::Dirty),
            page_snap: std::cell::Cell::new(false),
            snap_owed: std::cell::Cell::new(false),
            upto: std::cell::Cell::new(u64::MAX),
            reaching: std::cell::Cell::new(false),
            look_slot: std::cell::Cell::new(None),
            moved_pin: std::cell::Cell::new(None),
            moved: std::cell::Cell::new(None),
            moved_under: std::cell::RefCell::new(Vec::new()),
            cursors: std::cell::Cell::new(0),
            cursor_upto: std::cell::Cell::new(false),
            held: AtomicPtr::new(std::ptr::null_mut()),
            wm: std::cell::Cell::new(SEE_ALL),
            opts: self.opts.clone(),
            signalled: std::cell::Cell::new((0, usize::MAX)),
            scanned: std::cell::Cell::new(false),
            walked: std::cell::Cell::new(0),
            mode_note: ModeNote::default(),
            log_bound: std::cell::Cell::new(usize::MAX),
            len_bound: std::cell::Cell::new(usize::MAX),
            force_due: std::cell::Cell::new(false),
            share_scanned: std::cell::Cell::new(0),
            idle_rent: std::cell::Cell::new([0; 3]),
            share_passed: std::cell::Cell::new(0),
            filing: std::cell::Cell::new(false),
            shared_local: std::cell::RefCell::new(TableLocal::default()),
            wrote_shared: std::cell::Cell::new(false),
            fs: FormsCell::empty(),
        }
        .paged_bits()
        .tallied()
    }

    /// The upkeep thread's loop, on an understudy: see `Lend`.
    pub(super) fn keep_upkeep(&mut self, stop: &std::sync::atomic::AtomicU8) {
        let shared = self.shared.clone();
        let lend = &shared.upkeep;
        let _ = lend.thread.set(std::thread::current());
        let mut idle = UPKEEP_POLL_MIN;
        // Alert from the start: the first commits of a store's life are
        // the ones nobody has measured a wake for.
        let mut alert_until = std::time::Instant::now() + UPKEEP_ALERT;
        let mut last_pass = std::time::Instant::now();
        loop {
            // The tests' crash (`Db::crash`) waits for this thread, which
            // reads the store's files through their mappings: a file a
            // test cuts back after its crash is one no pass is reading.
            let asked = stop.load(AtomicOrdering::SeqCst);
            if asked != 0 || shared.life.dead() {
                if asked != UPKEEP_FAIL || shared.life.dead() {
                    break;
                }
                // A test's failed pass: the upkeep taken as a pass takes
                // it and put back, the failure counted and nothing of it done.
                // Nothing lent yet, the loop parks below as it does.
                let taken = lend.take_out();
                if let Some((fs, _)) = taken {
                    let _ = stop.compare_exchange(
                        UPKEEP_FAIL,
                        0,
                        AtomicOrdering::SeqCst,
                        AtomicOrdering::SeqCst,
                    );
                    lend.passes.fetch_add(1, AtomicOrdering::Relaxed);
                    self.form_not_made(&err("injected: a pass of the upkeep failed"));
                    lend.put_back(Some(fs), None);
                    continue;
                }
            }
            let Some((fs, to)) = lend.take_out() else {
                // Alert, the park is capped at a poll; past it, the
                // back-off climbs as before (`Options::upkeep_alert`).
                let cap = if self.opts.upkeep_alert
                    && lend.alert_hint.load(AtomicOrdering::Relaxed)
                    && std::time::Instant::now() < alert_until
                {
                    std::time::Duration::from_micros(u64::from(UPKEEP_ALERT_POLL_US))
                } else {
                    UPKEEP_POLL_MAX
                };
                lend.parks.fetch_add(1, AtomicOrdering::Relaxed);
                // Past `UPKEEP_IDLE_AFTER` with nothing lent to file, at the
                // back-off's top and not alert: asleep until a lend or a
                // post wakes it (`LEND_ASLEEP`), where it woke fifty times a
                // second for the life of a store at rest. The bit is set
                // only over a word that names nothing to do.
                let mut asleep = false;
                if cap == UPKEEP_POLL_MAX
                    && idle == UPKEEP_POLL_MAX
                    && last_pass.elapsed() >= UPKEEP_IDLE_AFTER
                    && self.opts.idle_sleep
                {
                    asleep = lend_sleeps(&lend.state);
                }
                // Asleep, the park has no deadline but one past any
                // store's life; the stop and the crash unpark it after
                // their word, which the loop's top reads.
                // The thread going quiet sweeps what is retired and waits
                // (`Shared::sweep_quiet`), as the segment work's does; where
                // a read in flight holds what is left, it polls at its
                // back-off's top until none does.
                if asleep && shared.sweep_quiet(false) == QuietEnd::Floor {
                    lend_rouses(&lend.state);
                    asleep = false;
                }
                let wait = if asleep {
                    lend.sleeps.fetch_add(1, AtomicOrdering::Relaxed);
                    IDLE_PROCESS_SLEEPS.fetch_add(1, AtomicOrdering::Relaxed);
                    IDLE_FOREVER
                } else {
                    idle.min(cap)
                };
                lend.parked_us.store(
                    wait.as_micros().min(u128::from(u32::MAX)) as u32,
                    AtomicOrdering::Release,
                );
                if !asleep || (stop.load(AtomicOrdering::SeqCst) == 0 && !shared.life.dead()) {
                    std::thread::park_timeout(wait);
                }
                lend.parked_us.store(0, AtomicOrdering::Relaxed);
                if asleep {
                    lend_rouses(&lend.state);
                    idle = UPKEEP_POLL_MIN;
                    last_pass = std::time::Instant::now();
                } else {
                    idle = (idle * 2).min(UPKEEP_POLL_MAX);
                }
                continue;
            };
            last_pass = std::time::Instant::now();
            alert_until = last_pass + UPKEEP_ALERT;
            lend.begun.fetch_add(1, AtomicOrdering::Relaxed);
            Reader::upkeep_held(&shared, 1);
            let began = std::time::Instant::now();
            let cpu0 = thread_cpu_ns();
            let lent = to.lent;
            let pass =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.upkeep_pass(fs, to)));
            lend.busy_ns
                .fetch_add(began.elapsed().as_nanos() as u64, AtomicOrdering::Relaxed);
            lend.cpu_ns.fetch_add(
                thread_cpu_ns().saturating_sub(cpu0),
                AtomicOrdering::Relaxed,
            );
            lend.passes.fetch_add(1, AtomicOrdering::Relaxed);
            match pass {
                Ok((fs, ran)) => {
                    // Filed only by a pass that ran, and ran to the commit:
                    // a commit holding for the thread
                    // was let go by passes that
                    // had filed nothing, and the writer's tables fell past
                    // the tables the state keeps for them, so its first
                    // scan after a burst dropped them and built the store,
                    // in one burst in four.
                    if ran {
                        lend.filed.store(lent, AtomicOrdering::Release);
                    } else {
                        lend.skipped.fetch_add(1, AtomicOrdering::Relaxed);
                    }
                    lend.put_back(Some(fs), None)
                }
                // The upkeep is whatever the pass left in the cell, which
                // the writer drops before it raises the panic
                // (`Reader::upkeep_unwound`), and the thread's last: a pass
                // after it would file into what this one left half done. The
                // commits after file their own (`hand_over_upkeep`).
                Err(p) => {
                    lend.put_back(self.lend_fs(), Some(p));
                    return;
                }
            }
            idle = UPKEEP_POLL_MIN;
        }
    }

    /// One pass: the writer's upkeep brought to `to` by the commit's own
    /// maintenance, bounded to what `to` names, and the forms and
    /// snapshots it replaced freed where no reader holds them.
    pub(super) fn upkeep_pass(&mut self, fs: FormsState, to: UpkeepTo) -> (FormsState, bool) {
        *self.fs.0.get_mut() = Some(fs);
        // Pinned, and the state held, for the pass: what it walks is not
        // freed under it, and one state answers for all of it. A table a
        // landing retires from here on is this pass's to hold.
        std::mem::forget(self.entered());
        let op = Op(self);
        #[cfg(test)]
        self.shared.panics_here(PANIC_PASS);
        self.fs()
            .pass_landed
            .set(self.shared.tables_landed.load(AtomicOrdering::Acquire));
        self.fs().pass_unit.set(0);
        Reader::upkeep_held(&self.shared, 2);
        // The writer's own publishes take the upkeep back before they
        // swap the state, so the live table is the commit's unless a
        // landing replaced a handed one meanwhile; the segment thread's
        // other publishes move the generation and not the table, and the
        // bounds are the table's, so the pass runs over them. Matched on
        // the generation, a landing between the hand-over and the pass
        // skipped it: most passes of a dense burst, a landing every few
        // milliseconds.
        let ran = self.state().lives == to.lives;
        // The pass reads the live log to the commit's position and settles
        // what the frozen tables carry, with no bound on how many writes that
        // is: a writer that wants the upkeep back waits for that, and for one
        // block of the fill after it (`Reader::fill_wanted`). The position
        // is asked where it is known, in the log read and the frozen settle.
        if ran {
            Reader::upkeep_held(&self.shared, 8);
            self.log_bound.set(to.log);
            self.len_bound.set(to.len);
            self.wm.set(to.wm);
            self.force_due.set(to.force);
            self.fs().pass_batch.set(to.big);
            self.fs().pass_lent.set(to.lent);
            // Asked to give the forms up before the pass began: nothing of
            // it is filed, and `settle_due` finds the store outrun.
            if self.abandon_asked() {
                self.abandon_forms();
            }
            self.maintain_forms();
            // A step that found the ask and returned leaves the forms to
            // give up here, before the upkeep goes back to the writer.
            self.abandon_forms();
            debug_assert!(
                self.fs().pending_frozen.borrow().is_empty(),
                "a pass left a frozen table's writes read and in no form"
            );
            self.fs().pass_batch.set(0);
            self.fs().pass_lent.set(0);
            self.give_up_carried();
            self.sweep_retired_forms();
        }
        drop(op);
        let fs = self.lend_fs().expect("the pass holds the upkeep");
        (fs, ran)
    }
}

/// What a copy holds for a record beside its key and value: its entry
/// and the length its value's run begins with (`CachedBlock::ents`,
/// `CachedBlock::vals`), what `Reader::copies_place` prices a partition's
/// copies by.
pub(super) const COPY_ENTRY_BYTES: u64 =
    (std::mem::size_of::<[u32; 4]>() + std::mem::size_of::<u32>()) as u64;

/// What building one block's form again is taken to cost, in nanoseconds:
/// what a fill's builds take each, one and a half to six microseconds over
/// the suite's stores (`Stats::pass_us` over the blocks built).
pub(super) const FORM_BUILD_NS: u64 = 4_000;
/// The writer's wait for the upkeep is worth ending from one part in this
/// many of its time: under it, giving the forms up gives the writer back
/// nothing it would notice.
pub(super) const UNSCANNED_SHARE: u64 = 8;

/// The blocks a handle's scans walk before it adds them to the store's
/// count: a cache line of the store's written once in as many.
pub(super) const WALKED_SAID: u64 = 32;

/// What keeping the forms current has cost past what the store's scans have
/// had of them (`Db::unscanned_look`): the time the writer has waited for
/// the filing or filed itself, and the time waited for the device, by the
/// reads for records the forms' memory keeps out and by the landings for
/// the ones the forms' bounds are taken by (`Shared::fault_ns`), less the
/// building of every block the scans walked. A scan
/// pays back what it used and no more, so that one now and then neither
/// hides the waits between nor is charged for them.
#[derive(Default)]
pub(super) struct Unscanned {
    /// `Upkeep::hold_ns`, `Shared::fault_ns` and `Shared::blocks_walked` at
    /// the last look.
    held: u64,
    faulted: u64,
    walked: u64,
    /// What is owed of each wait.
    owed_held: u64,
    owed_faulted: u64,
    /// The first look that found something owed, the last, and the waits
    /// and the time of the looks lately; the point reads made by the last
    /// look that found nothing owed.
    since: Option<(std::time::Instant, std::time::Duration)>,
    lately: Lately,
    points: u64,
    /// The store's scans (`Shared::scans_all`) when the forms were asked
    /// for, until they are given up or a scan makes the ask stale.
    asked: Option<u64>,
    /// `Shared::outran_at` at the last look: the giving up the counts here
    /// begin after.
    outran_at: u64,
    /// Whether the counts above were read for these forms: what was waited
    /// before the first look at them is not owed.
    begun: bool,
}

impl Unscanned {
    /// The counts read, and what they moved by owed or paid back.
    /// What was waited since the last look.
    pub(super) fn tally(&mut self, held: u64, faulted: u64, walked: u64) -> u64 {
        if !std::mem::replace(&mut self.begun, true) {
            (self.held, self.faulted, self.walked) = (held, faulted, walked);
        }
        let (by_writer, by_reads) = (
            held.saturating_sub(self.held),
            faulted.saturating_sub(self.faulted),
        );
        self.owed_held += by_writer;
        self.owed_faulted += by_reads;
        let paid = walked
            .saturating_sub(self.walked)
            .saturating_mul(FORM_BUILD_NS);
        let rest = paid.saturating_sub(self.owed_held);
        self.owed_held = self.owed_held.saturating_sub(paid);
        self.owed_faulted = self.owed_faulted.saturating_sub(rest);
        (self.held, self.faulted, self.walked) = (held, faulted, walked);
        by_writer + by_reads
    }
}

/// Two counts over the second in progress and the one before. Where a
/// second or more went by since the last of them, only what came with it:
/// a rest is no part of the time around it.
#[derive(Default)]
pub(super) struct Lately {
    secs: [(u64, u64); 2],
    /// When the second in progress began, and the last call.
    began: std::time::Duration,
    last: std::time::Duration,
}

impl Lately {
    pub(super) fn step(&mut self, now: std::time::Duration, a: u64, b: u64) -> (u64, u64) {
        let gap = now.saturating_sub(std::mem::replace(&mut self.last, now));
        if gap >= zselect::S1_PERIOD {
            (self.secs, self.began) = ([(0, 0); 2], now);
            return (a, b);
        }
        if now.saturating_sub(self.began) >= zselect::S1_PERIOD {
            (self.secs, self.began) = ([(0, 0), self.secs[0]], now);
        }
        self.secs[0].0 += a;
        self.secs[0].1 += b;
        let [(a0, b0), (a1, b1)] = self.secs;
        (a0 + a1, b0 + b1)
    }
}

/// Whether what point reads `waited` lately on the block cache's faults
/// outgrows what the scans `paid` back, so that the forms do stand down for
/// it (`Maint::z_faults_are_the_caches`): at least twice it, which leaves
/// half of every wait owed.
pub(super) fn outgrown((waited, paid): (u64, u64)) -> bool {
    waited > 0 && paid.saturating_mul(2) <= waited
}

/// Whether keeping the forms of `blocks` blocks current has cost more than
/// it can save. The writer is owed `held` nanoseconds of waiting for the
/// filing, and the reads and the landings `faulted` of waiting for the
/// device, past what scans paid back (`Unscanned`). The waits for the device
/// alone past what building every form again would take are enough. The two
/// together past it are where the store is `read` by the key as well, since
/// the scans a burst is for come after it, and where the wait is one somebody
/// notices: a share (`UNSCANNED_SHARE`) of the time gone by `lately`, given
/// as the wait and the time. Up to there the forms are a bet on the next
/// scan; past it, the scan that comes builds what it walks for less than the
/// wait has cost already.
pub(super) fn unscanned_costs(
    held: u64,
    faulted: u64,
    blocks: u64,
    lately: (u64, u64),
    read: bool,
) -> bool {
    let building = blocks.saturating_mul(FORM_BUILD_NS);
    faulted >= building
        || read
            && held.saturating_add(faulted) >= building
            && lately.0 >= lately.1 / UNSCANNED_SHARE
}

/// Whether reads are around: a scan over the store in its life, and no
/// more than two stores' worth of writes since the last. The upkeep's
/// hand-over and the idle seals' filing ask it alike.
pub(super) fn reads_around(life: u64, since_scan: u64, keys: usize) -> bool {
    life > 0 && since_scan <= 2 * keys as u64
}

/// A block's piece keys in key order and, among equal keys, by piece
/// index -- what sorting them all gives -- from `runs`, ranges of `held`
/// each in key order, as a piece's keys over a block are. The keys were
/// sorted whole, a comparison sort through a compare of the keys
/// themselves, a fifth of the scans of a pass over pieces a seal had
/// just landed. The runs are merged by a tournament over their heads, a
/// compare a level, each by the keys' leading sixteen bytes as two words
/// (`pre`) and by the keys only where those agree: a scan of every head
/// for every key cost about what the sort had at the nine or ten pieces
/// such a block has.
pub(super) fn merge_runs<'a>(
    held: &[(&'a [u8], usize, usize, u32)],
    pre: &[(u64, u64)],
    runs: &mut [(usize, usize)],
) -> Vec<(&'a [u8], usize, usize, u32)> {
    // Whether run `a`'s head comes before run `b`'s; a spent run, or a
    // leaf with no run, comes after everything.
    let first = |runs: &[(usize, usize)], a: usize, b: usize| -> bool {
        let live = |r: usize| r < runs.len() && runs[r].0 < runs[r].1;
        match (live(a), live(b)) {
            (false, _) => false,
            (true, false) => true,
            (true, true) => {
                let (x, y) = (runs[a].0, runs[b].0);
                match pre[x].cmp(&pre[y]) {
                    Ordering::Less => true,
                    Ordering::Greater => false,
                    Ordering::Equal => {
                        held[x].0.cmp(held[y].0).then(held[x].1.cmp(&held[y].1)) == Ordering::Less
                    }
                }
            }
        }
    };
    // A winner tree: leaves `width..2 * width` are the runs, each inner
    // node the run whose head wins below it, the root at 1.
    let width = runs.len().next_power_of_two();
    let mut tree = vec![usize::MAX; 2 * width];
    for (i, leaf) in tree[width..].iter_mut().enumerate() {
        *leaf = i;
    }
    for n in (1..width).rev() {
        let (a, b) = (tree[2 * n], tree[2 * n + 1]);
        tree[n] = if first(runs, b, a) { b } else { a };
    }
    let mut out = Vec::with_capacity(held.len());
    while out.len() < held.len() {
        let r = tree[1];
        let at = runs[r].0;
        debug_assert!(
            cfg!(supdb_guided) || misread() || at + 1 >= runs[r].1 || held[at].0 < held[at + 1].0,
            "a piece's keys over a block are in key order"
        );
        out.push(held[at]);
        runs[r].0 = at + 1;
        let mut n = (width + r) / 2;
        while n >= 1 {
            let (a, b) = (tree[2 * n], tree[2 * n + 1]);
            tree[n] = if first(runs, b, a) { b } else { a };
            n /= 2;
        }
    }
    out
}

/// The upkeep thread in flight: its handle and the flag that stops it.
pub(super) struct Upkeeper {
    pub(super) handle: Option<crate::bytes::ThreadHandle<()>>,
    /// Zero while the thread runs, `UPKEEP_STOP` to end it, and a test's
    /// `UPKEEP_FAIL`: one word, so that the loop's one test of it is all
    /// a pass pays for either.
    pub(super) stop: std::sync::Arc<std::sync::atomic::AtomicU8>,
}

/// `Upkeeper::stop`: the thread ends.
pub(super) const UPKEEP_STOP: u8 = 1;
/// `Upkeeper::stop`: a test's, the next pass fails before its first step
/// (`Db::fail_next_upkeep_pass`).
pub(super) const UPKEEP_FAIL: u8 = 2;

impl Db {
    /// The upkeep thread started, if the option asks and none has been.
    pub(super) fn start_upkeep(&mut self) {
        if self.upkeeper.is_some() || !matches!(self.opts.upkeep, Upkeep::Background(_)) {
            return;
        }
        let mut r = self.understudy();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicU8::new(0));
        let flag = stop.clone();
        let builder = thread_named("supdb-upkeep");
        let spawned = self.shared.life.thread(builder, move || {
            #[cfg(feature = "testing")]
            ON_UPKEEP.with(|t| t.set(true));
            r.keep_upkeep(&flag);
            // Ended by the tests' crash: nothing of the understudy's
            // freed, as nothing of the store's is.
            if r.shared.life.dead() {
                std::mem::forget(r);
            }
        });
        if let Ok(handle) = spawned {
            self.upkeeper = Some(Upkeeper {
                handle: Some(handle),
                stop,
            });
        }
    }

    /// The forms given up on a reading of the writer's scans, and a
    /// stretch of a mix's commits since with no scan between them: the
    /// reading says nothing of the scans to come, and the forms are taken
    /// back, so that this commit and the ones after it file their writes
    /// (`Options::scan_forms_off_stale_writes`). Asked at every commit,
    /// before its writes are committed, of the batch it is about to
    /// commit: the live table's log since the last commit that found the
    /// forms off, by the table (`State::lives`) as the hand-over counts
    /// its own. A scan starts the count again, since the regime decides at
    /// every scan, and so does a burst's batch, whose filing is the
    /// writer's to pay; the first commit after the forms are given up
    /// finds a scan since the last one counted, and starts it.
    pub(super) fn forms_off_stale(&mut self) {
        if !self.forms_off_now.get() {
            return;
        }
        let stale = self.opts.scan_forms_off_stale_writes() as u64;
        if stale == 0 {
            return;
        }
        let (lives, log) = (self.state().lives, self.mem().log_len());
        let batch = if self.forms_off_log.0 == lives {
            log.saturating_sub(self.forms_off_log.1)
        } else {
            log
        };
        self.forms_off_log = (lives, log);
        let life = self.shared.scans_life.load(AtomicOrdering::Relaxed);
        let scanned = life != self.forms_off_life;
        self.forms_off_life = life;
        if scanned || batch >= UPKEEP_WAKE_WRITES {
            self.forms_off_quiet = 0;
            return;
        }
        self.forms_off_quiet += batch as u64;
        if self.forms_off_quiet >= stale {
            self.forms_off_quiet = 0;
            self.shared
                .forms_off_stale
                .fetch_add(1, AtomicOrdering::Relaxed);
            self.forms_off_leave();
        }
    }

    /// Whether the forms stand down for want of scans: keeping them current
    /// has cost the writer, the reads and the landings more, past what the
    /// scans had of it, than building them again would (`Unscanned`,
    /// `unscanned_costs`), and point reads have come since something was
    /// first owed, so the store is read. The thread is asked to give them
    /// up as a publish that outran it asks (`Db::ask_abandon`), at the
    /// store's scan count, and files nothing until a scan moves it; a scan
    /// that comes first leaves what is owed, and the next look asks again.
    /// A stretch with no read at all keeps them whatever the writer waits: a
    /// burst's scans come after it. What the device was waited on for them
    /// gives them up there too: a full rewrite of random ids under a bound
    /// kept them through landings that read a record back from the device for
    /// every block, on the thread every landing goes through, and the scans
    /// after it met the pieces the merges had not come to
    /// (`docs/measurements.md`, "Copies a rewrite keeps"). Read at a
    /// commit's hand-over, of the waits before it.
    pub(super) fn unscanned_look(&mut self, keys: usize) -> bool {
        let (r, u) = (&self.r, &mut self.unscanned);
        let sh = &r.shared;
        let scans = sh.scans_all();
        if u.asked == Some(scans) {
            return true;
        }
        let outran_at = sh.outran_at.load(AtomicOrdering::Acquire);
        if u.outran_at != outran_at {
            // Given up, whoever asked, and taken back by the scan that has
            // this asked again: nothing is owed of the forms before.
            *u = Unscanned {
                outran_at,
                ..Unscanned::default()
            };
        }
        u.asked = None;
        if r.walked.get() > 0 {
            r.say_walked();
        }
        let waited = u.tally(
            sh.upkeep.hold_ns.load(AtomicOrdering::Relaxed),
            sh.fault_ns.load(AtomicOrdering::Relaxed),
            sh.blocks_walked.load(AtomicOrdering::Relaxed),
        );
        let points = sh.mode_points.load(AtomicOrdering::Relaxed) + r.mode_note.points.get();
        let (held, faulted) = (u.owed_held, u.owed_faulted);
        if held + faulted == 0 {
            (u.since, u.lately, u.points) = (None, Lately::default(), points);
            return false;
        }
        let (first, last) = u
            .since
            .get_or_insert_with(|| (std::time::Instant::now(), Default::default()));
        let now = first.elapsed();
        let gone = now.saturating_sub(std::mem::replace(last, now));
        let lately = u.lately.step(now, waited, gone.as_nanos() as u64);
        // One at the least: a partition whose every key was deleted has a block,
        // and its form the keys not yet sealed.
        let blocks = keys.div_ceil(CACHE_BLOCK).max(1) as u64;
        if !unscanned_costs(held, faulted, blocks, lately, points != u.points) {
            return false;
        }
        u.asked = Some(scans);
        sh.abandon_at.store(scans, AtomicOrdering::Release);
        sh.abandons_unscanned.fetch_add(1, AtomicOrdering::Relaxed);
        true
    }

    /// The forms taken back by a writer that gave them up, where a handle
    /// that keeps block tables may scan what the writer publishes: at its
    /// next commit, as it would at its next scan, since it may make none
    /// while the handles read (`Options::scan_forms_off_unreused`). Asked
    /// by every commit, whoever does its upkeep.
    pub(super) fn forms_back_for_handles(&self) {
        if self.forms_off_now.get()
            && self.shared.table_handles.load(AtomicOrdering::Relaxed) > 0
            && !self.opts.scan_forms_off_flip()
        {
            self.forms_off_leave();
        }
    }

    /// The upkeep handed to the thread, or the thread told of a later
    /// commit while it has it, and woken for a batch worth waking it for;
    /// and what the commit does after its barrier decided: see `Hand`.
    pub(super) fn hand_over_upkeep(&mut self, syncs: bool) {
        debug_assert!(
            !self.r.sharing(),
            "the upkeep handed over while a shared table stands"
        );
        self.forms_back_for_handles();
        let Upkeep::Background(level) = self.opts.upkeep else {
            return;
        };
        // The commit's three quantities and the store's keys, read
        // before any field of the writer's moves.
        // The quantities of the commit being made, which its mark takes
        // once its sync has returned where it syncs (`commit`): the batch
        // is closed and in the log, and nothing is written past it.
        let (gen, log, len, wm, keys, lives) = {
            let st = self.r.state();
            let mem = &st.mem;
            let keys: usize = st.part_totals.keys;
            let (log, len, wm) = mem.staged_at(self.wkey.writing());
            (st.gen, log, len, wm, keys, st.lives)
        };
        // The batch is the live table's log since the last hand-over: by
        // the table (`State::lives`), since a landing bumps the generation
        // over the same table and the whole log would be this commit's
        // batch (`Reader::settle_due` has the count's other half).
        let batch = if self.upkeep_log.0 == lives {
            log.saturating_sub(self.upkeep_log.1)
        } else {
            log
        };
        self.upkeep_log = (lives, log);
        // Reads around: a scan over the store since the last two stores'
        // worth of writes. The writer's own scans say so at every scan,
        // a handle's once per commit.
        let life = self.shared.scans_life.load(AtomicOrdering::Relaxed);
        let scanned = life != self.upkeep_life;
        if scanned {
            self.upkeep_life = life;
            self.upkeep_since_scan = 0;
        } else {
            self.upkeep_since_scan += batch as u64;
        }
        // Forms the writes have gone far past stand all the same, and what
        // they cost the reads is owed still: the look is asked of them too.
        let stands_down = self.shared.outran() || (life > 0 && self.unscanned_look(keys));
        let reads_around = reads_around(life, self.upkeep_since_scan, keys) && !stands_down;
        if batch > 0 {
            self.pace_runs.note(scanned, reads_around);
        }
        // The thread stays alert on its own timer while reads are around
        // (`Options::upkeep_alert`), but it chooses a park's length only
        // when it parks: one that fell into a long park while nothing was
        // posted -- the read passes before a mix -- sleeps through the mix
        // unless the commit that finds reads around wakes it. Once, at the
        // transition or on finding it parked long; its own polls carry it
        // from there, so this is a wake a regime and not a wake a commit.
        let lend = &self.shared.upkeep;
        let was_alert = lend.alert_hint.swap(reads_around, AtomicOrdering::Relaxed);
        if self.opts.upkeep_alert
            && reads_around
            && (!was_alert || lend.parked_us.load(AtomicOrdering::Acquire) > UPKEEP_ALERT_POLL_US)
        {
            lend.wake();
        }
        // With reads around, a batch worth waking the thread for is filed
        // by a commit that does not sync, and the thread is lent nothing
        // of it; one that syncs lends it, since the thread works through
        // the fsync: see `Options::upkeep_inline_bursts`, and
        // `UPKEEP_WAKE_WRITES` for where "worth waking for" is drawn.
        let mut pace = false;
        // The share of the store's keys a paced batch is within and the
        // thread may trail by (`Options::upkeep_pace_syncs_bp`).
        let mut share = 0u64;
        // Under the held log a burst's batch is lent and never filed here
        // or waited for (`Options::held_bursts_lend`).
        let burst_lent =
            self.opts.held_bursts_lend && self.opts.sync.by_hand() && batch >= UPKEEP_WAKE_WRITES;
        if level == 1
            && self.opts.upkeep_inline_bursts()
            && !burst_lent
            && !syncs
            && reads_around
            && batch >= UPKEEP_WAKE_WRITES
        {
            // Filed here, the first such batch after a scan and every one
            // after it.
            self.upkeep_hand = Hand::File;
            self.upkeep_file_first = self.upkeep_since_scan == 0;
            return;
        }
        // A syncing commit's batch of a burst paced as well, within its own
        // share, while the store is in core (`Options::upkeep_pace_syncs_bp`):
        // its thread files through the fsync, and the hold after it bounds
        // what the first scan after the burst meets. Out of core a resolve
        // is a major fault, and the hold would pace the writer by the device;
        // out of core is the compact form installed, the census being one a
        // full rewrite in core can enter, which the raw gate alone read as
        // out of core.
        let in_core = !self.shared.zgate.is_z();
        if level == 1
            && syncs
            && self.opts.upkeep_pace_syncs_bp > 0
            && reads_around
            && batch > 0
            && in_core
        {
            share = (keys as u64).saturating_mul(self.opts.upkeep_pace_syncs_bp as u64) / 10_000;
            pace = true;
        }
        // A smaller batch with a scan since the last commit: the scans
        // behind it take the batch back before the thread's first poll,
        // so its settle runs here and the forms wait for the scans that
        // walk them. `since_scan` is zero only where the scan count moved
        // since the last commit. And only while the thread has filed all it
        // was lent before: behind, it is most often in a pass, which the
        // settle here would wait out, and then settle whatever the thread
        // was behind by. That is a commit's to lend as any other's, the one
        // after a seal's freeze above all, whose own batch is empty. Nothing
        // begins a pass between the question and the settle but a lend, which
        // is this thread's to make.
        if level == 1
            && self.opts.upkeep_inline_bursts()
            && !burst_lent
            && !syncs
            && reads_around
            && self.upkeep_since_scan == 0
            && self.shared.upkeep.caught_up()
        {
            self.upkeep_hand = Hand::Settle;
            return;
        }
        // How far the thread trails, this batch included: what was lent
        // past what it has filed, or past everything lent before this
        // batch where it is caught up now.
        if self.shared.upkeep.caught_up() {
            self.upkeep_floor = self.upkeep_lent;
            self.upkeep_big = 0;
        }
        self.upkeep_lent += batch as u64;
        self.upkeep_big = self.upkeep_big.max(batch as u64);
        let force = match level {
            0 | 1 => false,
            2 => reads_around,
            _ => true,
        };
        // With reads around, a read is likely to follow the commit, and
        // whatever the thread has not filed by then that read waits for
        // and files: after a burst, the thread a commit or two behind
        // made the lag sweep's first scan wait up to 1.6 ms where the
        // commits filing inline had left it nothing. So the commit holds
        // until the thread has filed it, which costs the longer of the
        // barrier and the pass rather than both. Level 3 holds for every
        // batch. Level 2 holds only for what the commit's own rules would
        // leave to the next read, and otherwise does what they say: files
        // a batch they file at the commit, and leaves one too small to
        // wake the thread for. Holding where the commit files anyway took
        // nothing off the reads and cost the small stores' lag point a
        // fifth, through a writer parked on its hold and a burst that
        // ended with its seal still writing.
        // Nor does level 2 lend with nobody reading: the passes a load
        // lent the thread bought it nothing the suite could see, 0.95-
        // 1.06x, and left the drained scans after it reading forms the
        // thread had built, 0.79x at ten thousand keys in one sitting.
        self.upkeep_hand = match (level, reads_around, batch) {
            (2, true, b) if b >= UPKEEP_WAKE_WRITES && !self.commit_files_it() => Hand::Hold,
            (2, _, _) => Hand::Inline,
            (_, _, 0) | (0 | 1, _, _) | (_, false, _) => Hand::Lend,
            (_, true, _) => Hand::Hold,
        };
        if self.upkeep_hand == Hand::Inline {
            return;
        }
        // The thread started by the first commit that has something for
        // it, so a store whose commits never do runs none; one that could
        // not be spawned, or has stopped, leaves the commit its own.
        self.start_upkeep();
        if self
            .upkeeper
            .as_ref()
            .is_none_or(|u| u.handle.as_ref().is_none_or(|h| h.is_finished()))
        {
            self.upkeep_hand = Hand::Inline;
            return;
        }
        let to = UpkeepTo {
            gen,
            log,
            len,
            wm,
            force,
            lent: self.upkeep_lent,
            lives,
            big: self.upkeep_big,
        };
        match self.r.lend_fs() {
            Some(fs) => self.shared.upkeep.lend(fs, to),
            None => self.shared.upkeep.post(to),
        }
        // Woken for a batch worth waking for.
        if batch >= UPKEEP_WAKE_WRITES {
            self.shared.upkeep.wake();
        }
        // Lent as a batch of a burst: the commit waits at its end until
        // the thread trails by at most the share of the store's keys the
        // batch was within (`finish_hand`), so the thread's passes cover
        // several batches where it falls behind. A pass has a fixed part
        // -- the log read, the snapshot moved, the bounds walked -- and a
        // depth of one batch made every batch a pass: 3.2 ms a batch on
        // the thread at three million keys against 1.5 of filing, and
        // the writer waited for all of it.
        if pace && self.upkeep_hand == Hand::Lend {
            // A syncing batch's filing held for where a scan is the likelier
            // next, the backlog bound otherwise (`PaceRuns::hold_pays`).
            let most = share.max(batch as u64);
            let within = if self.pace_runs.hold_pays() { 0 } else { most };
            self.upkeep_hand = Hand::Pace(within, most.saturating_mul(PACE_SHARES));
        }
    }

    /// Whether the commit's own maintenance files its batch at this
    /// commit rather than leaving it to the next read; the upkeep taken
    /// home to ask, since the question reads its position.
    pub(super) fn commit_files_it(&mut self) -> bool {
        self.take_back_upkeep();
        self.settle_due(false) != Some(false)
    }

    /// The end of a commit's upkeep: handed over if it came home since
    /// the barrier, then what the hand-over decided -- filed here, or
    /// held for until the thread has filed it. Whether it was left lent
    /// with no pass waited for.
    pub(super) fn finish_hand(&mut self) -> bool {
        let own = matches!(self.upkeep_hand, Hand::Inline | Hand::File | Hand::Settle);
        if self.fs_home() {
            if !own {
                self.hand_over_upkeep(false);
            }
        } else if own {
            self.r.fs_back();
        }
        match std::mem::take(&mut self.upkeep_hand) {
            Hand::Lend => true,
            Hand::Inline => {
                self.answer_ask();
                self.maintain_forms();
                false
            }
            Hand::File => {
                self.r.force_due.set(true);
                self.r
                    .filing
                    .set(std::mem::take(&mut self.upkeep_file_first));
                // The writer's own filing is a wait for it as the thread's
                // is (`Unscanned`).
                let t = std::time::Instant::now();
                self.maintain_forms();
                self.shared.upkeep.say_held(t);
                self.r.filing.set(false);
                self.r.force_due.set(false);
                false
            }
            // What the first scan after the batch would have done first,
            // and nothing it would have left to its walk.
            Hand::Settle => {
                if self.r.sync_log() {
                    if let Err(e) = self.r.settle_pending() {
                        self.r.form_not_made(&e);
                    }
                }
                self.r.abandon_forms();
                false
            }
            // A burst's batch lent: the thread brought within a share of
            // the store of the writer before the next batch is committed,
            // so the thread files behind the writer and the backlog stays
            // within the share (`Options::upkeep_pace_syncs_bp`), or within
            // `PACE_SHARES` of it where the wait came to its end.
            Hand::Pace(within, most) => {
                self.hold_within(within, most);
                true
            }
            Hand::Hold => {
                self.hold_for_upkeep();
                false
            }
        }
    }

    /// The forms given up here, where they are asked for by want of scans
    /// (`unscanned_look`) and the commit keeps the upkeep itself: level 2
    /// lends nothing once they stand down, and a thread that ended, or was
    /// refused, answers no ask. Copies of them that a landing publishes after
    /// are dropped by the next commit here, which has no pass to do it.
    fn answer_ask(&mut self) {
        if self.shared.outran() {
            self.give_up_carried();
            return;
        }
        let scans = self.shared.scans_all();
        if self.unscanned.asked != Some(scans) {
            return;
        }
        self.take_back_upkeep();
        self.fs().abandoned.set(scans);
        self.abandon_forms();
        self.give_up_carried();
    }

    /// Writes lent and not yet filed, by the thread's last report or the
    /// floor where it was seen caught up.
    pub(super) fn upkeep_behind(&self) -> u64 {
        let filed = self.shared.upkeep.filed.load(AtomicOrdering::Acquire);
        self.upkeep_lent
            .saturating_sub(filed.max(self.upkeep_floor))
    }

    /// Wait until the thread trails by at most `within` writes, or has
    /// caught up, or does not have the upkeep: it goes on filing while
    /// the writer waits, and the writer goes on as soon as the bound is
    /// met rather than when the thread has nothing left, so the two
    /// stay side by side and the passes stay long. A pass says it is met
    /// once it has filed and published, ahead of its fill
    /// (`Lend::tell_filed`), and a fill under way stops for the commit that
    /// waits (`Reader::commit_waits`), so that no commit waits while the
    /// store's forms are built.
    ///
    /// A pass over the writes alone can be long too, on a machine with other
    /// work for the thread's core: past `PACE_WAIT_MOST` the commit goes on
    /// where the thread trails by at most `most`. And whatever the thread
    /// trails by, the commits wait no longer in all than the pace may hold the
    /// writer (`PaceLeft`): the forms of a thread left far behind are given up
    /// where the tables kept for it take too much (`Db::ask_abandon`), as
    /// where no commit waits.
    pub(super) fn hold_within(&mut self, within: u64, most: u64) {
        let t = std::time::Instant::now();
        let left = self.pace_left.at(t, self.upkeep_behind() <= most);
        let lend = &self.shared.upkeep;
        if self.upkeep_behind() > within {
            lend.paced
                .store(self.upkeep_lent - within, AtomicOrdering::Relaxed);
        }
        #[cfg(any(test, feature = "testing"))]
        let mut waited = false;
        #[cfg(any(test, feature = "testing"))]
        let waits_on = lend.waits_on.load(AtomicOrdering::Relaxed);
        #[cfg(not(any(test, feature = "testing")))]
        let waits_on = false;
        // Asked again once this thread is named the waiter
        // (`tell_and_take`).
        while self.upkeep_behind() > within
            && !lend.caught_up_or_home(std::thread::current())
            && self.upkeep_behind() > within
            && (waits_on
                || t.elapsed() < left
                    && (self.upkeep_behind() > most || t.elapsed() < PACE_WAIT_MOST))
        {
            #[cfg(any(test, feature = "testing"))]
            if !std::mem::replace(&mut waited, true) {
                lend.held_back.fetch_add(1, AtomicOrdering::Relaxed);
            }
            if self
                .upkeeper
                .as_ref()
                .is_none_or(|u| u.handle.as_ref().is_none_or(|h| h.is_finished()))
            {
                break;
            }
            lend.wake();
            // Holding nothing of the store's files for the wait
            // (`Reader::unlent`): the thread waited for reads them through
            // the cache this operation's pin would otherwise hold shut.
            self.r.unlent(|| {
                parked(
                    "holds a commit for the upkeep's pass",
                    std::time::Duration::from_millis(1),
                )
            });
        }
        #[cfg(test)]
        race_held::lend_seam(lend, race_held::TakeAt::Paced);
        lend.paced.store(0, AtomicOrdering::Relaxed);
        lend.holds.fetch_add(1, AtomicOrdering::Relaxed);
        lend.say_held(t);
        self.pace_left.held(t.elapsed());
    }

    /// Wait for the thread to bring the lent upkeep to the last commit
    /// named, leaving it lent.
    pub(super) fn hold_for_upkeep(&mut self) {
        let t = std::time::Instant::now();
        let lend = &self.shared.upkeep;
        while !lend.caught_up_or_home(std::thread::current()) {
            if self
                .upkeeper
                .as_ref()
                .is_none_or(|u| u.handle.as_ref().is_none_or(|h| h.is_finished()))
            {
                break;
            }
            lend.wake();
            // Holding nothing of the store's files for the wait
            // (`Reader::unlent`): the thread waited for reads them through
            // the cache this operation's pin would otherwise hold shut.
            self.r.unlent(|| {
                parked(
                    "holds a commit for the upkeep's pass",
                    std::time::Duration::from_millis(1),
                )
            });
        }
        lend.holds.fetch_add(1, AtomicOrdering::Relaxed);
        lend.say_held(t);
    }

    /// The upkeep home, once the thread has brought it to the last commit
    /// named: what `settle` does, so a caller that settles reads what the
    /// thread leaves rather than racing it.
    pub(super) fn join_upkeep(&mut self) {
        if self.fs_home() {
            return;
        }
        while !self.shared.upkeep.caught_up() {
            if self
                .upkeeper
                .as_ref()
                .is_none_or(|u| u.handle.as_ref().is_none_or(|h| h.is_finished()))
            {
                break;
            }
            self.shared.upkeep.wake();
            // A wait for the thread's pass, holding nothing of the store's
            // files (`Reader::unlent`). Pinned through it, a settle held
            // the cache of a store under a cipher shut against the very
            // pass it waited for: the pass's builds filled the cache, the
            // evictor waited for this pin, and the pass waited a breath
            // for the evictor and gave its forms up.
            self.r.unlent(|| {
                slept(
                    "waits for the upkeep's last pass",
                    std::time::Duration::from_micros(50),
                )
            });
        }
        self.take_back_upkeep();
    }

    /// The upkeep home, after the pass in flight: what the writer's own
    /// publishes do before they swap the state.
    pub(super) fn take_back_upkeep(&self) {
        self.r.fs_back();
    }

    /// A test's: the upkeep thread's next pass fails before its first
    /// step, as a pass whose read of a segment failed would, which no
    /// commit answers (`Reader::form_not_made`). False where no thread
    /// keeps the upkeep.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn fail_next_upkeep_pass(&self) -> bool {
        match &self.upkeeper {
            Some(u) => {
                u.stop.store(UPKEEP_FAIL, AtomicOrdering::SeqCst);
                self.shared.upkeep.wake();
                true
            }
            None => false,
        }
    }

    /// The forms, or the passes of them, that could not be made
    /// (`Reader::form_not_made`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn forms_not_made(&self) -> u64 {
        self.shared.forms_not_made.load(AtomicOrdering::Relaxed)
    }

    /// The upkeep home and its thread stopped and joined, for the store's
    /// drop, which drops the forms with it: a pass's panic is answered and not raised, since what the
    /// drop has yet to join would run on past it.
    pub(super) fn stop_upkeep(&mut self) -> Option<ThreadPanic> {
        let mut unwound = self.bring_fs_home_to_drop();
        if let Some(mut u) = self.upkeeper.take() {
            u.stop.store(UPKEEP_STOP, AtomicOrdering::SeqCst);
            self.shared.upkeep.wake();
            if let Some(h) = u.handle.take() {
                // And a panic outside a pass, at the thread's own end.
                unwound = unwound.or(self.r.unlent(|| thread_joined("joins the upkeep", h)).err());
            }
        }
        unwound
    }

    /// What the store has counted of its own work, the writer's handle's
    /// counts among them (`Stats`). It loads counters and pins the
    /// published state for the tables it keeps; it takes nothing back from
    /// the background threads, so it can be read beside them, and a read of
    /// it moves none of the counts. It waits for the segment of a flush
    /// already answered (`Db::flush`).
    pub fn stats(&self) -> Stats {
        self.await_landing();
        let sh = &self.shared;
        let ld = |a: &AtomicU64| a.load(AtomicOrdering::Relaxed);
        let arr = |a: &[AtomicU64; 16]| {
            let mut out = [0u64; 16];
            for (o, x) in out.iter_mut().zip(a.iter()) {
                *o = x.load(AtomicOrdering::Relaxed);
            }
            out
        };
        let (replaced_kept, table_lives) = {
            let _e = self.entered();
            let st = self.state();
            (st.replaced_kept(), st.lives)
        };
        // A plain store's table is the store's own registration, and a
        // store under a cipher keeps its envelopes in its vault's, found
        // by the directory the engine names its files in.
        let one = match &self.one {
            Some(o) => Some(o.one().counts()),
            None => vault::one_of(&self.dir).map(|o| o.counts()),
        };
        Stats {
            reader: self.r.stats(),
            maint_cpu_us: ld(&sh.maint_cpu_ns) / 1000,
            pass_us: [0, 1, 2, 3].map(|i| ld(&sh.pass_ns[i]) / 1000),
            fill_walked: ld(&sh.fill_walked),
            fill_passes: ld(&sh.fill_passes),
            fill_cuts: ld(&sh.fill_cuts),
            fill_deferred: ld(&sh.fill_deferred),
            fill_owed_due: ld(&sh.fill_owed_due),
            ahead_cold: ld(&sh.ahead_cold),
            heads_past_fill: ld(&sh.heads_events[3]),
            heads_beside_copies: ld(&sh.heads_events[2]),
            merges_in_flight: sh.in_merge.load(AtomicOrdering::Acquire),
            merge_in_flight_bytes: sh.in_merge_bytes.load(AtomicOrdering::Acquire),
            merges_put_off: ld(&sh.merges_put_off),
            merge_put_off_for: match sh.merge_put_off_for.load(AtomicOrdering::Relaxed) {
                0 => None,
                code => Some(code),
            },
            open_replayed_log_bytes: self.open_replayed[0],
            open_replayed_table_bytes: self.open_replayed[1],
            forms_rebased: ld(&sh.forms_rebased),
            forms_recut: ld(&sh.forms_recut),
            deltas_recut: ld(&sh.deltas_recut),
            settle_placed: ld(&sh.settle_placed),
            settle_converted: ld(&sh.settle_converted),
            settle_sheds_declined: ld(&sh.settle_sheds_declined),
            settle_apply_abandons: ld(&sh.apply_abandons),
            upkeep_abandons: ld(&sh.abandons),
            upkeep_abandons_pinned: ld(&sh.abandons_pinned),
            upkeep_abandons_unscanned: ld(&sh.abandons_unscanned),
            upkeep_behind_writes: self.upkeep_behind(),
            seal_table_snapshots: sh.snap_on_table.load(AtomicOrdering::Acquire),
            forms_drops: arr(&sh.drop_reasons),
            rebase_refusals: arr(&sh.rebase_refusals),
            table_lives,
            upkeep_look_lives: sh.upkeep_lives.load(AtomicOrdering::Relaxed),
            replaced_kept,
            unlinks_failed: ld(&sh.seal_counts.unlinks_failed),
            unlinks_owed: ld(&sh.seal_counts.unlinks_owed),
            one,
        }
    }

    /// Microseconds the fill's dense conversions spent building their
    /// copies, and in the whole conversion, over the store's life.
    #[doc(hidden)]
    pub fn convert_us(&self) -> (u64, u64) {
        (
            self.shared.convert_build_ns.load(AtomicOrdering::Relaxed) / 1000,
            self.shared.convert_total_ns.load(AtomicOrdering::Relaxed) / 1000,
        )
    }

    /// The level-0 pieces of the state whose open walked their records for
    /// their Bloom and tombstone flags (`Seg::open_first_read`), and how many
    /// level-0 pieces it holds: a piece a seal wrote carries its facts in
    /// its ordered index, and one a writer handed its facts to at its
    /// landing walked nothing either.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn level0_facts_walked(&self) -> (u64, u64) {
        self.await_landing();
        let _entered = self.entered();
        let l0 = self.segs().iter().filter(|s| s.level == 0);
        let (walked, all) = l0.fold((0u64, 0u64), |(w, a), s| {
            (
                w + u64::from(s.lazy.as_ref().is_some_and(|l| l.facts_walked)),
                a + 1,
            )
        });
        (walked, all)
    }

    /// The segments of the state whose open left their key sections'
    /// checks to their reads (`KeyCheck::AtFirstRead`, `Seg::open_first_read`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn segments_checked_as_read(&self) -> u64 {
        self.await_landing();
        let _entered = self.entered();
        self.segs()
            .iter()
            .filter(|s| s.lazy.as_ref().is_some_and(|l| l.keys.is_some()))
            .count() as u64
    }

    /// Under `KeyCheck::AtFirstRead`: the segments returned to the plain
    /// mapping, the pieces the segment work verified ahead of the reads,
    /// the kernel asks it made for them, and the bytes they asked for
    /// (`Maint::key_check_step`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn key_check_counts(&self) -> [u64; 4] {
        let c = &self.shared.key_returns;
        [0, 1, 2, 3].map(|i| c[i].load(AtomicOrdering::Relaxed))
    }

    /// The pieces of key sections this open of the store has hashed after
    /// its open, held or failed, however each was met -- at a read's first
    /// touch, by the segment work's verify, by a form file's build -- and
    /// under whichever name its file stood (`flatindex::StoreChecks`): a
    /// piece checked once in the store's life is hashed once.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn pieces_hashed(&self) -> u64 {
        self.shared.store_checks.hashed()
    }

    /// Under `KeyCheck::AtFirstRead`: the kernel asks the reads made ahead
    /// of their first touch of pieces not yet verified, over the segments
    /// still on their checks (`flatindex::PieceChecks::asks`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn key_piece_asks(&self) -> u64 {
        self.await_landing();
        let _entered = self.entered();
        self.segs()
            .iter()
            .filter_map(|s| s.lazy.as_ref().and_then(|l| l.keys.as_ref()))
            .map(|c| c.asks())
            .sum()
    }

    /// Whether this store's handles still end their reads through the
    /// checks of pieces left to them (`ATTN_LAZY`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn key_checks_routed(&self) -> bool {
        self.shared.attn_bits.load(AtomicOrdering::Acquire) & ATTN_LAZY != 0
    }

    /// The process's walks of a segment's key section in order outside the
    /// reads, by kind (`Walk`: a level-0 piece's walk for its facts at its
    /// open, an ordered index's rebuild, a piece's index written again with
    /// its facts, a partition's walk for a record with no value), each with the ones made under random
    /// advice, which no walk makes, and which a build without debug
    /// assertions does not count. The process's, every store's in it.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn in_order_walks() -> [[u64; 2]; 4] {
        std::array::from_fn(|i| {
            [
                IN_ORDER_WALKS[i][0].load(AtomicOrdering::Relaxed),
                IN_ORDER_WALKS[i][1].load(AtomicOrdering::Relaxed),
            ]
        })
    }

    /// Whether this open took one of the manifest's two slots with the
    /// other there and not taken: the other failed its check -- a write a
    /// power cut tore, or a slot damaged.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn slot_fell_back(&self) -> bool {
        self.shared.slot_fell_back
    }

    /// Ordered indexes this open made again from their segments' keys: those
    /// missing, damaged or describing another segment, and those an older
    /// release wrote, which gave an index its name unsynced.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn ord_rebuilt(&self) -> u64 {
        self.shared.ord_rebuilt.load(AtomicOrdering::Relaxed)
    }

    /// Ordered indexes this store rebuilt as it installed a segment it had
    /// just written: one its writer bound to another row than the segment's
    /// key section holds, which the install's open composes again.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn ord_rebuilt_at_install(&self) -> u64 {
        self.shared
            .ord_rebuilt_at_install
            .load(AtomicOrdering::Relaxed)
    }

    /// The partitions the open walked for a record with no value, the slot
    /// it took saying nothing of them (`MANIFEST_CLEAN`), and of those the
    /// ones that held one, which the scans take the merge paths around
    /// until a merge rewrites them (`State::segs_bare`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn bare_walks(&self) -> (u64, u64) {
        let w = &self.shared.bare_walks;
        (
            w[0].load(AtomicOrdering::Relaxed),
            w[1].load(AtomicOrdering::Relaxed),
        )
    }

    /// A test's: the pieces this store's open found laid below the fence
    /// their names give, and read and merged from where their keys lie
    /// (`Db::widen_below_fence`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn pieces_widened(&self) -> usize {
        self.shared.pieces_widened
    }

    /// A test's: the names of the live level-0 pieces, as the manifest
    /// holds them, a store under a cipher's among them.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn piece_names(&self) -> Vec<String> {
        self.await_landing();
        let _op = self.look();
        self.segs()
            .iter()
            .filter(|s| s.level == 0)
            .map(|s| s.name.clone())
            .collect()
    }

    /// A test's: whether the live table is a run of ordered ingest's.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn live_ordered(&self) -> bool {
        let _op = self.look();
        self.mem().ordered
    }

    /// Partitions' ordered-index heads copied into anonymous memory over
    /// the store's life, copies given back, and the bytes of the copies
    /// the live segments hold now (`Options::heads_owned`).
    #[doc(hidden)]
    pub fn heads_owned_counts(&self) -> (u64, u64, u64) {
        self.await_landing();
        let _e = self.r.entered();
        let bytes: usize = self.r.segs().iter().map(|s| s.heads_bytes()).sum();
        (
            self.shared.heads_events[0].load(AtomicOrdering::Relaxed),
            self.shared.heads_events[1].load(AtomicOrdering::Relaxed),
            bytes as u64,
        )
    }

    /// A test's: the writes counted since the store's last scan, by the
    /// commit's hand-over (`upkeep_since_scan`) and by the pass
    /// (`Reader::settle_due`), each of which reads whether scans are
    /// around from its count. The upkeep taken home to read the pass's.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn writes_since_scan(&mut self) -> (u64, u64) {
        self.take_back_upkeep();
        let fs = self.fs();
        (
            self.upkeep_since_scan,
            fs.writes_seen.get().saturating_sub(fs.writes_at_scan.get()),
        )
    }

    /// A test's: the heads' copies given back and not yet freed, each
    /// waiting for the readers pinned before its giving back.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn heads_retired_waiting(&self) -> usize {
        self.shared.retired_heads.len()
    }

    /// `Reader::memory_census` with the table a `sync` handed to a seal
    /// without freezing it, which only the writer holds.
    #[doc(hidden)]
    pub fn memory_census(&self) -> Vec<(String, u64)> {
        let handed: Vec<_> = self.mem_handed.iter().cloned().collect();
        let mut c = self.r.memory_census_with(&handed);
        // The log's buffer, by what it allocates: a batch's frames under a
        // policy that writes every commit, and every batch the log holds
        // under the one that does not (`SyncPolicy::Explicit`), up to its
        // cap, which is an owner of the process's memory as a table is. Of
        // a holding log's reservation, what it has written into: the rest
        // is address space no page stands behind.
        let wal = self.wal.touched.max(self.wal.pending.len());
        let wal = if self.wal.hold.is_some() {
            wal
        } else {
            self.wal.pending.capacity()
        };
        c.push(("wal_buffer".to_string(), wal as u64));
        // The blocks the store's pool holds for its next tables, and over
        // its life the blocks it gave out, took back, had made for it and
        // held none of the length of, with the kibibytes mapped fresh for
        // those: counts, and not bytes the process holds.
        let (held, takes, gives) = self.block_pool_counts();
        let (misses, missed) = self.block_pool_misses();
        let made = self.shared.block_pool.as_ref().map_or(0, |p| p.made());
        c.push(("block_pool".to_string(), held as u64));
        c.push(("block_pool_takes_n".to_string(), takes as u64));
        c.push(("block_pool_gives_n".to_string(), gives as u64));
        c.push(("block_pool_made_n".to_string(), made as u64));
        c.push(("block_pool_misses_n".to_string(), misses as u64));
        c.push(("block_pool_missed_kib_n".to_string(), (missed >> 10) as u64));
        let (held, takes, gives) = self.piece_pool_counts();
        c.push(("piece_pool".to_string(), held as u64));
        c.push(("piece_pool_takes_n".to_string(), takes as u64));
        c.push(("piece_pool_gives_n".to_string(), gives as u64));
        c
    }

    /// The writer's block cache by partition (`Reader::forms_by_partition`).
    #[doc(hidden)]
    pub fn forms_by_partition(&self) -> Vec<String> {
        self.r.forms_by_partition()
    }

    /// The sequence of the last manifest this store published: what the
    /// open read, plus one for every
    /// publish since. A landing in flight counts once it has published;
    /// `settle` first for the count of everything handed over.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn manifest_seq(&self) -> u64 {
        self.shared.manifest_seq.load(AtomicOrdering::Acquire)
    }

    /// A test's: the log sequence the next commit takes, which a manifest
    /// slot covers once its `covered` (`SlotWrite::covered`) is past every
    /// commit before it.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn next_seq(&self) -> u64 {
        self.wal.seq
    }

    /// Direct runs whose segment mapping the writer grew past the file's
    /// end for a recycled record stream, over this store's life.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn run_remaps(&self) -> u64 {
        self.shared.run_remaps.load(AtomicOrdering::Relaxed)
    }

    /// Blocks of a direct run's record stream given up for recycling
    /// once the file held them, over this store's life.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn stream_recycled(&self) -> u64 {
        self.shared.stream_recycled.load(AtomicOrdering::Relaxed)
    }

    /// The ordered runs of this store's life whose commits were sealed
    /// into the log as well, and those commits: every run and every
    /// commit of one under a cipher (`Db::log_run`), and none of a plain
    /// store's, which counts nothing here.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn direct_runs(&self) -> (u64, u64) {
        (
            self.shared.runs[0].load(AtomicOrdering::Relaxed),
            self.shared.runs[1].load(AtomicOrdering::Relaxed),
        )
    }

    /// Patches that copied a form shared with a published copy before
    /// writing it, over the store's life.
    #[doc(hidden)]
    pub fn forms_cloned(&self) -> u64 {
        self.shared.forms_cloned.load(AtomicOrdering::Relaxed)
    }

    /// Writes the settles have read from their batches' gathered records,
    /// over the store's life.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn settle_gathered(&self) -> u64 {
        self.shared.settle_gathered.load(AtomicOrdering::Relaxed)
    }

    /// A test's: while `on`, the upkeep thread holds the writer's upkeep
    /// before each pass it begins, as a thread behind the writer does, and
    /// the writer's writes and freezes go on past it. Nothing that takes
    /// the upkeep home -- a scan, a read of the forms' counters -- is made
    /// while it holds, since that waits for the pass in flight.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn hold_upkeep_pass(&self, on: bool) {
        Db::set_hold_bit(&self.shared.upkeep_hold_at, 1, on);
    }

    /// A test's: while `on`, the upkeep thread waits inside its pass, its
    /// state pinned, as a pass that faults on every key does; the writer's
    /// freezes and the seals' landings go on past it.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn hold_upkeep_pinned(&self, on: bool) {
        Db::set_hold_bit(&self.shared.upkeep_hold_at, 2, on);
    }

    /// A test's: while `on`, the upkeep thread waits inside each pass that
    /// is of the live table until the writer asks for its upkeep back: the
    /// pass then runs with the writer wanting it from its first step.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn hold_upkeep_unwanted(&self, on: bool) {
        Db::set_hold_bit(&self.shared.upkeep_hold_at, 8, on);
    }

    /// A test's: while `on`, the upkeep thread waits inside a settle's
    /// apply, at its look between two writes (`Options::settle_apply_looks`),
    /// its state pinned, as an apply that faults on every write does.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn hold_upkeep_applying(&self, on: bool) {
        Db::set_hold_bit(&self.shared.upkeep_hold_at, 4, on);
    }

    /// The blocks the store has been told its scans walked
    /// (`Shared::blocks_walked`): for a test.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn blocks_walked(&self) -> u64 {
        self.shared.blocks_walked.load(AtomicOrdering::Relaxed)
    }

    /// Whether the upkeep thread is waiting at a hold: for a test.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn upkeep_holding(&self) -> bool {
        self.shared.upkeep_holding.load(AtomicOrdering::Acquire)
    }

    /// A test's: while `on`, the publish that lands a seal's table waits
    /// between the state it has made, the kept tables copied into it, and
    /// its swap, so a look can be made to fall in that window.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn hold_landing_swap(&self, on: bool) {
        Db::set_hold_bit(&self.shared.kept_hold, 1, on);
    }

    /// Whether a landing is waiting at `hold_landing_swap`: for a test.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn landing_holding(&self) -> bool {
        self.shared.kept_holding.load(AtomicOrdering::Acquire) & 1 != 0
    }

    /// A test's: a look -- the scan or the pass that takes the writer's
    /// upkeep over a state -- waits before it stores where it stands, and
    /// a thread of this call's lets the held seals land once the look is
    /// waiting, waits for a landing to publish, and lets the look go on:
    /// the look then holds a state a landing has replaced since. The
    /// caller holds the seals' landing first (`hold_seal_landing`), and
    /// its thread is the one that looks.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn look_after_a_landing(&self) -> std::thread::JoinHandle<bool> {
        Db::set_hold_bit(&self.shared.kept_hold, 2, true);
        let shared = self.shared.clone();
        std::thread::spawn(move || {
            let t = std::time::Instant::now();
            let waited = |t: &std::time::Instant| t.elapsed() < std::time::Duration::from_secs(60);
            // Each poll sleeps before it looks, so that every line of it is
            // taken at its first look whether its condition held there or
            // not (`cover`).
            let poll = |until: &dyn Fn() -> bool| {
                std::iter::repeat(()).any(|()| {
                    std::thread::sleep(std::time::Duration::from_micros(200));
                    until() || !waited(&t)
                })
            };
            poll(&|| shared.kept_holding.load(AtomicOrdering::Acquire) & 2 != 0);
            let landed = shared.tables_landed.load(AtomicOrdering::Acquire);
            shared
                .seal_hold
                .fetch_and(!SEAL_HOLD_LANDING, AtomicOrdering::AcqRel);
            poll(&|| shared.tables_landed.load(AtomicOrdering::Acquire) != landed);
            let ok = waited(&t);
            shared.kept_hold.fetch_and(!2, AtomicOrdering::AcqRel);
            ok
        })
    }

    /// A test's: the upkeep thread's next look that moves where the look
    /// stands lands inside the writer's next freeze that read it behind,
    /// between the freeze's read and its publish. The look waits before it
    /// stores its position until the freeze waits; the freeze waits until
    /// the look has stored and trimmed; and the look then waits after its
    /// trim until `let_the_look_go`, so that nothing the upkeep does after
    /// it moves what the freeze left. Each wait is a minute at most. The
    /// caller's commit is lent to the upkeep thread, and its seal is the
    /// freeze; `look_inside_a_freeze_held` says after whether it was.
    /// `between_the_reads` holds the writer instead after the freeze's
    /// publish, between the two reads of its ask (`State::keeps_short`),
    /// so that the look stores and trims the published state there.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn look_inside_a_freeze(&self, between_the_reads: bool) {
        self.shared
            .kept_holding
            .fetch_and(!KEPT_CHAINED, AtomicOrdering::AcqRel);
        let writer = if between_the_reads {
            KEPT_HOLD_ASK
        } else {
            KEPT_HOLD_FREEZE
        };
        Db::set_hold_bit(
            &self.shared.kept_hold,
            writer | KEPT_HOLD_LOOK_STORE | KEPT_HOLD_LOOK_TRIMMED,
            true,
        );
    }

    /// Whether the freeze `look_inside_a_freeze` held published after the
    /// look stored its position and trimmed: for a test.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn look_inside_a_freeze_held(&self) -> bool {
        self.shared.kept_holding.load(AtomicOrdering::Acquire) & KEPT_CHAINED != 0
    }

    /// The upkeep thread's look held by `look_inside_a_freeze` let go,
    /// with every hold that call set.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn let_the_look_go(&self) {
        Db::set_hold_bit(
            &self.shared.kept_hold,
            KEPT_HOLD_FREEZE | KEPT_HOLD_ASK | KEPT_HOLD_LOOK_STORE | KEPT_HOLD_LOOK_TRIMMED,
            false,
        );
    }

    /// Tables the seals' landings have retired: for a test.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn tables_landed(&self) -> u64 {
        self.shared.tables_landed.load(AtomicOrdering::Acquire)
    }

    pub(super) fn set_hold_bit(hold: &std::sync::atomic::AtomicU8, bit: u8, on: bool) {
        if on {
            hold.fetch_or(bit, AtomicOrdering::AcqRel);
        } else {
            hold.fetch_and(!bit, AtomicOrdering::AcqRel);
        }
    }

    /// The bytes of forms the state readers follow holds published, and
    /// whether a replaced state not freed yet holds any: for a test.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn forms_in_states(&self) -> (usize, bool) {
        let _e = self.entered();
        let (mut retired, mut met) = (false, false);
        // A list found in a sweep's hands is asked for again, not taken for
        // an empty one; what was handed over to be freed is in no count.
        loop {
            self.shared.retired.census(&self.shared.readers, |s| {
                met = true;
                retired |= s.forms_bytes.load(AtomicOrdering::Relaxed) > 0
            });
            if met || self.shared.retired.len() == 0 {
                break;
            }
        }
        let given = &self.shared.readers.freer.states;
        given.census(&self.shared.readers, |p| retired |= p.bytes > 0);
        (
            self.state().forms_bytes.load(AtomicOrdering::Relaxed),
            retired,
        )
    }

    /// The bytes of forms given up and not yet free, a read's pin holding
    /// copies of them (`Shared::trim_owed`): for a test.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn forms_waiting_trim(&self) -> usize {
        // The asked first: both only grow, asked never past owed, and another
        // thread may owe and ask between the two.
        let asked = self.shared.trim_asked.load(AtomicOrdering::Acquire);
        let owed = self.shared.trim_owed.load(AtomicOrdering::Acquire);
        owed.saturating_sub(asked) as usize
    }

    /// The bytes of forms given up that a trim was asked for once no copy
    /// of them stood (`Shared::trim_asked`): for a test, which cannot tell
    /// that trim from the segment work's own among those begun
    /// (`Reader::forms_trims_begun`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn forms_trim_asked(&self) -> u64 {
        self.shared.trim_asked.load(AtomicOrdering::Acquire)
    }

    /// A test's: the writer has waited `ns` nanoseconds more for the
    /// upkeep thread, as its holds count (`Db::hold_within`), and from here
    /// its own waits, which the machine's load sets, are not counted.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn add_upkeep_wait(&self, ns: u64) {
        self.shared
            .upkeep
            .holds_told
            .store(true, AtomicOrdering::Relaxed);
        self.shared
            .upkeep
            .hold_ns
            .fetch_add(ns, AtomicOrdering::Relaxed);
    }

    /// Whether the writes have outrun the upkeep since the last scan:
    /// nothing is filed into forms until a scan comes.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn upkeep_outran(&self) -> bool {
        self.shared.outran()
    }

    /// A commit held to the pace waits until the thread has come within it,
    /// however long that is: for a test of the pace on a machine that keeps
    /// the thread off its core for longer than a commit's wait lasts
    /// (`PACE_WAIT_MOST`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn pace_waits_on(&self) {
        self.shared
            .upkeep
            .waits_on
            .store(true, AtomicOrdering::Relaxed);
    }

    /// Whether the upkeep thread has no pass to end and none to begin: for a
    /// test.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn upkeep_at_rest(&self) -> bool {
        self.shared.upkeep.caught_up()
    }

    /// Whether the upkeep thread is asked to give its forms up and has not
    /// yet, and what `State::replaced` keeps: for a test.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn upkeep_abandon_state(&self) -> (bool, usize, u64, u64) {
        let _e = self.entered();
        let st = self.state();
        (
            self.shared.abandon_at.load(AtomicOrdering::Acquire) != u64::MAX,
            st.replaced_kept(),
            st.lives,
            self.shared.upkeep_lives.load(AtomicOrdering::Relaxed),
        )
    }

    /// What the upkeep thread did over this store's life:
    /// passes, the times the writer took the upkeep back, the times it
    /// waited for a pass in flight, the microseconds it waited, the
    /// commits that held for their pass, the microseconds they held, and
    /// the microseconds the thread spent in its passes, the passes that
    /// found another table live than their commit's and filed nothing, a
    /// place that is 0, the microseconds of the passes the thread was on a
    /// core for, and the barriers the sweeps issued for the pins (`Readers`).
    /// The ninth place counted the passes cut short for the writer, which
    /// none is any more: it stands so that a suite of an older engine reads
    /// each of the others where it was. Atomics only: a read of them takes
    /// nothing back from the thread.
    #[doc(hidden)]
    pub fn upkeep_counts(&self) -> [u64; 11] {
        let l = &self.shared.upkeep;
        [
            l.passes.load(AtomicOrdering::Relaxed),
            l.takes.load(AtomicOrdering::Relaxed),
            l.waits.load(AtomicOrdering::Relaxed),
            l.wait_ns.load(AtomicOrdering::Relaxed) / 1000,
            l.holds.load(AtomicOrdering::Relaxed),
            l.hold_ns.load(AtomicOrdering::Relaxed) / 1000,
            l.busy_ns.load(AtomicOrdering::Relaxed) / 1000,
            l.skipped.load(AtomicOrdering::Relaxed),
            0,
            l.cpu_ns.load(AtomicOrdering::Relaxed) / 1000,
            self.shared.readers.barriers.load(AtomicOrdering::Relaxed),
        ]
    }
}

impl Db {
    /// The trim thread started at the open of a store that fits its forms
    /// from the start (`Options::forms_to_fit` with a stride), so that a
    /// handle's first request has a thread to wake. Another store starts it
    /// where one is first asked for: at the segment work's look that finds
    /// it short (`Maint::short_look`) or finds enough resident to be worth
    /// a look (`Maint::trim_ask`), at a landing short of room, at a
    /// snapshot's release, where forms are given up, and where a
    /// sweep has more to free than it does itself (`Freer`), which a store
    /// with threads of its own lets it from here on.
    pub(super) fn start_trimmer(&mut self) {
        if self.opts.publish_in_background {
            let freer = &self.shared.readers.freer;
            freer.arm(&self.shared, self.opts.forms_trim_bytes);
        }
        if self.opts.forms_to_fit {
            start_trimmer(&self.shared, &self.opts);
        }
    }

    /// The trim thread stopped and joined, which waits out a trim in
    /// progress, and the slot closed so that nothing starts it again; what it
    /// was handed and had not freed goes here (`Freer`). A
    /// test's hold on it is lifted first.
    pub(super) fn stop_trimmer(&mut self) {
        self.shared.trim_hold.store(false, AtomicOrdering::Release);
        let thread = self.shared.end_trimmer().and_then(|t| t.handle);
        let sh = &self.shared;
        // Nothing lent over either: the last of a merged segment in a store
        // of one file may wait for the device (`onefile::One::looked`).
        self.r.unlent(|| {
            if let Some(h) = thread {
                let _ = thread_joined("joins the trimmer", h);
            }
            sh.readers.freer.close(|| sh.free_given());
        });
    }

    /// Whether this process's allocator can say what it holds free, which
    /// the trim counts by (`Options::forms_trim_bytes`): not on a
    /// platform without glibc's, nor on a glibc older than 2.33. For a
    /// test that asks for a trim.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn trim_supported() -> bool {
        heap::resident().is_some()
    }

    /// This process's anonymous bytes resident beyond the allocator's use,
    /// what a trim at the rewarm reports giving back
    /// (`Options::zpages_rewarm_trims`). For a test.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn resident_beyond_use() -> Option<usize> {
        heap::resident_beyond_use()
    }

    /// The bytes of the engine's blocks mapped from the kernel and not yet
    /// unmapped, process-wide: zero past every
    /// store's close, which the leak test holds it to, and what the suite
    /// reads beside the allocator's bytes in use.
    #[doc(hidden)]
    pub fn mapped_bytes() -> usize {
        blocks::mapped_bytes()
    }

    /// How many of the jobs' large arrays have become mappings of the
    /// engine's own, process-wide and ever: a
    /// seal's sort, a segment writer's per-key arrays, an ordered index
    /// builder's keys, a merge's key list, a finish's trailer, each
    /// counted once as it passes `blocks::MAP_FROM` bytes, by which of
    /// those arrays it is (`blocks::Site`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn job_buffers_mapped() -> Vec<(&'static str, usize)> {
        blocks::big_maps()
    }

    /// How many cells the handles' memos have taken of their slabs
    /// (`Options::zpages_memo_slab`), process-wide and ever.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn memo_cells_taken() -> usize {
        blocks::slab_cells()
    }

    /// The bytes of those blocks the kernel has resident, read from it
    /// (`mincore`), process-wide: what the resident count
    /// (`Db::resident_beyond_use`) takes out, since a mapped page never
    /// touched is resident nowhere; the mapped bytes whole where the kernel
    /// cannot be asked.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn mapped_resident_bytes() -> usize {
        blocks::mapped_resident_bytes()
    }

    /// The engine's mapped blocks alive by length, process-wide, the most
    /// bytes first: for each length, how many blocks have it, the bytes of
    /// them the kernel has resident, and how many a pool holds idle
    /// (`BLOCK_POOL_BYTES`). What owns
    /// the mapped bytes, read beside the process's anonymous mappings,
    /// which the kernel merges where two lie side by side and so cannot
    /// say alone which are the engine's. It takes the list's lock for a
    /// copy and asks the kernel each block's pages, and takes nothing of a
    /// store's, so a thread beside a pass can read it. For the suite.
    #[doc(hidden)]
    pub fn mapped_by_length() -> Vec<(usize, usize, usize, usize)> {
        blocks::by_length()
    }
    /// The jobs' large mappings standing now, by site and in bytes,
    /// process-wide (`blocks::big_live`): what of `mapped_by_length` is a
    /// job's array and not a table's block. For the suite.
    #[doc(hidden)]
    pub fn mapped_by_site() -> Vec<(&'static str, usize)> {
        blocks::big_live()
    }
    /// A trim of every arena now, on the calling thread. For a test of what
    /// the resident count reads before and after one.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn trim_now() {
        heap::trim();
    }

    /// A test's: while `on`, the trim thread waits where a trim would
    /// begin, as one that took long would keep it, so a test can ask what
    /// the rest of the store does meanwhile; `forms_trims_begun` says it
    /// is there. Lifted at the close.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn hold_trim(&self, on: bool) {
        self.shared.trim_hold.store(on, AtomicOrdering::Release);
    }

    /// A test's: `hold_trim(false)` after `after`, from a thread of its
    /// own, for a test whose thread is the writer waiting on a store
    /// that the hold keeps. The thread ends as soon as the hold is lifted
    /// by another hand, so a test that lifts it is not made to wait out
    /// the time.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn release_trim_after(&self, after: std::time::Duration) -> std::thread::JoinHandle<()> {
        let shared = self.shared.clone();
        std::thread::spawn(move || {
            let t = std::time::Instant::now();
            while t.elapsed() < after && shared.trim_hold.load(AtomicOrdering::Acquire) {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            shared.trim_hold.store(false, AtomicOrdering::Release);
        })
    }

    /// Snapshots the seal thread published over the table it was writing
    /// over this store's life. For a test:
    /// a read during a seal that adopts one builds none of its own.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn seal_snapshots(&self) -> u64 {
        self.shared.snap_sealed.load(AtomicOrdering::Relaxed)
    }
}

#[cfg(test)]
mod unscanned_tests {
    use super::*;

    /// What the look for forms nobody scans does with its state: an ask that
    /// stands is not made again, a walk the writer's own scans have not said is
    /// said first, and with nothing owed the time and the reads begin anew.
    #[test]
    fn a_look_asks_once_and_begins_anew_with_nothing_owed() {
        let d = crate::scratch::path("unscanned-look");
        let _ = std::fs::remove_dir_all(&d);
        let mut db = Db::create(
            &d,
            Options {
                publish_in_background: false,
                ..Options::default()
            },
        )
        .unwrap();
        let asks = |db: &Db| db.shared.abandons_unscanned.load(AtomicOrdering::Relaxed);
        let op = db.op();
        let at = db.shared.scans_all();
        db.unscanned.asked = Some(at);
        db.shared.outran_at.store(at + 1, AtomicOrdering::Release);
        assert!(db.unscanned_look(5_000), "the ask stands");
        assert_eq!((db.unscanned.asked, asks(&db)), (Some(at), 0));

        db.unscanned = Unscanned::default();
        db.r.walked.set(3);
        let said = db.shared.blocks_walked.load(AtomicOrdering::Relaxed);
        assert!(!db.unscanned_look(5_000));
        let now = db.shared.blocks_walked.load(AtomicOrdering::Relaxed);
        assert_eq!((now - said, db.r.walked.get()), (3, 0));

        db.unscanned.since = Some((std::time::Instant::now(), Default::default()));
        db.unscanned.points = u64::MAX;
        assert!(!db.unscanned_look(5_000));
        assert!(db.unscanned.since.is_none());
        assert_eq!(db.unscanned.points, 0, "no point read yet");
        drop(op);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A store whose every key was deleted has a block to build still: the
    /// forms stand until what was waited for them has come to that one's.
    #[test]
    fn a_store_of_no_key_has_a_block_to_build() {
        let d = crate::scratch::path("unscanned-no-key");
        let _ = std::fs::remove_dir_all(&d);
        let o = Options {
            publish_in_background: false,
            ..Options::default()
        };
        let mut db = Db::create(&d, o).unwrap();
        let op = db.op();
        let sh = db.shared.clone();
        for (waits, asked) in [(0, false), (FORM_BUILD_NS - 1, false), (1, true)] {
            sh.fault_ns.fetch_add(waits, AtomicOrdering::Relaxed);
            assert_eq!(db.unscanned_look(0), asked, "{waits} ns more");
        }
        drop(op);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The waits outgrow what is paid at twice it, and none outgrow none.
    #[test]
    fn waits_outgrow_what_the_scans_pay_at_twice_it() {
        assert!(!outgrown((0, 0)));
        assert!(outgrown((1, 0)));
        assert!(outgrown((100, 50)));
        assert!(!outgrown((100, 51)));
    }

    #[test]
    fn a_rest_is_no_part_of_the_time_around_it() {
        let ms = std::time::Duration::from_millis;
        let mut l = Lately::default();
        assert_eq!(l.step(ms(0), 1, 10), (1, 10));
        assert_eq!(l.step(ms(500), 2, 20), (3, 30));
        // The second before is kept beside the one in progress, no older.
        assert_eq!(l.step(ms(1_000), 4, 40), (7, 70));
        assert_eq!(l.step(ms(1_900), 8, 80), (15, 150));
        assert_eq!(l.step(ms(2_000), 16, 160), (28, 280));
        // A rest is told with what came with it, and to nothing after.
        assert_eq!(l.step(ms(6_000), 5, 4_000), (5, 4_000));
        assert_eq!(l.step(ms(6_010), 5, 10), (5, 10));
        assert_eq!(l.step(ms(6_020), 5, 10), (10, 20));
    }

    #[test]
    fn a_scan_pays_back_the_blocks_it_walked_and_no_more() {
        let mut u = Unscanned::default();
        u.tally(1_000_000, 1_000_000, 1_000);
        assert_eq!((u.owed_held, u.owed_faulted), (0, 0), "before the forms");
        u.tally(1_010_000, 1_020_000, 1_001);
        assert_eq!((u.owed_held, u.owed_faulted), (6_000, 20_000));
        u.tally(1_010_000, 1_020_000, 1_003);
        assert_eq!((u.owed_held, u.owed_faulted), (0, 18_000));
        // Nothing is kept of what is paid past what is owed.
        u.tally(1_010_000, 1_020_000, 2_000);
        assert_eq!((u.owed_held, u.owed_faulted), (0, 0));
        u.tally(1_010_001, 1_020_000, 2_000);
        assert_eq!((u.owed_held, u.owed_faulted), (1, 0));
    }

    /// Point reads that wait 10 ms a step on faults the cache makes beside
    /// a commit a step, a scan every so many steps, at three sizes: the
    /// forms are given up or the compact form is bought, in no more steps
    /// than the form is bought in where the faults are never called the
    /// cache's.
    #[test]
    fn faults_beside_scans_end_in_one_of_the_two_at_every_size() {
        const STEP_NS: u64 = 10_000_000;
        #[derive(Debug, PartialEq)]
        enum End {
            GivenUp(u64),
            Bought(u64),
        }
        for keys in [400_000u64, 3_000_000, 100_000_000] {
            let blocks = keys.div_ceil(CACHE_BLOCK as u64);
            // The compact form's build by its keys, 0.7 us of CPU each.
            let c_build = keys as f64 * 0.7e-6;
            let run = |every: u64, walks: u64, called: bool| {
                let mut sel = zselect::ZSelect::new();
                let mut owed = Unscanned::default();
                let (mut faults, mut looks) = (Lately::default(), Lately::default());
                let (mut waited, mut walked) = (0u64, 0u64);
                owed.tally(0, 0, 0);
                for step in 1..=100_000u64 {
                    let now = zselect::CENSUS_INTERVAL * step as u32;
                    let paid = if every > 0 && step.is_multiple_of(every) {
                        walks
                    } else {
                        0
                    };
                    walked += paid;
                    waited += STEP_NS;
                    let displaced = outgrown(faults.step(now, STEP_NS, paid * FORM_BUILD_NS));
                    let d = sel.step(&zselect::Input {
                        now,
                        model: step.is_multiple_of(10).then_some(zselect::Model {
                            phi_raw: 0.5,
                            phi_z: Some(0.0),
                            phi_z_scan: Some(0.0),
                            refault_rate: 0.0,
                            budget: 870_000_000,
                        }),
                        census: zselect::Census {
                            reads: zselect::Window {
                                ops: 500,
                                faults: 250,
                            },
                            refaults: Some(250),
                            ..zselect::Census::default()
                        },
                        sampler: Some(zselect::Sampler {
                            costs: zselect::Costs::default(),
                            c_build,
                            declined: false,
                            generation: 0,
                            attach: false,
                        }),
                        displaced: called && displaced,
                        ..zselect::Input::default()
                    });
                    if d.event == Some(zselect::Event::BuildStart) {
                        return End::Bought(step);
                    }
                    let since = owed.tally(0, waited, walked);
                    let step_ns = zselect::CENSUS_INTERVAL.as_nanos() as u64;
                    let lately = looks.step(now, since, step_ns);
                    let (held, faulted) = (owed.owed_held, owed.owed_faulted);
                    if called && unscanned_costs(held, faulted, blocks, lately, true) {
                        return End::GivenUp(step);
                    }
                }
                panic!("neither: {keys} keys, a scan of {walks} every {every}");
            };
            for every in [0, 1, 2, 3, 5, 10] {
                let End::Bought(base) = run(every, 1, false) else {
                    unreachable!()
                };
                for walks in [1, blocks] {
                    let got = run(every, walks, true);
                    let what =
                        format!("{keys} keys, {walks} blocks every {every}: {got:?}, {base}");
                    let (End::GivenUp(at) | End::Bought(at)) = got;
                    assert!(at <= base, "{what}");
                    // A block's worth leaves the waits owed, and a scan of
                    // the store a step pays them where building it takes
                    // longer than a step's wait.
                    if every == 0 || walks == 1 {
                        assert!(matches!(got, End::GivenUp(_)), "{what}");
                    } else if every == 1 && blocks * FORM_BUILD_NS >= STEP_NS {
                        assert!(matches!(got, End::Bought(_)), "{what}");
                    }
                }
            }
        }
    }

    /// A store of `keys` keys in partitions, scanned whole, whose upkeep is
    /// level 1's.
    fn scanned(name: &str, keys: u32, sync: SyncPolicy) -> (PathBuf, Db) {
        let d = crate::scratch::path(name);
        let _ = std::fs::remove_dir_all(&d);
        let mut db = Db::create(
            &d,
            Options {
                upkeep: Upkeep::Background(1),
                sync,
                ..Options::default()
            },
        )
        .unwrap();
        for i in 0..keys {
            db.put(&i.to_be_bytes(), b"a");
        }
        db.commit().unwrap();
        db.flush().unwrap();
        db.settle().unwrap();
        let mut n = 0;
        db.scan(b"", usize::MAX, |_, _| n += 1).unwrap();
        assert_eq!(n, keys);
        (d, db)
    }

    /// A batch the writer files itself, where its commit does not sync, is
    /// a wait for the filing as the thread's is.
    #[test]
    fn the_writers_own_filing_is_a_wait_for_it() {
        let (d, mut db) = scanned("own-filing", 20_000, SyncPolicy::EveryN(1_000_000));
        let held = |db: &Db| db.shared.upkeep.hold_ns.load(AtomicOrdering::Relaxed);
        for i in 0..UPKEEP_WAKE_WRITES as u32 {
            db.put(&(i * 7).to_be_bytes(), b"b");
        }
        let (before, lent) = (held(&db), db.upkeep_lent);
        db.commit().unwrap();
        assert_eq!(db.upkeep_lent, lent, "premise: no thread has the batch");
        assert!(db.fs().pending.borrow().is_empty(), "premise: it is filed");
        assert!(held(&db) > before);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }

    /// What was owed of forms given up is owed no more once a scan takes
    /// them back, whoever asked for them: a small wait after is not added
    /// to a balance of before.
    #[test]
    fn forms_the_writes_outran_leave_nothing_owed() {
        let keys = 20_000u32;
        let (d, mut db) = scanned("outran-owes", keys, SyncPolicy::Always);
        let built = u64::from(keys).div_ceil(CACHE_BLOCK as u64) * FORM_BUILD_NS;
        let write = |db: &mut Db, i: u32| {
            db.put(&i.to_be_bytes(), b"b");
            db.commit().unwrap();
            db.read_all(&i.to_be_bytes(), |_| ()).unwrap();
        };
        db.add_upkeep_wait(0);
        write(&mut db, 1);
        db.add_upkeep_wait(built - 1);
        write(&mut db, 2);
        write(&mut db, 3);
        assert_eq!(db.unscanned.owed_held, built - 1, "premise: just short");
        // The ask of a publish that kept no table for the thread.
        let now = db.shared.scans_all();
        db.shared.abandon_at.store(now, AtomicOrdering::Release);
        write(&mut db, 4);
        db.settle().unwrap();
        assert!(db.upkeep_outran(), "premise: given up");
        db.scan(&9u32.to_be_bytes(), 1, |_, _| ()).unwrap();
        for i in 5..9 {
            db.add_upkeep_wait(FORM_BUILD_NS);
            write(&mut db, i);
        }
        assert!(db.unscanned.owed_held < built / 2, "nothing of before");
        assert_eq!(db.stats().upkeep_abandons_unscanned, 0);
        db.settle().unwrap();
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_wait_is_held_to_the_building_and_to_the_writers_time() {
        let building = 1_000 * FORM_BUILD_NS;
        let share = building * UNSCANNED_SHARE;
        let past = share + UNSCANNED_SHARE;
        // The writer's wait alone, the two together, and the faults alone,
        // which need no share and no read.
        for (held, faulted, wall, want, unread) in [
            (building, 0, building, true, false),
            (building - 1, 0, building, false, false),
            (building, 0, share, true, false),
            (building, 0, past, false, false),
            (building - 1, 1, share, true, false),
            (building - 1, 1, past, false, false),
            (1, building - 1, past, false, false),
            (1, building - 1, share, true, false),
            (0, building, past, true, true),
            (0, building - 1, 0, false, false),
        ] {
            for (read, want) in [(true, want), (false, unread)] {
                assert_eq!(
                    unscanned_costs(held, faulted, 1_000, (held + faulted, wall), read),
                    want,
                    "{held} {faulted} {wall} {read}"
                );
            }
        }
        assert!(unscanned_costs(
            u64::MAX,
            u64::MAX,
            1_000,
            (0, u64::MAX),
            true
        ));
        assert!(!unscanned_costs(1, 1, u64::MAX, (2, 0), true));
        // The suite's two shapes at a hundred thousand keys, a mix of
        // hundred-write commits and a rewrite beside a reader, by the wait
        // and the time each took.
        let blocks = 100_000u64.div_ceil(CACHE_BLOCK as u64);
        let ms = 1_000_000;
        assert!(!unscanned_costs(
            9 * ms,
            0,
            blocks,
            (9 * ms, 200 * ms),
            true
        ));
        assert!(unscanned_costs(
            42 * ms,
            0,
            blocks,
            (42 * ms, 181 * ms),
            true
        ));
    }
}
