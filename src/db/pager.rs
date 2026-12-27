//! A store under a cipher read by the piece: the plaintext of its files
//! held in a cache of bounded size, decrypted where it is first read and
//! given back where it has not been read for a while.
//!
//! A store reads by lending from mappings, and under a cipher the caller
//! supplies (`Encryption::Cipher`, `db::vault`) the plaintext is the process's
//! to hold: the kernel cannot decrypt a page into its cache. Here a file is
//! address space its plaintext's length, of which a chunk is present once
//! something has asked for it, and the chunks nobody has asked for lately are
//! given back when the cache passes its budget. A store of any size opens by
//! reading its files' headers, reads at the rate of its misses, and holds the
//! plaintext it was told it may.
//!
//! ## The pieces
//!
//! `Paged` is one file: a shared mapping of a memory file the plaintext's
//! length, a state a chunk, and the envelope (`supdb::crypt`) the chunks
//! are decrypted from. It is what stands behind a `bytes::MmapBytes` of
//! the paged kind, and `ensure` is the one way in: the readers of the
//! format ask their source for every range before they read it
//! (`Bytes::piecewise`, `flatindex::Pieces`), and for a paged file the ask
//! is a look at each chunk's state, one load where the chunk is present.
//!
//! `Pager` is the store's cache: what it holds against what it may, the
//! thread that gives chunks back, and the failure it remembers.
//!
//! ## What is given back, and when it is safe to
//!
//! A chunk is a stored page less its tag, so two chunks share a page of
//! plaintext and a page cannot be given back for one of them. What is
//! given back is a unit: the least run of chunks that is whole pages,
//! 256 of them, a megabyte. A unit with a chunk read since the evictor
//! last looked is passed over and its chunks marked unread, so a unit
//! goes when a whole pass has found nothing of it wanted.
//!
//! What the cache holds is counted by the page (`Paged::pages`): a chunk
//! read far from any other is the two pages it lies in, and counted by its
//! own bytes a cache of such chunks holds more memory than it was told.
//!
//! A reader holds what it was lent for the length of its operation, and
//! nothing says where in the mapping that is. So a unit is given back in
//! three steps. Its chunks are marked dying, after which a reader that
//! asks for one takes the unit back for itself (`rescue`) or, if the pages
//! are already going, waits for them to be gone and decrypts again. Then
//! the evictor waits out every reader that could have been lent a byte
//! before the mark: the store's reader table, by the epoch it bumps after
//! marking (`Grace`), and the threads that read with no slot in it, by the
//! era each stands at (`Hold`). Then the pages go. A reader pins before it
//! asks and the evictor marks before it reads the pins, both sequentially
//! consistent, so one of them sees the other.
//!
//! Addresses do not move, and a chunk decrypted again is the same bytes
//! at the same place: a reader that rests (`Hold::rest`) may keep a borrow
//! across it as long as it asks for the range again before it reads it.
//!
//! A merge may read its inputs beside the cache instead (`Hold::beside`,
//! `Stream`): each chunk decrypted into a buffer of
//! the merge's own, which the cache neither holds nor gives back, and
//! which the merge's rests write again. There a range asked for again
//! after a rest is the same bytes at another address, and what is read
//! after a rest is only what was asked for after it, which is how every
//! walk of a merge reads (`db::merge_ranks`).
//!
//! ## Who waits
//!
//! The evictor waits for readers, so a cache can run past its budget for as
//! long as some reader holds what it was lent, and two lines past the budget
//! say who waits for it in turn. Past the first (`crowded`, a sixteenth of the
//! budget over it) the store's own work does: a merge and a builder at their
//! rests, each for a breath at most and only for what it has put into the
//! cache itself (`Hold::rest`). A builder of the block cache stops if the
//! cache is crowded still, and one that is a commit's own fill rests a share
//! of its time over all the commits, and none where the cache is full at the
//! least its room leaves it (`db::Reader::writer_rest`). Past the second
//! (`swamped`, half the budget over it) a caller's read does, before it
//! begins. While a commit waits for the store's pieces the two lines change
//! places, and the merges and the builders go ahead of the reads
//! (`Pager::hurry`). Both are drawn against what the cache could give back: a
//! file being written is in memory whole until it has its envelope, counted in
//! what the cache holds, and no wait is for it.
//!
//! A reader that waits for another thread, or for the device, says for the
//! length of the wait that it holds nothing (`db::Reader::unlent`): pinned
//! and silent, it would hold the evictor for a wait in which it reads
//! nothing.
//!
//! ## What can go wrong
//!
//! A chunk that fails its tag, or an envelope that is not what its header
//! says, is the store damaged or changed, found at the read that first
//! wants the bytes and not at the open. The read path's answers are `Option`s in
//! which a failed read and an absent key look the same, so the pager
//! remembers the failure (`poison`) and every operation of the store
//! answers with it from then on (`Pager::check`): a store under a cipher
//! does not answer a read its bytes failed.

// The door (scripts/door/clippy.toml, tests/data/door.txt): the cache's memory files, their
// mappings and their advice.
#![allow(clippy::disallowed_methods, clippy::disallowed_types)]

#[cfg(feature = "cipher")]
use crate::bytes::{pages_inside, pages_of, Paging};
use crate::crypt::Aead;
#[cfg(feature = "cipher")]
use crate::crypt::{self, Header, TAG};
use std::cell::Cell;
#[cfg(feature = "cipher")]
use std::fs::File;
use std::io::Result;
#[cfg(feature = "cipher")]
use std::io::{Error, ErrorKind};
#[cfg(feature = "cipher")]
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicU8, AtomicUsize, Ordering};
#[cfg(feature = "cipher")]
use std::sync::{Arc, Condvar, OnceLock, RwLock, Weak};
use std::sync::{Mutex, MutexGuard};
#[cfg(feature = "cipher")]
use std::time::Duration;

type DynAead = dyn Aead + Send + Sync;

/// A chunk's states. `COLD` and `HOT` are a chunk present, lent to whoever
/// asks; `HOT` is one asked for since the evictor last looked. `DYING` is
/// a chunk present in a unit the evictor has marked: not lent until the
/// unit is taken back.
#[cfg(feature = "cipher")]
const EMPTY: u8 = 0;
#[cfg(feature = "cipher")]
const BUSY: u8 = 1;
#[cfg(feature = "cipher")]
const COLD: u8 = 2;
#[cfg(feature = "cipher")]
const HOT: u8 = 3;
#[cfg(feature = "cipher")]
const DYING: u8 = 4;

/// A unit's states: lent from, marked and waiting out its readers, and its
/// pages going.
#[cfg(feature = "cipher")]
const LIVE: u8 = 0;
#[cfg(feature = "cipher")]
const EVICTING: u8 = 1;
#[cfg(feature = "cipher")]
const FREEING: u8 = 2;

/// The stored chunk a store's envelopes are written in, and the plaintext
/// in one: `crypt`'s default, which is what `Vault::write_envelope` writes.
#[cfg(feature = "cipher")]
pub(crate) const CHUNK_SHIFT: u32 = crypt::DEFAULT_CHUNK_SHIFT;
#[cfg(feature = "cipher")]
pub(crate) const CHUNK: usize = (1 << CHUNK_SHIFT) - TAG;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(feature = "cipher")]
fn page_size() -> usize {
    crate::bytes::os_page_size().max(4096)
}

/// Chunks in a unit: the least count whose plaintext is whole pages. A
/// chunk is `2^12 - 16` bytes, so 256 of them are 255 pages of four
/// kilobytes, and on a machine of larger pages as many times that as the
/// page is larger.
#[cfg(feature = "cipher")]
fn unit_chunks() -> usize {
    256 * (page_size() / 4096)
}

// ------------------------------------------------------------------ lanes --

thread_local! {
    /// Pins this thread holds that an evictor waits out, of either kind: a
    /// hold on a pager (`Pager::hold`), or a slot of a store's reader table
    /// pinned (`debug_pinned`). Counted under debug assertions alone, for
    /// the check in `Paged::ensure` that nothing is lent to a thread with
    /// neither.
    static PINS: Cell<u32> = const { Cell::new(0) };

    /// Those of them that are the store's own, a merge's or a builder's
    /// hold or a slot of the writer's or its threads', under debug
    /// assertions: what a wait of the store's asks (`holds_nothing`).
    static LENT: Cell<u32> = const { Cell::new(0) };
}

#[cfg(feature = "cipher")]
thread_local! {
    /// The bytes this thread has put into the caches of the process: the
    /// chunks it decrypted into one and the files it wrote. What a hold's
    /// rest asks whether it has anything to wait for (`Hold::rest`).
    static PUT: Cell<u64> = const { Cell::new(0) };
}

#[cfg(all(test, feature = "cipher"))]
thread_local! {
    /// The chunks this thread has decrypted into the caches of the process:
    /// its own part of `Counts::fills`.
    static FILLED: Cell<u64> = const { Cell::new(0) };
}

/// The chunks this thread has decrypted (`FILLED`), for a test of what one
/// walk reads while the segment work reads beside it.
#[cfg(all(test, target_os = "linux", feature = "cipher"))]
pub(crate) fn filled_here() -> u64 {
    FILLED.get()
}

#[cfg(all(test, target_os = "linux"))]
thread_local! {
    /// This thread's looks at a cache that it found not full
    /// (`Pager::pressed`), and of the last of them the budget, what was held
    /// and what of it could be given back.
    static NOT_FULL: Cell<(u64, [u64; 3])> = const { Cell::new((0, [0; 3])) };
}

/// The chunks this thread has read, and its looks at a cache not full with
/// the last one's bytes (`NOT_FULL`), for the words of a test.
#[cfg(all(test, target_os = "linux", feature = "cipher"))]
pub(crate) fn reads_here() -> (u64, (u64, [u64; 3])) {
    (FILLED.get(), NOT_FULL.get())
}

/// What this thread has put into the caches (`PUT`), for a test of whose
/// the chunks read are.
#[cfg(all(test, target_os = "linux", feature = "cipher"))]
pub(crate) fn put_here() -> u64 {
    PUT.get()
}

#[cfg(feature = "cipher")]
thread_local! {
    /// When this thread's last wait for a crowded cache ended with the cache
    /// as crowded (`Pager::working`).
    static BREATHED: Cell<Option<std::time::Instant>> = const { Cell::new(None) };
}

/// No build without the cipher pins a cache (`cipher`): a hold is a type
/// nothing makes there, and every branch on one is removed.
#[cfg(not(feature = "cipher"))]
#[derive(Debug)]
pub(crate) enum Hold {}

#[cfg(not(feature = "cipher"))]
impl Hold {
    pub(crate) fn alone(self) -> Hold {
        match self {}
    }
    pub(crate) fn idle<T>(&self, _wait: impl FnOnce() -> T) -> T {
        match *self {}
    }
    pub(crate) fn rest(&self) {
        match *self {}
    }
    pub(crate) fn took_idle(&self) -> bool {
        match *self {}
    }
    pub(crate) fn wanted(&self) -> bool {
        match *self {}
    }
}

/// A thread's reads of a store's paged files protected for as long as this
/// lives: what a thread with no slot in the store's reader table holds
/// while it reads them -- a merge over its inputs, an open over its
/// segments. It stands at the era the pager was in when it was taken, and
/// the evictor, having marked what it means to give back, moves the era on
/// and waits for every hold to be at the new one or gone.
#[cfg(feature = "cipher")]
pub(crate) struct Hold {
    pager: Arc<Pager>,
    at: Arc<AtomicU64>,
    /// Whether the hold has stood for nothing since it was last asked
    /// (`idle`, `took_idle`).
    idled: Cell<bool>,
    /// How many times the holder has rested or idled: points at which it
    /// holds nothing it was lent, after which a view read in order under
    /// this hold writes its buffer again (`Stream`).
    rests: Arc<AtomicU64>,
    /// The bytes the hold's streams have been given buffers for since it
    /// last rested (`Ring::take`).
    streamed: Arc<AtomicU64>,
    /// `PUT` as it stood at the last rest that waited, or at the taking.
    put: Cell<u64>,
    /// The bytes of the inputs opened under the hold (`beside`).
    opened: Cell<u64>,
    /// Whether the hold is one its thread's waits are asked about
    /// (`LENT`); all but an open's are (`alone`).
    #[cfg(debug_assertions)]
    asked: Cell<bool>,
    /// The thread's own: the debug count of pins is the thread's.
    _thread: std::marker::PhantomData<*const ()>,
}

#[cfg(feature = "cipher")]
impl Hold {
    /// This thread's counts of what it holds, for the checked build.
    #[inline(always)]
    fn counted(&self, _taken: bool) {
        debug_pinned(_taken);
        #[cfg(debug_assertions)]
        if self.asked.get() {
            debug_lent(_taken);
        }
    }

    /// The hold of a thread no other fills the cache beside, an open's: its
    /// waits keep nothing from anybody, and a checked build asks nothing of
    /// them (`holds_nothing`).
    pub(crate) fn alone(self) -> Hold {
        #[cfg(debug_assertions)]
        if self.asked.replace(false) {
            debug_lent(false);
        }
        self
    }

    /// The hold at the era as it stands: a store, and the era read again,
    /// so an era the evictor moved between the two is not the one left
    /// standing. Sequentially consistent, as the evictor's move and its
    /// reads of the holds are: whichever of the two came second sees the
    /// first.
    fn pin(&self) {
        idle_class_holds_nothing();
        stand_at::<true>(&self.pager.era, &self.at);
    }

    /// A point where this thread reads nothing it was lent before: the
    /// hold moves to the era as it stands, so what the evictor marked
    /// before now is no longer waited for on this thread's account. The
    /// caller asks again for whatever it means to read after; a range
    /// asked for again is the same bytes at the same address.
    ///
    /// And where the cache is well past its budget, a wait for it to come
    /// back (`Pager::breathe`), holding nothing: a merge reads its inputs
    /// in order at the cipher's rate, hundreds of megabytes a second, and
    /// whenever the evictor waited fifty milliseconds for some reader the
    /// merges beside it had read the store into the cache. Only a holder
    /// that has put something into the cache since it last waited waits
    /// (`PUT`): a merge that reads its inputs beside the cache takes nothing
    /// of it, and asleep for what the scans beside it read it gave them the
    /// room and the store its pieces. Nor behind the readers where a commit
    /// waits for it (`Pager::hurry`).
    pub(crate) fn rest(&self) {
        self.rested();
        if self.put.get() != PUT.get() && self.pager.holders_wait() {
            self.put.set(PUT.get());
            self.at.store(0, Ordering::SeqCst);
            self.pager.breathe();
        }
        self.pin();
    }

    /// `wait` run with the hold standing for nothing, as it does in a
    /// rest's breath: for a step of the holder's that reads no file of
    /// the store and takes long -- a merge writing a finished output's
    /// envelope, fifty megabytes sealed, written and synced on the
    /// merge's own thread. With the hold left at its era the evictor
    /// waited the write out, a tenth of a second and more at every output
    /// of every merge, while the readers beside it filled the cache past
    /// its budget. Under debug assertions a read of a file inside what was
    /// called a wait panics (`debug_pinned`), as it does inside
    /// `db::Reader::unlent`. What the holder was lent before it is asked
    /// for again after, which `took_idle` is for.
    pub(crate) fn idle<T>(&self, wait: impl FnOnce() -> T) -> T {
        self.rested();
        self.at.store(0, Ordering::SeqCst);
        self.counted(false);
        let r = wait();
        self.pin();
        self.counted(true);
        self.idled.set(true);
        r
    }

    fn rested(&self) {
        self.rests.fetch_add(1, Ordering::Relaxed);
        self.streamed.store(0, Ordering::Relaxed);
    }

    /// Whether a rest is worth making now, whatever the holder has counted:
    /// a pass of the evictor waits on this hold, having moved the era past
    /// it, or the holder's streams have written `STREAM_REST` bytes since
    /// it last rested. A count of keys alone bounds neither where the
    /// values are wide.
    pub(crate) fn wanted(&self) -> bool {
        self.at.load(Ordering::Relaxed) < self.pager.era.load(Ordering::Relaxed)
            || self.streamed.load(Ordering::Relaxed) >= STREAM_REST
    }

    /// Whether the hold has idled since this was last asked, for a walk
    /// that keeps what it was lent from one step to the next: an idle is
    /// a rest, after which it asks again.
    pub(crate) fn took_idle(&self) -> bool {
        self.idled.replace(false)
    }

    /// Whether the holder, a merge, reads its next input, of `bytes`, beside
    /// the cache: where it is told to (`StoreCipher::merges_beside_cache`),
    /// and in a cache whose budget is what others leave of a room, wherever
    /// this input and those opened under the hold before it do not fit what
    /// the cache has free. Read through such a cache they put out what the
    /// readers beside are reading and are put out by them, and the merge goes
    /// at the evictor's rate while the store's pieces, and the commits that
    /// wait for them, pile up behind it.
    pub(crate) fn beside(&self, bytes: u64) -> bool {
        let opened = self.opened.get().saturating_add(bytes);
        self.opened.set(opened);
        self.pager.beside.load(Ordering::Relaxed)
            || self.pager.follow.is_some()
                && self.pager.could_give().saturating_add(opened) > self.pager.budget()
    }

    /// A view of the file whose envelope is `back`, read in order under
    /// this hold and kept out of the store's cache (`Stream`), taking the
    /// chunks the cache's view `cached` holds from it.
    #[cfg(feature = "cipher")]
    pub(crate) fn stream(
        &self,
        back: Back,
        cached: Option<Arc<Paged>>,
        label: &str,
    ) -> Result<Arc<Stream>> {
        Stream::new(
            &self.pager,
            back,
            cached,
            self.rests.clone(),
            self.streamed.clone(),
            label,
        )
    }
}

#[cfg(feature = "cipher")]
impl Drop for Hold {
    fn drop(&mut self) {
        self.counted(false);
        self.at.store(0, Ordering::SeqCst);
        lock(&self.pager.holds).retain(|a| !Arc::ptr_eq(a, &self.at));
    }
}

/// Under debug assertions, that the thread standing a hold, at its taking
/// and at every rest, is not in the idle scheduling class (`SCHED_IDLE`).
/// The kernel runs a thread of that class only when nothing else wants its
/// core, and every moment it is off its core is a wait under its hold that
/// does not say it holds nothing: the evictor waits it out, and the cache
/// holds whatever the threads beside it read meanwhile. A form builder of
/// that class, beside four busy threads, held the evictor 120 to 400 ms,
/// in which the segment work took a merge's outputs in whole, and the
/// cache held five to nine times its budget. A thread cannot leave the
/// class again without a privilege the store does not ask for, so a
/// thread that will hold stays out of it, and no thread of the store
/// enters it (`db::low_io_priority`).
#[cfg(feature = "cipher")]
#[inline]
fn idle_class_holds_nothing() {
    super::onefile::idle_class_refused(
        "the cache: the evictor waits for it to run, and it runs only when nothing else \
         wants its core",
    );
}

/// Count a pin of the other kind taken or given up, under debug assertions:
/// `db::Readers::pin` and `unpin`.
#[inline(always)]
pub(crate) fn debug_pinned(_taken: bool) {
    #[cfg(debug_assertions)]
    let _ = PINS.try_with(|p| counted_pin(p, _taken));
}

/// A test's: the pins this thread counts as standing.
#[cfg(all(test, debug_assertions))]
pub(crate) fn pins_here() -> u32 {
    PINS.with(|p| p.get())
}

/// `debug_pinned` of a pin that is the store's own (`LENT`).
#[cfg(debug_assertions)]
#[inline(always)]
pub(crate) fn debug_lent(taken: bool) {
    let _ = LENT.try_with(|p| counted_pin(p, taken));
}

/// One given up that was never counted would leave the count above what the
/// thread holds at the next one taken, and the checks that read it blind.
/// Inline, and the refusal out of the way: a pin's place against the accesses
/// around it is what the litmus tests move by single turns.
#[cfg(debug_assertions)]
#[inline(always)]
fn counted_pin(p: &Cell<u32>, taken: bool) {
    #[cold]
    #[inline(never)]
    fn never_counted() {
        if !unwinding() {
            panic!("a pin given up that this thread never counted");
        }
    }
    match (taken, p.get()) {
        (true, n) => p.set(n + 1),
        (false, 0) => never_counted(),
        (false, n) => p.set(n - 1),
    }
}

/// Whether this thread is unwinding: a check of its counts then would abort
/// the process over the panic it is in.
#[cfg(debug_assertions)]
fn unwinding() -> bool {
    std::thread::panicking()
}

/// Under debug assertions, that a thread of the store about to wait, for
/// another thread or for the device, holds nothing of a cache of plaintext:
/// the evictor waits for whoever does, so the cache gives nothing back for
/// as long, and grows by whatever is read beside the wait. Asked at every
/// sync (`vault::door`) and at the joins and the parks the store's work
/// waits by, so that a wait under a pin that does not say it holds nothing
/// (`db::Reader::unlent`, `Hold::idle`) fails the test that reaches it.
#[inline]
pub(crate) fn holds_nothing(_what: &'static str) {
    #[cfg(all(debug_assertions, any(test, feature = "testing")))]
    {
        #[cfg(feature = "testing")]
        WAITS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(_what);
        if LENT.try_with(|p| p.get()).is_ok_and(|n| n > 0) && !unwinding() {
            panic!("the store's own thread {_what} while it holds the cache of its plaintext");
        }
    }
}

/// The waits `holds_nothing` has asked of, in this process
/// (`db::waits_asked`).
#[cfg(all(debug_assertions, feature = "testing"))]
static WAITS: std::sync::Mutex<std::collections::BTreeSet<&'static str>> =
    std::sync::Mutex::new(std::collections::BTreeSet::new());

/// A test's: the kinds of wait of the stores of this process that a checked
/// build has asked whether the thread that waits holds nothing of a cache.
#[cfg(feature = "testing")]
pub(crate) fn waits_asked() -> Vec<&'static str> {
    #[cfg(debug_assertions)]
    return WAITS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .copied()
        .collect();
    #[cfg(not(debug_assertions))]
    Vec::new()
}

/// The store's reader table, as the evictor needs it: a new epoch, and the
/// oldest epoch a reader is pinned at (`db::Readers`).
#[cfg(feature = "cipher")]
pub(crate) trait Grace: Send + Sync {
    /// Move the epoch on and answer the new one: a reader that pins from
    /// here on pins at it or later.
    #[cfg(feature = "cipher")]
    fn bump(&self) -> u64;
    /// The oldest epoch a reader is pinned at, `u64::MAX` when none is.
    #[cfg(feature = "cipher")]
    fn oldest(&self) -> u64;
}

// ------------------------------------------------------------------ pager --

/// What a pager counts of its own work.
#[cfg(feature = "cipher")]
#[derive(Default)]
struct Counts {
    fills: AtomicU64,
    evicted_units: AtomicU64,
    evicted_bytes: AtomicU64,
    rescues: AtomicU64,
    waits: AtomicU64,
    passes: AtomicU64,
    stalls: AtomicU64,
    waited_us: AtomicU64,
    longest_wait_us: AtomicU64,
    breaths: AtomicU64,
    given_up: AtomicU64,
    behind: AtomicU64,
    adopted_bytes: AtomicU64,
    together: AtomicU64,
    rooms: AtomicU64,
    gave_way: AtomicU64,
    spared: AtomicU64,
    streamed: AtomicU64,
    dropped_units: AtomicU64,
    dropped_bytes: AtomicU64,
    /// Units whose pages the kernel would not take back (`Paged::free`).
    kept: AtomicU64,
}

/// How far under its budget a cache counts as full (`Pager::pressed`), at
/// the least.
#[cfg(feature = "cipher")]
const FULL: u64 = 1 << 20;

/// A commit waiting for the store's pieces (`Pager::hurry`).
#[cfg(not(feature = "cipher"))]
pub(crate) enum Hurry {}
#[cfg(feature = "cipher")]
pub(crate) struct Hurry(Arc<Pager>);

#[cfg(feature = "cipher")]
impl Drop for Hurry {
    fn drop(&mut self) {
        self.0.hurry_by(-1);
    }
}

/// The longest a reader waits for a crowded cache (`Pager::breathe`).
#[cfg(feature = "cipher")]
const BREATH: Duration = Duration::from_millis(20);

/// Between two looks of a wait for the cache.
#[cfg(feature = "cipher")]
fn look_again() {
    std::thread::sleep(Duration::from_micros(200));
}

/// A pager's counts, read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PagerCounts {
    /// The plaintext the cache may hold in memory, bytes, and what it holds
    /// now: whole pages of the platform's, so that a chunk read by itself is
    /// the pages it lies in.
    pub budget: u64,
    /// What the cache holds now, bytes, in whole pages.
    pub held: u64,
    /// The most it has held.
    pub peak: u64,
    /// Chunks decrypted.
    pub fills: u64,
    /// Plaintext taken whole from files just written, their bytes: what the
    /// cache held without decrypting it.
    pub adopted_bytes: u64,
    /// Units given back, and the memory they held.
    pub evicted_units: u64,
    /// The memory those units held, bytes.
    pub evicted_bytes: u64,
    /// Units marked and taken back by a reader before their pages went.
    pub rescues: u64,
    /// Reads that waited for a unit's pages to be gone.
    pub waits: u64,
    /// Passes of the evictor, and those that found nothing to give back
    /// with the cache over its budget or whose pages the kernel kept.
    pub passes: u64,
    /// Passes that found nothing to give back with the cache over its
    /// budget, or whose pages the kernel kept.
    pub stalls: u64,
    /// Units whose pages the kernel would not take back when asked to
    /// (`madvise` with `MADV_REMOVE`), each time it was asked: they stay
    /// present and held, and the evictor asks again. The open refuses a
    /// store whose kernel takes none back, so this is one that stopped
    /// since: while it grows with the cache past its budget, what is read
    /// is right, no read waits for these units, and the cache holds more
    /// than it was told.
    pub kept: u64,
    /// What the evictor's passes waited for the readers before them, in
    /// microseconds: all of it, and the longest one wait. A read holds
    /// what it was lent until it ends or rests, so a long wait is one
    /// long read, and the cache holds what was read during it.
    pub waited_us: u64,
    /// The longest one wait, microseconds.
    pub longest_wait_us: u64,
    /// Waits of a reader for the cache to come back from well past its
    /// budget, each twenty milliseconds at most (`StoreCipher::cache_bytes`).
    pub breaths: u64,
    /// Fills of the writer's own that gave the block cache's forms up,
    /// having rested as long as one commit may.
    pub given_up: u64,
    /// Waits of a merge or a builder for the cache to come back, of
    /// `breaths`, begun while a commit waited for the store's pieces.
    pub behind: u64,
    /// Asks of several chunks, two or more of them not here, whose
    /// ciphertext was asked of the kernel as one span before the first
    /// was decrypted.
    pub together: u64,
    /// Readings of the room by a cache whose budget follows it, and the
    /// times the budget was lowered between two readings for memory the
    /// process had claimed since (`StoreCipher::cache_bytes` unset).
    pub rooms: u64,
    /// Readings of the platform those were drawn from, of every store of the
    /// process together: one serves every cache that is due while it is young.
    pub platform_rooms: u64,
    /// Times the budget was lowered between two readings for memory the
    /// process had claimed since.
    pub gave_way: u64,
    /// What the last reading of the room kept back from the budget for
    /// the cache's own overshoot, bytes.
    pub spared: u64,
    /// Chunks decrypted by views read in order beside the cache (a merge's
    /// inputs, `Stream`), which the cache neither holds nor counts.
    pub streamed: u64,
    /// Of `evicted_units` and `evicted_bytes`, the units a drop of their
    /// file's pages gave back (`Paged::forget`), and their plaintext.
    pub dropped_units: u64,
    /// The plaintext those units held, bytes.
    pub dropped_bytes: u64,
    /// The evictor's thread id (`gettid`), 0 before its first look and off
    /// Linux: what a test reads `/proc/self/task` by to hold that a store's
    /// end, or its crash, ended the thread (`Db::crash`).
    pub evictor_tid: i64,
}

/// What a cache whose budget follows the room asks of the platform
/// (`Pager::following`).
///
/// Plaintext in a memory file is memory the kernel cannot take back: a
/// group at its limit gives up its page cache to a process whose own
/// memory grows, and has nothing of this to give, so the process is
/// killed. A budget read once is therefore either small, half of the room
/// at the open as it was, or a store killed in its first burst of writes;
/// one that follows the room holds what there is and gives way as the
/// process grows.
#[cfg(feature = "cipher")]
pub(crate) trait Room: Send + Sync {
    /// The bytes the plaintext of the cache `who` may hold: the limit in
    /// effect less the process's own memory, less what it has mapped and
    /// not yet touched, less a margin, and where several stores of the
    /// process follow the room, this one's share; from a reading less than
    /// `within` old. `None` where the platform does not say, which leaves
    /// the budget as it stands.
    #[cfg(feature = "cipher")]
    fn read(&self, who: &Pager, within: Duration) -> Option<Seen>;
    /// The least the cache is given, whatever the room: under it a store
    /// reads at the rate of its misses however little there is.
    #[cfg(feature = "cipher")]
    fn floor(&self) -> u64;
    /// A count that rises with memory the process is about to take: the
    /// bytes of large buffers it has mapped. Read at every turn of the
    /// evictor, which is a load, where `read` is files; a rise since the
    /// last reading comes off the budget at once.
    #[cfg(feature = "cipher")]
    fn claimed(&self) -> u64;
}

/// A room as a reading of it left it for one cache.
#[cfg(feature = "cipher")]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Seen {
    pub(crate) room: u64,
    /// When the reading was taken, which another cache may have asked for,
    /// and what was `claimed` then: a cache's next reading is due by the
    /// one, and what it gives way to meanwhile is counted from the other.
    pub(crate) at: std::time::Instant,
    pub(crate) claimed: u64,
}

/// How often a following cache reads the room while it is within a line
/// of its budget, and how often while it is not: a reading is half a
/// dozen small files, a cache far under its budget has nothing to give
/// way with, and a store left open and idle should not be read fifty
/// times a second for it.
#[cfg(feature = "cipher")]
const ROOM_EVERY: Duration = Duration::from_millis(20);
#[cfg(feature = "cipher")]
const ROOM_SELDOM: Duration = Duration::from_millis(200);

/// How long a following cache's evictor waits with nothing to do while
/// the cache is near its budget, where `claimed` is what it is waiting to
/// see move: a seal's copy of its table is a hundred megabytes mapped and
/// filled in tens of milliseconds.
#[cfg(feature = "cipher")]
const ROOM_WATCH: Duration = Duration::from_millis(5);

/// How far past its budget a following cache may hold before the store's
/// own work waits, and before a caller's read does, at most: the lines of
/// a cache whose budget is the room are drawn inside the margin the room
/// leaves, where a fixed budget's are shares of the budget.
#[cfg(feature = "cipher")]
const ROOM_HARD: u64 = 16 << 20;
#[cfg(feature = "cipher")]
const ROOM_SWAMP: u64 = 32 << 20;

#[cfg(feature = "cipher")]
struct Follow {
    room: Box<dyn Room>,
    at: Mutex<Followed>,
    /// A test's hold on the evictor's looks at the room, from its first,
    /// until the test lets it go (`Pager::following_held`).
    #[cfg(test)]
    held: AtomicBool,
}

/// Where a following cache stands with its room.
#[cfg(feature = "cipher")]
#[derive(Default)]
struct Followed {
    /// When the room was last read, and what was claimed then.
    read: Option<std::time::Instant>,
    claimed: u64,
    /// The most the cache has held past its budget, over the span in
    /// progress and the one before it (`ROOM_OVER_SPAN`): what comes off
    /// the room before it is the budget.
    over: (u64, u64),
    over_since: Option<std::time::Instant>,
    /// What the cache holds past its budget because the budget fell, not
    /// yet given back: no overshoot of the cache's, so it is taken out of
    /// what `over` remembers. Up by each fall of the budget, down by what
    /// the evictor has given back since (`evicted`), nothing once the
    /// cache is under its budget.
    debt: u64,
    evicted: u64,
}

/// How long an overshoot is remembered, once to twice this: a cache that
/// was past its budget a moment ago, by a file being written that it could
/// not give back or a reader it waited for, will be again. A tenth of a
/// second under the unit tests, which wait for it to be forgotten.
#[cfg(feature = "cipher")]
const ROOM_OVER_SPAN: Duration = Duration::from_millis(if cfg!(test) { 100 } else { 2000 });

/// The cache as a store holds it: shared under the cipher, and a type
/// nothing makes in a build without it (`cipher`), so that every branch on
/// a store's cache is one the compiler removes.
#[cfg(feature = "cipher")]
pub(crate) type PagerRef = Arc<Pager>;
#[cfg(not(feature = "cipher"))]
pub(crate) type PagerRef = NoPager;

/// No build without the cipher has a cache of plaintext (`cipher`).
#[cfg(not(feature = "cipher"))]
#[derive(Clone, Debug)]
pub(crate) enum NoPager {}

#[cfg(not(feature = "cipher"))]
impl NoPager {
    #[cfg(feature = "testing")]
    pub(crate) fn restart_peak(&self) {
        match *self {}
    }
    #[cfg(feature = "testing")]
    pub(crate) fn hold_evictor(&self, _hold: bool) {
        match *self {}
    }
    pub(crate) fn breathe_swamped(&self) {
        match *self {}
    }
    pub(crate) fn breathe_unless(&self, _leave: impl Fn() -> bool) {
        match *self {}
    }
    pub(crate) fn gave_up(&self) {
        match *self {}
    }
    pub(crate) fn pressed(&self) -> bool {
        match *self {}
    }
    pub(crate) fn hurry(&self) -> Hurry {
        match *self {}
    }
    pub(crate) fn budget(&self) -> u64 {
        match *self {}
    }
    pub(crate) fn mem_files(&self) -> [u64; 3] {
        match *self {}
    }
    pub(crate) fn check(&self) -> Result<()> {
        match *self {}
    }
    #[cfg(feature = "cipher")]
    pub(crate) fn counts(&self) -> PagerCounts {
        match *self {}
    }
    pub(crate) fn crowded(&self) -> bool {
        match *self {}
    }
    #[cfg(feature = "cipher")]
    pub(crate) fn given_gone(&self) -> Vec<(String, u64)> {
        match *self {}
    }
    #[cfg(feature = "cipher")]
    pub(crate) fn held(&self) -> u64 {
        match *self {}
    }
    pub(crate) fn hold(&self) -> Hold {
        match *self {}
    }
    pub(crate) fn enter(&self) {
        match *self {}
    }
    pub(crate) fn leave(&self) {
        match *self {}
    }
    #[cfg(feature = "cipher")]
    pub(crate) fn stop(&self) {
        match *self {}
    }
    pub(crate) fn swamped(&self) -> bool {
        match *self {}
    }
    #[cfg(feature = "cipher")]
    pub(crate) fn unbacked(&self) -> u64 {
        match *self {}
    }
}

/// A store's cache of plaintext: its budget, what it holds, and the thread
/// that gives back.
#[cfg(feature = "cipher")]
pub(crate) struct Pager {
    /// Where the cache is `crowded`: its budget and the slack past it,
    /// worked out where the budget is set, since every read of the store
    /// asks.
    hard: AtomicU64,
    /// Where it is `swamped`.
    swamp: AtomicU64,
    /// Where a merge or a builder waits: `hard`, and further past the
    /// budget while a commit waits for them (`hurry`).
    holders: AtomicU64,
    /// The commits waiting for the store's pieces, under the lock the lines
    /// are drawn under.
    hurried: Mutex<u32>,
    /// A test's: the budget taken for a room's (`press`).
    #[cfg(all(test, target_os = "linux", feature = "testing"))]
    pressing: AtomicBool,
    /// A test's hold on the evictor (`hold_evictor`): asked, and taken.
    #[cfg(feature = "testing")]
    hold_evictor: [AtomicBool; 2],
    /// The room the budget follows, where it follows one.
    follow: Option<Follow>,
    limit: AtomicU64,
    held: AtomicU64,
    /// Of `held`, what is in files with no envelope yet: a file just
    /// written, taken whole, of which nothing can be given back until
    /// there is somewhere to read it again from.
    unbacked: AtomicU64,
    /// Of `held`, what is in units the kernel would not take the pages of
    /// when last asked (`Paged::keep`).
    unwilling: AtomicU64,
    /// A test's: what the kernel answers a unit's give-back, whichever
    /// thread asks (`KEPT` is one thread's), where not 0.
    #[cfg(test)]
    keeps: std::sync::atomic::AtomicI32,
    peak: AtomicU64,
    /// Whether an ask of several chunks leaves each chunk's ciphertext to
    /// its own fault: a test's control (`keep_apart`).
    apart: AtomicBool,
    /// `StoreCipher::merges_beside_cache`.
    beside: AtomicBool,
    /// `StoreCipher::drops_keep_plaintext`.
    drops_keep: AtomicBool,
    /// Units a drop has asked to be given back since the evictor last
    /// looked (`Paged::forget`), each flagged on its file.
    dropped: AtomicUsize,
    /// What the evictor gave back of files since dropped, by the first
    /// field of each one's name, bytes: the cache's trace adds it to the
    /// files still viewed (`Paged::given_bytes`).
    given_gone: Mutex<Vec<(String, u64)>>,
    files: Mutex<Vec<Weak<Paged>>>,
    /// The era the holds stand in (`Hold`), and the holds.
    era: AtomicU64,
    /// The latest era whose pass gave a unit back: a test's way to tell a
    /// pass begun before a reader pinned from one begun after it.
    freed_era: AtomicU64,
    holds: Mutex<Vec<Arc<AtomicU64>>>,
    /// Where the evictor's pass stands: a file's place in `files` and a
    /// unit of it.
    hand: Mutex<(usize, usize)>,
    grace: RwLock<Option<Arc<dyn Grace>>>,
    poisoned: AtomicBool,
    poison: Mutex<Option<String>>,
    /// The evictor's wait: true while a wake is owed.
    wake: Mutex<bool>,
    /// Whether the evictor has been told since it last looked (`nudge`).
    told: Flag,
    woken: Condvar,
    stop: AtomicBool,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
    /// The system's refusal to make the evictor's thread, until the store
    /// that would have it asks (`started`).
    refused: Mutex<Option<Error>>,
    /// Who reads through the cache: the open store, and each handle its
    /// caller holds, which may outlive it. The evictor is stopped by the
    /// last to go (`leave`).
    users: AtomicUsize,
    /// The forks in this process's line when the cache was made
    /// (`forked::forks_now`).
    forks: u64,
    /// The process the evictor runs in: a child it forked has a copy of the
    /// cache and no such thread (`leave`).
    pid: u32,
    /// The evictor's thread id, from its first look; 0 before it, and off
    /// Linux.
    tid: AtomicI64,
    counts: Counts,
    /// What the store's writers have said is coming (`mem_files`).
    coming: std::sync::OnceLock<Arc<super::vault::Coming>>,
}

#[cfg(feature = "cipher")]
impl Pager {
    /// The store's writers say what is coming to `coming`: once, as the
    /// store's vault is made.
    #[cfg(feature = "cipher")]
    pub(crate) fn hears(&self, coming: Arc<super::vault::Coming>) {
        let _ = self.coming.set(coming);
    }

    /// What the store's files hold of the memory now, bytes: the cache's
    /// pages that can be given back (`could_give`); what the files its
    /// writers have in hand are to hold, and the part of that still to come.
    #[cfg(feature = "cipher")]
    pub(crate) fn mem_files(&self) -> [u64; 3] {
        let (announced, coming) = self.coming.get().map_or((0, 0), |c| c.sums());
        [self.could_give(), announced, coming]
    }

    /// A cache that may hold `limit` bytes of plaintext, with its evictor
    /// started.
    #[cfg(feature = "cipher")]
    pub(crate) fn new(limit: u64) -> Arc<Pager> {
        Pager::make(limit, None)
    }

    /// A cache whose budget is what `room` says, read again as the process
    /// runs (`Room`), with its evictor started. A gibibyte until the
    /// platform first says.
    #[cfg(feature = "cipher")]
    pub(crate) fn following(room: Box<dyn Room>) -> Arc<Pager> {
        Pager::following_from(room, false)
    }

    /// `following`, with the evictor's looks at the room held from its
    /// first until `release_looks`: a test's, for what the cache does
    /// between its first reading and the evictor's first look.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn following_held(room: Box<dyn Room>) -> Arc<Pager> {
        Pager::following_from(room, true)
    }

    /// A test's: the evictor's looks at the room let go
    /// (`following_held`).
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn release_looks(&self) {
        if let Some(f) = &self.follow {
            f.held.store(false, Ordering::SeqCst);
        }
    }

    #[cfg(feature = "cipher")]
    fn following_from(room: Box<dyn Room>, _held: bool) -> Arc<Pager> {
        let p = Pager::make(
            1 << 30,
            Some(Follow {
                room,
                at: Mutex::new(Followed::default()),
                #[cfg(test)]
                held: AtomicBool::new(_held),
            }),
        );
        p.follow_room();
        p
    }

    #[cfg(feature = "cipher")]
    fn make(limit: u64, follow: Option<Follow>) -> Arc<Pager> {
        let p = Arc::new(Pager {
            hard: AtomicU64::new(0),
            swamp: AtomicU64::new(0),
            holders: AtomicU64::new(0),
            hurried: Mutex::new(0),
            #[cfg(all(test, target_os = "linux", feature = "testing"))]
            pressing: AtomicBool::new(false),
            #[cfg(feature = "testing")]
            hold_evictor: Default::default(),
            follow,
            told: Flag(AtomicBool::new(false)),
            limit: AtomicU64::new(limit),
            held: AtomicU64::new(0),
            unbacked: AtomicU64::new(0),
            unwilling: AtomicU64::new(0),
            #[cfg(test)]
            keeps: Default::default(),
            peak: AtomicU64::new(0),
            apart: AtomicBool::new(false),
            beside: AtomicBool::new(false),
            drops_keep: AtomicBool::new(false),
            dropped: AtomicUsize::new(0),
            given_gone: Mutex::new(Vec::new()),
            files: Mutex::new(Vec::new()),
            era: AtomicU64::new(1),
            freed_era: AtomicU64::new(0),
            holds: Mutex::new(Vec::new()),
            hand: Mutex::new((0, 0)),
            grace: RwLock::new(None),
            poisoned: AtomicBool::new(false),
            poison: Mutex::new(None),
            wake: Mutex::new(false),
            woken: Condvar::new(),
            stop: AtomicBool::new(false),
            thread: Mutex::new(None),
            refused: Mutex::new(None),
            users: AtomicUsize::new(1),
            pid: std::process::id(),
            forks: super::forked::forks_now(),
            tid: AtomicI64::new(0),
            coming: std::sync::OnceLock::new(),
            counts: Counts::default(),
        });
        p.set_budget(limit);
        let weak = Arc::downgrade(&p);
        let builder = std::thread::Builder::new().name("supdb-pager".into());
        #[cfg(test)]
        let builder = match REFUSE_EVICTOR.take() {
            true => builder.stack_size(usize::MAX / 4),
            false => builder,
        };
        match builder.spawn(move || Pager::run(weak)) {
            Ok(t) => *lock(&p.thread) = Some(t),
            Err(e) => *lock(&p.refused) = Some(e),
        }
        p
    }

    /// The error the system refused the evictor's thread with, if it did: a
    /// cache that gives nothing back is the store held in memory, which no
    /// store is opened over. Nor is one opened over a cache whose memory the
    /// kernel does not take back (`gives_back`).
    pub(crate) fn started(&self) -> Result<()> {
        lock(&self.refused).take().map_or(Ok(()), Err)?;
        gives_back()
    }

    /// The budget and the two lines past it. A fixed budget's lines are
    /// shares of it, a sixteenth and a half, and four and six units at
    /// least; a following cache's are those held inside the margin its
    /// room leaves (`ROOM_HARD`, `ROOM_SWAMP`), since half of a budget
    /// that is the room is past the limit the room was read from.
    #[cfg(feature = "cipher")]
    fn set_budget(&self, limit: u64) {
        self.lines(limit, *lock(&self.hurried));
    }

    /// The lines drawn for a budget of `limit` with `hurried` commits
    /// waiting for a merge: the merge's line and the readers' change places
    /// while one does, so that what a commit waits for goes ahead of the
    /// scans, by no more than the readers may otherwise overshoot, and the
    /// scans stop for it where it stopped for them.
    #[cfg(feature = "cipher")]
    fn lines(&self, limit: u64, hurried: u32) {
        let unit = (unit_chunks() * CHUNK) as u64;
        let (hard, swamp) = ((limit / 16).max(4 * unit), (limit / 2).max(6 * unit));
        let (hard, swamp) = match self.follow {
            Some(_) => (
                hard.min(ROOM_HARD.max(4 * unit)),
                swamp.min(ROOM_SWAMP.max(6 * unit)),
            ),
            None => (hard, swamp),
        };
        self.limit.store(limit, Ordering::Relaxed);
        self.hard
            .store(limit.saturating_add(hard), Ordering::Relaxed);
        let (readers, holders) = if hurried > 0 {
            (hard, swamp)
        } else {
            (swamp, hard)
        };
        self.swamp
            .store(limit.saturating_add(readers), Ordering::Relaxed);
        self.holders
            .store(limit.saturating_add(holders), Ordering::Relaxed);
    }

    /// A commit's wait for the store's pieces, until what this returns is
    /// dropped: the merges and the builders it waits for go ahead of the
    /// readers (`lines`).
    #[cfg(feature = "cipher")]
    pub(crate) fn hurry(self: &Arc<Pager>) -> Hurry {
        self.hurry_by(1);
        Hurry(self.clone())
    }

    #[cfg(feature = "cipher")]
    fn hurry_by(&self, by: i32) {
        let mut n = lock(&self.hurried);
        *n = n.saturating_add_signed(by);
        self.lines(self.budget(), *n);
    }

    /// The commits waiting for the store's pieces.
    #[cfg(all(test, target_os = "linux", feature = "cipher"))]
    pub(crate) fn hurried(&self) -> u32 {
        *lock(&self.hurried)
    }

    /// Whether a merge or a builder is to wait for the cache.
    #[cfg(feature = "cipher")]
    fn holders_wait(&self) -> bool {
        self.could_give() > self.holders.load(Ordering::Relaxed)
    }

    /// Whether the cache is full and its budget what others leave of a room:
    /// what is read into it from here puts out what the readers beside are
    /// reading. Full is within what a pass of the evictor leaves free.
    #[cfg(feature = "cipher")]
    pub(crate) fn pressed(&self) -> bool {
        let follows = self.follow.is_some();
        #[cfg(all(test, target_os = "linux", feature = "testing"))]
        let follows = follows || self.pressing.load(Ordering::Relaxed);
        let (budget, could) = (self.budget(), self.could_give());
        let full = follows && could.saturating_add((budget / 16).max(FULL)) >= budget;
        #[cfg(all(test, target_os = "linux"))]
        if !full {
            NOT_FULL.set((NOT_FULL.get().0 + 1, [budget, self.held(), could]));
        }
        full
    }

    /// A test's: the units a drop asked for and the evictor has not taken.
    #[cfg(all(test, feature = "cipher", target_os = "linux"))]
    pub(crate) fn asked_back(&self) -> usize {
        self.dropped.load(Ordering::Acquire)
    }

    /// A test's: the cache full, and its budget a room's, from here on.
    #[cfg(all(test, target_os = "linux", feature = "cipher", feature = "testing"))]
    pub(crate) fn press(&self) {
        self.pressing.store(true, Ordering::Relaxed);
        self.set_budget(0);
    }

    /// The budget brought to the room, for a cache that follows one: read
    /// whole where the last reading is `ROOM_EVERY` old, and the room's
    /// floor at least; and between two readings lowered at once by
    /// whatever the process has claimed since the last (`Room::claimed`),
    /// which a reading does not see until the memory is touched. What the
    /// cache has lately held past its budget comes off the room first: a
    /// budget is where the cache gives back and not a line it holds under,
    /// a file being written is held whole and a reader is waited for, and
    /// a budget that is all of the room leaves that overshoot nowhere to
    /// be but past the limit. The evictor's, at every turn of it.
    #[cfg(feature = "cipher")]
    fn follow_room(&self) {
        let Some(f) = &self.follow else {
            return;
        };
        #[cfg(test)]
        while f.held.load(Ordering::SeqCst) && std::thread::current().name() == Some("supdb-pager")
        {
            std::thread::sleep(Duration::from_millis(1));
        }
        let mut at = lock(&f.at);
        let now = std::time::Instant::now();
        let evicted = self.counts.evicted_bytes.load(Ordering::Relaxed);
        at.debt = at.debt.saturating_sub(evicted - at.evicted);
        at.evicted = evicted;
        if self.over() == 0 {
            at.debt = 0;
        }
        let over = self.over().saturating_sub(at.debt);
        if at
            .over_since
            .is_none_or(|t| now.duration_since(t) >= ROOM_OVER_SPAN)
        {
            at.over = (0, at.over.0);
            at.over_since = Some(now);
        }
        at.over.0 = at.over.0.max(over);
        let spare = at.over.0.max(at.over.1);
        let claimed = f.room.claimed();
        let floor = f.room.floor();
        let every = if self.near_budget() {
            ROOM_EVERY
        } else {
            ROOM_SELDOM
        };
        let first = at.read.is_none();
        if at.read.is_none_or(|t| now.duration_since(t) >= every) {
            if let Some(seen) = f.room.read(self, every) {
                at.read = Some(seen.at);
                at.claimed = seen.claimed;
                Counts::bump(&self.counts.rooms);
                self.counts.spared.store(spare, Ordering::Relaxed);
                let (was, now) = (self.budget(), seen.room.saturating_sub(spare).max(floor));
                // The first reading replaces the budget the cache was made
                // with, which is a placeholder and not a budget anything was
                // held to: its fall is no debt. Booked as one, it stood
                // against every overshoot until a look found the cache under
                // its budget, and a cache that went past its room before the
                // evictor's first look never spared what it overshot.
                if first {
                    at.debt = 0;
                } else {
                    at.debt += was.saturating_sub(now);
                }
                self.set_budget(now);
            }
            // Where the platform said nothing the budget stands. Either way,
            // less what has been claimed since it last spoke: the reading
            // may be another cache's, of a while ago.
        }
        if claimed > at.claimed {
            let more = claimed - at.claimed;
            at.claimed = claimed;
            Counts::bump(&self.counts.gave_way);
            let (was, now) = (self.budget(), self.budget().saturating_sub(more).max(floor));
            at.debt += was.saturating_sub(now);
            self.set_budget(now);
        }
    }

    /// Whether the cache is within a line of its budget (`ROOM_SWAMP`).
    #[cfg(feature = "cipher")]
    fn near_budget(&self) -> bool {
        self.held().saturating_add(ROOM_SWAMP) >= self.budget()
    }

    /// How long the evictor waits with nothing to give back: a following
    /// cache within a line of its budget watches what the process claims.
    #[cfg(feature = "cipher")]
    fn idle_wait(&self) -> Duration {
        match self.follow {
            Some(_) if self.near_budget() => ROOM_WATCH,
            _ => Duration::from_millis(20),
        }
    }

    /// Hold this thread's reads of the store's files (`Hold`).
    #[cfg(feature = "cipher")]
    pub(crate) fn hold(self: &Arc<Pager>) -> Hold {
        let at = Arc::new(AtomicU64::new(0));
        lock(&self.holds).push(at.clone());
        let h = Hold {
            pager: self.clone(),
            at,
            idled: Cell::new(false),
            rests: Arc::new(AtomicU64::new(0)),
            streamed: Arc::new(AtomicU64::new(0)),
            put: Cell::new(PUT.get()),
            opened: Cell::new(0),
            #[cfg(debug_assertions)]
            asked: Cell::new(true),
            _thread: std::marker::PhantomData,
        };
        h.pin();
        h.counted(true);
        h
    }

    /// Whether every hold is at `era` or past it.
    #[cfg(feature = "cipher")]
    fn holds_past(&self, era: u64) -> bool {
        lock(&self.holds).iter().all(|a| held_past::<true>(a, era))
    }

    /// The store's reader table, once the store has one.
    #[cfg(feature = "cipher")]
    pub(crate) fn set_grace(&self, g: Option<Arc<dyn Grace>>) {
        let mut grace = self.grace.write().unwrap_or_else(|e| e.into_inner());
        let was = std::mem::replace(&mut *grace, g);
        drop(grace);
        // Past the lock: the store may end here (`leave`).
        drop(was);
    }

    #[cfg(feature = "cipher")]
    pub(crate) fn budget(&self) -> u64 {
        self.limit.load(Ordering::Relaxed)
    }

    #[cfg(feature = "cipher")]
    pub(crate) fn held(&self) -> u64 {
        self.held.load(Ordering::Relaxed)
    }

    /// The files `held` is of and what each holds, bytes, for the words of a
    /// test's failed wait.
    #[cfg(all(test, target_os = "linux", feature = "cipher"))]
    pub(crate) fn held_by(&self) -> Vec<(String, u64)> {
        let files: Vec<Arc<Paged>> = lock(&self.files).iter().filter_map(Weak::upgrade).collect();
        files
            .iter()
            .map(|f| (f.label.clone(), f.held_bytes()))
            .filter(|&(_, bytes)| bytes > 0)
            .collect()
    }

    /// Of `held`, the bytes of files with no envelope yet, which nothing
    /// can give back (`could_give`).
    #[cfg(feature = "cipher")]
    pub(crate) fn unbacked(&self) -> u64 {
        self.unbacked.load(Ordering::Relaxed)
    }

    /// Whether `bytes` more would fit under the budget.
    #[cfg(feature = "cipher")]
    pub(crate) fn room_for(&self, bytes: u64) -> bool {
        self.held().saturating_add(bytes) <= self.budget()
    }

    /// Start the peak again from what the cache holds now: for a test
    /// that holds one phase of a store's life to a line, where an earlier
    /// phase was held to another (`Db::restart_cipher_peak`).
    #[cfg(feature = "testing")]
    pub(crate) fn restart_peak(&self) {
        self.peak.store(self.held(), Ordering::Relaxed);
    }

    /// A test's: whether an ask of several chunks leaves each chunk's
    /// ciphertext to its own fault, the shape before the ask together.
    /// Its one caller is a Linux test's, as its neighbours' are.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn keep_apart(&self, apart: bool) {
        self.apart.store(apart, Ordering::Relaxed);
    }

    /// Whether a merge reads its inputs beside the cache
    /// (`StoreCipher::merges_beside_cache`).
    #[cfg(feature = "cipher")]
    pub(crate) fn merge_beside(&self, on: bool) {
        self.beside.store(on, Ordering::Relaxed);
    }

    /// What the evictor gave back of files since dropped, by the first
    /// field of each one's name (`given_gone`).
    #[cfg(feature = "cipher")]
    pub(crate) fn given_gone(&self) -> Vec<(String, u64)> {
        lock(&self.given_gone).clone()
    }

    /// Whether a drop of a file's pages leaves its plaintext here
    /// (`StoreCipher::drops_keep_plaintext`).
    #[cfg(feature = "cipher")]
    pub(crate) fn drops_keep(&self, keep: bool) {
        self.drops_keep.store(keep, Ordering::Relaxed);
    }

    #[cfg(feature = "cipher")]
    pub(crate) fn counts(&self) -> PagerCounts {
        let c = &self.counts;
        let r = |a: &AtomicU64| a.load(Ordering::Relaxed);
        PagerCounts {
            budget: self.budget(),
            held: self.held(),
            peak: r(&self.peak),
            fills: r(&c.fills),
            adopted_bytes: r(&c.adopted_bytes),
            evicted_units: r(&c.evicted_units),
            evicted_bytes: r(&c.evicted_bytes),
            rescues: r(&c.rescues),
            waits: r(&c.waits),
            passes: r(&c.passes),
            stalls: r(&c.stalls),
            kept: r(&c.kept),
            waited_us: r(&c.waited_us),
            longest_wait_us: r(&c.longest_wait_us),
            breaths: r(&c.breaths),
            given_up: r(&c.given_up),
            behind: r(&c.behind),
            together: r(&c.together),
            rooms: r(&c.rooms),
            platform_rooms: super::vault::platform_rooms(),
            gave_way: r(&c.gave_way),
            spared: r(&c.spared),
            streamed: r(&c.streamed),
            dropped_units: r(&c.dropped_units),
            dropped_bytes: r(&c.dropped_bytes),
            evictor_tid: self.tid.load(Ordering::Acquire),
        }
    }

    /// A test's: the era the next pass of the evictor will stand in is
    /// past this one, and `freed_era` is the latest whose pass gave a unit
    /// back. A pass that began after a reader pinned gives nothing back
    /// while it stands, where one begun before may give back what the
    /// reader never took.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn era_now(&self) -> u64 {
        self.era.load(Ordering::SeqCst)
    }

    /// A test's: the era moved, as a pass that has marked its units and now
    /// waits for the holds moves it.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn pass_marks(&self) {
        era_moved::<true>(&self.era);
    }

    /// A test's: whether the evictor has been stopped and joined.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn ended(&self) -> bool {
        self.stopped() && lock(&self.thread).is_none()
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn freed_era(&self) -> u64 {
        self.freed_era.load(Ordering::Relaxed)
    }

    /// One more reader through the cache: a caller's handle, made from the
    /// store or from another handle, so while one user stands.
    pub(crate) fn enter(&self) {
        self.users.fetch_add(1, Ordering::Relaxed);
    }

    /// Whether anyone reads through the cache.
    #[cfg(feature = "cipher")]
    pub(crate) fn used(&self) -> bool {
        self.users.load(Ordering::Acquire) > 0
    }

    /// The store closed, or a caller's handle dropped: where it is the last
    /// to read through the cache, the evictor is stopped and joined. A
    /// handle that outlives its store reads within the budget as it did.
    /// The share of the store the evictor was given (`PagerGrace`) goes
    /// after it is joined: where the store's own has gone before
    /// (`vault::Held`), the store ends here, on the caller's thread. In a
    /// child the process forked there is no evictor to stop, and the
    /// store's locks are as the fork found them: the share stays where it
    /// is, and the store with it, until the child ends.
    pub(crate) fn leave(&self) {
        if self.users.fetch_sub(1, Ordering::AcqRel) == 1 {
            if self.pid != std::process::id() {
                if let Ok(mut t) = self.thread.try_lock() {
                    std::mem::forget(t.take());
                }
                return;
            }
            self.stop();
            self.set_grace(None);
        }
    }

    /// The evictor stopped and joined. What the cache holds stays lent until
    /// its files go.
    #[cfg(feature = "cipher")]
    pub(crate) fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        self.nudge();
        let t = lock(&self.thread).take();
        if let Some(t) = t {
            let _ = t.join();
        }
    }

    /// Remember a read that failed: the first is kept, and every
    /// operation of the store answers with it from here on (`check`).
    fn poison(&self, what: &str) {
        crate::bytes::MISREAD.set(true);
        let mut p = lock(&self.poison);
        if p.is_none() {
            *p = Some(what.to_string());
        }
        self.poisoned.store(true, Ordering::SeqCst);
    }

    /// Whether this process is a child forked from the one the cache is of.
    /// The two share the memory files the plaintext is in and nothing that
    /// says what lies there: a chunk one of them gave back or filled, the
    /// other still held to be as it was, and a child's fill of a unit the
    /// parent had since given to nothing wrote over what the parent read.
    #[inline(always)]
    fn is_forked(&self) -> bool {
        self.forks != super::forked::forks_now()
    }

    /// The failure a read met, if one has, and the refusal of every read in
    /// a child the process forked (`is_forked`).
    #[cfg(feature = "cipher")]
    #[inline]
    pub(crate) fn check(&self) -> Result<()> {
        if !self.poisoned.load(Ordering::Relaxed) && !self.is_forked() {
            return Ok(());
        }
        self.failed()
    }

    #[cfg(feature = "cipher")]
    #[cold]
    fn failed(&self) -> Result<()> {
        if self.is_forked() {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "refused: this store is under a cipher and was opened by the process this one \
                 was forked from: a child that is to open a store is forked once its parent has \
                 closed every one",
            ));
        }
        let what = lock(&self.poison).clone().unwrap_or_default();
        Err(Error::new(
            ErrorKind::InvalidData,
            format!(
                "a file of the store under its cipher did not read, and nothing read from the \
                 store since is to be trusted: {what}"
            ),
        ))
    }

    fn add(&self, bytes: u64) {
        let now = self.held.fetch_add(bytes, Ordering::Relaxed) + bytes;
        if now > self.peak.load(Ordering::Relaxed) {
            self.peak.fetch_max(now, Ordering::Relaxed);
        }
        if now > self.limit.load(Ordering::Relaxed) {
            self.nudge();
        }
    }

    fn sub(&self, bytes: u64) {
        self.held.fetch_sub(bytes, Ordering::Relaxed);
    }

    /// Tell the evictor there is something to give back: once a look of
    /// its own, by the flag it clears before it looks. Every fill of a
    /// cache at its budget tells it, and the first version took the
    /// evictor's lock for each: three threads filling beside one another
    /// -- a scan, a merge, a builder -- slept on that lock a few thousand
    /// times a pass of ten thousand scans.
    fn nudge(&self) {
        if !tell::<true, _>(&self.told) {
            return;
        }
        let mut owed = lock(&self.wake);
        if !*owed {
            *owed = true;
            self.woken.notify_one();
        }
    }

    #[cfg(feature = "cipher")]
    fn over(&self) -> u64 {
        self.held().saturating_sub(self.budget())
    }

    /// Whether the cache holds well more than it may: past its budget by a
    /// sixteenth of it, or four units where that is more. Past here
    /// whoever reads through it waits a little for the evictor before
    /// reading on (`breathe`), and whoever reads in bulk for something the
    /// store can do without rests, and stops if it is crowded still
    /// (`Reader::build_rest`, `Db::same_blocks`).
    #[cfg(feature = "cipher")]
    #[inline]
    pub(crate) fn crowded(&self) -> bool {
        self.could_give() > self.hard.load(Ordering::Relaxed)
    }

    /// What the cache holds that it could give back: all of it but the
    /// files with no envelope yet and the units the kernel would not take
    /// the pages of when last asked. The lines a reader waits at are drawn
    /// against this, since a wait is for the evictor and the evictor can
    /// do nothing about a file being written: counted whole, a seal's
    /// output in flight read as a cache past every line for as long as the
    /// seal took to sync, each merge beside it slept a breath at every
    /// rest, and the builders gave their forms up.
    #[cfg(feature = "cipher")]
    #[inline]
    fn could_give(&self) -> u64 {
        self.held()
            .saturating_sub(self.unbacked.load(Ordering::Relaxed))
            .saturating_sub(self.unwilling.load(Ordering::Relaxed))
    }

    /// Whether the cache holds far more than it may: past its budget by
    /// half of it, or six units where that is more. `crowded` is where the
    /// store's own work waits -- a merge, a builder of the block cache --
    /// and this is where a caller's read does: a thread descheduled with a
    /// pin for one timeslice of a busy machine holds the evictor for ten
    /// milliseconds, the readers beside it fill past the first line in
    /// that time, and a read that waited there slept twenty milliseconds
    /// for an overshoot of megabytes.
    #[cfg(feature = "cipher")]
    #[inline]
    pub(crate) fn swamped(&self) -> bool {
        self.could_give() > self.swamp.load(Ordering::Relaxed)
    }

    /// `breathe` for a caller's read: a wait for a cache that is `swamped`
    /// to be so no longer, or for a breath.
    #[cfg(feature = "cipher")]
    pub(crate) fn breathe_swamped(&self) {
        if !self.swamped() || self.stopped() {
            return;
        }
        Counts::bump(&self.counts.breaths);
        let began = std::time::Instant::now();
        while self.swamped() && began.elapsed() < BREATH {
            self.nudge();
            look_again();
        }
    }

    /// A reader's wait, holding nothing it was lent, for a cache that is
    /// `crowded` to come back: until it is not, or `BREATH` has passed.
    /// The wait has an end because the evictor may be waiting for a reader
    /// that will not rest -- one with a snapshot's worth of reading to do
    /// in a single call that nobody taught to rest, or a file with no
    /// envelope yet to be read again from -- and a store that stopped
    /// there would be worse than one that held more than it was told. What
    /// the bound buys is that a cache nobody can empty grows by what each
    /// reader reads between two waits, a breath apart, and not by what the
    /// cipher can decrypt.
    #[cfg(feature = "cipher")]
    fn breathe(&self) {
        if self.stopped() || self.working() {
            return;
        }
        Counts::bump(&self.counts.breaths);
        if *lock(&self.hurried) > 0 {
            Counts::bump(&self.counts.behind);
        }
        self.breath(|| self.holders_wait(), || false);
    }

    /// The wait of `breathe` and `breathe_unless`, for the cache to be past
    /// the waiter's line no longer.
    #[cfg(feature = "cipher")]
    fn breath(&self, past: impl Fn() -> bool, leave: impl Fn() -> bool) {
        let began = std::time::Instant::now();
        while past() && began.elapsed() < BREATH && !leave() {
            self.nudge();
            look_again();
        }
        BREATHED.set(past().then(std::time::Instant::now));
    }

    /// Whether this thread is at the work its last wait earned it. A breath
    /// that ends with the cache as crowded gave nothing back: others read it
    /// full as fast. The thread then works for as long as it may wait before
    /// it waits again, short of `swamped`, where the readers wait too. With
    /// a wait at every rest two handles that scanned held the merges and the
    /// builds to a step a breath, and a commit behind a merge waited
    /// minutes.
    ///
    /// Two waiters have a stricter rule before they come here. The writer's
    /// own fill waits a share of what it has worked, over all its commits,
    /// and not at all where the cache is full of what others leave it
    /// (`Reader::writer_rest`, `pressed`).
    /// And a holder a commit waits for waits only past the second line,
    /// which the readers then do not reach (`Pager::hurry`): there it waits
    /// at every rest, for what it put there itself.
    #[cfg(feature = "cipher")]
    fn working(&self) -> bool {
        BREATHED.get().is_some_and(|t| t.elapsed() < BREATH) && !self.swamped()
    }

    /// `breathe` for a waiter someone may be waiting for in turn: the
    /// wait ends as well where `leave` says so, looked at between naps.
    #[cfg(feature = "cipher")]
    pub(crate) fn breathe_unless(&self, leave: impl Fn() -> bool) {
        if !self.crowded() || self.stopped() || leave() || self.working() {
            return;
        }
        Counts::bump(&self.counts.breaths);
        self.breath(|| self.crowded(), leave);
    }

    /// Counts a fill of the writer's own given up (`given_up`).
    #[cfg(feature = "cipher")]
    pub(crate) fn gave_up(&self) {
        Counts::bump(&self.counts.given_up);
    }

    /// A test's: the evictor held between two passes, or let go. Returns
    /// once it is held: from there nothing is given back. Asked for by a
    /// thread that holds nothing it was lent (`Reader::unlent`), which the
    /// pass it waits out may be waiting for.
    #[cfg(all(feature = "cipher", feature = "testing"))]
    pub(crate) fn hold_evictor(&self, hold: bool) {
        self.hold_evictor[1].store(false, Ordering::SeqCst);
        self.hold_evictor[0].store(hold, Ordering::SeqCst);
        while hold && !self.stopped() && !self.hold_evictor[1].load(Ordering::SeqCst) {
            self.nudge();
            std::hint::spin_loop();
        }
    }

    /// Whether a test holds the evictor, which is told that it is held.
    #[cfg(all(feature = "cipher", feature = "testing"))]
    fn evictor_held(&self) -> bool {
        let held = self.hold_evictor[0].load(Ordering::SeqCst);
        self.hold_evictor[1].store(held, Ordering::SeqCst);
        held
    }

    /// Whether the evictor is gone, or going: a store left as a crash
    /// leaves it (`vault::crash`). Nobody waits for it to give back.
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    // -- the evictor ---------------------------------------------------

    #[cfg(feature = "cipher")]
    fn run(me: Weak<Pager>) {
        #[cfg(target_os = "linux")]
        if let Some(p) = me.upgrade() {
            // By its number: a glibc before 2.30 has no `gettid`.
            // SAFETY: a call with no arguments that only reads.
            let tid = unsafe { libc::syscall(libc::SYS_gettid) };
            p.tid.store(tid as i64, Ordering::Release);
        }
        loop {
            let Some(p) = me.upgrade() else {
                return;
            };
            if p.stop.load(Ordering::SeqCst) {
                return;
            }
            // Cleared before the look: a fill counted before this is in
            // what the look reads, and one after it tells again (`nudge`).
            clear_told::<true, _>(&p.told);
            #[cfg(feature = "testing")]
            let held = p.evictor_held();
            #[cfg(not(feature = "testing"))]
            let held = false;
            // A held one leaves the budget as it stands too.
            if !held {
                p.follow_room();
            }
            let kept = p.counts.kept.load(Ordering::Relaxed);
            let idle = held || !p.pass();
            if p.counts.kept.load(Ordering::Relaxed) != kept {
                // The kernel would not take a unit's pages, and asked again
                // at once it would not again: the wait stands whatever the
                // fills tell meanwhile.
                let mut owed = p
                    .woken
                    .wait_timeout_while(lock(&p.wake), p.idle_wait(), |_| !p.stopped())
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
                *owed = false;
            } else if idle {
                // Nothing to give back, or nothing that may be: wait to be
                // told, and look again before long in case the telling was
                // missed or a file has its envelope now.
                let owed = lock(&p.wake);
                let mut owed = if *owed {
                    owed
                } else {
                    p.woken
                        .wait_timeout(owed, p.idle_wait())
                        .unwrap_or_else(|e| e.into_inner())
                        .0
                };
                *owed = false;
            }
        }
    }

    /// One pass: the units a drop asked for marked (`Paged::forget`), and
    /// where the cache is over its budget, units from the hand until what
    /// the marked hold covers what it is over by and a little more; the
    /// readers waited out once for all of them, and whichever were not
    /// taken back meanwhile given back. False when nothing was marked, or
    /// the kernel kept what was.
    #[cfg(feature = "cipher")]
    fn pass(&self) -> bool {
        let (mut marked, dropped) = self.mark_dropped();
        let over = self.over();
        if over > 0 {
            Counts::bump(&self.counts.passes);
            // Under the budget by a margin, so that the next fill does not
            // start the next pass: a sixteenth of the budget, and a unit
            // at least. The first margin was eight units at least, eight
            // megabytes, which under a budget of two was every pass giving
            // back everything the store held.
            let budget = self.budget();
            let goal = over.saturating_add((budget / 16).max((unit_chunks() * CHUNK) as u64));
            if dropped < goal {
                marked.extend(self.mark(goal - dropped));
            }
            if marked.is_empty() {
                Counts::bump(&self.counts.stalls);
                return false;
            }
        } else if marked.is_empty() {
            return false;
        }
        let kept = self.counts.kept.load(Ordering::Relaxed);
        self.give(&marked);
        if self.counts.kept.load(Ordering::Relaxed) != kept {
            // The kernel would not take a unit's pages, and the evictor
            // rests before it asks again (`run`).
            Counts::bump(&self.counts.stalls);
            return false;
        }
        true
    }

    /// `p` among the files whose units a pass takes. The files gone since
    /// leave the list where it would grow, so that it holds at most twice
    /// the most that stood at once, in a store that never comes to its
    /// budget as in one that is always past it.
    #[cfg(feature = "cipher")]
    fn list(&self, p: &Arc<Paged>) {
        let mut files = lock(&self.files);
        if files.len() == files.capacity() {
            files.retain(|w| w.strong_count() > 0);
            let live = files.len();
            files.reserve_exact(live.max(16));
        }
        files.push(Arc::downgrade(p));
    }

    /// The units a drop asked to be given back (`Paged::forget`), whatever
    /// the budget, each marked unless a chunk of it was read since the
    /// drop, and the plaintext they hold.
    #[cfg(feature = "cipher")]
    fn mark_dropped(&self) -> (Vec<(Arc<Paged>, usize)>, u64) {
        let mut marked = Vec::new();
        let mut bytes = 0u64;
        if self.dropped.swap(0, Ordering::AcqRel) == 0 {
            return (marked, bytes);
        }
        let files: Vec<Arc<Paged>> = lock(&self.files).iter().filter_map(Weak::upgrade).collect();
        for f in &files {
            for (u, asked) in f.drop_asked.iter().enumerate() {
                if asked.swap(false, Ordering::AcqRel) {
                    let got = f.mark(u);
                    if got > 0 {
                        bytes += got;
                        f.dropping[u].store(true, Ordering::Relaxed);
                        marked.push((f.clone(), u));
                    }
                }
            }
        }
        (marked, bytes)
    }

    /// The marked units' pages given back once every reader that could
    /// have been lent a byte of them has gone, unless a reader took a unit
    /// back meanwhile, those a drop asked for counted apart. Nothing is
    /// given back where the store is closing.
    #[cfg(feature = "cipher")]
    fn give(&self, marked: &[(Arc<Paged>, usize)]) {
        // Every reader that could have been lent a byte of a marked unit
        // pinned before now. The epoch and the era move after the marks,
        // and the pins are read after they move.
        let era = era_moved::<true>(&self.era);
        let grace = self.grace.read().unwrap_or_else(|e| e.into_inner()).clone();
        let tag = grace.as_ref().map(|g| g.bump());
        let mut nap = Duration::from_micros(20);
        let began = std::time::Instant::now();
        loop {
            let slots = match (&grace, tag) {
                (Some(g), Some(tag)) => g.oldest() >= tag,
                _ => true,
            };
            if slots && self.holds_past(era) {
                break;
            }
            if self.stop.load(Ordering::SeqCst) {
                // The store is closing under readers still pinned: nothing
                // is given back, and the marks are lifted.
                for (f, u) in marked {
                    f.unmark(*u);
                    f.dropping[*u].store(false, Ordering::Relaxed);
                }
                return;
            }
            std::thread::sleep(nap);
            nap = (nap * 2).min(Duration::from_millis(2));
        }
        let waited = began.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
        self.counts.waited_us.fetch_add(waited, Ordering::Relaxed);
        self.counts
            .longest_wait_us
            .fetch_max(waited, Ordering::Relaxed);
        for (f, u) in marked {
            let freed = f.free(*u);
            // This pass's word, whether or not the unit went: one a reader
            // took back is the budget's where a later pass takes it.
            let dropped = f.dropping[*u].swap(false, Ordering::Relaxed);
            if freed > 0 {
                self.freed_era.fetch_max(era, Ordering::Relaxed);
                Counts::bump(&self.counts.evicted_units);
                self.counts
                    .evicted_bytes
                    .fetch_add(freed, Ordering::Relaxed);
                if dropped {
                    Counts::bump(&self.counts.dropped_units);
                    self.counts
                        .dropped_bytes
                        .fetch_add(freed, Ordering::Relaxed);
                } else {
                    f.given.fetch_add(freed, Ordering::Relaxed);
                }
            }
        }
    }

    /// Mark units for a pass, from where the hand stands and at most twice
    /// round: a unit with a chunk read since the hand last passed it has
    /// its chunks marked unread and is passed over, and a unit with none
    /// is marked, until the marked hold `goal` bytes.
    #[cfg(feature = "cipher")]
    fn mark(&self, goal: u64) -> Vec<(Arc<Paged>, usize)> {
        let files: Vec<Arc<Paged>> = {
            let mut list = lock(&self.files);
            list.retain(|w| w.strong_count() > 0);
            list.iter().filter_map(Weak::upgrade).collect()
        };
        let mut out = Vec::new();
        if files.is_empty() {
            return out;
        }
        let total: usize = files.iter().map(|f| f.unit.len()).sum();
        let mut hand = lock(&self.hand);
        let (mut fi, mut ui) = *hand;
        if fi >= files.len() {
            (fi, ui) = (0, 0);
        }
        let mut bytes = 0u64;
        let mut seen = 0usize;
        while bytes < goal && seen < 2 * total {
            let f = &files[fi];
            if ui >= f.unit.len() {
                fi = (fi + 1) % files.len();
                ui = 0;
                continue;
            }
            seen += 1;
            if f.back.get().is_some() {
                let got = f.mark(ui);
                if got > 0 {
                    // The budget's from here, where a reader took it back
                    // from a drop in this pass.
                    f.dropping[ui].store(false, Ordering::Relaxed);
                    bytes += got;
                    out.push((f.clone(), ui));
                }
            }
            ui += 1;
        }
        *hand = (fi, ui);
        out
    }
}

#[cfg(feature = "cipher")]
impl Counts {
    fn bump(c: &AtomicU64) {
        c.fetch_add(1, Ordering::Relaxed);
    }
}

// ------------------------------------------------------------------ files --

/// A file's envelope: where its ciphertext lies, and the cipher under the
/// file's key.
#[cfg(feature = "cipher")]
pub(crate) struct Back {
    map: memmap2::Mmap,
    hdr: Header,
    /// What every chunk's tag covers beside it: the header and the file's
    /// context (`crypt::Header::aad`).
    aad: Box<[u8]>,
    aead: SecretAead,
    /// Where the envelope was opened, for a drop of the kernel's cache of
    /// it (`Paged::forget`), which a mapping's own advice does not reach;
    /// and where in that file it begins, which is its start for an
    /// envelope that is a file and its place for one kept in a store's
    /// data file (`onefile`).
    path: std::path::PathBuf,
    at: u64,
    /// What holds the envelope's place in a store's data file for as long
    /// as this reads it: dropped with it, and the room is the store's.
    /// What the envelope is called in a failure's message, where the
    /// store named it (`named`).
    named: Option<String>,
    /// The envelope of a file the store can make again, a form file
    /// (`remade`): a chunk of it that fails its tag is that file's failure
    /// and not the store's, the read answered as a range the file cannot
    /// lend, and the form's reader takes the file out of service and reads
    /// the partition raw (`ZFile::page_bytes`). Every other file's failure
    /// poisons the store. Said by whoever opens the envelope, from its kind:
    /// the view over it is made where the file is first read, which is
    /// under whatever name its writer gave it.
    remade: bool,
    _room: Option<Box<dyn std::any::Any + Send + Sync>>,
}

#[cfg(feature = "cipher")]
impl Back {
    /// Where the mapping holds the stored bytes of the chunks `a` to `b`,
    /// the last of `last` bytes, by address.
    fn stored_at(&self, a: usize, b: usize, last: usize) -> std::ops::Range<usize> {
        let base = self.map.as_ptr() as usize;
        let end = self.hdr.stored_off(b as u64) as usize + last + TAG;
        let end = end.min(self.map.len());
        base + (self.hdr.stored_off(a as u64) as usize).min(end)..base + end
    }

    /// The envelope at `path`, under `aead`, bound to `context`
    /// (`crypt::encrypt_for`): its header checked as an open of an envelope
    /// checks it, and its first chunk decrypted, whose tag covers the
    /// header.
    #[cfg(feature = "cipher")]
    pub(crate) fn open(path: &std::path::Path, aead: SecretAead, context: &[u8]) -> Result<Back> {
        // The door's question of a store's thread (`vault::door`): this
        // open reaches the kernel past the vault's own.
        super::vault::door("opens an envelope");
        let file = crate::bytes::store_open(std::fs::OpenOptions::new().read(true), path)
            .map_err(|e| crate::error::said_at(e, "opening", path))?;
        // SAFETY: the contract `MmapBytes::open` takes: an envelope is
        // written once, before the store names it, and not again.
        let map = super::vault::mapped(unsafe { memmap2::Mmap::map(&file) })
            .map_err(|e| crate::error::said_at(e, "mapping", path))?;
        Back::over(map, path, 0, None, aead, context)
    }

    /// The envelope `map` is a mapping of, under `aead` and bound to
    /// `context`: the file at `path` from its byte `at` on, held where it
    /// lies by `room` for as long as this stands.
    #[cfg(feature = "cipher")]
    pub(crate) fn over(
        map: memmap2::Mmap,
        path: &std::path::Path,
        at: u64,
        room: Option<Box<dyn std::any::Any + Send + Sync>>,
        aead: SecretAead,
        context: &[u8],
    ) -> Result<Back> {
        // The header is held to the mapping's length, and then the first
        // chunk to its tag, which covers the header: the plaintext length
        // that sizes the file's view (`Paged::make`, a few bytes a chunk
        // and address space) is the writer's before anything is sized by
        // it. Without the tag, a sparse file of terabytes under a header
        // that agrees with it had the view allocate gigabytes, an abort and
        // not a refusal. The price is a chunk decrypted a file, at its open.
        let hdr = crypt::of_a_store(crypt::checked_header(&crate::bytes::SliceBytes(&map)))?;
        if hdr.chunk_shift() != CHUNK_SHIFT {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "an envelope of another shape than a store's files are written in",
            ));
        }
        // A read is of one chunk and then, as likely as not, of one far
        // from it: the kernel's read-ahead would be pages nobody asked for.
        let _ = map.advise(memmap2::Advice::Random);
        Ok(Back {
            aad: hdr.aad(context).into_boxed_slice(),
            map,
            hdr,
            aead,
            path: path.to_path_buf(),
            at,
            named: None,
            remade: false,
            _room: room,
        })
        .and_then(|b| {
            let n = b.hdr.plain_len().min(b.hdr.chunk_len() as u64) as usize;
            let mut first = crypt::Wiped(vec![0u8; n]);
            let label = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            b.open_chunk(0, b.stored(0, n, &label)?, &mut first.0, &label)?;
            Ok(b)
        })
    }

    #[cfg(feature = "cipher")]
    pub(crate) fn plain_len(&self) -> u64 {
        self.hdr.plain_len()
    }

    /// Every chunk held to its tag, beside the cache: decrypted one after
    /// another into one buffer, which nobody reads.
    #[cfg(feature = "cipher")]
    pub(crate) fn whole(&self) -> Result<()> {
        let _ = self.map.advise(memmap2::Advice::Sequential);
        let mut buf = crypt::Wiped(vec![0u8; self.hdr.chunk_len()]);
        let mut left = self.hdr.plain_len();
        let mut c = 0;
        while left > 0 {
            let n = left.min(buf.0.len() as u64) as usize;
            self.open_chunk(c, self.stored(c, n, "")?, &mut buf.0[..n], "")?;
            (c, left) = (c + 1, left - n as u64);
        }
        Ok(())
    }

    /// The envelope named in what its failures say, in place of the label
    /// of the view it backs: a view made before its file had an envelope
    /// has a label that names none.
    #[cfg(feature = "cipher")]
    pub(crate) fn named(mut self, name: String) -> Back {
        self.named = Some(name);
        self
    }

    /// Whether the store can make the file again (`Back::remade`).
    #[cfg(feature = "cipher")]
    pub(crate) fn remade(mut self, yes: bool) -> Back {
        self.remade = yes;
        self
    }

    /// Chunk `c`'s plaintext into `dst`, its length: `stored` is the
    /// chunk's ciphertext and tag as the envelope holds them. A chunk that
    /// fails its check leaves `dst` zeroed.
    #[cfg(feature = "cipher")]
    fn open_chunk(&self, c: usize, stored: &[u8], dst: &mut [u8], label: &str) -> Result<()> {
        let label = self.named.as_deref().unwrap_or(label);
        let n = dst.len();
        dst.copy_from_slice(&stored[..n]);
        let tag: [u8; TAG] = stored[n..].try_into().expect("a tag's length");
        let holds = caught("decrypted", || {
            let nonce = self.hdr.nonce(c as u64);
            Ok(self.aead.decrypt(&nonce, &self.aad, dst, &tag))
        });
        if !matches!(holds, Ok(true)) {
            // Whatever the cipher left there is not plaintext anyone may
            // see.
            dst.fill(0);
            holds.map_err(|e| super::vault::context(e, &format!("{label}: chunk {c}")))?;
            return Err(Error::new(
                ErrorKind::InvalidData,
                format!(
                    "{label}: chunk {c} failed its check: the store's files were changed, or the \
                     key is not theirs"
                ),
            ));
        }
        Ok(())
    }

    /// Chunk `c`'s ciphertext and tag, `n` bytes of plaintext long, as the
    /// envelope holds them.
    #[cfg(feature = "cipher")]
    fn stored(&self, c: usize, n: usize, label: &str) -> Result<&[u8]> {
        let label = self.named.as_deref().unwrap_or(label);
        let at = self.hdr.stored_off(c as u64) as usize;
        self.map.get(at..at + n + TAG).ok_or_else(|| {
            Error::new(
                ErrorKind::UnexpectedEof,
                format!("{label}: its envelope is shorter than its header says"),
            )
        })
    }
}

/// One file of a store under a cipher, read by the piece.
#[cfg(feature = "cipher")]
pub(crate) struct Paged {
    pager: Arc<Pager>,
    base: *mut u8,
    /// Bytes mapped: the plaintext's length rounded up to pages, zero for
    /// a file of no bytes, which has no mapping.
    mapped: usize,
    len: u64,
    unit_chunks: usize,
    state: Box<[AtomicU8]>,
    unit: Box<[AtomicU8]>,
    /// The units a drop of the file's pages has asked the evictor to give
    /// back (`Paged::forget`, `Pager::mark_dropped`).
    drop_asked: Box<[AtomicBool]>,
    /// The units the pass under way marked for a drop, for the count
    /// of what drops gave back (`PagerCounts::dropped_units`).
    dropping: Box<[AtomicBool]>,
    /// By unit, the bytes of it counted in `Pager::unwilling`.
    unwilling: Box<[AtomicU64]>,
    /// The pages of memory the file holds, a bit each, `page_words` words a
    /// unit: what is counted in `Pager::held`, since a chunk present alone
    /// holds the two pages it lies in. A bit is set by the first fill that
    /// touches the page (`page_in`) and all of a unit's are cleared as its
    /// pages go (`free`).
    pages: Box<[AtomicU64]>,
    page_words: usize,
    back: OnceLock<Back>,
    /// The view advised for reads in order (`Paging::advise` with `random`
    /// false), which its envelope is given where it has one and when it
    /// comes where it has not: an envelope opens advised for reads far
    /// apart (`Back::open`), and a segment a seal lands readable is a
    /// memory file when its open advises it (`db::Seg::open_full`).
    around: Flag,
    /// What the file is called, for an error.
    label: String,
    /// Chunks present, for the drop's count; kept by the fills and the
    /// frees.
    present: AtomicUsize,
    /// Plaintext the evictor has given back of this file over the budget,
    /// a drop's apart, bytes: the cache's trace sums it by kind of file
    /// (`SUPDB_PAGER_TRACE`).
    given: AtomicU64,
    /// A test's hold on a reader between its taking a unit back and its
    /// saying a chunk of it is lent (`pause_after_rescue`): 1 asked, 2
    /// held.
    #[cfg(test)]
    pause: AtomicU8,
    /// As `pause`, on a reader between its claim of an empty chunk and its
    /// look at the unit.
    #[cfg(test)]
    pause_claim: AtomicU8,
    /// As `pause`, on the evictor between a unit's pages going and its
    /// chunks being said empty (`free`).
    #[cfg(test)]
    pause_sweep: AtomicU8,
    /// The memory file this is the one view of (`VIEWED`).
    #[cfg(debug_assertions)]
    viewed: Option<u64>,
}

/// The memory files a view was made of and not yet dropped, by inode,
/// under debug assertions: a memory file has one view (`Vault::settled`),
/// since a page given back through one mapping of it is gone from every
/// mapping of it, with nothing in the other's states to say so.
#[cfg(feature = "cipher")]
#[cfg(debug_assertions)]
static VIEWED: Mutex<std::collections::BTreeSet<u64>> =
    Mutex::new(std::collections::BTreeSet::new());

// SAFETY: the mapping is this value's for its life; a chunk of it is
// written by the one thread that moved the chunk to `BUSY` and read only
// once it is present, and its pages are given back only past every reader
// that could hold a borrow (the module's docs).
#[cfg(feature = "cipher")]
unsafe impl Send for Paged {}
// SAFETY: as `Send`'s.
#[cfg(feature = "cipher")]
unsafe impl Sync for Paged {}

/// `SUPDB_PAGER_TRACE=1`: a `pagerback` line on stderr where a view is
/// given its envelope, the file's name beside the envelope's and the
/// envelope's place in the file it lies in, so that a fault laid to an
/// envelope by its address is laid to the file it holds: by the
/// envelope's name where it is a file of the directory, and by its place
/// where every envelope is a range of one data file.
#[cfg(feature = "cipher")]
fn trace_back(label: &str, back: &Back) {
    if pager_traced() {
        let env = back
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned());
        eprintln!(
            "pagerback {label} {} at {} len {}",
            env.unwrap_or_default(),
            back.at,
            back.map.len()
        );
    }
}

/// The page cache's clean pages of `len` bytes of the file at `path` from
/// `from` dropped (`POSIX_FADV_DONTNEED`): Linux's advice, and nothing
/// elsewhere, where no store under a cipher is made (`memfile`).
#[cfg(feature = "cipher")]
#[cfg(target_os = "linux")]
fn drop_cached(path: &std::path::Path, from: usize, len: usize) {
    super::vault::door("opens an envelope");
    if let Ok(f) = File::open(path) {
        use std::os::fd::AsRawFd;
        // SAFETY: an advice over a descriptor this call holds.
        unsafe {
            libc::posix_fadvise(
                f.as_raw_fd(),
                from as libc::off_t,
                len as libc::off_t,
                libc::POSIX_FADV_DONTNEED,
            );
        }
    }
}

#[cfg(feature = "cipher")]
#[cfg(not(target_os = "linux"))]
fn drop_cached(_path: &std::path::Path, _from: usize, _len: usize) {}

/// The `len` bytes of a read-only mapping at `p` mapped into this
/// process's page tables (`MADV_POPULATE_READ`), and whether the kernel
/// did so: Linux's advice, and nothing elsewhere.
///
/// # Safety
/// `p` is the start of a page of a mapping of at least `len` bytes that
/// lives through the call; the advice changes no byte.
#[cfg(feature = "cipher")]
#[cfg(target_os = "linux")]
unsafe fn populate_read(p: *const u8, len: usize) -> bool {
    // SAFETY: the caller's, above.
    unsafe { libc::madvise(p.cast_mut().cast(), len, libc::MADV_POPULATE_READ) == 0 }
}

/// # Safety
/// As the Linux one's.
#[cfg(feature = "cipher")]
#[cfg(not(target_os = "linux"))]
unsafe fn populate_read(_p: *const u8, _len: usize) -> bool {
    false
}

/// A memory file: anonymous, the process's, gone with its last handle and
/// its last mapping.
#[cfg(feature = "cipher")]
#[cfg(target_os = "linux")]
pub(crate) fn memfile() -> Result<File> {
    use std::os::fd::FromRawFd;
    // SAFETY: a NUL-terminated name and a flag; the descriptor returned is
    // owned by nothing else.
    let fd = unsafe { libc::memfd_create(c"supdb".as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err(super::vault::wanted(
            Error::last_os_error(),
            "memory files (memfd_create) for what it holds decrypted",
        ));
    }
    // SAFETY: a descriptor just made and owned here.
    Ok(unsafe { File::from_raw_fd(fd) })
}

#[cfg(feature = "cipher")]
#[cfg(not(target_os = "linux"))]
pub(crate) fn memfile() -> Result<File> {
    Err(Error::new(
        ErrorKind::Unsupported,
        "a store under a cipher keeps its plaintext in memory files, which this platform has not",
    ))
}

#[cfg(feature = "cipher")]
impl Paged {
    #[cfg(feature = "cipher")]
    fn make(
        pager: &Arc<Pager>,
        mem: &File,
        len: u64,
        label: &str,
        first: u8,
        #[cfg(debug_assertions)] viewed: Option<u64>,
    ) -> Result<Arc<Paged>> {
        let size = usize::try_from(len)
            .map_err(|_| Error::new(ErrorKind::InvalidInput, "a file longer than an address"))?;
        let page = page_size();
        let mapped = size.div_ceil(page) * page;
        let base = if mapped == 0 {
            std::ptr::NonNull::<u8>::dangling().as_ptr()
        } else {
            map_shared(mem, mapped)?
        };
        let chunks = size.div_ceil(CHUNK);
        let unit_chunks = unit_chunks();
        let unit_pages = unit_chunks * CHUNK / page;
        let page_words = unit_pages.div_ceil(64);
        // A file adopted holds every page of it.
        let whole = |w: usize| {
            let (u, at) = (w / page_words, w % page_words * 64);
            let n = (mapped / page - u * unit_pages).min(unit_pages);
            match n.saturating_sub(at) {
                n if n < 64 => (1 << n) - 1,
                _ => u64::MAX,
            }
        };
        let p = Arc::new(Paged {
            pager: pager.clone(),
            base,
            mapped,
            len,
            unit_chunks,
            state: (0..chunks).map(|_| AtomicU8::new(first)).collect(),
            unit: (0..chunks.div_ceil(unit_chunks))
                .map(|_| AtomicU8::new(LIVE))
                .collect(),
            drop_asked: (0..chunks.div_ceil(unit_chunks))
                .map(|_| AtomicBool::new(false))
                .collect(),
            dropping: (0..chunks.div_ceil(unit_chunks))
                .map(|_| AtomicBool::new(false))
                .collect(),
            unwilling: (0..chunks.div_ceil(unit_chunks))
                .map(|_| AtomicU64::new(0))
                .collect(),
            pages: (0..chunks.div_ceil(unit_chunks) * page_words)
                .map(|w| AtomicU64::new(if first == EMPTY { 0 } else { whole(w) }))
                .collect(),
            page_words,
            back: OnceLock::new(),
            around: Flag(AtomicBool::new(false)),
            label: label.to_string(),
            present: AtomicUsize::new(if first == EMPTY { 0 } else { chunks }),
            given: AtomicU64::new(0),
            #[cfg(test)]
            pause: AtomicU8::new(0),
            #[cfg(test)]
            pause_claim: AtomicU8::new(0),
            #[cfg(test)]
            pause_sweep: AtomicU8::new(0),
            #[cfg(debug_assertions)]
            viewed,
        });
        if first != EMPTY {
            pager.counts.adopted_bytes.fetch_add(len, Ordering::Relaxed);
            let held = mapped as u64;
            pager.unbacked.fetch_add(held, Ordering::Relaxed);
            PUT.set(PUT.get() + held);
            pager.add(held);
        }
        pager.list(&p);
        Ok(p)
    }

    /// A file just written, whole in its memory file `mem`: every chunk
    /// present, and nothing of it given back until it has its envelope
    /// (`back`).
    #[cfg(feature = "cipher")]
    pub(crate) fn adopt(
        pager: &Arc<Pager>,
        mem: &File,
        len: u64,
        label: &str,
    ) -> Result<Arc<Paged>> {
        #[cfg(debug_assertions)]
        let viewed = {
            use std::os::unix::fs::MetadataExt;
            let ino = mem.metadata()?.ino();
            assert!(
                lock(&VIEWED).insert(ino),
                "{label}: a second view of one memory file: giving back a page of either \
                 takes it from both"
            );
            ino
        };
        let p = Paged::make(
            pager,
            mem,
            len,
            label,
            COLD,
            #[cfg(debug_assertions)]
            Some(viewed),
        )?;
        if p.mapped > 0 {
            // Every page of it mapped now: the pages are in memory already,
            // a memory file's are small, and a first touch through an empty
            // table maps sixteen of them a fault where a plain file's
            // megabyte folios map one a fault.
            #[cfg(target_os = "linux")]
            // SAFETY: advice over the whole of a mapping this value owns.
            unsafe {
                libc::madvise(p.base.cast(), p.mapped, libc::MADV_POPULATE_READ);
            }
        }
        Ok(p)
    }

    /// A file known by its envelope alone: nothing of it present, and each
    /// chunk decrypted where it is first asked for.
    #[cfg(feature = "cipher")]
    pub(crate) fn sparse(pager: &Arc<Pager>, back: Back, label: &str) -> Result<Arc<Paged>> {
        let len = back.plain_len();
        let mem = memfile()?;
        mem.set_len(len)?;
        let p = Paged::make(
            pager,
            &mem,
            len,
            label,
            EMPTY,
            #[cfg(debug_assertions)]
            None,
        )?;
        if p.mapped != 0 {
            // Nothing is in it yet: pages the mapping came with, a locked
            // one's, go now, since no chunk's going would take them.
            // Kept, they are pages of zeroes the fills write over.
            // SAFETY: the whole of the mapping just made, lent to nobody.
            let _ = unsafe { give_back(p.base, p.mapped) };
        }
        trace_back(label, &back);
        let _ = p.back.set(back);
        Ok(p)
    }

    /// The file's envelope, written: from here its chunks may be given
    /// back, since there is somewhere to read them again from.
    #[cfg(feature = "cipher")]
    pub(crate) fn back(&self, back: Back) -> Result<()> {
        if back.plain_len() != self.len {
            return Err(Error::new(
                ErrorKind::InvalidData,
                format!(
                    "{}: an envelope of {} bytes for a file of {}",
                    self.label,
                    back.plain_len(),
                    self.len
                ),
            ));
        }
        trace_back(&self.label, &back);
        // The advice the view was given before it had an envelope, read
        // after the set (`back_then_around`), as `advise` writes the word
        // before it reads the envelope: one of the two applies it.
        let (set, around) =
            back_then_around::<true, _>(|| self.back.set(back).is_ok(), &self.around);
        if set {
            self.pager
                .unbacked
                .fetch_sub(self.mapped as u64, Ordering::Relaxed);
        }
        if around {
            self.advise_back(false);
        }
        self.pager.nudge();
        Ok(())
    }

    /// The plaintext's bytes.
    pub(crate) fn len_of(&self) -> u64 {
        self.len
    }

    pub(crate) fn backed(&self) -> bool {
        self.back.get().is_some()
    }

    /// The kernel told how the envelope is read, where the file has one:
    /// far apart, or in order, when the kernel's own read-ahead brings the
    /// next chunks' ciphertext in beside the one asked for.
    fn advise_back(&self, random: bool) {
        if let Some(b) = self.back.get() {
            Paged::advise_this(b, random);
        }
    }

    fn advise_this(b: &Back, random: bool) {
        let _ = b.map.advise(if random {
            memmap2::Advice::Random
        } else {
            memmap2::Advice::Normal
        });
    }

    fn chunk_len(&self, c: usize) -> usize {
        (self.len - (c * CHUNK) as u64).min(CHUNK as u64) as usize
    }

    /// The pages of chunk `c`, just filled, said to be held: the bytes of
    /// those no chunk had brought in. Two fills of chunks that share a page
    /// count it once between them, and the evictor clears a unit's pages
    /// with no fill of it under way (`free`).
    fn page_in(&self, c: usize) -> u64 {
        let page = page_size();
        let (u, at) = (c / self.unit_chunks, c % self.unit_chunks * CHUNK);
        let mut new = 0;
        for p in at / page..=(at + self.chunk_len(c) - 1) / page {
            let bit = 1 << (p % 64);
            let was = self.pages[u * self.page_words + p / 64].fetch_or(bit, Ordering::Relaxed);
            new += u64::from(was & bit == 0);
        }
        new * page as u64
    }

    /// The words of unit `u`'s pages.
    fn pages_of_unit(&self, u: usize) -> &[AtomicU64] {
        &self.pages[u * self.page_words..][..self.page_words]
    }

    /// What `pages` hold, bytes, as `read` takes a word of them.
    fn pages_held(pages: &[AtomicU64], read: impl Fn(&AtomicU64) -> u64) -> u64 {
        let n: u64 = pages.iter().map(|w| u64::from(read(w).count_ones())).sum();
        n * page_size() as u64
    }

    /// Chunk `c` decrypted into its place. The caller moved it to `BUSY`.
    fn fill(&self, c: usize) -> Result<()> {
        let back = self.back.get().ok_or_else(|| {
            crate::error::marked(
                crate::ErrorKind::Damaged,
                Error::new(
                    ErrorKind::NotFound,
                    format!(
                        "{}: a chunk is gone and the file has no envelope",
                        self.label
                    ),
                ),
            )
        })?;
        let n = self.chunk_len(c);
        let at = back.hdr.stored_off(c as u64) as usize;
        let stored = back.map.get(at..at + n + TAG).ok_or_else(|| {
            Error::new(
                ErrorKind::UnexpectedEof,
                format!(
                    "{}: its envelope is shorter than its header says",
                    self.label
                ),
            )
        })?;
        if guard_on() {
            let ps = page_size();
            let a = (c * CHUNK) / ps * ps;
            let b = ((c * CHUNK + n).div_ceil(ps) * ps).min(self.mapped);
            // SAFETY: the pages this chunk lies in, of this mapping.
            unsafe {
                libc::mprotect(
                    self.base.add(a).cast(),
                    b - a,
                    libc::PROT_READ | libc::PROT_WRITE,
                )
            };
        }
        // SAFETY: the chunk's bytes are inside the mapping, writable since
        // the call above or from the start, and the chunk is `BUSY` by this
        // thread's hand, so nobody else writes it and nobody reads it.
        let dst = unsafe { std::slice::from_raw_parts_mut(self.base.add(c * CHUNK), n) };
        back.open_chunk(c, stored, dst, &self.label)
    }

    /// The ciphertext of chunks `c..=b` asked of the kernel as one span,
    /// where two or more of them are not here: `c` is the first chunk of
    /// an ask of several that is not lent as it stands. The envelope is
    /// mapped for reads far apart, so each chunk's fill faults its own
    /// page of ciphertext and waits for the device by itself, and an ask
    /// that lies across two chunks, which is every page of a form file
    /// and one record in thirty, waited twice for two pages that lie side
    /// by side on the device. Asked for first, they come in one read, and a
    /// longer span in as many as the kernel reads whole (`will_need`).
    /// Nothing for an ask with one chunk gone, whose fault is the whole of
    /// its read, and nothing where a test keeps the chunks apart
    /// (`Pager::keep_apart`). A hint, read with no claim on the
    /// chunks: one that another thread fills meanwhile was asked for
    /// nothing.
    #[cold]
    #[inline(never)]
    fn ask_together(&self, c: usize, b: usize) {
        if self.pager.apart.load(Ordering::Relaxed) {
            return;
        }
        let Some((first, last)) = self.gone_span(c, b) else {
            return;
        };
        let Some(back) = self.back.get() else {
            return;
        };
        let at = pages_of(back.stored_at(first, last, self.chunk_len(last)));
        // SAFETY: pages of the envelope's mapping.
        if unsafe { will_need(at) } {
            self.pager.counts.together.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// The first and the last of chunks `c..=b` that are not here, where
    /// two or more are not: what `ask_together` asks for.
    fn gone_span(&self, c: usize, b: usize) -> Option<(usize, usize)> {
        let mut gone = (c..=b).filter(|&i| self.state[i].load(Ordering::Relaxed) == EMPTY);
        let first = gone.next()?;
        let last = gone.next_back()?;
        Some((first, last))
    }

    /// Chunk `c` copied into `dst`, its length, where the cache holds it:
    /// for a reader under a hold that keeps its own copy (`Stream`), which
    /// leaves the chunk's recency as it found it. A chunk seen held is
    /// one the evictor had not marked when the holder last stood at its
    /// era, so the evictor waits for the holder's next rest before it
    /// gives the chunk back, and the copy is made before then.
    fn copy_present(&self, c: usize, dst: &mut [u8]) -> bool {
        if !matches!(
            self.state.get(c).map(|s| s.load(Ordering::SeqCst)),
            Some(HOT | COLD)
        ) {
            return false;
        }
        // SAFETY: a chunk present, inside the mapping, `dst.len()` its
        // length, and not given back before the holder rests (above).
        dst.copy_from_slice(unsafe {
            std::slice::from_raw_parts(self.base.add(c * CHUNK), dst.len())
        });
        true
    }

    /// `ensure` for a chunk that is not `HOT`.
    #[inline(never)]
    fn slow(&self, c: usize) -> bool {
        let state = &self.state[c];
        let unit = &self.unit[c / self.unit_chunks];
        loop {
            match state.load(Ordering::SeqCst) {
                HOT => return true,
                COLD => {
                    // Read since the hand last passed. Lost to the
                    // evictor's mark, the chunk is dying and the next
                    // turn says so.
                    if state
                        .compare_exchange(COLD, HOT, Ordering::SeqCst, Ordering::SeqCst)
                        .is_ok()
                    {
                        return true;
                    }
                }
                DYING => {
                    if !self.rescue(unit) {
                        self.gone(unit);
                        continue;
                    }
                    #[cfg(test)]
                    self.pause_after_rescue();
                    // The unit is lent from again, and this chunk with it
                    // -- if the unit is still the one taken back. Between
                    // the two a thread may lose its core for as long as it
                    // takes the evictor to end the pass this rescue was
                    // from and mark the unit again, this chunk dying in it
                    // as the mark found it. Said to be lent then, it is a
                    // chunk every reader after takes on that word alone
                    // (`ensure`), in a unit the evictor gives back as soon
                    // as the readers before its mark have gone, and those
                    // do not include the reader that has just been lent
                    // it. So the unit is looked at again once the chunk
                    // says so, and where it is marked the chunk is put
                    // back and the unit taken back from that mark too,
                    // which this thread is in time for: it has been pinned
                    // since before the mark, and the mark waits for it.
                    lend_rescued::<true>(state, unit);
                }
                EMPTY => {
                    if state
                        .compare_exchange(EMPTY, BUSY, Ordering::SeqCst, Ordering::SeqCst)
                        .is_err()
                    {
                        continue;
                    }
                    let claim = Claim(state);
                    #[cfg(test)]
                    stand_there(&self.pause_claim);
                    // A fill must not land in pages on their way out: the
                    // unit is taken back first, or waited for -- with the
                    // chunk put back before the wait, since the evictor
                    // waits in turn for no chunk of the unit to be `BUSY`
                    // before it lets the pages go.
                    if !self.rescue(unit) {
                        drop(claim);
                        self.gone(unit);
                        continue;
                    }
                    match self.fill(c) {
                        Ok(()) => {
                            self.present.fetch_add(1, Ordering::Relaxed);
                            let held = self.page_in(c);
                            claim.filled();
                            Counts::bump(&self.pager.counts.fills);
                            #[cfg(test)]
                            FILLED.set(FILLED.get() + 1);
                            PUT.set(PUT.get() + held);
                            self.pager.add(held);
                            return true;
                        }
                        Err(e) => {
                            drop(claim);
                            if !self.back.get().is_some_and(|b| b.remade) {
                                self.pager.poison(&e.to_string());
                            }
                            return false;
                        }
                    }
                }
                // Another thread is decrypting it: microseconds.
                _ => std::thread::yield_now(),
            }
        }
    }

    /// A test's: a reader that has taken a unit back held there, before it
    /// says its chunk is lent, until the test lets it go.
    #[cfg(test)]
    fn pause_after_rescue(&self) {
        stand_there(&self.pause);
    }

    /// The unit lent from: true where it is `LIVE`, having been so or
    /// having been taken back from the evictor's mark here; false where
    /// its pages are going, and the caller waits for that (`gone`) holding
    /// no chunk of the unit and then looks at its chunk again.
    fn rescue(&self, unit: &AtomicU8) -> bool {
        match unit.compare_exchange(EVICTING, LIVE, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => {
                Counts::bump(&self.pager.counts.rescues);
                true
            }
            Err(LIVE) => true,
            Err(_) => false,
        }
    }

    /// Wait for a unit whose pages are going to be lent from again.
    fn gone(&self, unit: &AtomicU8) {
        Counts::bump(&self.pager.counts.waits);
        while unit.load(Ordering::SeqCst) == FREEING {
            std::thread::yield_now();
        }
    }

    /// The evictor's look at unit `u`: its chunks read since the last look
    /// marked unread and nothing else, or, with none read, the unit marked
    /// and every chunk present in it dying. The bytes marked.
    #[cfg(feature = "cipher")]
    fn mark(&self, u: usize) -> u64 {
        let lo = u * self.unit_chunks;
        let hi = (lo + self.unit_chunks).min(self.state.len());
        let (mut hot, mut present) = (false, false);
        for s in &self.state[lo..hi] {
            match s.load(Ordering::Relaxed) {
                HOT => {
                    hot = true;
                    let _ = s.compare_exchange(HOT, COLD, Ordering::SeqCst, Ordering::SeqCst);
                }
                COLD | DYING => present = true,
                _ => {}
            }
        }
        if hot || !present {
            return 0;
        }
        if !evicting::<true>(&self.unit[u]) {
            return 0;
        }
        let mut any = false;
        for s in &self.state[lo..hi] {
            any |= dying::<true>(s);
        }
        if any {
            self.unit_held(u)
        } else {
            0
        }
    }

    /// The memory unit `u` holds, bytes.
    fn unit_held(&self, u: usize) -> u64 {
        Paged::pages_held(self.pages_of_unit(u), |w| w.load(Ordering::Relaxed))
    }

    /// A mark lifted with nothing given back.
    #[cfg(feature = "cipher")]
    fn unmark(&self, u: usize) {
        let _ = self.unit[u].compare_exchange(EVICTING, LIVE, Ordering::SeqCst, Ordering::SeqCst);
    }

    /// Unit `u` counted as `bytes` the kernel would not take
    /// (`Pager::unwilling`), whatever it was counted as before: by the
    /// evictor as each ask of the kernel is answered, and none once the
    /// file goes.
    #[cfg(feature = "cipher")]
    fn keep(&self, u: usize, bytes: u64) {
        let was = self.unwilling[u].swap(bytes, Ordering::Relaxed);
        if was != bytes {
            // Added to before it is taken from, so that it never wraps.
            self.pager.unwilling.fetch_add(bytes, Ordering::Relaxed);
            self.pager.unwilling.fetch_sub(was, Ordering::Relaxed);
        }
    }

    /// Unit `u`'s pages given back, unless a reader took the unit back
    /// since it was marked. The bytes given back: none too where the kernel
    /// keeps the pages, whose chunks then stay as the mark left them,
    /// present and counted, for a read or a later pass. A refusal is of the
    /// whole unit, which lies in one mapping: nothing of it went. One a drop
    /// asked for is asked for again, at the evictor's next look, and a read
    /// before then keeps it as it would have.
    #[cfg(feature = "cipher")]
    fn free(&self, u: usize) -> u64 {
        if self.unit[u]
            .compare_exchange(EVICTING, FREEING, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return 0;
        }
        let lo = u * self.unit_chunks;
        let hi = (lo + self.unit_chunks).min(self.state.len());
        // The fills begun before the unit was going, waited out. A reader
        // that moves a chunk to `BUSY` from here on finds the unit going,
        // puts the chunk back and waits, or finds it lent from again and
        // fills: the claim is its own, and `taken_back` leaves it.
        for s in &self.state[lo..hi] {
            while s.load(Ordering::SeqCst) == BUSY {
                std::thread::yield_now();
            }
        }
        let a = lo * CHUNK;
        let b = (hi * CHUNK).min(self.mapped).div_ceil(page_size()) * page_size();
        let b = b.min(self.mapped);
        if a < b {
            // SAFETY: whole pages of a shared mapping of a memory file this
            // value owns; every reader that could hold a borrow into them
            // has been waited out, and none is lent from them until the
            // unit is `LIVE` again. The pages and the file's store behind
            // them go, and read as zeroes until filled again.
            let ask = || unsafe { give_back(self.base.add(a), b - a) };
            #[cfg(not(test))]
            let went = ask();
            #[cfg(test)]
            let went = match self.pager.keeps.load(Ordering::SeqCst) {
                0 => ask(),
                code => Err(Error::from_raw_os_error(code)),
            };
            if went.is_err() {
                Counts::bump(&self.pager.counts.kept);
                self.keep(u, self.unit_held(u));
                self.unit[u].store(LIVE, Ordering::SeqCst);
                if self.dropping[u].load(Ordering::Relaxed)
                    && !self.drop_asked[u].swap(true, Ordering::AcqRel)
                {
                    self.pager.dropped.fetch_add(1, Ordering::AcqRel);
                }
                return 0;
            }
            if guard_on() {
                // SAFETY: the pages just given back, of this mapping.
                unsafe { libc::mprotect(self.base.add(a).cast(), b - a, libc::PROT_NONE) };
            }
        }
        #[cfg(test)]
        stand_there(&self.pause_sweep);
        let mut chunks = 0usize;
        for (i, s) in self.state[lo..hi].iter().enumerate() {
            let was = taken_back(s);
            // Dying, as the mark left it: a chunk lent in a unit given
            // back is one a reader after the mark was reading.
            debug_assert!(
                !matches!(was, COLD | HOT),
                "{}: chunk {} was lent in a unit given back",
                self.label,
                lo + i
            );
            if matches!(was, DYING | COLD | HOT) {
                chunks += 1;
            }
        }
        self.present.fetch_sub(chunks, Ordering::Relaxed);
        let bytes = Paged::pages_held(self.pages_of_unit(u), |w| w.swap(0, Ordering::Relaxed));
        self.pager.sub(bytes);
        self.keep(u, 0);
        self.unit[u].store(LIVE, Ordering::SeqCst);
        bytes
    }

    /// Chunks present now.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn present_chunks(&self) -> usize {
        self.present.load(Ordering::Relaxed)
    }

    /// The units wholly inside `len` bytes of plaintext from `off`, of a
    /// file with its envelope, asked of the evictor to be given back at its
    /// next turn whatever the budget, as a plain store's drop gives back
    /// its pages (`StoreCipher::drops_keep_plaintext` leaves them): each
    /// unit's chunks marked unread, so that a read after the drop, which
    /// marks its chunk read again, keeps the unit, and the unit flagged for
    /// the evictor (`Pager::mark_dropped`). A unit is a megabyte, so a
    /// range under one asks for nothing, and a range's ends inside a unit
    /// leave that unit, as the kernel's drop leaves a folio a range does
    /// not cover whole.
    fn drop_units(&self, off: u64, len: usize) {
        if self.pager.drops_keep.load(Ordering::Relaxed)
            || len == 0
            || off >= self.len
            || self.back.get().is_none()
        {
            return;
        }
        let ub = (self.unit_chunks * CHUNK) as u64;
        let end = off.saturating_add(len as u64).min(self.len);
        let mut asked = 0usize;
        for u in off.div_ceil(ub) as usize..self.unit.len() {
            if ((u as u64 + 1) * ub).min(self.len) > end {
                break;
            }
            let lo = u * self.unit_chunks;
            let hi = (lo + self.unit_chunks).min(self.state.len());
            let mut present = false;
            for s in &self.state[lo..hi] {
                match s.load(Ordering::Relaxed) {
                    HOT => {
                        unread(s);
                        present = true;
                    }
                    // Dying where the kernel kept the unit's pages: as
                    // `mark` has it.
                    COLD | DYING => present = true,
                    _ => {}
                }
            }
            if present && !self.drop_asked[u].swap(true, Ordering::AcqRel) {
                asked += 1;
            }
        }
        if asked > 0 {
            self.pager.dropped.fetch_add(asked, Ordering::AcqRel);
            self.pager.nudge();
        }
    }

    /// What the evictor has given back of this file over the budget,
    /// bytes, a drop's apart.
    pub(crate) fn given_bytes(&self) -> u64 {
        self.given.load(Ordering::Relaxed)
    }

    /// The memory this file holds, bytes: its pages with a chunk present in
    /// them, whole.
    pub(crate) fn held_bytes(&self) -> u64 {
        Paged::pages_held(&self.pages, |w| w.load(Ordering::Relaxed))
    }
}

/// A chunk this thread moved to `BUSY` to fill: empty again unless the fill
/// ends well, one ended by a panic of the caller's cipher included, which
/// every later reader of the chunk and the evictor would wait on for ever.
#[cfg(feature = "cipher")]
struct Claim<'a>(&'a AtomicU8);

#[cfg(feature = "cipher")]
impl Claim<'_> {
    /// The chunk's plaintext is in its place.
    fn filled(self) {
        self.0.store(COLD, Ordering::SeqCst);
        std::mem::forget(self);
    }
}

#[cfg(feature = "cipher")]
impl Drop for Claim<'_> {
    fn drop(&mut self) {
        self.0.store(EMPTY, Ordering::SeqCst);
    }
}

#[cfg(feature = "cipher")]
impl Drop for Paged {
    fn drop(&mut self) {
        #[cfg(debug_assertions)]
        if let Some(ino) = self.viewed {
            lock(&VIEWED).remove(&ino);
        }
        self.pager.sub(self.held_bytes());
        for u in 0..self.unwilling.len() {
            self.keep(u, 0);
        }
        let given = self.given_bytes();
        if given > 0 {
            let field = self.label.split('-').next().unwrap_or(&self.label);
            let mut gone = lock(&self.pager.given_gone);
            match gone.iter_mut().find(|(f, _)| f == field) {
                Some((_, g)) => *g += given,
                None => gone.push((field.to_string(), given)),
            }
        }
        if !self.backed() {
            // Taken whole and gone before it had an envelope.
            self.pager
                .unbacked
                .fetch_sub(self.mapped as u64, Ordering::Relaxed);
        }
        if self.mapped > 0 {
            // SAFETY: the mapping made in `make`, and nothing borrows from
            // a file whose last holder is going.
            unsafe { libc::munmap(self.base.cast(), self.mapped) };
        }
    }
}

#[cfg(feature = "cipher")]
impl Paging for Paged {
    fn base_address(&self, _: crate::bytes::BaseAddressToken) -> *const u8 {
        self.base
    }

    fn size(&self) -> u64 {
        self.len
    }

    #[inline]
    fn place(&self, off: u64, len: usize) -> Option<*const u8> {
        // Inside the mapping: the caller holds the range to the file's
        // length.
        self.ensure(off, len)
            .then(|| self.base.wrapping_add(off as usize).cast_const())
    }

    #[inline]
    fn place_piece(&self, off: u64) -> Option<(*const u8, usize)> {
        match self.piece_from(off) {
            0 => None,
            n => Some((self.base.wrapping_add(off as usize).cast_const(), n)),
        }
    }

    #[inline]
    fn ensure(&self, off: u64, len: usize) -> bool {
        if len == 0 {
            return true;
        }
        debug_assert!(
            PINS.with(|p| p.get()) > 0,
            "{}: read with nothing pinned: the evictor would not wait for this thread",
            self.label
        );
        if self.pager.is_forked() {
            return false;
        }
        // A chunk's length is a constant, so the divide is a multiply the
        // compiler writes. The loads are sequentially consistent, against
        // the pin before them and the evictor's mark: a chunk seen `HOT`
        // here was not marked when this thread pinned.
        let a = (off / CHUNK as u64) as usize;
        // Most asks are of a few bytes inside one chunk: one divide, and
        // the second only for an ask that crosses.
        if (off - (a * CHUNK) as u64) + len as u64 <= CHUNK as u64 {
            return match self.state.get(a) {
                Some(s) => s.load(Ordering::SeqCst) == HOT || self.slow(a),
                None => false,
            };
        }
        let b = ((off + len as u64 - 1) / CHUNK as u64) as usize;
        if b >= self.state.len() {
            return false;
        }
        let mut first = true;
        (a..=b).all(|c| {
            if self.state[c].load(Ordering::SeqCst) == HOT {
                return true;
            }
            if std::mem::take(&mut first) && c < b {
                self.ask_together(c, b);
            }
            self.slow(c)
        })
    }

    fn piece_end(&self, off: u64) -> u64 {
        ((off / CHUNK as u64 + 1) * CHUNK as u64).min(self.len)
    }

    #[inline]
    fn piece_from(&self, off: u64) -> usize {
        if off >= self.len || self.pager.is_forked() {
            return 0;
        }
        let c = (off / CHUNK as u64) as usize;
        let ready = match self.state.get(c) {
            Some(s) => s.load(Ordering::SeqCst) == HOT || self.slow(c),
            None => false,
        };
        if !ready {
            return 0;
        }
        (((c as u64 + 1) * CHUNK as u64).min(self.len) - off) as usize
    }

    /// The kernel told how the envelope is read, which is where a chunk
    /// that is not present comes from (`Paged::advise_back`), and the
    /// advice kept for an envelope the file has not yet.
    fn advise(&self, random: bool) {
        if let Some(b) = around_then_back::<true, _, _>(&self.around, !random, || self.back.get()) {
            Paged::advise_this(b, random);
        }
    }

    /// The chunks of the range a read would not wait on the device for:
    /// present here, or their ciphertext in the kernel's cache of the
    /// envelope, by one `mincore` over the envelope's bytes for the range.
    /// A hint, read with no pin: a chunk present now may be given back
    /// before anyone reads it.
    fn resident(&self, off: u64, len: usize) -> f64 {
        if len == 0 || off >= self.len {
            return 0.0;
        }
        let a = (off / CHUNK as u64) as usize;
        let b = (((off + len as u64).min(self.len) - 1) / CHUNK as u64) as usize;
        let page = crate::bytes::os_page_size();
        let cached = self.back.get().map(|back| {
            let at = pages_of(back.stored_at(a, b, self.chunk_len(b)));
            let mut vec = vec![0u8; at.len() / page];
            // SAFETY: whole pages of the envelope's mapping, which lives
            // as long as this view, and a byte of `vec` for each.
            let rc = unsafe {
                libc::mincore(
                    at.start as *mut libc::c_void,
                    at.len(),
                    vec.as_mut_ptr().cast(),
                )
            };
            (rc == 0, at.start, vec)
        });
        let mut have = 0usize;
        for c in a..=b {
            let s = self.state[c].load(Ordering::Relaxed);
            if s == HOT || s == COLD {
                have += 1;
                continue;
            }
            if let (Some((true, from, vec)), Some(back)) = (&cached, self.back.get()) {
                let pages = pages_of(back.stored_at(c, c, self.chunk_len(c)));
                if pages
                    .step_by(page)
                    .map(|p| (p - from) / page)
                    .all(|i| vec.get(i).is_some_and(|b| b & 1 != 0))
                {
                    have += 1;
                }
            }
        }
        have as f64 / (b - a + 1) as f64
    }

    /// The range given up: the units wholly inside it asked of the
    /// evictor (`drop_units`), and the kernel's cache of the envelope's
    /// bytes for it, this process's entries for them dropped and then the
    /// file's clean pages, which a drop skips while a mapping holds them,
    /// whole pages inside the range's ciphertext alone.
    fn forget(&self, off: u64, len: usize) {
        self.drop_units(off, len);
        let Some((back, mut at)) = self.stored_pages(off, len, true) else {
            return;
        };
        let base = back.map.as_ptr() as usize;
        let mut file = at.clone();
        // The whole file is dropped whole, its header's page with it: the
        // page cache holds a file in folios the size of the writes that
        // made them, a megabyte for an envelope, and a drop takes only the
        // folios wholly inside its range, so a range a page short of the
        // file left the first megabyte of it.
        if off == 0 && len as u64 >= self.len {
            file = base..base + back.map.len();
            at = pages_of(file.clone());
        }
        // SAFETY: an advice over whole pages of a read-only shared mapping
        // of a file this view holds: no byte changes, and a chunk read
        // after it is read from the file again.
        unsafe {
            libc::madvise(at.start as *mut libc::c_void, at.len(), libc::MADV_DONTNEED);
        }
        let from = back.at as usize + (file.start - base);
        drop_cached(&back.path, from, file.len());
    }

    /// The envelope's bytes for the range asked of the kernel, in the
    /// pieces it reads whole (`bytes::WILLNEED_PIECE`): the read a chunk
    /// not present here will make of the file, started before the reader
    /// gets there. The envelope is mapped for far-apart reads, so nothing
    /// reads ahead of a walk but this.
    fn willneed(&self, off: u64, len: usize) -> usize {
        let Some((_, pages)) = self.stored_pages(off, len, false) else {
            return 0;
        };
        // Nothing for a range every chunk of which is here already.
        let a = (off / CHUNK as u64) as usize;
        let b = (((off + len as u64).min(self.len) - 1) / CHUNK as u64) as usize;
        if (a..=b).all(|c| matches!(self.state[c].load(Ordering::Relaxed), HOT | COLD)) {
            return 0;
        }
        let n = pages.len();
        // SAFETY: pages of the envelope's mapping.
        let _ = unsafe { will_need(pages) };
        n
    }

    /// The envelope's pages for the chunks of the range that are not
    /// present here, mapped into this process's page tables
    /// (`MADV_POPULATE_READ`): the pages a fill of such a chunk reads its
    /// ciphertext through, each a fault where the kernel's cache holds it
    /// unmapped. A run of chunks at a time, so nothing of a chunk
    /// decrypted already is read back from the device. A hint, read with
    /// no pin, as `resident` is.
    fn populate(&self, off: u64, len: usize) -> bool {
        let Some(back) = self.back.get() else {
            return false;
        };
        if len == 0 || off >= self.len {
            return false;
        }
        let here = |c: usize| matches!(self.state[c].load(Ordering::Relaxed), HOT | COLD);
        let a = (off / CHUNK as u64) as usize;
        let b = (((off + len as u64).min(self.len) - 1) / CHUNK as u64) as usize;
        let (mut c, mut any) = (a, false);
        while c <= b {
            if here(c) {
                c += 1;
                continue;
            }
            let first = c;
            while c <= b && !here(c) {
                c += 1;
            }
            let at = pages_of(back.stored_at(first, c - 1, self.chunk_len(c - 1)));
            // SAFETY: pages of the envelope's read-only mapping, which
            // lives as long as this view.
            any |= unsafe { populate_read(at.start as *const u8, at.len()) };
        }
        any
    }

    /// The chunks of the range a read reaches with no fault of the page
    /// tables': present here, or every page their ciphertext lies in
    /// mapped in the envelope's mapping, by `/proc/self/pagemap`. `None`
    /// where a chunk is not present and the kernel will not say.
    fn mapped(&self, off: u64, len: usize) -> Option<f64> {
        if len == 0 || off >= self.len {
            return None;
        }
        let page = crate::bytes::os_page_size();
        let a = (off / CHUNK as u64) as usize;
        let b = (((off + len as u64).min(self.len) - 1) / CHUNK as u64) as usize;
        let back = self.back.get();
        let behind = back.and_then(|back| {
            let at = pages_of(back.stored_at(a, b, self.chunk_len(b)));
            crate::bytes::pagemap_present(at.start, at.end).map(|bits| (at.start, bits))
        });
        let mut have = 0usize;
        for c in a..=b {
            if matches!(self.state[c].load(Ordering::Relaxed), HOT | COLD) {
                have += 1;
                continue;
            }
            let (Some(back), Some((from, bits))) = (back, &behind) else {
                return None;
            };
            if pages_of(back.stored_at(c, c, self.chunk_len(c)))
                .step_by(page)
                .all(|p| bits.get((p - from) / page).is_some_and(|&b| b))
            {
                have += 1;
            }
        }
        Some(have as f64 / (b - a + 1) as f64)
    }

    #[cfg(all(test, target_os = "linux", feature = "cipher"))]
    fn given_back(&self, off: u64) -> bool {
        self.state[(off / CHUNK as u64) as usize].load(Ordering::SeqCst) == EMPTY
    }
}

/// A file of a store under a cipher read once and in order by one thread
/// under a hold, a merge over its inputs: its chunks decrypted into a
/// buffer of the view's own and lent from there, and nothing of it in the
/// store's cache.
///
/// Read through the cache, a merge filled a fresh page of a memory file
/// for every chunk of its inputs, a fault on that page and one on the
/// envelope's, and the cache gave the units back behind it, a megabyte at
/// a time across every core's page tables, while the scans beside it lost
/// what the merge's reads had put out: in the lag sweep's full rewrite at
/// ten million keys under 1.25 GiB the fills were two thirds of what the
/// cipher added to a merge, and seven tenths of a fill was faults. A
/// compaction of a store that keeps a cache of blocks reads past the cache
/// for the same reason. Here the buffer's pages are touched once and
/// written again at every rest of the holder: a lend stands until the
/// holder next rests or idles (`Hold::rest`, `Hold::idle`), where by the
/// hold's contract it holds nothing it was lent, and the first ask after
/// that writes the buffer from its start. So unlike the cache's, a range
/// asked for again after a rest is the same bytes at another address, and
/// a walk read under a stream reads only what it asked for since its last
/// rest -- which every walk of a merge does, asking for each input's key
/// again at the step after a rest (`db::merge_ranks`).
///
/// One thread's: the hold it was made under is, and a stream is used by
/// that thread alone (checked under debug assertions).
#[cfg(feature = "cipher")]
pub(crate) struct Stream {
    pager: Arc<Pager>,
    back: Back,
    /// The cache's view of the file, where it has one: a chunk it holds is
    /// copied from it and not decrypted again, which for a file just
    /// written is every chunk, its plaintext still whole in the cache and
    /// its envelope, under a bound, out of the kernel's.
    cached: Option<Arc<Paged>>,
    len: u64,
    /// Address space the file's length mapped with no access, which is
    /// what `base_address` answers: nothing reads a stream through it.
    base: *mut u8,
    mapped: usize,
    /// The holder's rests (`Hold::rests`).
    rests: Arc<AtomicU64>,
    /// The holder's count of what its streams wrote (`Hold::streamed`).
    streamed: Arc<AtomicU64>,
    ring: std::cell::UnsafeCell<Ring>,
    label: String,
    #[cfg(debug_assertions)]
    owner: usize,
}

/// This thread, as a stream's debug check of its reader tells threads
/// apart: the address of a value of the thread's own.
#[cfg(feature = "cipher")]
#[cfg(debug_assertions)]
fn this_thread() -> usize {
    thread_local!(static MARK: u8 = const { 0 });
    MARK.with(|m| std::ptr::from_ref(m) as usize)
}

// SAFETY: a stream is read by the one thread whose hold made it (checked
// under debug assertions); `base` is address space nothing reads and the
// ring's buffers are the stream's own.
#[cfg(feature = "cipher")]
unsafe impl Send for Stream {}
// SAFETY: as above; `Paging` asks for `Sync` because the cache's views are
// shared, and a stream is not.
#[cfg(feature = "cipher")]
unsafe impl Sync for Stream {}

/// What a stream has decrypted over its holder's last two stretches
/// between rests: buffers it writes in order, and the runs of chunks in
/// them, each a run of the file's chunks one after another. A buffer
/// written in the stretch before the last one is free to write again, and
/// a run is lent from while it is in this stretch or the one before: what
/// the walk asks for again after a rest is where the last stretch left it,
/// the chunk each input's walk stands on, and is found there rather than
/// decrypted again. A rest is a promise that nothing lent before it is
/// read, so a buffer of the stretch before is not written while a lend of
/// it could be wanted, and nothing of it is read that was not lent again.
#[cfg(feature = "cipher")]
struct Ring {
    /// The holder's rests as the ring last saw them: the stretch it is in.
    rest: u64,
    /// Each buffer: where, how long, how much of it is written, and the
    /// last stretch it was written in.
    bufs: Vec<Buf>,
    /// The buffer being written.
    buf: usize,
    /// The runs most lately written: the first chunk, the chunk after the
    /// last, where the first lies, its buffer and the last stretch it grew
    /// in.
    runs: [Run; STREAM_RUNS],
    newest: usize,
}

#[cfg(feature = "cipher")]
#[derive(Clone, Copy)]
struct Buf {
    at: *mut u8,
    cap: usize,
    used: usize,
    rest: u64,
}

#[cfg(feature = "cipher")]
#[derive(Clone, Copy)]
struct Run {
    first: u64,
    end: u64,
    at: *const u8,
    buf: usize,
    rest: u64,
}

#[cfg(feature = "cipher")]
impl Run {
    #[cfg(feature = "cipher")]
    const NONE: Run = Run {
        first: 0,
        end: 0,
        at: std::ptr::null(),
        buf: 0,
        rest: 0,
    };

    /// Lent from in stretch `rest`: written in it or the one before.
    #[cfg(feature = "cipher")]
    fn lends(&self, rest: u64) -> bool {
        !self.at.is_null() && self.rest + 1 >= rest
    }
}

/// The runs a stream remembers: an input of a merge is asked for at a key,
/// its extents and its values, a few places a step, and the runs since the
/// last rest are few.
#[cfg(feature = "cipher")]
const STREAM_RUNS: usize = 8;

/// A stream's buffer: what a merge reads of one input between two rests is
/// a few chunks, and a range longer than this has a buffer of its own.
#[cfg(feature = "cipher")]
const STREAM_BUF: usize = 64 << 10;

/// What a holder's streams write before it is asked to rest
/// (`Hold::wanted`): two stretches of it are what their buffers hold, and
/// the widest record beside.
#[cfg(feature = "cipher")]
const STREAM_REST: u64 = 4 << 20;

#[cfg(feature = "cipher")]
impl Stream {
    #[cfg(feature = "cipher")]
    fn new(
        pager: &Arc<Pager>,
        back: Back,
        cached: Option<Arc<Paged>>,
        rests: Arc<AtomicU64>,
        streamed: Arc<AtomicU64>,
        label: &str,
    ) -> Result<Arc<Stream>> {
        let len = back.plain_len();
        let size = usize::try_from(len)
            .map_err(|_| Error::new(ErrorKind::InvalidInput, "a file longer than an address"))?;
        let page = page_size();
        let mapped = size.div_ceil(page) * page;
        let base = if mapped == 0 {
            std::ptr::NonNull::<u8>::dangling().as_ptr()
        } else {
            // SAFETY: a new mapping of address space the kernel places,
            // with no access and no memory behind it.
            let p = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    mapped,
                    libc::PROT_NONE,
                    libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
                    -1,
                    0,
                )
            };
            if p == libc::MAP_FAILED {
                return Err(Error::last_os_error());
            }
            p.cast()
        };
        Ok(Arc::new(Stream {
            pager: pager.clone(),
            back,
            cached,
            len,
            base,
            mapped,
            ring: std::cell::UnsafeCell::new(Ring {
                rest: rests.load(Ordering::Relaxed),
                bufs: Vec::new(),
                buf: 0,
                runs: [Run::NONE; STREAM_RUNS],
                newest: 0,
            }),
            rests,
            streamed,
            label: label.to_string(),
            #[cfg(debug_assertions)]
            owner: this_thread(),
        }))
    }

    fn chunk_len(&self, c: u64) -> usize {
        (self.len - c * CHUNK as u64).min(CHUNK as u64) as usize
    }

    /// Chunks `a..=b` lent from where the ring holds them, decrypting what
    /// it does not hold since the holder's last rest.
    fn chunks(&self, a: u64, b: u64) -> Option<*const u8> {
        #[cfg(debug_assertions)]
        assert_eq!(
            this_thread(),
            self.owner,
            "{}: a stream read by a thread other than its holder's",
            self.label
        );
        // SAFETY: the ring is this thread's alone (above), and no borrow of
        // it outlives this call: what is lent is the buffers' bytes, which
        // the ring's own fields do not alias.
        let ring = unsafe { &mut *self.ring.get() };
        let rest = self.rests.load(Ordering::Relaxed);
        if rest != ring.rest {
            ring.restart(rest);
        }
        for i in 0..STREAM_RUNS {
            let r = ring.runs[i];
            if r.lends(rest) && r.first <= a && b < r.end {
                // Lent in this stretch: its buffer is kept through the
                // next, and the run with it.
                if r.rest < rest {
                    ring.runs[i].rest = rest;
                    ring.bufs[r.buf].rest = rest;
                }
                return Some(r.at.wrapping_add((a - r.first) as usize * CHUNK));
            }
        }
        // The run written last, where the ask goes on from its end or from
        // inside it, and nothing has been written after it in its buffer:
        // the walk reads in order, and the run grows.
        let r = ring.runs[ring.newest];
        let grows = r.lends(rest)
            && r.first <= a
            && a <= r.end
            && b >= r.end
            && ring.buf == r.buf
            && ring.bufs.get(r.buf).is_some_and(|s| {
                r.at.wrapping_add((r.end - r.first) as usize * CHUNK)
                    == s.at.wrapping_add(s.used).cast_const()
                    && s.used + (b + 1 - r.end) as usize * CHUNK <= s.cap
            });
        let new = (b + 1 - if grows { r.end } else { a }) * CHUNK as u64;
        self.streamed.fetch_add(new, Ordering::Relaxed);
        let from = if grows { r.end } else { a };
        let dst = match ring.take((b + 1 - from) as usize * CHUNK) {
            Ok(dst) => dst,
            Err(e) => {
                self.pager.poison(&format!("{}: {e}", self.label));
                return None;
            }
        };
        let mut put = dst;
        for c in from..=b {
            let n = self.chunk_len(c);
            // SAFETY: `n` bytes of a buffer the ring has just handed out,
            // which nothing lent in this stretch or the one before
            // overlaps.
            let into = unsafe { std::slice::from_raw_parts_mut(put, n) };
            // A chunk a run holds is copied from it: a record across two
            // chunks asks for both, and the run that holds the first is
            // seldom the one that can grow, an input's directory being
            // read beside its records.
            if let Some(r) = ring
                .runs
                .iter()
                .find(|r| r.lends(rest) && r.first <= c && c < r.end)
            {
                // SAFETY: `n` bytes of a run lent in this stretch or the
                // one before, which no buffer handed out since overlaps.
                into.copy_from_slice(unsafe {
                    std::slice::from_raw_parts(r.at.wrapping_add((c - r.first) as usize * CHUNK), n)
                });
                put = put.wrapping_add(CHUNK);
                continue;
            }
            if self
                .cached
                .as_ref()
                .is_some_and(|p| p.copy_present(c as usize, into))
            {
                put = put.wrapping_add(CHUNK);
                continue;
            }
            let got = self
                .back
                .stored(c as usize, n, &self.label)
                .and_then(|s| self.back.open_chunk(c as usize, s, into, &self.label));
            if let Err(e) = got {
                ring.runs = [Run::NONE; STREAM_RUNS];
                self.pager.poison(&e.to_string());
                return None;
            }
            Counts::bump(&self.pager.counts.streamed);
            put = put.wrapping_add(CHUNK);
        }
        if grows {
            let r = &mut ring.runs[ring.newest];
            r.end = b + 1;
            r.rest = rest;
            Some(r.at.wrapping_add((a - r.first) as usize * CHUNK))
        } else {
            ring.newest = (ring.newest + 1) % STREAM_RUNS;
            ring.runs[ring.newest] = Run {
                first: a,
                end: b + 1,
                at: dst.cast_const(),
                buf: ring.buf,
                rest,
            };
            Some(dst.cast_const())
        }
    }
}

#[cfg(feature = "cipher")]
impl Ring {
    /// The holder has rested: the stretch it was in is now the one before,
    /// lent from still, and what was written before it is free.
    #[cfg(feature = "cipher")]
    fn restart(&mut self, rest: u64) {
        self.rest = rest;
        if guard_on() {
            // What a stale borrow of a free buffer would read, made plain:
            // not plaintext.
            for s in &self.bufs {
                if s.rest + 1 < rest {
                    // SAFETY: a buffer of the ring's, `cap` bytes long,
                    // that nothing lent in the last two stretches lies in.
                    unsafe { std::ptr::write_bytes(s.at, 0xA5, s.cap) };
                }
            }
        }
    }

    /// `n` bytes of buffer nothing lent in this stretch or the one before
    /// lies in: the rest of the buffer being written, a free one, or a new
    /// one. The buffer it is in is marked as written in this stretch.
    /// The kernel's refusal of a new one leaves the ring as it was.
    #[cfg(feature = "cipher")]
    fn take(&mut self, n: usize) -> Result<*mut u8> {
        let rest = self.rest;
        if let Some(s) = self.bufs.get_mut(self.buf) {
            if s.rest + 1 >= rest && s.used + n <= s.cap {
                let at = s.at.wrapping_add(s.used);
                s.used += n;
                s.rest = rest;
                return Ok(at);
            }
        }
        if let Some((i, s)) = self
            .bufs
            .iter_mut()
            .enumerate()
            .find(|(_, s)| s.rest + 1 < rest && s.cap >= n)
        {
            s.used = n;
            s.rest = rest;
            self.buf = i;
            return Ok(s.at);
        }
        let cap = n.max(STREAM_BUF);
        let at = plain_map(cap)?;
        self.bufs.push(Buf {
            at,
            cap,
            used: n,
            rest,
        });
        self.buf = self.bufs.len() - 1;
        Ok(at)
    }
}

#[cfg(feature = "cipher")]
impl Drop for Ring {
    fn drop(&mut self) {
        for s in &self.bufs {
            // SAFETY: each a mapping of `cap` bytes made in `take`, and the
            // stream that lent from it is going.
            unsafe { plain_unmap(s.at, s.cap) };
        }
    }
}

#[cfg(feature = "cipher")]
impl Drop for Stream {
    fn drop(&mut self) {
        if self.mapped > 0 {
            // SAFETY: the address space made in `new`, read by nobody.
            unsafe { libc::munmap(self.base.cast(), self.mapped) };
        }
    }
}

#[cfg(feature = "cipher")]
impl Paging for Stream {
    fn base_address(&self, _: crate::bytes::BaseAddressToken) -> *const u8 {
        // Address space with no access: a stream lends by `place` alone.
        self.base.cast_const()
    }

    fn size(&self) -> u64 {
        self.len
    }

    /// Nothing is made present where the mapping is: a stream lends from
    /// its ring, by `place`.
    fn ensure(&self, _: u64, _: usize) -> bool {
        false
    }

    fn place(&self, off: u64, len: usize) -> Option<*const u8> {
        if len == 0 {
            return Some(self.base.cast_const());
        }
        let end = off.checked_add(len as u64).filter(|&e| e <= self.len)?;
        let (a, b) = (off / CHUNK as u64, (end - 1) / CHUNK as u64);
        let at = self.chunks(a, b)?;
        Some(at.wrapping_add((off - a * CHUNK as u64) as usize))
    }

    fn place_piece(&self, off: u64) -> Option<(*const u8, usize)> {
        if off >= self.len {
            return None;
        }
        let c = off / CHUNK as u64;
        let at = self.chunks(c, c)?;
        let n = (((c + 1) * CHUNK as u64).min(self.len) - off) as usize;
        Some((at.wrapping_add((off - c * CHUNK as u64) as usize), n))
    }

    fn piece_end(&self, off: u64) -> u64 {
        ((off / CHUNK as u64 + 1) * CHUNK as u64).min(self.len)
    }

    fn piece_from(&self, off: u64) -> usize {
        self.place_piece(off).map_or(0, |(_, n)| n)
    }

    fn advise(&self, random: bool) {
        let _ = self.back.map.advise(if random {
            memmap2::Advice::Random
        } else {
            memmap2::Advice::Normal
        });
    }

    /// Nothing of a stream stays: a read finds in memory only the
    /// envelope's pages the kernel holds, which a stream does not ask
    /// after.
    fn resident(&self, _: u64, _: usize) -> f64 {
        0.0
    }

    fn forget(&self, off: u64, len: usize) {
        let Some(at) = self.stored_span(off, len) else {
            return;
        };
        // SAFETY: an advice over whole pages of a read-only shared mapping
        // of a file this view holds: no byte changes.
        unsafe {
            libc::madvise(at.start as *mut libc::c_void, at.len(), libc::MADV_DONTNEED);
        }
    }

    fn willneed(&self, off: u64, len: usize) -> usize {
        let Some(pages) = self.stored_span(off, len) else {
            return 0;
        };
        let n = pages.len();
        // SAFETY: pages of the envelope's mapping.
        let _ = unsafe { will_need(pages) };
        n
    }

    fn populate(&self, _: u64, _: usize) -> bool {
        false
    }

    fn mapped(&self, _: u64, _: usize) -> Option<f64> {
        None
    }
}

#[cfg(feature = "cipher")]
impl Stream {
    /// The envelope's pages for the chunks of `len` bytes at `off`, whole
    /// and by address.
    fn stored_span(&self, off: u64, len: usize) -> Option<std::ops::Range<usize>> {
        if len == 0 || off >= self.len {
            return None;
        }
        let a = off / CHUNK as u64;
        let b = ((off + len as u64).min(self.len) - 1) / CHUNK as u64;
        let at = self
            .back
            .stored_at(a as usize, b as usize, self.chunk_len(b));
        Some(pages_of(at))
    }
}

#[cfg(feature = "cipher")]
impl Paged {
    /// The envelope and the pages of it that hold the chunks of `len`
    /// bytes at `off`, by address: the pages wholly inside those chunks'
    /// stored bytes (`inside`), which is what may be dropped, or every page
    /// a byte of them lies in, which is what a read of them touches.
    fn stored_pages(
        &self,
        off: u64,
        len: usize,
        inside: bool,
    ) -> Option<(&Back, std::ops::Range<usize>)> {
        let back = self.back.get()?;
        if len == 0 || off >= self.len {
            return None;
        }
        let a = (off / CHUNK as u64) as usize;
        let b = (((off + len as u64).min(self.len) - 1) / CHUNK as u64) as usize;
        let at = back.stored_at(a, b, self.chunk_len(b));
        let at = if inside {
            pages_inside(at)
        } else {
            pages_of(at)
        };
        (!at.is_empty()).then_some((back, at))
    }
}

/// `len` bytes of `mem` mapped shared and writable.
#[cfg(feature = "cipher")]
fn map_shared(mem: &File, len: usize) -> Result<*mut u8> {
    use std::os::fd::AsRawFd;
    // SAFETY: a new mapping of a descriptor this call borrows, at an
    // address the kernel chooses.
    let p = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            len,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED,
            mem.as_raw_fd(),
            0,
        )
    };
    if p == libc::MAP_FAILED {
        return Err(Error::last_os_error());
    }
    #[cfg(target_os = "linux")]
    // SAFETY: advice over the mapping just made. A huge page under a file
    // of which one chunk is present would be two megabytes held for four
    // kilobytes wanted, and the count of what the cache holds would be of
    // nothing. And the file is plaintext, which a core file is not to
    // hold: asked, and not checked, since a kernel without the advice
    // reads as no worse than one that was not asked.
    unsafe {
        libc::madvise(p, len, libc::MADV_NOHUGEPAGE);
        libc::madvise(p, len, libc::MADV_DONTDUMP);
    }
    Ok(p.cast())
}

/// Whether pages given back are made unreadable until they are filled
/// again: under debug assertions, with `SUPDB_PAGER_GUARD` set. A page
/// given back reads as zeroes, so a read through a borrow that outlived
/// its pages is a key that is not there or a record of nothing, found far
/// from where it was made; with this it is a fault at the read, and
/// `gdb -batch -ex run -ex bt` over the test names the reader. A chunk
/// shares a page with its neighbour, so a page is readable from the first
/// of its chunks filled, and a read of the other half of it is not seen.
/// It is how the chunk lent out of a unit marked twice was found
/// (`Paged::slow`): one seed in three hundred of the fuzz under a cache of
/// sixteen kilobytes, four seeds at a time, and a fault in the first run
/// with this set.
#[cfg(feature = "cipher")]
#[cfg(all(debug_assertions, feature = "testing"))]
fn guard_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("SUPDB_PAGER_GUARD").is_some())
}

#[cfg(feature = "cipher")]
#[cfg(not(all(debug_assertions, feature = "testing")))]
const fn guard_on() -> bool {
    false
}

/// Whether the pager's units are traced (`SUPDB_PAGER_TRACE`), read once,
/// under the tests' seams alone (`testing`): the library as it ships reads
/// no environment.
#[cfg(feature = "cipher")]
#[cfg(feature = "testing")]
fn pager_traced() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("SUPDB_PAGER_TRACE").is_some())
}

#[cfg(feature = "cipher")]
#[cfg(not(feature = "testing"))]
const fn pager_traced() -> bool {
    false
}

/// The pages at `at` and their store given back. Locked pages the kernel
/// refuses to take (`EINVAL`), as every page of a process under
/// `mlockall(MCL_FUTURE)` is: they are unlocked for it and locked again as
/// each comes back, or as they stand where the kernel keeps them all the
/// same, so that the caller's lock holds for what is there and the budget
/// holds too. Whether a lock is what it refuses for is asked first
/// (`MADV_COLD`, which only ages pages about to go and answers `EINVAL`
/// over locked ones, as a kernel older than it does over any): pages nobody
/// locked are not locked here. The refusal, where the kernel keeps them.
///
/// # Safety
/// `at..at + len` is whole pages of a shared, writable mapping of a memory
/// file, and nothing reads them until they are filled again.
#[cfg(feature = "cipher")]
unsafe fn give_back(at: *mut u8, len: usize) -> Result<()> {
    #[cfg(target_os = "linux")]
    // SAFETY: the caller's.
    unsafe {
        let remove = || {
            #[cfg(test)]
            match KEPT.get() {
                Some(0) => return Ok(()),
                Some(code) => return Err(Error::from_raw_os_error(code)),
                None => {}
            }
            match libc::madvise(at.cast(), len, libc::MADV_REMOVE) {
                0 => Ok(()),
                _ => Err(Error::last_os_error()),
            }
        };
        let locked = || {
            libc::madvise(at.cast(), len, libc::MADV_COLD) != 0
                && Error::last_os_error().raw_os_error() == Some(libc::EINVAL)
        };
        match remove() {
            Err(e) if e.raw_os_error() == Some(libc::EINVAL) && locked() => {
                libc::munlock(at.cast(), len);
                let went = remove();
                libc::mlock2(at.cast(), len, libc::MLOCK_ONFAULT as _);
                went
            }
            went => went,
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (at, len);
        Ok(())
    }
}

/// The pages at `at` asked of the kernel ahead of their reads, in the
/// pieces it reads whole (`bytes::WILLNEED_PIECE`): of a longer ask it
/// reads the start and answers as if it had taken the rest. True where it
/// took every piece. Its count of the pages says nothing of the ask yet
/// (`mincore`): a page being read counts as absent until it is there, so
/// what a look at once would ask for again is the whole of the ask.
///
/// # Safety
/// `at` is whole pages of a mapping of a file.
#[cfg(feature = "cipher")]
unsafe fn will_need(at: std::ops::Range<usize>) -> bool {
    let mut took = true;
    for from in at.clone().step_by(crate::bytes::WILLNEED_PIECE) {
        let n = (at.end - from).min(crate::bytes::WILLNEED_PIECE);
        // What a device of smaller requests reads of the ask.
        #[cfg(test)]
        let n = n.min(TAKES.get());
        // SAFETY: the caller's.
        took &= unsafe { libc::madvise(from as *mut libc::c_void, n, libc::MADV_WILLNEED) } == 0;
    }
    took
}

/// Whether the kernel takes back the memory of a memory file, asked of a
/// page of one: a cache whose pages it keeps is the store held in memory,
/// whatever its budget, and no store is opened over one.
#[cfg(feature = "cipher")]
fn gives_back() -> Result<()> {
    let len = page_size();
    let mem = memfile()?;
    mem.set_len(len as u64)?;
    let at = super::vault::mapped(map_shared(&mem, len))?;
    // SAFETY: the mapping just made, whole, written and given up here alone.
    let went = unsafe {
        at.write_volatile(1);
        // The page and not the answer alone: one that went reads as zeroes.
        // Under qemu-user none goes, whatever it answers.
        let went = give_back(at, len).and_then(|()| match at.read_volatile() {
            0 => Ok(()),
            _ if cfg!(supdb_emulated) => Ok(()),
            _ => Err(Error::new(
                ErrorKind::Unsupported,
                "the page is still there",
            )),
        });
        libc::munmap(at.cast(), len);
        went
    };
    went.map_err(|e| {
        super::vault::wanted(
            e,
            "the memory of a memory file given back (madvise with MADV_REMOVE) for its cache",
        )
    })
}

// ---------------------------------------------------------------- secrets --

/// Memory for what a store under a cipher must not let out of the process:
/// the keys it draws and unwraps, and the ciphers it makes of them, whose
/// key schedules hold the keys whole (the first two round keys of AES-256
/// are the key). It is mappings of its own, asked to be left out of a core
/// file (`MADV_DONTDUMP`) and locked so the kernel never writes them to
/// swap (`mlock`), and every piece of it is zeroed where it is given back.
///
/// The pieces are of a few sizes, each a power of two from thirty-two
/// bytes to a page, carved from slabs of `SLAB` bytes and kept on a list a
/// size once given back; a thing larger than a page has a mapping of its
/// own. A slab is never unmapped: what a store held at its busiest it may
/// hold again, and a slab's bytes are zeroes once nothing holds them.
///
/// A lock can be refused (`RLIMIT_MEMLOCK`, on a platform with none): the
/// slab is used unlocked and the refusal counted
/// (`CipherCounts::secret_unlocked`), since a store that cannot open is the
/// worse failure. Nothing here is on a read or a write: a piece is taken
/// where a key is drawn or unwrapped and where a file's cipher is made, once
/// a file.
pub(crate) mod secret {
    use std::alloc::Layout;
    use std::io::{Error, Result};
    use std::ptr::NonNull;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Mutex;

    /// The bytes a slab maps.
    const SLAB: usize = 64 << 10;
    /// The smallest piece, and the classes after it up to a page.
    const MIN_SHIFT: u32 = 5;
    const CLASSES: usize = 8;

    struct Arena {
        /// Each class's pieces given back, as addresses.
        free: [Vec<usize>; CLASSES],
        /// Where the slab being carved goes on, and where it ends.
        at: usize,
        end: usize,
    }

    static ARENA: Mutex<Arena> = Mutex::new(Arena {
        free: [const { Vec::new() }; CLASSES],
        at: 0,
        end: 0,
    });

    /// Mappings made for secrets whose lock was refused.
    static UNLOCKED: AtomicU64 = AtomicU64::new(0);
    /// Mappings made for secrets.
    static MAPPED: AtomicU64 = AtomicU64::new(0);

    /// The mappings made for secrets, and how many of them could not be
    /// locked.
    #[cfg(feature = "cipher")]
    pub(crate) fn counts() -> (u64, u64) {
        (
            MAPPED.load(Ordering::Relaxed),
            UNLOCKED.load(Ordering::Relaxed),
        )
    }

    /// The class of a piece that holds `layout`, or none for one past a
    /// page.
    fn class(layout: Layout) -> Option<usize> {
        let need = layout.size().max(layout.align()).max(1 << MIN_SHIFT);
        let shift = need.next_power_of_two().trailing_zeros();
        let c = (shift - MIN_SHIFT) as usize;
        (c < CLASSES).then_some(c)
    }

    /// `len` bytes mapped for secrets, page aligned and zeroed: left out of
    /// a core file and locked where the platform will.
    fn map(len: usize) -> Result<*mut u8> {
        // SAFETY: a new private anonymous mapping at an address the kernel
        // chooses.
        let p = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if p == libc::MAP_FAILED {
            return Err(Error::last_os_error());
        }
        #[cfg(target_os = "linux")]
        // SAFETY: advice over the mapping just made. Not checked: a kernel
        // without the advice dumps what it would have dumped.
        unsafe {
            libc::madvise(p, len, libc::MADV_DONTDUMP);
        }
        MAPPED.fetch_add(1, Ordering::Relaxed);
        // SAFETY: a lock over the mapping just made.
        if unsafe { libc::mlock(p, len) } != 0 {
            UNLOCKED.fetch_add(1, Ordering::Relaxed);
        }
        Ok(p.cast())
    }

    fn page() -> usize {
        crate::bytes::os_page_size().max(4096)
    }

    #[cfg(test)]
    thread_local! {
        /// A test's: this thread's next piece is refused, as a mapping for
        /// it is where the process has no more to make.
        pub(crate) static REFUSED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    /// A piece for `layout`, zeroed.
    fn alloc(layout: Layout) -> Result<NonNull<u8>> {
        #[cfg(test)]
        if REFUSED.take() {
            return Err(Error::from_raw_os_error(libc::ENOMEM));
        }
        let Some(c) = class(layout) else {
            let len = layout.size().div_ceil(page()) * page();
            return Ok(NonNull::new(map(len)?).expect("a mapping is not at null"));
        };
        let size = 1usize << (c as u32 + MIN_SHIFT);
        let mut a = super::lock(&ARENA);
        if let Some(p) = a.free[c].pop() {
            return Ok(NonNull::new(p as *mut u8).expect("a piece is not at null"));
        }
        // A slab is page aligned and a piece is a power of two at most a
        // page, so a piece carved at its own size's multiple is aligned to
        // its size, which is at least the layout's alignment.
        let at = a.at.div_ceil(size) * size;
        if at + size > a.end || a.end == 0 {
            let p = map(SLAB)? as usize;
            a.at = p + size;
            a.end = p + SLAB;
            return Ok(NonNull::new(p as *mut u8).expect("a mapping is not at null"));
        }
        a.at = at + size;
        Ok(NonNull::new(at as *mut u8).expect("a piece is not at null"))
    }

    /// The piece at `p`, taken for `layout`, zeroed and given back.
    ///
    /// # Safety
    ///
    /// `p` was taken by `alloc` for `layout`, and nothing reads it again.
    unsafe fn free(p: NonNull<u8>, layout: Layout) {
        let (len, c) = match class(layout) {
            Some(c) => (1usize << (c as u32 + MIN_SHIFT), Some(c)),
            None => (layout.size().div_ceil(page()) * page(), None),
        };
        // SAFETY: the caller's: the piece is `len` bytes this module took.
        // Volatile so that the zeroes are not taken for dead stores before
        // the piece is given back.
        unsafe { wipe(p.as_ptr(), len) };
        match c {
            Some(c) => super::lock(&ARENA).free[c].push(p.as_ptr() as usize),
            None => {
                // SAFETY: the piece is a mapping of its own, of `len` bytes.
                unsafe {
                    libc::munlock(p.as_ptr().cast(), len);
                    libc::munmap(p.as_ptr().cast(), len);
                }
            }
        }
    }

    /// `len` bytes at `p` zeroed where nothing can take the writes away.
    ///
    /// # Safety
    ///
    /// `p..p + len` is writable memory nothing else is reading.
    pub(crate) unsafe fn wipe(p: *mut u8, len: usize) {
        for i in 0..len {
            // SAFETY: the caller's.
            unsafe { std::ptr::write_volatile(p.add(i), 0) };
        }
    }

    /// The stack below the caller's frame zeroed, as deep as a cipher's
    /// making goes: where the frames of a call that just returned left a
    /// key, or a cipher built on the stack before it was moved into its
    /// piece.
    #[inline(never)]
    pub(crate) fn scrub_stack() {
        let mut below = [0xa5u8; 32 << 10];
        // SAFETY: a write to a local, at memset's rate; the frame is read
        // after it (`black_box`), so the zeroes are not taken for dead
        // stores.
        unsafe { std::ptr::write_bytes(below.as_mut_ptr(), 0, below.len()) };
        std::hint::black_box(&mut below);
    }

    /// A value held in secret memory, dropped where it lies and its bytes
    /// zeroed after. `T` may be unsized (a cipher behind its trait), made
    /// so from a sized value by `Secret::place`.
    pub(crate) struct Secret<T: ?Sized> {
        ptr: NonNull<T>,
        layout: Layout,
    }

    // SAFETY: a `Secret` owns its value as a `Box` does.
    unsafe impl<T: ?Sized + Send> Send for Secret<T> {}
    // SAFETY: as above; a shared `Secret` lends only `&T`.
    unsafe impl<T: ?Sized + Sync> Sync for Secret<T> {}

    impl<T> Secret<T> {
        /// `make`'s value made into a piece of secret memory, and the stack
        /// it was made on zeroed: the value is written where it stays, and
        /// a copy it passed through on the way is not left behind.
        pub(crate) fn place(make: impl FnOnce() -> T) -> Result<Secret<T>> {
            let layout = Layout::new::<T>();
            let p = alloc(layout)?.cast::<T>();
            fill(p, make);
            scrub_stack();
            Ok(Secret { ptr: p, layout })
        }
    }

    /// `make`'s value written at `p`, in a frame of its own below the
    /// caller's, which `scrub_stack` reaches once it has returned.
    #[inline(never)]
    fn fill<T>(p: NonNull<T>, make: impl FnOnce() -> T) {
        // SAFETY: `p` is a fresh piece for `T`'s layout.
        unsafe { p.as_ptr().write(make()) };
    }

    impl<T: ?Sized> Secret<T> {
        /// The secret as another view of itself, a sized value as the trait
        /// it implements: `Secret<A>` into `Secret<dyn Aead>`.
        pub(crate) fn map_ptr<U: ?Sized>(self, f: impl FnOnce(*mut T) -> *mut U) -> Secret<U> {
            let me = std::mem::ManuallyDrop::new(self);
            Secret {
                ptr: NonNull::new(f(me.ptr.as_ptr())).expect("a view of a piece is not at null"),
                layout: me.layout,
            }
        }
    }

    impl<T: ?Sized> std::ops::Deref for Secret<T> {
        type Target = T;
        fn deref(&self) -> &T {
            // SAFETY: the value is live until the drop.
            unsafe { self.ptr.as_ref() }
        }
    }

    impl<T: ?Sized> std::ops::DerefMut for Secret<T> {
        fn deref_mut(&mut self) -> &mut T {
            // SAFETY: as `deref`, and the `Secret` is held mutably.
            unsafe { self.ptr.as_mut() }
        }
    }

    impl<T: ?Sized> Drop for Secret<T> {
        fn drop(&mut self) {
            // SAFETY: the value is live, dropped once, and the piece is
            // given back after it, as it was taken.
            unsafe {
                std::ptr::drop_in_place(self.ptr.as_ptr());
                free(self.ptr.cast(), self.layout);
            }
        }
    }

    impl<T: ?Sized> std::fmt::Debug for Secret<T> {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("Secret(..)")
        }
    }
}

/// `len` bytes of memory of their own for plaintext a store holds for a
/// while beside its cache (a stream's ring): a private anonymous mapping,
/// left out of a core file, and given back by `plain_unmap`, whose pages
/// the kernel frees and zeroes before anyone has them again, so that
/// nothing of the plaintext is left behind in the process's heap. A mapping
/// the kernel refuses is an error (`plain_refused`).
#[cfg(feature = "cipher")]
fn plain_map(len: usize) -> Result<*mut u8> {
    #[cfg(test)]
    let len = refusing(len);
    // SAFETY: a new private anonymous mapping at an address the kernel
    // chooses.
    let p = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            len,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    if p == libc::MAP_FAILED {
        return Err(plain_refused(len));
    }
    #[cfg(target_os = "linux")]
    // SAFETY: advice over the mapping just made.
    unsafe {
        libc::madvise(p, len, libc::MADV_DONTDUMP);
    }
    Ok(p.cast())
}

/// The kernel's refusal of `len` bytes for plaintext, just met.
#[cfg(feature = "cipher")]
#[cold]
fn plain_refused(len: usize) -> Error {
    let e = Error::last_os_error();
    super::vault::context(
        e,
        &format!("mapping {len} bytes of memory for a store's plaintext"),
    )
}

#[cfg(all(test, feature = "cipher"))]
thread_local! {
    /// A test's: which of this thread's next mappings for plaintext the
    /// kernel refuses, counted from one, none at nought.
    pub(crate) static REFUSE_PLAIN: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// The length to ask the kernel for: the whole of a process's addresses,
/// which it has no room for, where a test has this mapping refused. A longer
/// one is an argument it refuses, and not memory.
#[cfg(all(test, feature = "cipher"))]
fn refusing(len: usize) -> usize {
    let n = REFUSE_PLAIN.get();
    REFUSE_PLAIN.set(n.saturating_sub(1));
    match n {
        1 => (1usize << if cfg!(target_arch = "x86_64") { 47 } else { 48 }) - page_size(),
        _ => len,
    }
}

/// A mapping `plain_map` made given back.
///
/// # Safety
///
/// `at` and `len` are of a mapping `plain_map` made, which nothing reads
/// again.
#[cfg(feature = "cipher")]
unsafe fn plain_unmap(at: *mut u8, len: usize) {
    // SAFETY: the caller's.
    unsafe { libc::munmap(at.cast(), len) };
}

/// Plaintext a store holds for a while and gives up whole: the log as an
/// open replays it. A buffer that grows as a `Vec` does, in a mapping of
/// its own (`plain_map`), left out of a core file; it grows by moving its
/// pages (`mremap`), which leaves no copy of what it held behind, where a
/// `Vec`'s growth leaves the old allocation's bytes in the heap; and its
/// pages are freed, and so zeroed, where it is dropped.
#[cfg(feature = "cipher")]
pub(crate) struct PlainBuf {
    at: *mut u8,
    cap: usize,
    len: usize,
}

// SAFETY: a `PlainBuf` owns its mapping as a `Vec` owns its allocation.
#[cfg(feature = "cipher")]
unsafe impl Send for PlainBuf {}
// SAFETY: as above; a shared `PlainBuf` lends only `&[u8]`.
#[cfg(feature = "cipher")]
unsafe impl Sync for PlainBuf {}

#[cfg(feature = "cipher")]
impl PlainBuf {
    /// A buffer holding `bytes`, with room for `cap` bytes at least.
    #[cfg(feature = "cipher")]
    pub(crate) fn with(bytes: &[u8], cap: usize) -> Result<PlainBuf> {
        let mut p = PlainBuf {
            at: std::ptr::null_mut(),
            cap: 0,
            len: 0,
        };
        p.reserve(cap.max(bytes.len()))?;
        p.extend_from_slice(bytes);
        Ok(p)
    }

    #[cfg(feature = "cipher")]
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    #[cfg(feature = "cipher")]
    pub(crate) fn truncate(&mut self, len: usize) {
        self.len = self.len.min(len);
    }

    /// Room for `more` bytes past the length, or the kernel's refusal of it
    /// and the buffer as it was.
    #[cfg(feature = "cipher")]
    pub(crate) fn reserve(&mut self, more: usize) -> Result<()> {
        let need = self.len.checked_add(more).expect("a length in range");
        if need <= self.cap {
            return Ok(());
        }
        let page = page_size();
        let cap = need.max(self.cap * 2).max(page).div_ceil(page) * page;
        if self.at.is_null() {
            self.at = plain_map(cap)?;
        } else {
            self.at = plain_remap(self.at, self.cap, cap, self.len)?;
        }
        self.cap = cap;
        Ok(())
    }

    /// `bytes` past the length, in the room `reserve` took for them.
    #[cfg(feature = "cipher")]
    pub(crate) fn extend_from_slice(&mut self, bytes: &[u8]) {
        assert!(bytes.len() <= self.cap - self.len, "no room was reserved");
        if bytes.is_empty() {
            return;
        }
        // SAFETY: room for `bytes` past the length, asserted above, in a
        // mapping `bytes` cannot be in while this is held mutably.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.at.add(self.len), bytes.len());
        }
        self.len += bytes.len();
    }
}

#[cfg(feature = "cipher")]
impl std::ops::Deref for PlainBuf {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        if self.at.is_null() {
            return &[];
        }
        // SAFETY: the first `len` bytes of the mapping are written.
        unsafe { std::slice::from_raw_parts(self.at, self.len) }
    }
}

#[cfg(feature = "cipher")]
impl std::ops::DerefMut for PlainBuf {
    fn deref_mut(&mut self) -> &mut [u8] {
        if self.at.is_null() {
            return &mut [];
        }
        // SAFETY: as `deref`, and the buffer is held mutably.
        unsafe { std::slice::from_raw_parts_mut(self.at, self.len) }
    }
}

#[cfg(feature = "cipher")]
impl Drop for PlainBuf {
    fn drop(&mut self) {
        if !self.at.is_null() {
            // SAFETY: the mapping `plain_map` or `plain_remap` made, of
            // `cap` bytes, which nothing reads again.
            unsafe { plain_unmap(self.at, self.cap) };
        }
    }
}

/// The mapping of `cap` bytes at `at` grown to `to`, its first `len` bytes
/// kept: its pages moved where the kernel can (`mremap`), and elsewhere
/// copied into a new mapping and the old one given back, as under the
/// thread sanitizer (`blocks::regrow`). Refused, the mapping is as it was.
#[cfg(feature = "cipher")]
fn plain_remap(at: *mut u8, cap: usize, to: usize, len: usize) -> Result<*mut u8> {
    #[cfg(test)]
    let to = refusing(to);
    #[cfg(all(target_os = "linux", not(supdb_tsan)))]
    {
        // SAFETY: a mapping of `cap` bytes this module made, moved whole.
        let p = unsafe { libc::mremap(at.cast(), cap, to, libc::MREMAP_MAYMOVE) };
        if p == libc::MAP_FAILED {
            return Err(plain_refused(to));
        }
        // The advice is the mapping's, and moves with it.
        let _ = len;
        Ok(p.cast())
    }
    #[cfg(not(all(target_os = "linux", not(supdb_tsan))))]
    {
        let p = plain_map(to)?;
        // SAFETY: `len` bytes written at `at`, into a fresh mapping of
        // `to` bytes; then the old mapping, read by nobody, given back.
        unsafe {
            std::ptr::copy_nonoverlapping(at, p, len);
            plain_unmap(at, cap);
        }
        Ok(p)
    }
}

/// A cipher made from a key, held where its key schedule is left out of a
/// core file and swap (`secret`).
pub(crate) type SecretAead = secret::Secret<DynAead>;

/// What `ask`, which calls the caller's cipher (`Aead`), answers, a panic of
/// that cipher the failure of what the store asked of it, for either call
/// has no other way to say one. An unwind through the store would leave
/// undone what each step does with a failure: a commit's take back of the
/// write it could not make (`Wal::put_back`), whose batch would stand at the
/// head of the next commit's; a handle's drop of the blocks it was settling,
/// whose writes it had taken off its list and would never file.
pub(crate) fn caught<T>(
    what: &str,
    ask: impl FnOnce() -> std::io::Result<T>,
) -> std::io::Result<T> {
    let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(ask));
    ran.unwrap_or_else(|p| {
        let why = p
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| p.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "a panic".to_string());
        Err(std::io::Error::other(format!(
            "the store's cipher panicked as it {what}: {why}"
        )))
    })
}

/// `make`'s cipher placed in secret memory, behind the trait.
pub(crate) fn secret_aead<A: Aead + Send + Sync + 'static>(
    make: impl FnOnce() -> A,
) -> Result<SecretAead> {
    let placed = caught("was made of its key", || secret::Secret::place(make))?;
    Ok(placed.map_ptr(|p| p as *mut DynAead))
}

/// Two store-buffering pairs meet in the
/// cache. Each side publishes and then reads what the other side
/// publishes, with a sequentially consistent fence between the two, so
/// that of the two sides one reads the other's publish:
/// - a fill's count (`held` in `add`, `unbacked` in `back`) and then its
///   telling (`tell`), against the evictor's clear of the flag and then its
///   look at the counts (`clear_told`, `run`). Missed both ways, the fill
///   reads the flag still set and tells nobody, while the evictor's look
///   reads the count without the fill: the cache stays over its budget
///   until the evictor's idle wait ends;
/// - an envelope set and then the advice word read (`back_then_around`),
///   against the advice word written and then the envelope read
///   (`around_then_back`). Missed both ways, the envelope keeps the advice
///   it was made with.
///
/// `FENCED` false is a pair without its fence, which the litmus tests run
/// to show what the fence is for. The cache's own code passes true.
#[cfg(feature = "cipher")]
#[inline(always)]
fn pair_fence<const FENCED: bool, W: PairWord>() {
    if FENCED {
        W::fence(Ordering::SeqCst);
    }
}

/// A word of the two pairs, as their functions take it: the cache's flag
/// (`Flag`), and under `cfg(loom)` the model checker's (`LoomFlag`,
/// `loom_models`), whose fence is its own.
#[cfg(feature = "cipher")]
trait PairWord {
    fn load(&self, order: Ordering) -> bool;
    fn store(&self, v: bool, order: Ordering);
    fn swap(&self, v: bool, order: Ordering) -> bool;
    fn fence(order: Ordering);
}

/// A flag one of the two pairs is about: the evictor's `told`, a file's
/// `around`.
#[cfg(feature = "cipher")]
struct Flag(AtomicBool);

#[cfg(feature = "cipher")]
impl PairWord for Flag {
    #[inline(always)]
    fn load(&self, order: Ordering) -> bool {
        self.0.load(order)
    }
    #[inline(always)]
    fn store(&self, v: bool, order: Ordering) {
        self.0.store(v, order)
    }
    #[inline(always)]
    fn swap(&self, v: bool, order: Ordering) -> bool {
        self.0.swap(v, order)
    }
    #[inline(always)]
    fn fence(order: Ordering) {
        std::sync::atomic::fence(order)
    }
}

/// A flag under the model checker.
#[cfg(all(test, loom, feature = "cipher"))]
struct LoomFlag(loom::sync::atomic::AtomicBool);

#[cfg(all(test, loom, feature = "cipher"))]
impl PairWord for LoomFlag {
    fn load(&self, order: Ordering) -> bool {
        self.0.load(order)
    }
    fn store(&self, v: bool, order: Ordering) {
        self.0.store(v, order)
    }
    fn swap(&self, v: bool, order: Ordering) -> bool {
        self.0.swap(v, order)
    }
    fn fence(order: Ordering) {
        loom::sync::atomic::fence(order)
    }
}

/// A fill's telling, after its count: true where the flag was clear, and
/// the caller wakes the evictor.
#[cfg(feature = "cipher")]
#[inline(always)]
fn tell<const FENCED: bool, W: PairWord>(told: &W) -> bool {
    pair_fence::<FENCED, W>();
    !told.swap(true, Ordering::AcqRel)
}

/// The evictor's clear of the flag, before its look at the counts.
#[cfg(feature = "cipher")]
#[inline(always)]
fn clear_told<const FENCED: bool, W: PairWord>(told: &W) {
    told.store(false, Ordering::Release);
    pair_fence::<FENCED, W>();
}

/// An envelope set (`set`, true where this call set it), then the advice
/// word read: whether this call set it, and whether the word asks for
/// reading around.
#[cfg(feature = "cipher")]
#[inline(always)]
fn back_then_around<const FENCED: bool, W: PairWord>(
    set: impl FnOnce() -> bool,
    around: &W,
) -> (bool, bool) {
    let set = set();
    pair_fence::<FENCED, W>();
    (set, around.load(Ordering::SeqCst))
}

/// The advice word written, then the envelope read (`get`): the envelope
/// to advise now, where the file has one.
#[cfg(feature = "cipher")]
#[inline(always)]
fn around_then_back<const FENCED: bool, W: PairWord, R>(
    around: &W,
    to: bool,
    get: impl FnOnce() -> R,
) -> R {
    around.store(to, Ordering::SeqCst);
    pair_fence::<FENCED, W>();
    get()
}

/// The ordering of a pair's accesses where its sides are each a write and
/// a read of the other's word with no fence between (`stand_at`,
/// `era_moved`, `held_past`; `lend_rescued`, `evicting`, `dying`):
/// sequentially consistent, or relaxed in the bare copy a litmus runs to
/// show what the ordering is for.
#[cfg(feature = "cipher")]
#[inline(always)]
const fn pair_order<const FENCED: bool>() -> Ordering {
    if FENCED {
        Ordering::SeqCst
    } else {
        Ordering::Relaxed
    }
}

/// A hold stood at the era as it stands (`Hold::pin`): `at` written and
/// the era read again, so an era the evictor moved between the two is not
/// the one left standing. Against the evictor's move of the era and its
/// read of the holds (`era_moved`, `held_past`), the store-buffering
/// shape: whichever of the two came second sees the first. The era stood
/// at.
#[cfg(feature = "cipher")]
#[inline(always)]
fn stand_at<const FENCED: bool>(era: &AtomicU64, at: &AtomicU64) -> u64 {
    loop {
        let e = era.load(pair_order::<FENCED>());
        at.store(e, pair_order::<FENCED>());
        if era.load(pair_order::<FENCED>()) == e {
            return e;
        }
    }
}

/// The evictor's move of the era past its marks (`Pager::give`): the era
/// moved to.
#[cfg(feature = "cipher")]
#[inline(always)]
fn era_moved<const FENCED: bool>(era: &AtomicU64) -> u64 {
    era.fetch_add(1, pair_order::<FENCED>()) + 1
}

/// Whether the hold `at` is at `era` or past it, or holds nothing, read
/// after the era moved (`Pager::holds_past`).
#[cfg(feature = "cipher")]
#[inline(always)]
fn held_past<const FENCED: bool>(at: &AtomicU64, era: u64) -> bool {
    let at = at.load(pair_order::<FENCED>());
    at == 0 || at >= era
}

/// A dying chunk lent again by the reader that took its unit back
/// (`Paged::slow`): the chunk said lent, then the unit read again, and
/// where the evictor has marked it since, the chunk put back to dying,
/// out of either state it may be lent in: a drop asked for between the two
/// leaves it `COLD` (`Paged::drop_units`). Against the evictor's mark (`evicting`, then `dying`), the
/// store-buffering shape: either the reader reads the unit marked, or the
/// mark reads the chunk lent and marks it dying again.
#[cfg(feature = "cipher")]
#[inline(always)]
fn lend_rescued<const FENCED: bool>(state: &AtomicU8, unit: &AtomicU8) {
    let o = pair_order::<FENCED>();
    if state.compare_exchange(DYING, HOT, o, o).is_ok() && unit.load(o) != LIVE {
        while let was @ (HOT | COLD) = state.load(o) {
            if state.compare_exchange(was, DYING, o, o).is_ok() {
                break;
            }
        }
    }
}

/// A chunk marked unread, by a drop asked for (`Paged::drop_units`).
#[cfg(feature = "cipher")]
#[inline(always)]
fn unread(state: &AtomicU8) {
    let _ = state.compare_exchange(HOT, COLD, Ordering::SeqCst, Ordering::SeqCst);
}

/// The evictor's mark of a unit (`Paged::mark`): true where it was `LIVE`
/// and is marked now.
#[cfg(feature = "cipher")]
#[inline(always)]
fn evicting<const FENCED: bool>(unit: &AtomicU8) -> bool {
    let o = pair_order::<FENCED>();
    unit.compare_exchange(LIVE, EVICTING, o, o).is_ok()
}

/// A chunk of a unit just marked (`evicting`) made dying: true where it is
/// present and dying now, false where it is empty. A fill that began
/// before the mark is waited out: it finishes, and its reader pinned
/// before the mark too.
#[cfg(feature = "cipher")]
#[inline(always)]
fn dying<const FENCED: bool>(s: &AtomicU8) -> bool {
    let o = pair_order::<FENCED>();
    loop {
        match s.load(o) {
            EMPTY => return false,
            DYING => return true,
            BUSY => std::thread::yield_now(),
            was => {
                if s.compare_exchange(was, DYING, o, o).is_ok() {
                    return true;
                }
            }
        }
    }
}

/// A chunk of a unit whose pages have gone (`Paged::free`) said to be
/// empty, where the mark left it present: what it was. One a reader has
/// claimed (`BUSY`) stays claimed. The reader puts it back itself where it
/// finds the unit going, and fills it where it finds the unit lent from
/// again; taken from it here, a second reader's claim stood beside its
/// own, and one of the two wrote ciphertext over what the other had lent.
#[cfg(feature = "cipher")]
#[inline(always)]
fn taken_back(s: &AtomicU8) -> u8 {
    let mut was = s.load(Ordering::SeqCst);
    while !matches!(was, EMPTY | BUSY) {
        match s.compare_exchange(was, EMPTY, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => break,
            Err(now) => was = now,
        }
    }
    was
}

#[cfg(all(test, feature = "cipher"))]
thread_local! {
    /// A test's: the next cache this thread makes asks for an evictor whose
    /// stack no system has the room for.
    pub(crate) static REFUSE_EVICTOR: Cell<bool> = const { Cell::new(false) };
    /// A test's: the kernel keeps the pages this thread gives back, with
    /// this answer (`give_back`), 0 for one that says they went.
    static KEPT: Cell<Option<i32>> = const { Cell::new(None) };
    /// A test's: the most of one ask ahead the kernel reads, as a device of
    /// small requests has it (`will_need`).
    static TAKES: Cell<usize> = const { Cell::new(usize::MAX) };
}

/// A test's: the thread that comes here while `seam` is asked for (1)
/// stands here (2) until the test lets it go (0).
#[cfg(all(test, feature = "cipher"))]
fn stand_there(seam: &AtomicU8) {
    if seam
        .compare_exchange(1, 2, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
    {
        while seam.load(Ordering::SeqCst) == 2 {
            std::thread::yield_now();
        }
    }
}

/// The cache's two store-buffering pairs (`pair_fence`) under the model
/// checker (`sh scripts/check.sh loom`): each side the cache's own function
/// over `loom`'s atomics (`PairWord`), explored across every
/// interleaving the bounds admit. Built only with `--cfg loom` and the cipher. Kept here
/// rather than in `db::loom_models`, which the wall keeps from naming the
/// cache (`tests/data/couplings.txt`).
#[cfg(all(test, loom, feature = "cipher"))]
mod loom_models {
    use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};

    fn model(f: impl Fn() + Sync + Send + 'static) {
        let mut b = loom::model::Builder::new();
        // A red input's smaller bound first, as in `db::loom_models`.
        let most = std::env::var("SUPDB_LOOM_PREEMPTIONS").ok();
        let most = most.map_or(2, |m| m.parse().expect("a count"));
        b.preemption_bound = Some(most.min(2));
        b.max_branches = 100_000;
        b.check(f);
    }

    /// The telling (`tell`, `clear_told`): a fill counts and then tells,
    /// while the evictor clears the flag and then looks at the count. With
    /// a fence between each side's two, one of the two reads the other's
    /// word: the fill tells the evictor, or the evictor's look counts the
    /// fill.
    #[test]
    fn a_fills_telling_or_the_evictors_look_reads_the_other() {
        model(|| {
            let w = loom::sync::Arc::new((
                super::LoomFlag(loom::sync::atomic::AtomicBool::new(true)),
                loom::sync::atomic::AtomicU64::new(0),
            ));
            let f = w.clone();
            let filler = loom::thread::spawn(move || {
                f.1.fetch_add(1, Relaxed);
                super::tell::<true, _>(&f.0)
            });
            super::clear_told::<true, _>(&w.0);
            let counted = w.1.load(Relaxed) == 1;
            let told = filler.join().unwrap();
            assert!(
                told || counted,
                "the telling and the look missed each other"
            );
        });
    }

    /// An envelope set against an advice given (`back_then_around`,
    /// `around_then_back`): the set reads the advice word after it, the
    /// advice reads the envelope after its word, and one of the two
    /// applies the advice. The envelope's cell stands in for `OnceLock`'s,
    /// which completes a set with a release and reads with an acquire.
    #[test]
    fn an_envelopes_set_or_an_advice_reads_the_other() {
        model(|| {
            let w = loom::sync::Arc::new((
                loom::sync::atomic::AtomicU64::new(0),
                super::LoomFlag(loom::sync::atomic::AtomicBool::new(false)),
            ));
            let s = w.clone();
            let setter = loom::thread::spawn(move || {
                super::back_then_around::<true, _>(
                    || {
                        s.0.store(1, Release);
                        true
                    },
                    &s.1,
                )
                .1
            });
            let backed =
                super::around_then_back::<true, _, _>(&w.1, true, || w.0.load(Acquire) == 1);
            let around = setter.join().unwrap();
            assert!(backed || around, "the set and the advice missed each other");
        });
    }
}

#[cfg(all(test, target_os = "linux", feature = "cipher"))]
mod tests {
    use super::*;
    use crate::bytes::wait_for;
    use crate::crypt::{EncryptOptions, NONCE};
    use std::io::Write;

    /// A cipher for the tests: a keystream and a tag that are functions of
    /// the key, the nonce, the associated data and the bytes, and nothing
    /// anybody should use.
    struct Toy(u64);

    fn mix(mut h: u64, bytes: &[u8]) -> u64 {
        for &b in bytes {
            h = (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3);
        }
        h
    }

    impl Toy {
        fn stream(&self, nonce: &[u8; NONCE], buf: &mut [u8]) {
            let mut s = mix(self.0 ^ 0x9e37_79b9_7f4a_7c15, nonce);
            for b in buf {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                *b ^= s as u8;
            }
        }
        fn tag(&self, nonce: &[u8; NONCE], aad: &[u8], ct: &[u8]) -> [u8; TAG] {
            let a = mix(mix(mix(self.0, nonce), aad), ct);
            let b = mix(a ^ 0xa5a5, ct);
            let mut t = [0u8; TAG];
            t[..8].copy_from_slice(&a.to_le_bytes());
            t[8..].copy_from_slice(&b.to_le_bytes());
            t
        }
    }

    impl Aead for Toy {
        fn encrypt(&self, nonce: &[u8; NONCE], aad: &[u8], buf: &mut [u8]) -> [u8; TAG] {
            self.stream(nonce, buf);
            self.tag(nonce, aad, buf)
        }
        fn decrypt(
            &self,
            nonce: &[u8; NONCE],
            aad: &[u8],
            buf: &mut [u8],
            tag: &[u8; TAG],
        ) -> bool {
            if &self.tag(nonce, aad, buf) != tag {
                return false;
            }
            self.stream(nonce, buf);
            true
        }
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        let d = crate::scratch::path(&format!("pager-{name}"));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn plain(n: usize, salt: u64) -> Vec<u8> {
        let mut s = 0x1234_5678_9abc_def0u64 ^ salt;
        (0..n)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                s as u8
            })
            .collect()
    }

    /// An envelope of `bytes` at `path` under key `key`.
    fn envelope(path: &std::path::Path, bytes: &[u8], key: u64) {
        let mut out = File::create(path).unwrap();
        crypt::encrypt(
            &crate::bytes::SliceBytes(bytes),
            &mut out,
            &Toy(key),
            &EncryptOptions::default(),
        )
        .unwrap();
        out.flush().unwrap();
    }

    fn sparse(pager: &Arc<Pager>, path: &std::path::Path, key: u64) -> Arc<Paged> {
        let back = Back::open(path, secret_aead(|| Toy(key)).unwrap(), &[]).unwrap();
        Paged::sparse(pager, back, "test").unwrap()
    }

    fn read(p: &Paged, off: u64, len: usize) -> Option<Vec<u8>> {
        p.ensure(off, len).then(|| {
            // SAFETY: made present by `ensure`, under the caller's hold.
            unsafe { std::slice::from_raw_parts(p.base.add(off as usize), len) }.to_vec()
        })
    }

    /// A stream of `path`'s envelope under `hold`, as a merge reads one.
    fn stream_of(hold: &Hold, path: &std::path::Path, key: u64) -> crate::bytes::MmapBytes {
        let back = Back::open(path, secret_aead(|| Toy(key)).unwrap(), &[]).unwrap();
        crate::bytes::MmapBytes::paged(hold.stream(back, None, "test").unwrap())
    }

    /// A stream lends the plaintext of any range of its file -- inside a
    /// chunk, across chunks, longer than its buffer, empty, a piece -- and
    /// refuses a range past the end, and the store's cache neither holds
    /// nor counts any of it.
    #[test]
    fn a_stream_lends_any_range_and_holds_nothing_in_the_cache() {
        use crate::bytes::Bytes;
        let dir = scratch("stream-ranges");
        let bytes = plain(3 * STREAM_BUF + 12_345, 5);
        let path = dir.join("e");
        envelope(&path, &bytes, 4);
        let pager = Pager::new(u64::MAX);
        let hold = pager.hold();
        let m = stream_of(&hold, &path, 4);
        let len = bytes.len() as u64;
        assert_eq!(m.len(), len);
        let mut s = 99u64;
        let mut next = |n: u64| {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            s % n
        };
        let mut ranges: Vec<(u64, usize)> = vec![
            (0, 0),
            (0, 1),
            (CHUNK as u64 - 3, 7),
            (len - 1, 1),
            (5 * CHUNK as u64, 2 * STREAM_BUF),
            (0, bytes.len()),
        ];
        for _ in 0..400 {
            let off = next(len);
            let n = next((len - off).min(3 * CHUNK as u64) + 1) as usize;
            ranges.push((off, n));
        }
        for (i, &(off, n)) in ranges.iter().enumerate() {
            if i % 37 == 0 {
                hold.rest();
            }
            let got = m.slice_at(off, n).expect("a range inside the file");
            assert_eq!(got, &bytes[off as usize..off as usize + n], "{off}+{n}");
        }
        assert!(m.slice_at(len - 1, 2).is_none(), "past the end");
        assert!(m.slice_at(len, 1).is_none(), "past the end");
        let p = m.piece_at(2 * CHUNK as u64 + 10).expect("a piece");
        assert_eq!(p, &bytes[2 * CHUNK + 10..3 * CHUNK]);
        assert_eq!(pager.held(), 0, "nothing in the cache");
        assert!(
            pager.counts().streamed > 0,
            "the chunks counted as streamed"
        );
        assert_eq!(pager.counts().fills, 0, "and not as the cache's fills");
        assert!(pager.check().is_ok());
    }

    /// A child the process forked is lent nothing of a file, by either way a
    /// reader asks, a chunk that was there at the fork included, and its
    /// parent is lent it as before.
    #[test]
    fn a_forked_child_is_lent_nothing() {
        use crate::bytes::Bytes;
        let dir = scratch("forked");
        let bytes = plain(4 * CHUNK, 6);
        envelope(&dir.join("e"), &bytes, 2);
        // As a store does before its cache is made.
        super::super::forked::forks().unwrap();
        let pager = Pager::new(u64::MAX);
        let m = crate::bytes::MmapBytes::paged(sparse(&pager, &dir.join("e"), 2));
        let _in = pager.hold();
        assert!(m.slice_at(0, 1).is_some() && m.piece_at(0).is_some());
        // SAFETY: the child asks of its copies and leaves by `_exit`.
        let child = unsafe { libc::fork() };
        if child == 0 {
            let lent = u8::from(m.slice_at(0, 1).is_some())
                | u8::from(m.slice_at(CHUNK as u64, 1).is_some())
                | u8::from(m.piece_at(0).is_some()) << 1
                | u8::from(pager.check().is_ok()) << 2;
            // SAFETY: as above.
            unsafe { libc::_exit(i32::from(lent)) };
        }
        assert!(child > 0, "no child");
        let mut status = 0;
        // SAFETY: a wait for the child just made.
        assert_eq!(unsafe { libc::waitpid(child, &mut status, 0) }, child);
        assert_eq!(status, 0, "lent, by the bits of its status");
        assert_eq!(m.slice_at(0, bytes.len()).unwrap(), &bytes[..]);
        assert!(pager.check().is_ok());
    }

    /// A hold is asked to rest by a pass that waits on it, and by what its
    /// streams have written since it last rested, whatever its holder has
    /// counted; and a rest answers both.
    #[test]
    fn a_hold_is_asked_to_rest_by_a_pass_and_by_what_its_streams_wrote() {
        use crate::bytes::Bytes;
        let dir = scratch("wanted");
        let bytes = plain(STREAM_REST as usize + 4 * CHUNK, 6);
        envelope(&dir.join("e"), &bytes, 2);
        let pager = Pager::new(u64::MAX);
        let hold = pager.hold();
        assert!(!hold.wanted());
        pager.pass_marks();
        assert!(hold.wanted(), "a pass waits on it");
        hold.rest();
        assert!(!hold.wanted());
        let m = stream_of(&hold, &dir.join("e"), 2);
        for c in 0..STREAM_REST / CHUNK as u64 {
            assert_eq!(hold.streamed.load(Ordering::Relaxed), c * CHUNK as u64);
            assert!(!hold.wanted(), "asked at chunk {c}");
            m.slice_at(c * CHUNK as u64, CHUNK).unwrap();
        }
        // Lent again from where it lies, which writes nothing.
        let last = STREAM_REST / CHUNK as u64 * CHUNK as u64;
        m.slice_at(last - CHUNK as u64, CHUNK).unwrap();
        assert!(!hold.wanted());
        m.slice_at(last, CHUNK).unwrap();
        assert!(hold.wanted(), "a stretch's bytes written");
        hold.rest();
        assert!(!hold.wanted());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The files gone leave the list a pass walks though no pass comes, and
    /// those that stand stay in it.
    #[test]
    fn the_files_gone_leave_a_list_no_pass_walks() {
        let dir = scratch("listed");
        envelope(&dir.join("e"), &plain(3 * CHUNK, 9), 27);
        let pager = Pager::new(1 << 40);
        let kept: Vec<_> = (0..40)
            .map(|_| sparse(&pager, &dir.join("e"), 27))
            .collect();
        for _ in 0..500 {
            drop(sparse(&pager, &dir.join("e"), 27));
        }
        let list = lock(&pager.files);
        assert!(list.len() <= 2 * (kept.len() + 1), "{} kept", list.len());
        assert_eq!(
            list.iter().filter(|w| w.strong_count() > 0).count(),
            kept.len()
        );
        drop(list);
        assert_eq!(pager.counts().passes, 0, "the premise");
    }

    /// Pages the kernel will not take back stay what they are: their chunks
    /// present and counted, read as before, and locked by nobody; the
    /// evictor does not ask again at once, and gives them back once the
    /// kernel takes them.
    #[cfg(not(supdb_emulated))]
    #[test]
    fn pages_the_kernel_keeps_stay_present_and_counted() {
        let dir = scratch("kept");
        let bytes = plain(2 * unit_chunks() * CHUNK, 4);
        envelope(&dir.join("e"), &bytes, 9);
        for code in [libc::EOPNOTSUPP, libc::EINVAL] {
            let pager = Pager::new(u64::MAX);
            pager.stop();
            let p = sparse(&pager, &dir.join("e"), 9);
            let whole = || {
                let _h = pager.hold();
                assert_eq!(read(&p, 0, bytes.len()).as_deref(), Some(&bytes[..]));
            };
            whole();
            pager.set_budget(0);
            std::thread::scope(|s| {
                s.spawn(|| {
                    KEPT.set(Some(code));
                    assert!(gives_back().is_err(), "the premise");
                    assert!(!pager.pass(), "a pass that gave nothing back");
                });
            });
            assert_eq!(pager.held(), bytes.len() as u64, "counted still");
            assert_eq!(p.held_bytes(), bytes.len() as u64);
            assert_eq!(resident(&p), p.mapped, "the premise: the pages are there");
            assert!(!has_flag(p.base, "lo"), "locked by the cache");
            let c = pager.counts();
            assert_eq!((c.evicted_units, c.stalls), (0, 1), "{c:?}");
            assert_eq!(c.kept, 2, "each unit counted: {c:?}");
            whole();
            assert_eq!(pager.counts().fills, c.fills, "nothing decrypted again");
            // Where the kernel takes them: marked unread, then given back.
            while pager.held() > 0 {
                assert!(pager.pass());
            }
            assert_eq!(resident(&p), 0);
            whole();
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The open's look is at the page and not at the kernel's answer: one
    /// that says the page went and keeps it is refused as one that says no.
    #[cfg(not(supdb_emulated))]
    #[test]
    fn a_kernel_that_says_it_took_a_page_and_kept_it_is_refused() {
        gives_back().unwrap();
        KEPT.set(Some(0));
        let e = gives_back().expect_err("the page is there still");
        KEPT.set(None);
        assert_eq!(e.kind(), ErrorKind::Unsupported, "{e}");
        assert!(e.to_string().contains("MADV_REMOVE"), "{e}");
    }

    /// A drop the kernel refuses is asked again at the evictor's next look,
    /// with the cache inside its budget and nobody dropping again, until the
    /// pages go; a unit read meanwhile stays, as after any drop.
    #[cfg(not(supdb_emulated))]
    #[test]
    fn a_drop_the_kernel_refuses_is_asked_again() {
        let dir = scratch("dropkept");
        let unit = unit_chunks() * CHUNK;
        let bytes = plain(2 * unit, 4);
        envelope(&dir.join("e"), &bytes, 9);
        let pager = Pager::new(u64::MAX);
        pager.stop();
        let p = sparse(&pager, &dir.join("e"), 9);
        {
            let _h = pager.hold();
            assert_eq!(read(&p, 0, bytes.len()).as_deref(), Some(&bytes[..]));
        }
        p.forget(0, bytes.len());
        std::thread::scope(|s| {
            s.spawn(|| {
                KEPT.set(Some(libc::EOPNOTSUPP));
                for n in 1..=2 {
                    assert!(!pager.pass(), "the evictor waits before it asks again");
                    assert_eq!(pager.counts().kept, 2 * n, "both units asked for");
                }
            });
        });
        assert_eq!(pager.held(), bytes.len() as u64, "the premise");
        {
            let _h = pager.hold();
            assert!(read(&p, unit as u64, 10).is_some());
        }
        assert!(pager.pass());
        let c = pager.counts();
        assert_eq!((c.evicted_units, c.dropped_units), (1, 1), "{c:?}");
        assert_eq!(pager.held(), unit as u64, "the unit read stays");
        assert!(!pager.pass(), "and nothing is asked for any more");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// So is one asked for after the kernel refused the unit to the budget,
    /// which left its chunks as the evictor's mark has them.
    #[cfg(not(supdb_emulated))]
    #[test]
    fn a_unit_the_kernel_kept_can_be_dropped() {
        let dir = scratch("keptdrop");
        let bytes = plain(2 * unit_chunks() * CHUNK, 4);
        envelope(&dir.join("e"), &bytes, 9);
        let pager = Pager::new(u64::MAX);
        pager.stop();
        let p = sparse(&pager, &dir.join("e"), 9);
        {
            let _h = pager.hold();
            assert_eq!(read(&p, 0, bytes.len()).as_deref(), Some(&bytes[..]));
        }
        pager.set_budget(0);
        KEPT.set(Some(libc::EOPNOTSUPP));
        assert!(!pager.pass(), "the premise");
        KEPT.set(None);
        pager.set_budget(u64::MAX);
        assert_eq!(pager.held(), bytes.len() as u64, "the premise");
        p.forget(0, bytes.len());
        pager.pass();
        assert_eq!(pager.counts().dropped_units, 2, "{:?}", pager.counts());
        assert_eq!(pager.held(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Where the kernel stops taking pages back under an open store, the
    /// cache holds what it is made to and nobody waits for it: neither a
    /// read nor a merge, and the evictor asks again at its rest's pace
    /// however often it is told. Once the kernel takes them again the
    /// cache is brought to its budget.
    #[cfg(not(supdb_emulated))]
    #[test]
    fn nobody_waits_for_pages_the_kernel_keeps() {
        let dir = scratch("keptwait");
        let bytes = plain(10 * unit_chunks() * CHUNK, 4);
        envelope(&dir.join("e"), &bytes, 9);
        let pager = Pager::new(0);
        pager.keeps.store(libc::EOPNOTSUPP, Ordering::Relaxed);
        let p = sparse(&pager, &dir.join("e"), 9);
        {
            let _h = pager.hold();
            assert_eq!(read(&p, 0, bytes.len()).as_deref(), Some(&bytes[..]));
        }
        let len = bytes.len() as u64;
        crate::bytes::wait_for("every unit refused", || {
            pager.unwilling.load(Ordering::Relaxed) == len
        });
        assert_eq!(pager.held(), len, "held all the same");
        assert_eq!(pager.mem_files(), [0; 3], "and nobody's to take");
        assert!(len > pager.swamp.load(Ordering::Relaxed), "the premise");
        assert!(!pager.crowded() && !pager.swamped() && !pager.holders_wait());
        let before = pager.counts();
        pager.breathe_swamped();
        assert_eq!(pager.counts().breaths, before.breaths, "a read waited");
        let began = std::time::Instant::now();
        while began.elapsed() < Duration::from_millis(200) {
            pager.nudge();
            std::thread::yield_now();
        }
        let passes = pager.counts().passes - before.passes;
        let rests = began.elapsed().as_millis() as u64 / 20 + 2;
        assert!(passes <= rests, "{passes} passes in {rests} rests");
        pager.keeps.store(0, Ordering::Relaxed);
        crate::bytes::wait_for("the cache at its budget", || pager.held() == 0);
        assert_eq!(pager.unwilling.load(Ordering::Relaxed), 0);
        // A file that goes takes its count with it.
        {
            let _h = pager.hold();
            pager.keeps.store(libc::EOPNOTSUPP, Ordering::Relaxed);
            assert_eq!(read(&p, 0, bytes.len()).as_deref(), Some(&bytes[..]));
        }
        crate::bytes::wait_for("a unit refused", || {
            pager.unwilling.load(Ordering::Relaxed) > 0
        });
        pager.stop();
        drop(p);
        assert_eq!(pager.unwilling.load(Ordering::Relaxed), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The bytes of a view's mapping that are in memory.
    #[cfg(not(supdb_emulated))]
    fn resident(p: &Paged) -> usize {
        crate::db::blocks::resident_of(p.base, p.mapped)
    }

    /// Whether the kernel has `vm_flag` on the mapping that holds `at`.
    #[cfg(not(supdb_emulated))]
    fn has_flag(at: *const u8, vm_flag: &str) -> bool {
        let smaps = std::fs::read_to_string("/proc/self/smaps").unwrap();
        let mut inside = false;
        for l in smaps.lines() {
            if let Some((a, b)) = l
                .split_once(' ')
                .and_then(|(r, _)| r.split_once('-'))
                .and_then(|(a, b)| {
                    Some((
                        usize::from_str_radix(a, 16).ok()?,
                        usize::from_str_radix(b, 16).ok()?,
                    ))
                })
            {
                inside = (a..b).contains(&(at as usize));
            } else if let Some(flags) = l.strip_prefix("VmFlags:") {
                if inside {
                    return flags.split_whitespace().any(|f| f == vm_flag);
                }
            }
        }
        panic!("no mapping holds {at:?}");
    }

    const LOCKED: &str = "SUPDB_TEST_LOCKED";

    /// The body of the test below, in a process of its own, since what it
    /// asks for is every mapping's the process makes after it: a view of a
    /// file takes no memory for being made, a unit given back is memory
    /// given back, and the caller's lock stands on what is there.
    #[cfg(not(supdb_emulated))]
    #[test]
    fn the_child_reads_through_a_cache_of_locked_pages() {
        if std::env::var_os(LOCKED).is_none() {
            return;
        }
        let dir = scratch("locked");
        let bytes = plain(3 * unit_chunks() * CHUNK, 9);
        envelope(&dir.join("e"), &bytes, 27);
        let pager = Pager::new(1 << 40);
        // SAFETY: a setting of the process's own.
        let rc = unsafe { libc::mlockall(libc::MCL_FUTURE) };
        assert_eq!(rc, 0, "{}", Error::last_os_error());
        let p = sparse(&pager, &dir.join("e"), 27);
        assert!(has_flag(p.base, "lo"), "the premise: its pages are locked");
        assert_eq!(resident(&p), 0, "made with its pages");
        let h = pager.hold();
        for c in 0..p.state.len() {
            assert!(p.ensure((c * CHUNK) as u64, 1));
        }
        assert_eq!(resident(&p), p.mapped);
        h.rest();
        assert!(p.mark(1) > 0);
        assert!(p.free(1) > 0);
        let unit = unit_chunks() * CHUNK;
        assert_eq!(resident(&p), p.mapped - unit, "the unit's stayed");
        assert!(has_flag(p.base.wrapping_add(unit), "lo"));
        // One the kernel refuses once it is unlocked is locked again.
        assert!(p.mark(0) > 0);
        KEPT.set(Some(libc::EINVAL));
        assert_eq!(p.free(0), 0, "the premise");
        KEPT.set(None);
        assert_eq!(resident(&p), p.mapped - unit, "the premise");
        assert!(has_flag(p.base, "lo"), "what the kernel kept is unlocked");
        assert_eq!(
            read(&p, unit as u64, 100).as_deref(),
            Some(&bytes[unit..unit + 100])
        );
        drop(h);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Under `mlockall(MCL_FUTURE)` the cache gives back memory as it does
    /// without it.
    #[cfg(not(supdb_emulated))]
    #[test]
    fn a_process_that_locks_its_memory_gets_the_caches_back() {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "db::pager::tests::the_child_reads_through_a_cache_of_locked_pages",
                "--exact",
                "--nocapture",
            ])
            .env(LOCKED, "1")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stdout).into_owned()
            + &String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{said}");
        assert!(said.contains("1 passed"), "the child ran no test: {said}");
    }

    /// What a stream lends stands until its holder rests or idles, however
    /// much is asked for meanwhile, and a walk in order decrypts each chunk
    /// once. After a rest the walk asks again for where it stood, which is
    /// lent from the stretch before without decrypting it again and kept
    /// another stretch for being found; what nothing asks for through two
    /// rests is written over, from the first buffer, and a chunk of it is
    /// decrypted again. An idle is a rest.
    #[test]
    fn a_stream_keeps_its_lends_until_a_rest_and_the_stretch_before_until_the_next() {
        use crate::bytes::Bytes;
        let dir = scratch("stream-rests");
        let bytes = plain(4 * STREAM_BUF, 6);
        let path = dir.join("e");
        envelope(&path, &bytes, 2);
        let pager = Pager::new(u64::MAX);
        let hold = pager.hold();
        let m = stream_of(&hold, &path, 2);
        let chunks = bytes.len().div_ceil(CHUNK) as u64;
        // A walk in order, in asks that cross chunks, every lend kept.
        let mut kept: Vec<(usize, &[u8])> = Vec::new();
        let mut off = 0usize;
        while off < bytes.len() {
            let n = 300.min(bytes.len() - off);
            kept.push((off, m.slice_at(off as u64, n).unwrap()));
            off += n;
        }
        for &(off, got) in &kept {
            assert_eq!(got, &bytes[off..off + got.len()], "a lend at {off} kept");
        }
        // Each chunk once, but where a run reaches the end of a buffer: the
        // ask across it starts the run again in the next, with the chunk
        // the last one ended on.
        let walked = pager.counts().streamed;
        let buffers = (chunks as usize * CHUNK).div_ceil(STREAM_BUF) as u64;
        assert!(
            (chunks..chunks + buffers).contains(&walked),
            "{walked} chunks decrypted for {chunks} in {buffers} buffers"
        );
        let first = kept[0].1.as_ptr();
        let (last, tail) = *kept.last().unwrap();
        let tail = tail.as_ptr();
        drop(kept);
        let count = || pager.counts().streamed;
        // A rest: where the walk stood is lent again as it lies, and found
        // so it is kept through the next rest too.
        hold.rest();
        let again = m.slice_at(last as u64, bytes.len() - last).unwrap();
        assert_eq!(again, &bytes[last..]);
        assert_eq!(again.as_ptr(), tail, "the stretch before lent from");
        assert_eq!(count(), walked, "and nothing decrypted again");
        hold.rest();
        let again = m.slice_at(last as u64, bytes.len() - last).unwrap();
        assert_eq!(again.as_ptr(), tail, "a run found is kept another stretch");
        assert_eq!(count(), walked);
        // Two rests with nothing asked: the first buffer is free, and is
        // written again.
        hold.rest();
        hold.rest();
        let fresh = m.slice_at(0, 300).unwrap();
        assert_eq!(fresh, &bytes[..300]);
        assert_eq!(fresh.as_ptr(), first, "the first buffer written again");
        assert_eq!(count(), walked + 1);
        // An idle is a rest: the stretch before is lent from, and then not.
        hold.idle(|| ());
        assert_eq!(m.slice_at(0, 300).unwrap(), &bytes[..300]);
        assert_eq!(count(), walked + 1, "lent from the stretch before an idle");
        hold.idle(|| ());
        hold.idle(|| ());
        assert_eq!(m.slice_at(0, 300).unwrap(), &bytes[..300]);
        assert_eq!(count(), walked + 2, "decrypted again two idles on");
        // And between two rests nothing is decrypted twice.
        let _ = m.slice_at(100, 200).unwrap();
        assert_eq!(count(), walked + 2);
    }

    /// A stream's ring writes no buffer written in this stretch or the one
    /// before, which is what a walk may still be lent after a rest, and
    /// writes again one written two rests ago.
    #[test]
    fn a_rings_buffer_is_written_again_two_rests_after_it_was_written() {
        let mut ring = Ring {
            rest: 0,
            bufs: Vec::new(),
            buf: 0,
            runs: [Run::NONE; STREAM_RUNS],
            newest: 0,
        };
        let a = ring.take(STREAM_BUF).unwrap();
        let b = ring.take(STREAM_BUF).unwrap();
        assert_ne!(a, b);
        ring.restart(1);
        let c = ring.take(STREAM_BUF).unwrap();
        assert!(
            c != a && c != b,
            "a buffer of the stretch before written over"
        );
        ring.restart(2);
        let d = ring.take(STREAM_BUF).unwrap();
        assert!(d == a || d == b, "a buffer two rests old not written again");
        let e = ring.take(STREAM_BUF).unwrap();
        assert!(e == a || e == b, "the other one either");
        assert_ne!(d, e);
        assert_eq!(ring.bufs.len(), 3);
    }

    /// An input of a merge is read in two places at once, its directory
    /// and its records, so the run a record across two chunks starts in is
    /// seldom the one written last: the chunk it already holds is copied
    /// from it, and no chunk the walk touches is decrypted twice.
    #[test]
    fn a_stream_read_in_two_places_decrypts_each_chunk_once() {
        use crate::bytes::Bytes;
        let dir = scratch("stream-two");
        let bytes = plain(40 * CHUNK, 8);
        let path = dir.join("e");
        envelope(&path, &bytes, 5);
        let pager = Pager::new(u64::MAX);
        let hold = pager.hold();
        let m = stream_of(&hold, &path, 5);
        let dir_at = 36 * CHUNK;
        let mut touched = std::collections::BTreeSet::new();
        let mut rec = 0usize;
        let mut i = 0usize;
        while rec + 300 < 30 * CHUNK {
            let d = dir_at + 8 * i;
            assert_eq!(m.slice_at(d as u64, 8).unwrap(), &bytes[d..d + 8]);
            assert_eq!(m.slice_at(rec as u64, 300).unwrap(), &bytes[rec..rec + 300]);
            for at in [d, d + 7, rec, rec + 299] {
                touched.insert(at / CHUNK);
            }
            rec += 300;
            i += 1;
        }
        assert_eq!(
            pager.counts().streamed,
            touched.len() as u64,
            "each chunk touched decrypted once"
        );
    }

    /// A stream over a file the cache holds part of takes those chunks from
    /// the cache's view, as they lie and without touching their recency,
    /// and decrypts the rest.
    #[test]
    fn a_stream_takes_what_the_cache_holds_from_it() {
        use crate::bytes::Bytes;
        let dir = scratch("stream-cached");
        let bytes = plain(30 * CHUNK, 9);
        let path = dir.join("e");
        envelope(&path, &bytes, 6);
        let pager = Pager::new(u64::MAX);
        let hold = pager.hold();
        let view = sparse(&pager, &path, 6);
        for c in [3usize, 4, 10, 29] {
            read(&view, (c * CHUNK) as u64, 10).unwrap();
        }
        let fills = pager.counts().fills;
        let back = Back::open(&path, secret_aead(|| Toy(6)).unwrap(), &[]).unwrap();
        let m = crate::bytes::MmapBytes::paged(hold.stream(back, Some(view.clone()), "t").unwrap());
        let mut off = 0usize;
        while off < bytes.len() {
            let n = 500.min(bytes.len() - off);
            assert_eq!(m.slice_at(off as u64, n).unwrap(), &bytes[off..off + n]);
            off += n;
        }
        assert_eq!(pager.counts().streamed, 30 - 4, "the cache's four copied");
        assert_eq!(pager.counts().fills, fills, "and nothing filled into it");
    }

    /// A chunk a stream reads that fails its check is the store's failure,
    /// as a fill's is: the read answers nothing and every read of the
    /// store after answers the failure (`Pager::check`).
    #[test]
    fn a_chunk_that_fails_its_check_through_a_stream_poisons_the_store() {
        use crate::bytes::Bytes;
        let dir = scratch("stream-damage");
        let bytes = plain(10 * CHUNK, 7);
        let path = dir.join("e");
        envelope(&path, &bytes, 3);
        let mut env = std::fs::read(&path).unwrap();
        let hdr = Header::parse(&env[..Header::LEN]).unwrap();
        let at = hdr.stored_off(4) as usize + 9;
        env[at] ^= 1;
        std::fs::write(&path, &env).unwrap();
        let pager = Pager::new(u64::MAX);
        let hold = pager.hold();
        let m = stream_of(&hold, &path, 3);
        assert_eq!(m.slice_at(0, 10).unwrap(), &bytes[..10], "a chunk whole");
        assert!(pager.check().is_ok());
        assert!(
            m.slice_at(4 * CHUNK as u64 + 1, 5).is_none(),
            "the chunk changed"
        );
        assert!(pager.check().is_err(), "the store refuses from then on");
    }

    /// A stream refused the memory of a buffer has read nothing, and the
    /// failure is kept as one of a read is.
    #[test]
    fn a_stream_refused_its_buffer_is_a_read_that_failed() {
        use crate::bytes::Bytes;
        let dir = scratch("stream-no-memory");
        let bytes = plain(STREAM_BUF + 2 * CHUNK, 7);
        let path = dir.join("e");
        envelope(&path, &bytes, 3);
        for grown in [false, true] {
            let pager = Pager::new(u64::MAX);
            let hold = pager.hold();
            let m = stream_of(&hold, &path, 3);
            if grown {
                assert_eq!(m.slice_at(0, 10).unwrap(), &bytes[..10]);
            }
            REFUSE_PLAIN.set(1);
            // More than a buffer holds, so that the second case maps one too.
            let read = m.slice_at(CHUNK as u64, bytes.len() - CHUNK);
            assert_eq!(REFUSE_PLAIN.replace(0), 0, "the premise: a buffer mapped");
            assert!(read.is_none(), "{grown}: lent what was not read");
            let kept = pager.check().expect_err("kept").to_string();
            assert!(kept.contains("memory for a store's plaintext"), "{kept}");
        }
    }

    /// A view says what of a range is in memory, here or in the kernel's
    /// cache of the envelope, gives the kernel's up, and asks it back: the
    /// three things the engine asks of a mapped file's pages, asked of the
    /// file a paged mapping stands in front of. Not under qemu-user
    /// (`supdb_emulated`), which answers the ask with success and passes
    /// nothing to the kernel, so the file dropped never comes back there;
    /// the native ARM leg runs it.
    #[cfg(not(supdb_emulated))]
    #[test]
    fn a_view_says_what_is_in_memory_and_drops_and_asks_for_what_stands_behind_it() {
        let dir = scratch("resident");
        let bytes = plain(4 * 1024 * 1024, 3);
        let path = dir.join("e");
        envelope(&path, &bytes, 9);
        // Clean pages are what a drop takes.
        File::open(&path).unwrap().sync_all().unwrap();
        let pager = Pager::new(u64::MAX);
        // The kernel's side of a drop: what a drop gives back of the
        // plaintext held here is the next test's.
        pager.drops_keep(true);
        let p = sparse(&pager, &path, 9);
        let len = bytes.len();
        assert_eq!(p.resident(0, 0), 0.0);
        let just_written = p.resident(0, len);
        assert!(just_written > 0.99, "a file just written: {just_written}");
        p.forget(0, len);
        let dropped = p.resident(0, len);
        assert!(dropped < 0.05, "a forget left {dropped} of the file");
        // A chunk here is in memory whatever the kernel holds of it.
        {
            let _h = pager.hold();
            read(&p, 1_000_000, 10).unwrap();
        }
        p.forget(0, len);
        assert_eq!(p.resident(1_000_000, 10), 1.0, "a chunk present");
        assert_eq!(p.resident(2_000_000, 10), 0.0, "a chunk nobody holds");
        assert_eq!(p.willneed(1_000_000, 10), 0, "nothing asked for it");
        // A part dropped leaves the rest.
        let asked = p.willneed(0, len);
        assert!(asked >= len, "the whole file asked for: {asked}");
        crate::bytes::wait_for("the file back in the kernel's cache", || {
            p.resident(0, len) >= 0.99
        });
        p.forget(2_000_000, 1_000_000);
        assert!(p.resident(2_100_000, 800_000) < 0.05, "the range dropped");
        assert!(p.resident(0, 1_900_000) > 0.99, "and nothing before it");
        assert!(p.resident(3_100_000, 900_000) > 0.99, "or after it");
        // And as the engine asks, through the mapping a reader holds: the
        // advice a mapped file takes for its own pages reaches the file
        // behind a paged one.
        use crate::bytes::Bytes;
        let m = crate::bytes::MmapBytes::paged(p.clone());
        assert_eq!(m.resident_at(2_500_000), Some(false));
        assert_eq!(m.resident_at(100_000), Some(true));
        assert_eq!(m.resident_at(len as u64), None, "past the end");
        assert!(m.advise_willneed(2_000_000, 1_000_000) >= 1_000_000);
        // The ask is advice and its read is on the kernel's time: the page
        // in the middle of what was asked is back before the last of it, so
        // the whole file's share is waited for as that page is. Read once
        // behind the page alone, the share was short in one run of six.
        crate::bytes::wait_for("the range back in the kernel's cache", || {
            m.resident_at(2_500_000) == Some(true)
                && m.resident_share(0, len).map(|s| s > 0.99) == Some(true)
        });
        m.advise_dontneed_range(2_000_000, 1_000_000);
        assert_eq!(m.resident_at(2_500_000), Some(false));
        m.advise_dontneed();
        assert_eq!(m.resident_at(100_000), Some(false), "the whole file");
        assert_eq!(m.resident_at(1_000_000), Some(true), "but the chunk here");
    }

    /// An envelope whose mapping begins inside a system page, as one that
    /// lies in a store's data file does where a page is larger than what the
    /// file lays a segment on, answers and takes every ask as one that
    /// begins with a page: its pages are found by address, which is what
    /// the kernel refuses an ask over. Not under qemu-user, as the test
    /// above.
    #[cfg(all(target_os = "linux", not(supdb_emulated)))]
    #[test]
    fn an_envelope_that_begins_inside_a_page_is_asked_about_by_its_pages() {
        let dir = scratch("inside-a-page");
        let bytes = plain(4 * 1024 * 1024, 3);
        let path = dir.join("e");
        envelope(&path, &bytes, 9);
        // The envelope past the file's third mebibyte and 512 bytes in,
        // written a page at a time so that a drop of a range takes the range.
        const AT: usize = (3 << 20) + 512;
        let alone = std::fs::read(&path).unwrap();
        let whole = [&[0u8; AT][..], &alone].concat();
        let mut f = File::create(&path).unwrap();
        whole.chunks(4096).for_each(|c| f.write_all(c).unwrap());
        f.sync_all().unwrap();
        let back = || {
            let mut o = memmap2::MmapOptions::new();
            // SAFETY: the test's own file, written once above.
            let map = unsafe { o.offset(AT as u64).map(&File::open(&path).unwrap()) }.unwrap();
            assert_ne!(map.as_ptr() as usize % page_size(), 0, "the premise");
            let aead = secret_aead(|| Toy(9)).unwrap();
            Back::over(map, &path, AT as u64, None, aead, &[]).unwrap()
        };
        let pager = Pager::new(u64::MAX);
        let p = Paged::sparse(&pager, back(), "test").unwrap();
        let len = bytes.len();
        assert_eq!(p.resident(0, len), 1.0, "a file just written");
        assert!(p.populate(1_000_000, 1_000_000), "the kernel took it");
        assert_eq!(p.mapped(1_000_000, 1_000_000), Some(1.0));
        p.forget(1_000_000, 1_000_000);
        assert!(p.resident(1_100_000, 800_000) < 0.05, "the range dropped");
        assert_eq!(p.mapped(1_100_000, 800_000), Some(0.0), "and unmapped");
        assert_eq!(p.resident(2_100_000, 1_000_000), 1.0, "and none after it");
        assert!(p.willneed(1_000_000, 1_000_000) >= 1_000_000);
        crate::bytes::wait_for("the range back in the kernel's cache", || {
            p.resident(1_000_000, 1_000_000) == 1.0
        });
        // A read of several chunks asks for them all, on a device that
        // reads 256 KiB of an ask as on any.
        p.forget(1_000_000, 1_000_000);
        assert!(p.resident(1_100_000, 800_000) < 0.05, "the premise");
        TAKES.set(256 << 10);
        p.ask_together(1_000_000 / CHUNK, 1_999_999 / CHUNK);
        assert_eq!(pager.counts().together, 1, "the kernel took the ask");
        crate::bytes::wait_for("what the read asked for", || {
            p.resident(1_000_000, 1_000_000) == 1.0
        });
        TAKES.set(usize::MAX);
        // And as a merge reads it: what a stream maps and asks for.
        assert!(p.populate(1_000_000, 1_000_000));
        let hold = pager.hold();
        let s = hold.stream(back(), None, "test").unwrap();
        assert!(s.back.map.len() > len, "the premise");
        let at = s.stored_span(1_100_000, 800_000).unwrap();
        // SAFETY: pages of the stream's own mapping.
        assert!(unsafe { populate_read(at.start as *const u8, at.len()) });
        let mapped = || {
            let pages = crate::bytes::pagemap_present(at.start, at.end).unwrap();
            pages.iter().filter(|&&p| p).count()
        };
        assert!(mapped() > 100, "the premise");
        s.forget(1_100_000, 800_000);
        assert_eq!(mapped(), 0, "a stream's pages given up");
        p.forget(1_000_000, 1_000_000);
        assert!(p.resident(1_100_000, 800_000) < 0.05, "the premise");
        assert!(s.willneed(1_000_000, 1_000_000) >= 1_000_000);
        crate::bytes::wait_for("what a stream asked for", || {
            p.resident(1_000_000, 1_000_000) == 1.0
        });
    }

    /// A drop of a range gives back the units wholly inside it, whatever
    /// the budget, as a plain store's drop gives back its pages: a unit a
    /// range covers in part stays, as does one read after the drop, and
    /// the shape that leaves the plaintext (`StoreCipher::
    /// drops_keep_plaintext`) gives nothing back. The evictor is stopped,
    /// so that each give-back is the test's own call.
    #[test]
    fn a_drop_gives_back_the_units_it_covers_and_not_one_read_after_it() {
        let dir = scratch("dropunits");
        let bytes = plain(4 * 1024 * 1024, 4);
        let path = dir.join("e");
        envelope(&path, &bytes, 9);
        let pager = Pager::new(u64::MAX);
        pager.stop();
        let p = sparse(&pager, &path, 9);
        let len = bytes.len();
        {
            let _h = pager.hold();
            assert_eq!(read(&p, 0, len).as_deref(), Some(&bytes[..]));
        }
        let ub = p.unit_chunks * CHUNK;
        assert_eq!(p.unit.len(), len.div_ceil(ub), "five units, the last short");
        let present = |u: usize| {
            let lo = u * p.unit_chunks;
            let hi = (lo + p.unit_chunks).min(p.state.len());
            p.state[lo..hi]
                .iter()
                .filter(|s| matches!(s.load(Ordering::SeqCst), COLD | HOT))
                .count()
        };
        let whole = |u: usize| ((u + 1) * p.unit_chunks).min(p.state.len()) - u * p.unit_chunks;
        // Units 1 and 2 lie wholly inside; 0 and 3 in part.
        let (off, n) = (ub as u64 - 10, 2 * ub + 20);
        p.forget(off, n);
        assert_eq!(pager.dropped.load(Ordering::SeqCst), 2, "two units asked");
        // A read after the drop keeps its unit.
        {
            let _h = pager.hold();
            let at = 2 * ub + 100;
            assert_eq!(
                read(&p, at as u64, 10).as_deref(),
                Some(&bytes[at..at + 10])
            );
        }
        pager.pass();
        let c = pager.counts();
        assert_eq!(c.dropped_units, 1, "{c:?}");
        assert_eq!(c.dropped_bytes, ub as u64, "{c:?}");
        assert_eq!(present(1), 0, "the unit dropped is given back");
        for u in [0, 2, 3, 4] {
            assert_eq!(present(u), whole(u), "unit {u} stays");
        }
        assert_eq!(pager.held(), (len - ub) as u64, "what is held is counted");
        // Read back, the plaintext is the file's.
        {
            let _h = pager.hold();
            assert_eq!(read(&p, 0, len).as_deref(), Some(&bytes[..]));
        }
        // The whole file: every unit.
        p.forget(0, len);
        assert_eq!(pager.dropped.load(Ordering::SeqCst), 5, "every unit asked");
        pager.pass();
        assert_eq!(pager.held(), 0, "the file given back whole");
        assert_eq!(pager.counts().dropped_units, 6);
        // The shape before: the drop leaves the plaintext here.
        {
            let _h = pager.hold();
            assert_eq!(read(&p, 0, len).as_deref(), Some(&bytes[..]));
        }
        pager.drops_keep(true);
        p.forget(0, len);
        assert_eq!(pager.dropped.load(Ordering::SeqCst), 0, "nothing asked");
        pager.pass();
        assert_eq!(pager.held(), len as u64, "nothing given back");
    }

    /// A unit a drop asked for and a reader took back is given back later
    /// for the budget, and counted so: the drop gave nothing back.
    #[test]
    fn a_unit_taken_back_from_a_drop_is_the_budgets_when_it_goes() {
        let dir = scratch("dropthenbudget");
        let bytes = plain(unit_chunks() * CHUNK, 4);
        envelope(&dir.join("e"), &bytes, 9);
        let pager = Pager::new(u64::MAX);
        pager.stop();
        let p = sparse(&pager, &dir.join("e"), 9);
        let h = pager.hold();
        assert!(p.ensure(0, bytes.len()));
        p.forget(0, bytes.len());
        let (marked, _) = pager.mark_dropped();
        assert_eq!(marked.len(), 1, "the drop's unit marked");
        assert!(p.ensure(0, bytes.len()), "and taken back");
        drop(h);
        pager.give(&marked);
        assert_eq!(pager.counts().evicted_units, 0, "the premise");
        pager.set_budget(0);
        while pager.held() > 0 {
            assert!(pager.pass());
        }
        let c = pager.counts();
        assert_eq!((c.evicted_units, c.dropped_units), (1, 0), "{c:?}");
        assert_eq!((c.dropped_bytes, p.given_bytes()), (0, bytes.len() as u64));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// So is one the budget takes in the drop's own pass, after a reader
    /// took it back from the drop.
    #[test]
    fn a_unit_taken_back_from_a_drop_is_the_budgets_in_the_same_pass() {
        let dir = scratch("dropandbudget");
        let bytes = plain(unit_chunks() * CHUNK, 4);
        envelope(&dir.join("e"), &bytes, 9);
        let pager = Pager::new(u64::MAX);
        pager.stop();
        let p = sparse(&pager, &dir.join("e"), 9);
        let h = pager.hold();
        assert!(p.ensure(0, bytes.len()));
        p.forget(0, bytes.len());
        let (mut marked, _) = pager.mark_dropped();
        assert_eq!(marked.len(), 1, "the drop's unit marked");
        assert!(p.ensure(0, bytes.len()), "and taken back");
        drop(h);
        marked.extend(pager.mark(1));
        assert_eq!(marked.len(), 2, "and marked for the budget");
        pager.give(&marked);
        let c = pager.counts();
        assert_eq!((c.evicted_units, c.dropped_units), (1, 0), "{c:?}");
        assert_eq!((c.dropped_bytes, p.given_bytes()), (0, bytes.len() as u64));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A paged mapping and a mapped file over the same plaintext say alike
    /// what of a range is in memory, once both are: the one question the
    /// engine asks a source about a span of its pages, asked of either
    /// kind (`Bytes::resident_share`). A paged mapping answered "none" to
    /// the page count a warm of a form file asked, every page of it
    /// present. Not under qemu-user
    /// (`supdb_emulated`), whose ask passes nothing to the kernel.
    #[cfg(not(supdb_emulated))]
    #[test]
    fn a_paged_mapping_and_a_mapped_file_say_alike_what_is_resident() {
        let dir = scratch("alike");
        let bytes = plain(1 << 20, 5);
        let (sealed, flat) = (dir.join("e"), dir.join("f"));
        envelope(&sealed, &bytes, 9);
        std::fs::write(&flat, &bytes).unwrap();
        let pager = Pager::new(u64::MAX);
        let p = sparse(&pager, &sealed, 9);
        let len = bytes.len();
        let _ = p.willneed(0, len);
        crate::bytes::wait_for("the envelope in the kernel's cache", || {
            p.resident(0, len) >= 1.0
        });
        use crate::bytes::Bytes;
        let paged = crate::bytes::MmapBytes::paged(p.clone());
        let mapped = crate::bytes::MmapBytes::open_store(&flat).unwrap();
        let page = crate::bytes::os_page_size();
        for (off, n) in [(0, len), (page, 2 * page), (len / 2 + 7, 100), (len - 1, 1)] {
            assert_eq!(
                paged.resident_share(off as u64, n),
                mapped.resident_share(off as u64, n),
                "{n} bytes at {off}"
            );
            assert_eq!(paged.resident_share(off as u64, n), Some(1.0));
        }
        assert_eq!(
            paged.resident_share(len as u64, 5),
            Some(0.0),
            "past the end"
        );
        assert_eq!(
            mapped.resident_share(len as u64, 5),
            Some(0.0),
            "past the end"
        );
        use std::os::unix::io::AsRawFd;
        // Each out of the cache whole and its first quarter asked back: a
        // range is answered by its own place, whole in or whole out, by
        // either kind. (Whole: the cache holds a file in folios the size of
        // the writes that made it, and a drop of part of one leaves it.)
        for f in [&sealed, &flat] {
            std::fs::File::open(f).unwrap().sync_all().unwrap();
        }
        p.forget(0, len);
        mapped.advise_dontneed();
        let f = std::fs::File::open(&flat).unwrap();
        // SAFETY: a hint on an open descriptor.
        let rc = unsafe { libc::posix_fadvise(f.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
        assert_eq!(rc, 0, "fadvise");
        assert_eq!(paged.resident_share(0, len), Some(0.0), "paged: out");
        assert_eq!(mapped.resident_share(0, len), Some(0.0), "mapped: out");
        let _ = p.willneed(0, len / 4);
        mapped.advise_willneed(0, len / 4);
        crate::bytes::wait_for("the quarter in the kernel's cache", || {
            paged.resident_share(0, len / 4) >= Some(1.0)
                && mapped.resident_share(0, len / 4) >= Some(1.0)
        });
        for (off, n, want) in [
            (0, page, 1.0),
            (page, 2 * page, 1.0),
            (len / 4 * 3, 2 * page, 0.0),
            (len / 4 * 3 + 5000, 1, 0.0),
        ] {
            assert_eq!(
                paged.resident_share(off as u64, n),
                Some(want),
                "paged: {n} at {off}"
            );
            assert_eq!(
                mapped.resident_share(off as u64, n),
                Some(want),
                "mapped: {n} at {off}"
            );
        }
    }

    /// What a populate maps is the ciphertext a fill would fault on
    /// (`Paging::populate`, `Paging::mapped`): an envelope in the kernel's
    /// cache and out of this process's page tables reads as resident and
    /// as not mapped; a populate of a range maps the envelope's pages for
    /// its chunks and decrypts nothing, and maps nothing far from it; a
    /// chunk present here reads as mapped whatever the tables hold of its
    /// ciphertext, and a populate of it asks the kernel for nothing. And
    /// as the engine asks, through the mapping a reader holds. Not under
    /// qemu-user (`supdb_emulated`), whose ask passes nothing to the
    /// kernel.
    #[cfg(all(target_os = "linux", not(supdb_emulated)))]
    #[test]
    fn a_populate_maps_the_ciphertext_of_what_is_not_present_and_decrypts_nothing() {
        let dir = scratch("populate");
        let bytes = plain(8 * 1024 * 1024, 3);
        let path = dir.join("e");
        envelope(&path, &bytes, 9);
        File::open(&path).unwrap().sync_all().unwrap();
        let pager = Pager::new(u64::MAX);
        // The kernel's side of a drop, as the test before.
        pager.drops_keep(true);
        let p = sparse(&pager, &path, 9);
        let len = bytes.len();
        // Out of the tables and the cache, then back into the cache alone.
        p.forget(0, len);
        let _ = p.willneed(0, len);
        crate::bytes::wait_for("the envelope in the kernel's cache", || {
            p.resident(0, len) >= 0.99
        });
        assert_eq!(p.mapped(0, len), Some(0.0), "resident and not mapped");
        assert_eq!(p.mapped(0, 0), None, "an empty range");
        assert_eq!(p.mapped(len as u64, 5), None, "past the end");
        let fills = pager.counts().fills;
        assert!(p.populate(2_000_000, 1_000_000), "the kernel took it");
        assert_eq!(p.mapped(2_000_000, 1_000_000), Some(1.0), "the range");
        assert_eq!(p.mapped(6_000_000, 2_000_000), Some(0.0), "and nothing far");
        assert_eq!(p.mapped(0, 500_000), Some(0.0), "on either side");
        assert_eq!(pager.counts().fills, fills, "nothing decrypted");
        assert!(!p.populate(0, 0), "an empty range");
        assert!(!p.populate(len as u64, 5), "past the end");
        // A chunk here is reached with no fault whatever the tables hold
        // of its ciphertext, and nothing is asked for it.
        {
            let _h = pager.hold();
            read(&p, 7_000_000, 10).unwrap();
        }
        p.forget(0, len);
        assert_eq!(p.mapped(7_000_000, 10), Some(1.0), "a chunk present");
        assert_eq!(p.mapped(6_500_000, 10), Some(0.0), "a chunk nobody holds");
        assert!(!p.populate(7_000_000, 10), "nothing mapped for it");
        assert_eq!(p.resident(6_500_000, 10), 0.0, "and nothing read back");
        // As the engine asks, through the mapping a reader holds.
        use crate::bytes::Bytes;
        let m = crate::bytes::MmapBytes::paged(p.clone());
        let _ = m.advise_willneed(0, len);
        crate::bytes::wait_for("the envelope back in the kernel's cache", || {
            m.resident_share(0, len).map(|s| s > 0.99) == Some(true)
        });
        assert_eq!(m.mapped_share(3_000_000, 1_000_000), Some(0.0));
        assert!(m.populate_read(3_000_000, 1_000_000));
        assert_eq!(m.mapped_share(3_000_000, 1_000_000), Some(1.0));
        assert_eq!(m.mapped_share(len as u64, 5), None, "past the end");
        assert_eq!(pager.counts().fills, fills + 1, "one chunk read, no other");
    }

    #[test]
    fn a_unit_is_whole_pages() {
        let bytes = unit_chunks() * CHUNK;
        assert_eq!(bytes % page_size(), 0);
        assert_eq!(CHUNK, 4080);
    }

    /// The pages the chunks `at` of `bytes` lie in, whole, bytes.
    fn pages_under(bytes: &[u8], at: &[usize]) -> u64 {
        let mut pages = std::collections::BTreeSet::new();
        for c in at {
            let end = ((c + 1) * CHUNK).min(bytes.len());
            pages.extend((c * CHUNK..end).map(|b| b / page_size()));
        }
        (pages.len() * page_size()) as u64
    }

    /// The cache counts the pages its chunks lie in: one two chunks share
    /// once, whichever comes first, in each unit by itself, and counted
    /// again once the unit has gone and come back; a file taken whole by all
    /// of its pages, the last a part of one.
    #[test]
    fn a_page_two_chunks_share_is_counted_once() {
        let dir = scratch("shared-pages");
        let n = unit_chunks();
        let bytes = plain(2 * n * CHUNK + 5_000, 3);
        envelope(&dir.join("e"), &bytes, 7);
        let pager = Pager::new(u64::MAX);
        let p = sparse(&pager, &dir.join("e"), 7);
        let h = pager.hold();
        let mut had = Vec::new();
        for c in [70, 69, 71, 0, n - 1, n, n + 65, 2 * n + 1, 2 * n] {
            assert!(p.ensure((c * CHUNK) as u64, 1));
            had.push(c);
            assert_eq!(pager.held(), pages_under(&bytes, &had), "after chunk {c}");
        }
        drop(h);
        let of = |u: usize| -> Vec<usize> {
            let here = had.iter().copied().filter(|c| c / n == u);
            here.collect()
        };
        for u in 0..3 {
            let held = pages_under(&bytes, &of(u));
            assert_eq!(p.mark(u), held, "what the mark holds of unit {u}");
            let before = pager.held();
            assert_eq!(p.free(u), held, "what unit {u} gave back");
            assert_eq!(pager.held(), before - held);
        }
        assert_eq!(pager.held(), 0);
        let h = pager.hold();
        assert!(p.ensure((70 * CHUNK) as u64, 1));
        assert_eq!(pager.held(), pages_under(&bytes, &[70]), "come back");
        drop((h, p));
        assert_eq!(pager.held(), 0);

        let mem = memfile().unwrap();
        std::io::Write::write_all(&mut &mem, &bytes).unwrap();
        mem.set_len(bytes.len().next_multiple_of(page_size()) as u64)
            .unwrap();
        let p = Paged::adopt(&pager, &mem, bytes.len() as u64, "a file").unwrap();
        let whole = bytes.len().next_multiple_of(page_size()) as u64;
        assert_eq!((pager.held(), pager.unbacked()), (whole, whole));
        assert_eq!(p.held_bytes(), whole);
        assert_eq!(p.unit_held(2), 2 * page_size() as u64, "the last unit");
        drop(p);
        assert_eq!((pager.held(), pager.unbacked()), (0, 0));
        pager.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Every range reads as the plaintext does, a chunk is decrypted once,
    /// and nothing is present that was not asked for.
    #[test]
    fn a_range_asked_for_is_the_plaintext_and_nothing_else_is_decrypted() {
        let dir = scratch("ranges");
        let bytes = plain(3 * 1024 * 1024 + 123, 1);
        envelope(&dir.join("e"), &bytes, 7);
        let pager = Pager::new(u64::MAX);
        let p = sparse(&pager, &dir.join("e"), 7);
        let _h = pager.hold();
        assert_eq!(p.present_chunks(), 0, "an open decrypts nothing");
        for (off, len) in [
            (0u64, 1usize),
            (4079, 2),
            (4080, 4080),
            (1_000_000, 9000),
            (bytes.len() as u64 - 5, 5),
            (123_456, 0),
        ] {
            let got = read(&p, off, len).unwrap();
            assert_eq!(got, &bytes[off as usize..off as usize + len], "{off}+{len}");
        }
        // The first two chunks, three at the megabyte, and the last.
        assert_eq!(p.present_chunks(), 6);
        assert_eq!(pager.counts().fills, 6);
        assert_eq!(read(&p, 4079, 2).unwrap(), &bytes[4079..4081]);
        assert_eq!(
            pager.counts().fills,
            6,
            "a chunk present is not decrypted again"
        );
        let last = bytes.len() / CHUNK;
        assert_eq!(
            pager.held(),
            pages_under(&bytes, &[0, 1, 245, 246, 247, last])
        );
        drop(p);
        assert_eq!(pager.held(), 0, "a file gone gives back what it held");
        pager.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A cache over its budget gives units back and reads them again as
    /// the same bytes; what it holds comes back under the budget.
    #[test]
    fn a_cache_over_its_budget_gives_back_and_reads_again() {
        let dir = scratch("evict");
        let bytes = plain(24 * 1024 * 1024, 2);
        envelope(&dir.join("e"), &bytes, 9);
        let unit = (unit_chunks() * CHUNK) as u64;
        let pager = Pager::new(4 * unit);
        let p = sparse(&pager, &dir.join("e"), 9);
        let step = 64 * 1024;
        for round in 0..3 {
            let mut off = 0usize;
            while off < bytes.len() {
                let _h = pager.hold();
                let len = step.min(bytes.len() - off);
                let got = read(&p, off as u64, len).unwrap();
                assert_eq!(got, &bytes[off..off + len], "round {round} at {off}");
                off += len;
            }
        }
        let c = pager.counts();
        assert!(c.evicted_units > 0, "nothing was given back: {c:?}");
        // Settled: nobody holds, and the evictor has had its turn.
        crate::bytes::wait_for_with(
            || pager.held() <= pager.budget(),
            || format!("the cache under its budget: {:?}", pager.counts()),
        );
        assert!(
            c.peak < pager.budget() + 16 * unit,
            "the cache ran far past its budget: {c:?}"
        );
        // What the budget took is the file's to say, for the trace, and a
        // file that goes hands its count to the cache by the first field
        // of its name. Read with the evictor stopped: a pass goes on past
        // the budget to its margin and holds every file for its length
        // (`Pager::mark`), so beside one the file's count was a unit short
        // of what its drop handed over, fourteen runs of a hundred and
        // fifty with six at once, and the drop itself was the evictor's to
        // finish, the count not there when it was read, once in a gate.
        pager.stop();
        let c = pager.counts();
        assert_eq!(p.given_bytes(), c.evicted_bytes - c.dropped_bytes, "{c:?}");
        assert!(p.given_bytes() > 0);
        assert!(pager.given_gone().is_empty());
        let given = p.given_bytes();
        drop(p);
        assert_eq!(pager.given_gone(), vec![("test".to_string(), given)]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The calling thread put in the scheduling class `policy`: the
    /// test's, as a form builder once took the idle one. Its one
    /// caller is a test of a check made under debug assertions.
    #[cfg(debug_assertions)]
    fn set_policy(policy: libc::c_int) {
        // SAFETY: a parameter block owned here, for the calling thread.
        let r = unsafe {
            let param: libc::sched_param = std::mem::zeroed();
            libc::sched_setscheduler(0, policy, &param)
        };
        assert_eq!(r, 0, "sched_setscheduler: {}", Error::last_os_error());
        // SAFETY: as above, a read of the calling thread's policy.
        assert_eq!(unsafe { libc::sched_getscheduler(0) }, policy);
    }

    /// A thread of the idle scheduling class stands no hold: one that takes
    /// a hold in the class, and one that enters the class under its hold
    /// and rests, are each stopped there, and a thread of the normal class
    /// holds and rests as before. Under debug assertions, which the tests
    /// run with: the check a form builder of that class met at its first
    /// read under a cipher (`idle_class_holds_nothing`).
    #[cfg(debug_assertions)]
    #[test]
    fn a_thread_of_the_idle_class_holds_nothing_of_the_cache() {
        let pager = Pager::new(1 << 20);
        let said = |r: std::thread::Result<()>| -> String {
            let e = r.expect_err("a thread of the idle class stood a hold");
            e.downcast_ref::<String>()
                .cloned()
                .or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string()))
                .unwrap_or_default()
        };
        let p = pager.clone();
        let taken = std::thread::spawn(move || {
            set_policy(libc::SCHED_IDLE);
            let _h = p.hold();
        })
        .join();
        let taken = said(taken);
        assert!(
            taken.contains("idle scheduling class holds the cache"),
            "{taken}"
        );
        let p = pager.clone();
        let rested = std::thread::spawn(move || {
            let h = p.hold();
            set_policy(libc::SCHED_IDLE);
            h.rest();
        })
        .join();
        let rested = said(rested);
        assert!(
            rested.contains("idle scheduling class holds the cache"),
            "{rested}"
        );
        assert!(lock(&pager.holds).is_empty(), "a hold left standing");
        let p = pager.clone();
        std::thread::spawn(move || {
            set_policy(libc::SCHED_OTHER);
            let h = p.hold();
            h.rest();
        })
        .join()
        .unwrap();
        pager.stop();
    }

    /// A thread holding its lane keeps what it was lent: the evictor marks
    /// and waits, and gives nothing back until the hold is gone or rested.
    #[test]
    fn nothing_is_given_back_under_a_hold() {
        let dir = scratch("hold");
        let bytes = plain(8 * 1024 * 1024, 3);
        envelope(&dir.join("e"), &bytes, 11);
        let unit = (unit_chunks() * CHUNK) as u64;
        let pager = Pager::new(unit);
        let p = sparse(&pager, &dir.join("e"), 11);
        let h = pager.hold();
        let era = pager.era.load(Ordering::SeqCst);
        // Far past the budget, under one hold. The evictor has marked what
        // it means to give back once it moves the era past the hold's, and
        // from there waits for the hold (`Pager::give`).
        let got = read(&p, 0, bytes.len()).unwrap();
        assert_eq!(got, bytes);
        crate::bytes::wait_past("the evictor's mark past the hold", era, || {
            pager.era.load(Ordering::SeqCst)
        });
        assert_eq!(
            pager.counts().evicted_units,
            0,
            "a unit went while its reader held"
        );
        // SAFETY: lent above and held since.
        let lent = unsafe { std::slice::from_raw_parts(p.base, bytes.len()) };
        assert_eq!(lent, &bytes[..], "the bytes lent are still the bytes");
        drop(h);
        crate::bytes::wait_for_with(
            || pager.held() <= pager.budget(),
            || format!("the cache under its budget: {:?}", pager.counts()),
        );
        drop(p);
        pager.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A hold idles for a wait and stands again after it (`Hold::idle`):
    /// through the wait the cache gives back what the holder read before,
    /// the holder is told it idled, once, and from the wait's end the
    /// evictor waits for it as it did. A hold left at nothing after its
    /// wait read on for a walk's next rest with nothing waited for on its
    /// account, which no test of a merge caught: a unit just read is
    /// passed over once by the evictor's hand.
    #[test]
    fn a_hold_idles_for_a_wait_and_stands_again_after_it() {
        let dir = scratch("idle");
        let bytes = plain(8 * 1024 * 1024, 5);
        envelope(&dir.join("e"), &bytes, 14);
        let unit = (unit_chunks() * CHUNK) as u64;
        let pager = Pager::new(unit);
        let p = sparse(&pager, &dir.join("e"), 14);
        let h = pager.hold();
        let era = pager.era.load(Ordering::SeqCst);
        // Far past the budget, under the hold: nothing goes, the evictor's
        // mark past the hold's era once made.
        assert_eq!(read(&p, 0, bytes.len()).unwrap(), bytes);
        crate::bytes::wait_past("the evictor's mark past the hold", era, || {
            pager.era.load(Ordering::SeqCst)
        });
        assert_eq!(pager.counts().evicted_units, 0);
        assert!(!h.took_idle(), "a hold that has not idled");
        // Through the wait the hold stands for nothing, and the cache
        // comes back to its budget.
        let at = h.idle(|| {
            crate::bytes::wait_for_with(
                || pager.held() <= pager.budget(),
                || format!("the cache under its budget: {:?}", pager.counts()),
            );
            h.at.load(Ordering::SeqCst)
        });
        assert_eq!(at, 0, "the hold through its wait");
        assert!(h.took_idle(), "the holder is told");
        assert!(!h.took_idle(), "once");
        // From the wait's end it holds again: at the era as it stands,
        // and what it reads now is not given back under it.
        assert_eq!(
            h.at.load(Ordering::SeqCst),
            pager.era.load(Ordering::SeqCst),
            "the hold after its wait"
        );
        // A give whose marks came before the hold stood again may still be
        // freeing them (the wait above ends at the budget, inside such a
        // give): what is held to nothing is a give after the hold's era,
        // which the evictor's next mark makes once the read crowds it.
        let era = h.at.load(Ordering::SeqCst);
        assert_eq!(read(&p, 0, bytes.len()).unwrap(), bytes);
        crate::bytes::wait_past("the evictor's mark past the hold", era, || {
            pager.era.load(Ordering::SeqCst)
        });
        assert!(
            pager.freed_era.load(Ordering::SeqCst) <= era,
            "a unit went while its reader held again: freed at era {}, the hold at {era}",
            pager.freed_era.load(Ordering::SeqCst)
        );
        // SAFETY: lent above and held since.
        let lent = unsafe { std::slice::from_raw_parts(p.base, bytes.len()) };
        assert_eq!(lent, &bytes[..], "the bytes lent are still the bytes");
        drop(h);
        drop(p);
        pager.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A rest lets the evictor past a hold, and a range asked for again
    /// after it is the same bytes at the same address.
    #[test]
    fn a_rest_gives_way_and_a_range_asked_again_is_the_same_bytes() {
        let dir = scratch("rest");
        let bytes = plain(16 * 1024 * 1024, 4);
        envelope(&dir.join("e"), &bytes, 13);
        let unit = (unit_chunks() * CHUNK) as u64;
        let pager = Pager::new(2 * unit);
        let evicted = pager.counts().evicted_units;
        let p = sparse(&pager, &dir.join("e"), 13);
        let h = pager.hold();
        assert!(p.ensure(0, 100));
        // SAFETY: lent by the line above.
        let first = unsafe { std::slice::from_raw_parts(p.base, 100) };
        assert_eq!(first, &bytes[..100]);
        let mut off = 0usize;
        while off < bytes.len() {
            let len = (256 * 1024).min(bytes.len() - off);
            assert_eq!(read(&p, off as u64, len).unwrap(), &bytes[off..off + len]);
            off += len;
            h.rest();
        }
        crate::bytes::wait_past("a unit given back past the rests", evicted, || {
            h.rest();
            pager.counts().evicted_units
        });
        h.rest();
        assert!(p.ensure(0, 100));
        assert_eq!(
            first,
            &bytes[..100],
            "asked for again, the borrow reads as it did"
        );
        drop(p);
        pager.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A room a test moves: what it says, whether it says anything, and
    /// what the process has claimed.
    struct TestRoom {
        room: Arc<AtomicU64>,
        quiet: Arc<AtomicBool>,
        claimed: Arc<AtomicU64>,
    }

    impl Room for TestRoom {
        fn read(&self, _: &Pager, _: Duration) -> Option<Seen> {
            (!self.quiet.load(Ordering::SeqCst)).then(|| Seen {
                at: std::time::Instant::now(),
                claimed: self.claimed(),
                room: self.room.load(Ordering::SeqCst),
            })
        }
        fn floor(&self) -> u64 {
            0
        }
        fn claimed(&self) -> u64 {
            self.claimed.load(Ordering::SeqCst)
        }
    }

    /// In a cache whose budget is a room's a merge reads beside it the input
    /// that does not fit what is free, counted with those opened before it
    /// under its hold, and so every later one; and through it what fits. The
    /// cache need not have its least. One of a fixed budget is read through
    /// whatever its size, and any is read beside where it is told to be.
    #[test]
    fn a_merge_reads_beside_a_rooms_cache_what_does_not_fit_it() {
        let dir = scratch("merge-fits");
        const MB: u64 = 1 << 20;
        let bytes = plain(24 << 20, 21);
        envelope(&dir.join("e"), &bytes, 9);
        let room = || {
            Pager::following(Box::new(TestRoom {
                room: Arc::new(AtomicU64::new(64 * MB)),
                quiet: Default::default(),
                claimed: Default::default(),
            }))
        };
        let pager = room();
        let merge = pager.hold();
        let asked = [40, 24, 1, 1].map(|mb| merge.beside(mb * MB));
        assert_eq!(asked, [false, false, true, true], "an empty cache of 64");
        drop(merge);
        // What the cache holds is not free; and a merge counts its own.
        let merge = pager.hold();
        let p = sparse(&pager, &dir.join("e"), 9);
        for off in (0..bytes.len()).step_by(CHUNK) {
            assert!(p.ensure(off as u64, 1));
        }
        assert!(pager.held() >= 24 * MB, "premise: {}", pager.held());
        assert_eq!([30, 20].map(|mb| merge.beside(mb * MB)), [false, true]);
        assert!(!pager.pressed(), "room for a third yet");
        drop(merge);
        let fixed = Pager::new(64 * MB);
        let merge = fixed.hold();
        assert!(!merge.beside(200 * MB), "a fixed budget");
        fixed.merge_beside(true);
        assert!(merge.beside(0), "told to");
        drop((merge, p));
        pager.stop();
        fixed.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A cache whose budget is a room's is `pressed` once it is within what
    /// a pass of the evictor leaves free of that budget, a sixteenth, with
    /// the budget well past the cache's least; one of a fixed budget is not.
    #[test]
    fn a_rooms_cache_is_pressed_as_it_fills_and_a_fixed_one_never() {
        let dir = scratch("pressed");
        const MB: u64 = 1 << 20;
        let bytes = plain(32 << 20, 22);
        envelope(&dir.join("e"), &bytes, 9);
        for follows in [true, false] {
            let pager = match follows {
                true => Pager::following(Box::new(TestRoom {
                    room: Arc::new(AtomicU64::new(32 * MB)),
                    quiet: Default::default(),
                    claimed: Default::default(),
                })),
                false => Pager::new(32 * MB),
            };
            // Nothing is given back under the hold.
            let h = pager.hold();
            let p = sparse(&pager, &dir.join("e"), 9);
            let fill = |to: u64| {
                for off in (0..to).step_by(CHUNK) {
                    assert!(p.ensure(off, 1));
                }
                assert!(pager.held() >= to, "premise: {} of {to}", pager.held());
                assert!(!pager.crowded(), "premise: within the budget");
            };
            fill(28 * MB);
            assert!(!pager.pressed(), "an eighth of it free");
            fill(61 * MB / 2);
            let free = 32 * MB - pager.held();
            assert!(free > FULL && free < 2 * MB, "premise: {free} B free");
            assert_eq!(pager.pressed(), follows);
            drop((h, p));
            pager.stop();
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A cache that follows its room holds what the room says as the room
    /// moves, with nobody reading: it gives back when the room falls,
    /// holds more when it rises, and between two readings gives way at
    /// once to what the process claims, which a reading sees only once the
    /// memory is touched. A fall of the room is no overshoot of the
    /// cache's: once it has given back, its budget is the room. Its lines
    /// stand inside the room's margin, where a fixed budget's are shares
    /// of it.
    #[test]
    fn a_cache_that_follows_its_room_gives_way_as_the_room_does() {
        let dir = scratch("room");
        let bytes = plain(24 * 1024 * 1024, 7);
        envelope(&dir.join("e"), &bytes, 3);
        let unit = (unit_chunks() * CHUNK) as u64;
        // A room the file passes by six units at most: what the cache
        // holds past its budget comes off the room for a while, so read
        // through under an evictor that never ran it settles at the room
        // less six units and the pass's margin, ten units or more, which
        // is more than the eight the room falls to below. At sixteen it
        // settled at seven where the evictor was off its core for the
        // read, and the fall had nothing to take back.
        let room = Arc::new(AtomicU64::new(18 * unit));
        let quiet = Arc::new(AtomicBool::new(false));
        let claimed = Arc::new(AtomicU64::new(0));
        let pager = Pager::following(Box::new(TestRoom {
            room: room.clone(),
            quiet: quiet.clone(),
            claimed: claimed.clone(),
        }));
        assert_eq!(pager.budget(), 18 * unit, "the room as the cache is made");
        let p = sparse(&pager, &dir.join("e"), 3);
        let read_through = || {
            let step = 64 * 1024;
            let mut off = 0usize;
            while off < bytes.len() {
                let _h = pager.hold();
                let len = step.min(bytes.len() - off);
                assert_eq!(
                    read(&p, off as u64, len).unwrap(),
                    &bytes[off..off + len],
                    "at {off}"
                );
                off += len;
            }
        };
        // Settled: under its room, and whatever it overshot while it was
        // read through taken off the room and forgotten again, so the
        // budget is the room. In that order, with a reading of the room
        // between: asked for its budget first, a cache the evictor had not
        // looked at yet read as settled, its overshoot still to come off.
        let settled = |at: u64| {
            crate::bytes::wait_for("the cache under its room", || pager.held() <= at);
            let read = pager.counts().rooms;
            crate::bytes::wait_past("a reading of the room after it", read, || {
                pager.counts().rooms
            });
            crate::bytes::wait_for("the budget at its room", || pager.budget() == at);
        };
        read_through();
        settled(18 * unit);
        assert!(
            pager.held() > 8 * unit,
            "premise: more held than the room is about to be: {}",
            pager.held()
        );
        // The room falls: the cache gives back to it, nobody having read,
        // and what it held past the new budget meanwhile was no overshoot.
        let before = pager.counts();
        room.store(8 * unit, Ordering::SeqCst);
        settled(8 * unit);
        let after = pager.counts();
        assert!(after.evicted_units > before.evicted_units);
        assert_eq!(after.spared, 0, "a fall of the room kept back: {after:?}");
        // What the process claims comes off at once and stays off until
        // the platform is read again.
        quiet.store(true, Ordering::SeqCst);
        std::thread::sleep(2 * ROOM_SELDOM);
        claimed.fetch_add(3 * unit, Ordering::SeqCst);
        crate::bytes::wait_for("the budget less what was claimed", || {
            pager.budget() == 5 * unit
        });
        crate::bytes::wait_for("the cache under it", || pager.held() <= 5 * unit);
        assert!(pager.counts().gave_way >= 1, "{:?}", pager.counts());
        std::thread::sleep(2 * ROOM_SELDOM);
        assert_eq!(
            pager.budget(),
            5 * unit,
            "nothing said by the platform, nothing given back to the cache"
        );
        // A claim that falls is nothing given back either: what was
        // unmapped is the platform's to say.
        claimed.fetch_sub(3 * unit, Ordering::SeqCst);
        std::thread::sleep(2 * ROOM_SELDOM);
        assert_eq!(pager.budget(), 5 * unit);
        // The room rises and the platform says so: the cache holds more.
        room.store(20 * unit, Ordering::SeqCst);
        quiet.store(false, Ordering::SeqCst);
        crate::bytes::wait_for("the budget up with the room", || pager.budget() > 12 * unit);
        read_through();
        settled(20 * unit);
        assert!(pager.held() > 12 * unit, "held {}", pager.held());
        assert!(pager.counts().rooms >= 3, "{:?}", pager.counts());
        // The lines: inside the margin for a cache whose budget is the
        // room, shares of the budget for one whose budget is fixed.
        room.store(1 << 34, Ordering::SeqCst);
        crate::bytes::wait_for("the lines of a room of sixteen gibibytes", || {
            let b = pager.budget();
            b == 1 << 34
                && pager.hard.load(Ordering::Relaxed) == b + ROOM_HARD.max(4 * unit)
                && pager.swamp.load(Ordering::Relaxed) == b + ROOM_SWAMP.max(6 * unit)
        });
        let fixed = Pager::new(1 << 34);
        assert_eq!(fixed.hard.load(Ordering::Relaxed), (1u64 << 34) + (1 << 30));
        assert_eq!(
            fixed.swamp.load(Ordering::Relaxed),
            (1u64 << 34) + (1 << 33)
        );
        fixed.stop();
        drop(p);
        pager.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A reading another cache asked for is as old as it is: the cache's
    /// next is due by when it was taken, and what the process has claimed
    /// since then comes off the budget with it.
    #[test]
    fn a_reading_taken_before_the_cache_came_for_it_is_of_its_own_time() {
        struct Old;
        impl Room for Old {
            fn read(&self, _: &Pager, _: Duration) -> Option<Seen> {
                Some(Seen {
                    room: 100 << 20,
                    at: std::time::Instant::now() - Duration::from_secs(3600),
                    claimed: 10 << 20,
                })
            }
            fn floor(&self) -> u64 {
                0
            }
            fn claimed(&self) -> u64 {
                40 << 20
            }
        }
        let pager = Pager::following_held(Box::new(Old));
        for look in 1..=3 {
            let c = pager.counts();
            assert_eq!((c.rooms, c.budget), (look, 70 << 20), "{c:?}");
            pager.follow_room();
        }
        pager.release_looks();
        pager.stop();
    }

    /// Whether the live mapping of `path` this process holds is advised
    /// for reads far apart, by the kernel's own word (`rr` in its
    /// `VmFlags`); `None` where nothing maps it.
    #[cfg(all(target_os = "linux", not(supdb_emulated)))]
    fn mapped_random(path: &std::path::Path) -> Option<bool> {
        let want = path.to_string_lossy().into_owned();
        let smaps = std::fs::read_to_string("/proc/self/smaps").unwrap();
        let mut ours = false;
        for line in smaps.lines() {
            if let Some(flags) = line.strip_prefix("VmFlags:") {
                if ours {
                    return Some(flags.split_whitespace().any(|f| f == "rr"));
                }
            } else if line.split_whitespace().nth(5) == Some(want.as_str()) {
                ours = true;
            }
        }
        None
    }

    /// An advice given a view before it has its envelope is the
    /// envelope's when it comes (`Paged::advise`, `Paged::back`): an
    /// envelope opens advised for reads far apart (`Back::open`), and a
    /// segment a seal lands readable as a memory file is advised to be
    /// read in order wherever its store is in a scan's phase, before the
    /// seal has written its envelope -- left random, the plain store's
    /// default being to read around a fault. And an advice given after the
    /// envelope is the envelope's at once, both ways. It reads the
    /// kernel's answer to the advice, which qemu-user accepts and passes
    /// to no kernel: not under it (`supdb_emulated`), and run on the
    /// native ARM leg.
    #[cfg(all(target_os = "linux", not(supdb_emulated)))]
    #[test]
    fn an_advice_given_before_the_envelope_is_the_envelopes_when_it_comes() {
        let dir = scratch("advice-before");
        let bytes = plain(8 * CHUNK, 5);
        let pager = Pager::new(u64::MAX);
        for (before, random) in [(Some(false), false), (Some(true), true), (None, true)] {
            let path = dir.join(format!("e-{before:?}"));
            let mut mem = memfile().unwrap();
            mem.write_all(&bytes).unwrap();
            let p = Paged::adopt(&pager, &mem, bytes.len() as u64, "file").unwrap();
            drop(mem);
            if let Some(r) = before {
                p.advise(r);
            }
            envelope(&path, &bytes, 31);
            p.back(Back::open(&path, secret_aead(|| Toy(31)).unwrap(), &[]).unwrap())
                .unwrap();
            assert_eq!(
                mapped_random(&path),
                Some(random),
                "advised {before:?} before the envelope"
            );
            p.advise(!random);
            assert_eq!(mapped_random(&path), Some(!random), "advised after it");
            drop(p);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// What a following cache holds past its budget and cannot give back
    /// comes off the room before the room is its budget: a file with no
    /// envelope yet is held whole, and a budget that is all of the room
    /// would leave it past the limit the room was read from. Kept back by
    /// what it is and no more -- the budget's own fall is not counted
    /// again as overshoot, which would walk the budget to nothing -- and
    /// forgotten a span after the file has its envelope.
    #[test]
    fn a_following_cache_keeps_back_what_it_overshot() {
        let dir = scratch("spare");
        let unit = (unit_chunks() * CHUNK) as u64;
        let bytes = plain(12 * unit as usize, 4);
        let room = Arc::new(AtomicU64::new(8 * unit));
        // The evictor's looks held until the file is adopted: the cache is
        // past its room at its first look, as a store that fills before the
        // evictor's thread is on a core is.
        let pager = Pager::following_held(Box::new(TestRoom {
            room: room.clone(),
            quiet: Arc::new(AtomicBool::new(false)),
            claimed: Arc::new(AtomicU64::new(0)),
        }));
        assert_eq!(pager.budget(), 8 * unit);
        let mut mem = memfile().unwrap();
        mem.write_all(&bytes).unwrap();
        let p = Paged::adopt(&pager, &mem, bytes.len() as u64, "unbacked").unwrap();
        drop(mem);
        assert_eq!(pager.held(), 12 * unit);
        assert_eq!(pager.mem_files(), [0; 3], "none of it a read's to take");
        pager.release_looks();
        // Four units past the room, none of it the cache's to give back.
        crate::bytes::wait_for("the overshoot kept back", || pager.budget() == 4 * unit);
        for _ in 0..10 {
            std::thread::sleep(ROOM_SELDOM / 2);
            assert_eq!(
                pager.budget(),
                4 * unit,
                "the room less what was overshot, and no less: {:?}",
                pager.counts()
            );
        }
        let c = pager.counts();
        assert_eq!((c.spared, c.evicted_units), (4 * unit, 0), "{c:?}");
        // With its envelope the file is given back, and the overshoot is
        // forgotten: the budget is the room again.
        envelope(&dir.join("e"), &bytes, 23);
        p.back(Back::open(&dir.join("e"), secret_aead(|| Toy(23)).unwrap(), &[]).unwrap())
            .unwrap();
        crate::bytes::wait_for("the cache under its budget", || {
            pager.held() <= pager.budget()
        });
        crate::bytes::wait_for("the budget at its room", || pager.budget() == 8 * unit);
        assert_eq!(pager.counts().spared, 0);
        assert!(pager.held() > 0);
        assert_eq!(pager.mem_files(), [pager.held(), 0, 0]);
        drop(p);
        pager.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An ask that lies across chunks asks the kernel for the ciphertext
    /// of the ones that are gone in one piece where two or more are, and
    /// for nothing otherwise: an ask inside one chunk, an ask with one
    /// chunk gone, an ask whose chunks are all here, and any ask of a
    /// store that keeps its chunks apart. And what is read is the
    /// plaintext, whichever way the ciphertext came.
    #[test]
    fn an_ask_of_several_chunks_asks_for_their_ciphertext_together() {
        let dir = scratch("together");
        let bytes = plain(1024 * 1024, 5);
        envelope(&dir.join("e"), &bytes, 31);
        let pager = Pager::new(u64::MAX);
        let p = sparse(&pager, &dir.join("e"), 31);
        let _h = pager.hold();
        let together = || pager.counts().together;
        let at = |chunk: usize, back: usize| (chunk * CHUNK - back) as u64;
        let same = |off: u64, len: usize| {
            let got = read(&p, off, len).expect("a range of the file");
            assert_eq!(got, &bytes[off as usize..off as usize + len], "at {off}");
        };
        // Inside one chunk: its own fault is the whole of its read.
        same(10, 100);
        assert_eq!(together(), 0, "an ask inside one chunk");
        // Across two chunks, the first of them here.
        same(at(1, 50), 100);
        assert_eq!(together(), 0, "an ask with one chunk gone");
        // Across two chunks, both gone.
        same(at(4, 50), 100);
        assert_eq!(together(), 1, "an ask with two chunks gone");
        // Again: both are here, and nothing is asked of the kernel.
        same(at(4, 50), 100);
        assert_eq!(together(), 1, "an ask whose chunks are here");
        // Three chunks, the middle one here: the two gone are a span.
        same(at(11, 0), 10);
        assert_eq!(p.gone_span(10, 12), Some((10, 12)));
        same(at(10, 0), 3 * CHUNK);
        assert_eq!(together(), 2, "two gone about one that is here");
        assert_eq!(p.gone_span(10, 12), None, "none gone");
        // Three chunks, the middle one gone: no span, and nothing asked.
        same(at(20, 0), 10);
        same(at(22, 0), 10);
        assert_eq!(p.gone_span(20, 22), None, "one gone");
        same(at(20, 0), 3 * CHUNK);
        assert_eq!(together(), 2, "one gone between two that are here");
        // Kept apart, an ask with two gone asks for nothing together.
        pager.keep_apart(true);
        same(at(31, 50), 100);
        assert_eq!(together(), 2, "kept apart");
        pager.keep_apart(false);
        same(at(41, 50), 100);
        assert_eq!(together(), 3, "and together again");
        drop(p);
        pager.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A chunk is not lent out of a unit marked again under the rescue
    /// that lent it. A reader that finds its chunk dying takes the unit
    /// back and then says the chunk is lent, two steps, and a thread can
    /// lose its core between them for long enough that the evictor ends
    /// the pass the rescue was from and marks the unit in its next: the
    /// chunk then said to be lent stood in a unit about to be given back,
    /// and the next reader, pinned after that mark and so not waited for,
    /// took it on the word and read pages as they went. The interleaving
    /// by hand: a mark, a reader held after its rescue, the first pass's
    /// end, a second mark, the reader let go. The reader takes the unit
    /// back from the second mark too, so nothing of it is given back
    /// while its chunk is lent.
    #[test]
    fn a_chunk_is_not_lent_out_of_a_unit_marked_again_under_its_rescue() {
        let dir = scratch("remark");
        let bytes = plain(4 * 1024 * 1024, 9);
        envelope(&dir.join("e"), &bytes, 23);
        // A budget the file is far inside: the evictor marks nothing of
        // its own, and the marks here are the test's.
        let pager = Pager::new(1 << 40);
        let p = sparse(&pager, &dir.join("e"), 23);
        let h = pager.hold();
        assert!(p.ensure(0, 100));
        // A first look finds the chunk read and passes the unit over; the
        // second marks it.
        let t = std::time::Instant::now();
        while p.mark(0) == 0 {
            assert!(
                t.elapsed() < Duration::from_secs(10),
                "the unit is never marked"
            );
        }
        assert_eq!(p.unit[0].load(Ordering::SeqCst), EVICTING);
        assert_eq!(p.state[0].load(Ordering::SeqCst), DYING);
        p.pause.store(1, Ordering::SeqCst);
        std::thread::scope(|scope| {
            let reader = scope.spawn(|| {
                let _h = pager.hold();
                p.ensure(0, 100)
            });
            let t = std::time::Instant::now();
            while p.pause.load(Ordering::SeqCst) != 2 {
                assert!(
                    t.elapsed() < Duration::from_secs(10),
                    "the reader never took the unit back"
                );
                std::thread::yield_now();
            }
            // Taken back: the first pass gives nothing of it back.
            assert_eq!(p.unit[0].load(Ordering::SeqCst), LIVE);
            assert_eq!(p.free(0), 0, "a unit taken back was given back");
            // Marked again, its chunk dying still, as the reader left it.
            assert!(p.mark(0) > 0, "the unit was not marked a second time");
            assert_eq!(p.unit[0].load(Ordering::SeqCst), EVICTING);
            p.pause.store(0, Ordering::SeqCst);
            assert!(reader.join().unwrap());
        });
        assert_eq!(p.state[0].load(Ordering::SeqCst), HOT, "the chunk is lent");
        assert_eq!(
            p.unit[0].load(Ordering::SeqCst),
            LIVE,
            "a chunk is lent in a unit marked to go"
        );
        assert_eq!(p.free(0), 0, "a unit with a chunk lent was given back");
        assert_eq!(read(&p, 0, 100).unwrap(), &bytes[..100]);
        drop(h);
        drop(p);
        pager.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A reader's claim of an empty chunk stands through the end of a pass
    /// that gives the chunk's unit back. The claim comes before the look at
    /// the unit, so a reader may claim while the pages go and look once the
    /// unit is lent from again. The pass ends in between, by hand: the
    /// chunk is claimed still, so a second reader of it waits for the first
    /// one's fill, and the chunk is decrypted once and counted once.
    #[test]
    fn a_claim_made_while_a_unit_goes_stands_when_it_has_gone() {
        let dir = scratch("claim");
        let bytes = plain(4 * 1024 * 1024, 9);
        envelope(&dir.join("e"), &bytes, 23);
        // The marks are the test's, as above.
        let pager = Pager::new(1 << 40);
        let p = sparse(&pager, &dir.join("e"), 23);
        let h = pager.hold();
        assert!(p.ensure(0, 100));
        assert_eq!(p.state[1].load(Ordering::SeqCst), EMPTY);
        wait_for("the unit marked", || p.mark(0) > 0);
        let fills = pager.counts().fills;
        p.pause_sweep.store(1, Ordering::SeqCst);
        std::thread::scope(|scope| {
            let evictor = scope.spawn(|| p.free(0));
            wait_for("the pages gone", || {
                p.pause_sweep.load(Ordering::SeqCst) == 2
            });
            assert_eq!(p.unit[0].load(Ordering::SeqCst), FREEING);
            p.pause_claim.store(1, Ordering::SeqCst);
            let read_one = || {
                let _h = pager.hold();
                read(&p, CHUNK as u64, 100)
            };
            let first = scope.spawn(read_one);
            wait_for("the reader's claim", || {
                p.pause_claim.load(Ordering::SeqCst) == 2
            });
            assert_eq!(p.state[1].load(Ordering::SeqCst), BUSY);
            p.pause_sweep.store(0, Ordering::SeqCst);
            let given = evictor.join().unwrap();
            let (unit, claimed) = (
                p.unit[0].load(Ordering::SeqCst),
                p.state[1].load(Ordering::SeqCst),
            );
            let second = scope.spawn(read_one);
            // Let go before anything is asserted, so that a failure ends.
            p.pause_claim.store(0, Ordering::SeqCst);
            let (first, second) = (first.join().unwrap(), second.join().unwrap());
            let held = pages_under(&bytes, &[0]);
            assert_eq!(given, held, "the pages of the one chunk present");
            assert_eq!(unit, LIVE);
            assert_eq!(claimed, BUSY, "the pass took a reader's claim from it");
            assert_eq!(first.as_deref(), Some(&bytes[CHUNK..CHUNK + 100]));
            assert_eq!(second, first);
        });
        assert_eq!(pager.counts().fills, fills + 1, "one chunk, one fill");
        assert_eq!(p.present_chunks(), 1);
        assert_eq!(pager.held(), pages_under(&bytes, &[1]));
        drop(h);
        drop(p);
        pager.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A merge or a builder waits at its rest for a cache past its line only
    /// where it has put something there since it last waited: one that read
    /// nothing through the cache has nothing to wait for. While a commit
    /// waits for it, its line and the readers' change places: it goes on
    /// where the readers wait, and waits itself no sooner than they did.
    #[test]
    fn a_holder_waits_for_what_it_put_there_and_a_commit_puts_it_ahead() {
        let dir = scratch("holders");
        let bytes = plain(32 * 1024 * 1024, 7);
        envelope(&dir.join("e"), &bytes, 35);
        let unit = (unit_chunks() * CHUNK) as u64;
        let pager = Pager::new(8 * unit);
        let p = sparse(&pager, &dir.join("e"), 35);
        // A hold that never rests, under which nothing is given back.
        std::thread::scope(|scope| {
            let (put, asked) = std::sync::mpsc::channel::<u64>();
            let (done, filled) = std::sync::mpsc::channel();
            let (pg, view) = (&pager, &p);
            scope.spawn(move || {
                let _h = pg.hold();
                let mut c = 0;
                for to in asked {
                    while pg.held() < to {
                        assert!(view.ensure((c * CHUNK) as u64, 1));
                        c += 1;
                    }
                    done.send(()).unwrap();
                }
            });
            let fill = |to: u64| {
                put.send(to).unwrap();
                filled.recv().unwrap();
            };
            let own = Cell::new(p.state.len());
            let put_one = || {
                own.set(own.get() - 1);
                assert!(p.ensure((own.get() * CHUNK) as u64, 1));
            };
            let waits = || {
                let c = pager.counts();
                (c.breaths, c.behind)
            };
            let h = pager.hold();
            fill(13 * unit);
            assert!(pager.crowded() && !pager.swamped(), "premise: between");
            h.rest();
            assert_eq!(waits(), (0, 0), "a holder that put nothing there");
            put_one();
            h.rest();
            h.rest();
            assert_eq!(waits(), (1, 0), "one that did waits, and once");
            let commit = pager.hurry();
            put_one();
            h.rest();
            assert_eq!(waits(), (1, 0), "a holder a commit waits for");
            assert!(pager.swamped(), "the readers' line where the holder's was");
            pager.set_budget(8 * unit);
            assert!(pager.swamped(), "and where the budget is drawn again");
            fill(15 * unit);
            put_one();
            h.rest();
            assert_eq!(waits(), (2, 1), "past the readers' own line");
            drop(commit);
            pager.set_budget(10 * unit);
            assert!(pager.crowded() && !pager.swamped(), "the lines as before");
            // As though it had worked for as long as it just waited.
            BREATHED.set(None);
            put_one();
            h.rest();
            assert_eq!(waits(), (3, 1), "a holder nobody waits for");
            drop(h);
            drop(put);
        });
        drop(p);
        pager.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Nobody waits for an evictor that is gone: past both lines of a cache
    /// whose evictor was stopped, a read and the store's own work go on at
    /// once.
    #[test]
    fn a_cache_with_no_evictor_is_not_waited_for() {
        let dir = scratch("nobody");
        let bytes = plain(16 * 1024 * 1024, 5);
        envelope(&dir.join("e"), &bytes, 33);
        let pager = Pager::new(0);
        let p = sparse(&pager, &dir.join("e"), 33);
        pager.stop();
        let _h = pager.hold();
        for c in 0..p.state.len() {
            assert!(p.ensure((c * CHUNK) as u64, 1));
        }
        assert!(pager.swamped() && pager.crowded(), "the premise");
        pager.breathe_swamped();
        pager.breathe();
        assert_eq!(pager.counts().breaths, 0);
        drop(p);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `Toy`, panicking at a decryption while it is told to.
    struct Trips(Toy, Arc<AtomicBool>);

    impl Aead for Trips {
        fn encrypt(&self, nonce: &[u8; NONCE], aad: &[u8], buf: &mut [u8]) -> [u8; TAG] {
            self.0.encrypt(nonce, aad, buf)
        }
        fn decrypt(
            &self,
            nonce: &[u8; NONCE],
            aad: &[u8],
            buf: &mut [u8],
            tag: &[u8; TAG],
        ) -> bool {
            let ok = self.0.decrypt(nonce, aad, buf, tag);
            assert!(!self.1.load(Ordering::SeqCst), "a caller's cipher trips");
            ok
        }
    }

    /// A caller's cipher that panics is a chunk that did not read: the read
    /// answers so and unwinds past nobody, the words are the panic's, and
    /// every read of the store after it is refused. The chunk is empty and
    /// counted nowhere, and nobody waits for it.
    #[test]
    fn a_cipher_that_panics_is_a_chunk_that_did_not_read() {
        let dir = scratch("trips");
        let bytes = plain(4 * 1024 * 1024, 9);
        envelope(&dir.join("e"), &bytes, 27);
        // The marks are the test's, as above.
        let pager = Pager::new(1 << 40);
        let trip = Arc::new(AtomicBool::new(false));
        let aead = secret_aead(|| Trips(Toy(27), trip.clone())).unwrap();
        let back = Back::open(&dir.join("e"), aead, b"").unwrap();
        let p = Paged::sparse(&pager, back, "a file").unwrap();
        let h = pager.hold();
        assert!(p.ensure(0, 100));
        trip.store(true, Ordering::SeqCst);
        let read = p.ensure(CHUNK as u64, 100);
        trip.store(false, Ordering::SeqCst);
        assert!(!read, "a chunk lent that did not decrypt");
        // Asserted before anything reads the chunk or marks its unit, either
        // of which would wait for ever for a chunk left `BUSY`.
        assert_eq!(p.state[1].load(Ordering::SeqCst), EMPTY);
        assert_eq!(p.present_chunks(), 1);
        assert_eq!(pager.held(), pages_under(&bytes, &[0]));
        let kept = pager.check().expect_err("kept").to_string();
        let words = "a file: chunk 1: the store's cipher panicked as it decrypted: a caller's \
                     cipher trips";
        assert!(kept.ends_with(words), "{kept}");
        wait_for("the unit marked", || p.mark(0) > 0);
        assert_eq!(p.free(0), pages_under(&bytes, &[0]));
        drop(h);
        drop(p);
        pager.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Threads reading at random under a budget a tenth of the file, each
    /// holding for a read: every read is the plaintext, whatever the
    /// evictor did between. Each waits first where the cache is far past
    /// its budget, as a caller's read does: readers that never wait take
    /// back every unit an evictor off its core for a millisecond has
    /// marked, and the cache gives nothing back.
    #[test]
    fn threads_read_the_plaintext_while_the_cache_turns_over() {
        let dir = scratch("threads");
        let bytes = Arc::new(plain(40 * 1024 * 1024, 5));
        envelope(&dir.join("e"), &bytes, 17);
        let unit = (unit_chunks() * CHUNK) as u64;
        let pager = Pager::new(4 * unit);
        let p = sparse(&pager, &dir.join("e"), 17);
        let threads: Vec<_> = (0..4u64)
            .map(|t| {
                let (p, bytes, pager) = (p.clone(), bytes.clone(), pager.clone());
                std::thread::spawn(move || {
                    let mut s = 0x9e37_79b9u64 ^ (t << 32) | 1;
                    for _ in 0..20_000 {
                        s ^= s << 13;
                        s ^= s >> 7;
                        s ^= s << 17;
                        let off = (s % (bytes.len() as u64 - 9000)) as usize;
                        let len = 1 + (s >> 40) as usize % 9000;
                        pager.breathe_swamped();
                        let _h = pager.hold();
                        let got = read(&p, off as u64, len).expect("a read");
                        assert_eq!(got, &bytes[off..off + len], "at {off}+{len}");
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        let c = pager.counts();
        assert!(c.evicted_units > 0, "{c:?}");
        assert!(pager.check().is_ok());
        drop(p);
        pager.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A cache others keep crowded is waited for half the time and worked
    /// beside the other half, and one far past its budget at every rest. A
    /// hold that keeps the evictor from giving back stands for the readers
    /// that take back what it gives.
    #[test]
    fn a_cache_kept_crowded_holds_the_stores_work_to_half_its_time() {
        let dir = scratch("half");
        let unit = (unit_chunks() * CHUNK) as u64;
        let bytes = plain(16 * unit as usize, 23);
        envelope(&dir.join("e"), &bytes, 23);
        let pager = Pager::new(4 * unit);
        let p = sparse(&pager, &dir.join("e"), 23);
        let kept = pager.hold();
        let mut at = 0;
        while !pager.crowded() {
            assert!(read(&p, at, 100).is_some());
            at += 4080;
        }
        assert!(!pager.swamped(), "premise: between the two lines");
        let rests = |n: u32| {
            let pager = pager.clone();
            std::thread::spawn(move || {
                let began = std::time::Instant::now();
                (0..n).for_each(|_| pager.breathe());
                began.elapsed()
            })
            .join()
            .unwrap()
        };
        let took = rests(1);
        assert!(
            took >= BREATH,
            "a crowded cache was not waited for: {took:?}"
        );
        let took = rests(200);
        assert!(took < 100 * BREATH, "a wait at every rest: {took:?}");
        assert!(pager.crowded(), "premise: crowded throughout");
        while !pager.swamped() {
            assert!(read(&p, at, 100).is_some());
            at += 4080;
        }
        let took = rests(5);
        assert!(took >= 5 * BREATH, "a swamped cache read on: {took:?}");
        drop(kept);
        drop(p);
        pager.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A chunk changed on the device fails its read and is remembered: the
    /// read answers nothing, zeroes stand where the plaintext would, and
    /// the store's every operation answers with the failure after.
    #[test]
    fn a_changed_chunk_fails_its_read_and_poisons_the_store() {
        let dir = scratch("poison");
        let bytes = plain(64 * 1024, 6);
        envelope(&dir.join("e"), &bytes, 19);
        let mut raw = std::fs::read(dir.join("e")).unwrap();
        // In the third chunk's ciphertext.
        raw[crypt::DATA_START as usize + 2 * 4096 + 100] ^= 1;
        std::fs::write(dir.join("e"), &raw).unwrap();
        let pager = Pager::new(u64::MAX);
        let p = sparse(&pager, &dir.join("e"), 19);
        let _h = pager.hold();
        assert_eq!(read(&p, 0, 4080).unwrap(), &bytes[..4080]);
        assert!(pager.check().is_ok());
        assert!(
            read(&p, 2 * 4080 + 5, 10).is_none(),
            "the changed chunk read"
        );
        let e = pager.check().unwrap_err().to_string();
        assert!(e.contains("chunk 2 failed its check"), "{e}");
        // SAFETY: inside the mapping; the chunk is not lent, and this
        // looks at what was left where it would be.
        let left = unsafe { std::slice::from_raw_parts(p.base.add(2 * 4080), 4080) };
        assert!(
            left.iter().all(|&b| b == 0),
            "what the cipher left is not zeroes"
        );
        assert!(
            read(&p, 4080, 10).is_some(),
            "the chunks beside it still read"
        );
        assert!(
            pager.check().is_err(),
            "a failure once is a failure from then on"
        );
        drop(p);
        pager.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A file adopted from its memory file is whole from the start, holds
    /// its bytes against the budget, and is given back only once it has an
    /// envelope to be read again from.
    #[test]
    fn a_file_adopted_is_whole_and_stays_until_it_has_its_envelope() {
        let dir = scratch("adopt");
        let bytes = plain(6 * 1024 * 1024, 8);
        let unit = (unit_chunks() * CHUNK) as u64;
        let pager = Pager::new(unit);
        let stalls = pager.counts().stalls;
        let mut mem = memfile().unwrap();
        mem.write_all(&bytes).unwrap();
        let p = Paged::adopt(&pager, &mem, bytes.len() as u64, "adopted").unwrap();
        drop(mem);
        assert_eq!(pager.held(), bytes.len() as u64);
        // A pass over the budget that found nothing it may give back.
        crate::bytes::wait_for_with(
            || {
                let c = pager.counts();
                c.stalls > stalls || c.evicted_units > 0
            },
            || format!("a pass of the evictor over the file: {:?}", pager.counts()),
        );
        assert_eq!(
            pager.counts().evicted_units,
            0,
            "given back with no envelope"
        );
        {
            let _h = pager.hold();
            assert_eq!(read(&p, 0, bytes.len()).unwrap(), bytes);
        }
        envelope(&dir.join("e"), &bytes, 23);
        p.back(Back::open(&dir.join("e"), secret_aead(|| Toy(23)).unwrap(), &[]).unwrap())
            .unwrap();
        crate::bytes::wait_for_with(
            || pager.held() <= pager.budget(),
            || format!("the cache under its budget: {:?}", pager.counts()),
        );
        {
            let _h = pager.hold();
            assert_eq!(
                read(&p, 0, bytes.len()).unwrap(),
                bytes,
                "read again from the envelope"
            );
        }
        let short = plain(100, 9);
        envelope(&dir.join("s"), &short, 23);
        assert!(
            p.back(Back::open(&dir.join("s"), secret_aead(|| Toy(23)).unwrap(), &[]).unwrap())
                .is_err(),
            "an envelope of another length was taken"
        );
        drop(p);
        pager.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A value made on the stack and placed in secret memory leaves no
    /// copy of itself on the stack below the caller (`secret::place`,
    /// `scrub_stack`): the thread's stack below its frame is read, as a
    /// core file would read it, for the bytes the value held, and none is
    /// there. The premise first: the same value made and then moved
    /// somewhere of no account leaves its copy, so the read sees one.
    #[cfg(not(supdb_emulated))]
    #[test]
    fn a_value_placed_in_secret_memory_leaves_no_copy_on_the_stack() {
        const LEN: usize = 512;
        struct Schedule([u8; LEN]);
        // A pattern no other memory holds: bytes from a seed nothing else
        // draws.
        fn pattern(seed: u64) -> [u8; LEN] {
            let mut p = [0u8; LEN];
            let mut x = seed;
            for b in p.iter_mut() {
                x = x
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                *b = (x >> 56) as u8;
            }
            p
        }
        // Built on the stack and handed back by value, as a cipher's
        // constructor builds its key schedule.
        #[inline(never)]
        fn make(seed: u64) -> Schedule {
            let mut s = Schedule(pattern(seed));
            std::hint::black_box(&mut s);
            s
        }
        // Whether the stack below this frame holds the pattern's first
        // sixty-four bytes anywhere.
        #[inline(never)]
        fn below_holds(seed: u64) -> bool {
            use std::os::unix::fs::FileExt;
            let here = 0u8;
            let sp = std::hint::black_box(&here) as *const u8 as u64;
            let len = 48 << 10;
            let mut bytes = vec![0u8; len];
            let mem = std::fs::File::open("/proc/self/mem").unwrap();
            mem.read_exact_at(&mut bytes, sp - len as u64).unwrap();
            let want = &pattern(seed)[..64];
            bytes.windows(64).any(|w| w == want)
        }
        // The premise: a value made and moved to the heap leaves its copy.
        #[inline(never)]
        fn boxed(seed: u64) -> Box<Schedule> {
            Box::new(make(seed))
        }
        let b = boxed(0x5eed_0001);
        assert!(
            below_holds(0x5eed_0001),
            "the read of the stack does not see a value made there"
        );
        drop(b);
        #[inline(never)]
        fn placed(seed: u64) -> secret::Secret<Schedule> {
            secret::Secret::place(|| make(seed)).unwrap()
        }
        let s = placed(0x5eed_0002);
        assert_eq!(s.0, pattern(0x5eed_0002));
        assert!(
            !below_holds(0x5eed_0002),
            "a value placed in secret memory left a copy on the stack"
        );
    }

    /// A secret dropped leaves zeroes where it lay, a small one in its
    /// slab and one past a page in its own mapping before that is given
    /// back, so a key freed is in no memory the process holds.
    #[test]
    fn a_secret_dropped_leaves_zeroes_where_it_lay() {
        use std::os::unix::fs::FileExt;
        let small = secret::Secret::place(|| [0x7bu8; 48]).unwrap();
        let at = &*small as *const [u8; 48] as u64;
        drop(small);
        // The slab stays mapped: read where the value lay.
        let mut after = [1u8; 48];
        std::fs::File::open("/proc/self/mem")
            .unwrap()
            .read_exact_at(&mut after, at)
            .unwrap();
        assert_eq!(after, [0u8; 48], "a small secret dropped left its bytes");
        // One past a page has a mapping of its own: the wipe is counted by
        // the next piece of its size, which takes the same place zeroed or
        // another, and is zeroes either way.
        let big = secret::Secret::place(|| [0x7bu8; 8192]).unwrap();
        assert!(big.iter().all(|&b| b == 0x7b));
        drop(big);
        let again = secret::Secret::place(|| [0u8; 48]).unwrap();
        assert_eq!(
            &*again as *const [u8; 48] as u64, at,
            "the piece is taken again"
        );
    }

    /// The flags `smaps` gives the mapping that holds `at`.
    #[cfg(not(supdb_emulated))]
    fn flags_at(at: usize) -> Vec<String> {
        let text = std::fs::read_to_string("/proc/self/smaps").unwrap();
        let mut inside = false;
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("VmFlags:") {
                if inside {
                    return rest.split_whitespace().map(String::from).collect();
                }
                continue;
            }
            if let Some((range, _)) = line.split_once(' ') {
                if let Some((a, b)) = range.split_once('-') {
                    if let (Ok(a), Ok(b)) =
                        (usize::from_str_radix(a, 16), usize::from_str_radix(b, 16))
                    {
                        inside = a <= at && at < b;
                    }
                }
            }
        }
        panic!("no mapping holds {at:x}");
    }

    /// Plaintext held beside the cache is in mappings a core file leaves
    /// out, through a buffer's growth and in a stream's ring, and a buffer
    /// grown keeps what it held.
    #[cfg(not(supdb_emulated))]
    #[test]
    fn plaintext_beside_the_cache_is_left_out_of_a_core_file() {
        let mut p = PlainBuf::with(b"head", 0).unwrap();
        let mut want = b"head".to_vec();
        for i in 0..2000u32 {
            let piece = [i as u8; 1000];
            p.reserve(piece.len()).unwrap();
            p.extend_from_slice(&piece);
            want.extend_from_slice(&piece);
            if i % 500 == 0 {
                assert!(flags_at(p.as_ptr() as usize).iter().any(|f| f == "dd"));
            }
        }
        assert_eq!(&*p, &want[..]);
        p.truncate(4);
        assert_eq!(&*p, b"head");
        assert!(flags_at(p.as_ptr() as usize).iter().any(|f| f == "dd"));
        let m = plain_map(STREAM_BUF).unwrap();
        assert!(flags_at(m as usize).iter().any(|f| f == "dd"));
        // SAFETY: the mapping just made, read by nobody.
        unsafe { plain_unmap(m, STREAM_BUF) };
    }

    /// The cache's two store-buffering pairs (`pair_fence`), each side run
    /// by the cache's own function at its own orderings, round after
    /// round with the two sides' starts moved against each other. A round
    /// is missed where each side read the other's word as it stood before
    /// the round: the outcome the fence is for.
    mod pairs {
        use super::super::{
            around_then_back, back_then_around, clear_told, dying, era_moved, evicting, held_past,
            lend_rescued, stand_at, tell, unread, Flag, COLD, DYING, EVICTING, HOT, LIVE,
        };
        use crate::litmus;
        use std::sync::atomic::{
            AtomicBool, AtomicU64, AtomicU8,
            Ordering::{Acquire, Relaxed, Release},
        };
        use std::sync::{Arc, OnceLock};

        /// `at` waited for until it reads `v`.
        fn wait(at: &AtomicU64, v: u64) {
            litmus::until(|| at.load(Acquire) == v);
        }

        fn delay(n: u64) {
            for k in 0..n {
                std::hint::black_box(k);
            }
        }

        /// A round's delay for a side: 0 to 15 turns, from the round and
        /// the side by a multiplicative hash.
        fn jitter(i: u64, side: u64) -> u64 {
            (i.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ side.wrapping_mul(0xc2b2_ae3d_27d4_eb4f)) >> 60
        }

        struct Telling {
            told: Flag,
            held: AtomicU64,
            go: AtomicU64,
            filled: AtomicU64,
            looked: AtomicU64,
            woke: AtomicBool,
        }

        /// The rounds of `n` whose fill read the flag still set, so told
        /// nobody, while the evictor's look read the count without the
        /// fill: a fill's count and `tell`, against `clear_told` and the
        /// look at the count, at `add`'s and `held`'s orderings.
        fn telling<const FENCED: bool>(n: u64) -> u64 {
            let w = Arc::new(Telling {
                told: Flag(AtomicBool::new(true)),
                held: AtomicU64::new(0),
                go: AtomicU64::new(0),
                filled: AtomicU64::new(0),
                looked: AtomicU64::new(0),
                woke: AtomicBool::new(false),
            });
            let f = w.clone();
            let filler = std::thread::spawn(move || {
                for i in 1..=n {
                    wait(&f.go, i);
                    delay(jitter(i, 1));
                    f.held.fetch_add(1, Relaxed);
                    let woke = tell::<FENCED, _>(&f.told);
                    f.woke.store(woke, Relaxed);
                    f.filled.store(i, Release);
                }
            });
            let e = w.clone();
            let evictor = std::thread::spawn(move || {
                let mut missed = 0;
                for i in 1..=n {
                    wait(&e.go, i);
                    delay(jitter(i, 2));
                    clear_told::<FENCED, _>(&e.told);
                    let saw = e.held.load(Relaxed);
                    wait(&e.filled, i);
                    if !e.woke.load(Relaxed) && saw < i {
                        missed += 1;
                    }
                    e.looked.store(i, Release);
                }
                missed
            });
            for i in 1..=n {
                // The flag set, as a telling before the round left it.
                w.told.0.store(true, Relaxed);
                w.go.store(i, Release);
                wait(&w.looked, i);
            }
            filler.join().unwrap();
            evictor.join().unwrap()
        }

        /// The rounds of `n` whose envelope's set read the advice word
        /// unwritten while the advice read no envelope: `back_then_around`
        /// against `around_then_back`, each round over a cell and a word of
        /// its own.
        fn advice<const FENCED: bool>(n: u64) -> u64 {
            struct Advice {
                cells: Vec<OnceLock<u64>>,
                around: Vec<Flag>,
                go: AtomicU64,
                set: AtomicU64,
                advised: AtomicU64,
                saw_around: AtomicBool,
            }
            let w = Arc::new(Advice {
                cells: (0..=n).map(|_| OnceLock::new()).collect(),
                around: (0..=n).map(|_| Flag(AtomicBool::new(false))).collect(),
                go: AtomicU64::new(0),
                set: AtomicU64::new(0),
                advised: AtomicU64::new(0),
                saw_around: AtomicBool::new(false),
            });
            let s = w.clone();
            let setter = std::thread::spawn(move || {
                for i in 1..=n {
                    let k = i as usize;
                    wait(&s.go, i);
                    delay(jitter(i, 1));
                    let (set, around) =
                        back_then_around::<FENCED, _>(|| s.cells[k].set(i).is_ok(), &s.around[k]);
                    assert!(set, "premise: the round's envelope set once");
                    s.saw_around.store(around, Relaxed);
                    s.set.store(i, Release);
                }
            });
            let a = w.clone();
            let adviser = std::thread::spawn(move || {
                let mut missed = 0;
                for i in 1..=n {
                    let k = i as usize;
                    wait(&a.go, i);
                    delay(jitter(i, 2));
                    let seen =
                        around_then_back::<FENCED, _, _>(&a.around[k], true, || a.cells[k].get());
                    let seen = seen.is_some();
                    wait(&a.set, i);
                    if !seen && !a.saw_around.load(Relaxed) {
                        missed += 1;
                    }
                    a.advised.store(i, Release);
                }
                missed
            });
            for i in 1..=n {
                w.go.store(i, Release);
                wait(&w.advised, i);
            }
            setter.join().unwrap();
            adviser.join().unwrap()
        }

        #[test]
        fn a_fills_telling_and_the_evictors_look_never_miss_each_other() {
            let _alone = litmus::alone();
            let missed = telling::<true>(litmus::ROUNDS);
            litmus::line(&format!(
                "cache telling: {} rounds, {missed} missed",
                litmus::ROUNDS
            ));
            assert_eq!(missed, 0, "a telling and a look that missed each other");
        }

        /// Without the fence the processors show the pair's outcome: the
        /// evictor's clear is a release store and its look a relaxed load,
        /// which x86-64 and aarch64 both let pass the store. Rounds until
        /// some show it, twenty million at most (`litmus::missed_of`). Under
        /// qemu-user, which orders the guest's accesses its own way, and under
        /// the cover group's instrumentation the outcome is not asked for
        /// (`supdb_emulated`, `supdb_cover`).
        #[test]
        fn a_fills_telling_and_a_look_without_the_fence_can_miss_each_other() {
            let _alone = litmus::alone();
            let (ran, missed) = litmus::missed_of(20_000_000, telling::<false>);
            litmus::line(&format!(
                "cache telling bare: {ran} rounds, {missed} missed"
            ));
            #[cfg(not(any(supdb_emulated, supdb_cover)))]
            assert!(missed > 0, "the processors never showed the pair's outcome");
        }

        /// Without the fence the processors here do not show this pair's
        /// outcome: `OnceLock` completes a set with a swap, and the advice
        /// word is written `SeqCst`, each a full barrier on x86-64 (`xchg`)
        /// and, on aarch64 without RCpc, a release that the next acquiring
        /// load (`ldar`) is ordered after. The memory model does not give
        /// that order, and the model checker shows the pair missing with
        /// the set's fence gone (`loom_models::an_envelopes_set_or_an_
        /// advice_reads_the_other`, `scripts/loom.sh`'s red input `set`).
        #[test]
        fn an_envelopes_set_and_an_advice_never_miss_each_other() {
            let _alone = litmus::alone();
            let missed = advice::<true>(litmus::ROUNDS);
            litmus::line(&format!(
                "cache advice: {} rounds, {missed} missed",
                litmus::ROUNDS
            ));
            assert_eq!(missed, 0, "a set and an advice that missed each other");
        }

        /// Two sides started together round after round, each with its own
        /// jitter, `a` and `b` each returning what it read; `setup` before
        /// each round, and `judge` given both, true for a round missed.
        /// The rounds missed of `n`.
        fn race(
            n: u64,
            setup: impl Fn(u64),
            a: impl Fn(u64) -> u64 + Send + 'static,
            b: impl Fn(u64) -> u64 + Send + 'static,
            judge: impl Fn(u64, u64, u64) -> bool,
        ) -> u64 {
            // The round both start on; each side's round done; what each read.
            let w = Arc::new([
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
            ]);
            let side = |k: usize, f: Box<dyn Fn(u64) -> u64 + Send>| {
                let w = w.clone();
                std::thread::spawn(move || {
                    for i in 1..=n {
                        wait(&w[0], i);
                        delay(jitter(i, k as u64));
                        let got = f(i);
                        w[2 + k].store(got, Relaxed);
                        w[k].store(i, Release);
                    }
                })
            };
            let (sa, sb) = (side(1, Box::new(a)), side(2, Box::new(b)));
            let mut missed = 0;
            for i in 1..=n {
                setup(i);
                w[0].store(i, Release);
                wait(&w[1], i);
                wait(&w[2], i);
                missed += u64::from(judge(i, w[3].load(Relaxed), w[4].load(Relaxed)));
            }
            sa.join().unwrap();
            sb.join().unwrap();
            missed
        }

        /// The rounds of `n` whose hold stood at the era before the
        /// evictor's move while the evictor read the hold holding nothing:
        /// `stand_at` against `era_moved` and `held_past`, the hold starting
        /// each round at nothing, as a rest leaves it.
        fn eras<const FENCED: bool>(n: u64) -> u64 {
            let w = Arc::new((AtomicU64::new(1), AtomicU64::new(0)));
            let (ws, wa, wb) = (w.clone(), w.clone(), w.clone());
            race(
                n,
                move |i| {
                    ws.0.store(i, Relaxed);
                    ws.1.store(0, Relaxed);
                },
                move |_| stand_at::<FENCED>(&wa.0, &wa.1),
                move |_| {
                    let era = era_moved::<FENCED>(&wb.0);
                    u64::from(held_past::<FENCED>(&wb.1, era))
                },
                // Stood at the era before the move, and the evictor read
                // nothing held: it gives back what the hold reads.
                |i, stood, past| stood == i && past == 1,
            )
        }

        /// The rounds of `n` that left a chunk lent in a unit the evictor
        /// marked: `lend_rescued` against `evicting` and `dying` and then a
        /// drop's `unread`, the chunk dying and its unit taken back at each
        /// round's start. Marked unread it is lent all the same: the next
        /// reader takes it on its own state's word (`Paged::slow`).
        fn rescues<const FENCED: bool>(n: u64) -> u64 {
            let w = Arc::new((AtomicU8::new(DYING), AtomicU8::new(LIVE)));
            let (ws, wa, wb, wj) = (w.clone(), w.clone(), w.clone(), w.clone());
            race(
                n,
                move |_| {
                    ws.0.store(DYING, Relaxed);
                    ws.1.store(LIVE, Relaxed);
                },
                move |_| {
                    lend_rescued::<FENCED>(&wa.0, &wa.1);
                    0
                },
                move |_| {
                    let marked = evicting::<FENCED>(&wb.1) && dying::<FENCED>(&wb.0);
                    unread(&wb.0);
                    u64::from(marked)
                },
                move |_, _, _| {
                    matches!(wj.0.load(Acquire), HOT | COLD) && wj.1.load(Acquire) == EVICTING
                },
            )
        }

        #[test]
        fn a_holds_stand_and_the_evictors_move_never_miss_each_other() {
            let _alone = litmus::alone();
            let missed = eras::<true>(litmus::ROUNDS);
            litmus::line(&format!(
                "cache era: {} rounds, {missed} missed",
                litmus::ROUNDS
            ));
            assert_eq!(missed, 0, "a hold stood at an era the evictor moved past");
        }

        /// Relaxed, the hold's store of its era is a plain store, which its
        /// read of the era again may pass on x86-64 and aarch64 both, so the
        /// processors show the evictor reading the hold empty while the hold
        /// stands at the era before the move. Rounds until some show it,
        /// twenty million at most (`litmus::missed_of`); under qemu-user and
        /// the cover group's instrumentation the outcome is not asked for
        /// (`supdb_emulated`, `supdb_cover`).
        #[test]
        fn a_holds_stand_and_the_evictors_move_relaxed_can_miss_each_other() {
            let _alone = litmus::alone();
            let (ran, missed) = litmus::missed_of(20_000_000, eras::<false>);
            litmus::line(&format!("cache era bare: {ran} rounds, {missed} missed"));
            #[cfg(not(any(supdb_emulated, supdb_cover)))]
            assert!(missed > 0, "the processors never showed the pair's outcome");
        }

        #[test]
        fn a_rescue_and_a_mark_never_leave_a_chunk_lent_in_a_marked_unit() {
            let _alone = litmus::alone();
            let missed = rescues::<true>(litmus::ROUNDS);
            litmus::line(&format!(
                "cache rescue: {} rounds, {missed} missed",
                litmus::ROUNDS
            ));
            assert_eq!(missed, 0, "a chunk left lent in a unit the evictor marked");
        }

        /// Relaxed, each side's write is a read-modify-write, which x86-64
        /// makes a full barrier whatever its ordering: there the outcome
        /// cannot show, and nothing is asked there. On aarch64 a relaxed
        /// compare-and-swap is followed by no barrier, and the load after it
        /// passes its store: hosted ARM Linux showed 729,864 rounds of a
        /// million. Rounds until some show it, twenty million at most, and on
        /// x86-64 `litmus::ROUNDS` (`litmus::missed_of`); under qemu-user and the cover group's
        /// instrumentation the outcome is not asked for (`supdb_emulated`,
        /// `supdb_cover`).
        #[test]
        fn a_rescue_and_a_mark_relaxed_can_leave_a_chunk_lent_in_a_marked_unit() {
            let _alone = litmus::alone();
            let (ran, missed) = litmus::missed_of(
                if cfg!(target_arch = "x86_64") {
                    litmus::ROUNDS
                } else {
                    20_000_000
                },
                rescues::<false>,
            );
            litmus::line(&format!(
                "cache rescue bare: {ran} rounds, {missed} missed{}",
                if cfg!(target_arch = "x86_64") {
                    " (x86-64 cannot show it: its read-modify-writes are full barriers)"
                } else {
                    ""
                }
            ));
            #[cfg(all(not(any(supdb_emulated, supdb_cover)), target_arch = "aarch64"))]
            assert!(missed > 0, "the processors never showed the pair's outcome");
        }
    }
}
