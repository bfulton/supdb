//! Entering and leaving a read: the state taken, the pin held, the isolation
//! asked for.

use super::*;

/// One of the cursors whose handle's pin has an end counted out, `left`
/// still standing (`Reader::cursor_gone`): whether the pin has no end from
/// here, so that what a publish replaces in place in the state it holds may
/// be followed under it. The last one's going takes the end out of the slot
/// first; one before it leaves the end to those that stand.
pub(super) fn cursor_end_gone(rd: &Readers, s: &Slot, left: u32) -> bool {
    if left > 0 {
        return false;
    }
    rd.reopen_at(s);
    true
}

impl Reader {
    /// Whether this handle still ends its reads through the checks of the
    /// pieces its store's open left to its reads (`ATTN_LAZY`); false once
    /// it has read past their end (`Reader::lazy_end`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn reads_end_through_checks(&self) -> bool {
        self.attn.get() & ATTN_LAZY != 0
    }
}

#[cfg(test)]
thread_local! {
    /// A test's turn right after this thread publishes a state, before
    /// anything else its publisher does (`Db::swap_state`).
    pub(super) static AFTER_PUBLISH: std::cell::RefCell<Option<Box<dyn FnMut()>>> =
        const { std::cell::RefCell::new(None) };
    /// A test's turn, once, right before a snapshot this thread takes, or a
    /// builder ahead's hold of a commit, loads its state
    /// (`Reader::snapshot`, `Reader::pin_at`), or, in a snapshot taken inside
    /// an operation, right after its first look at the store's
    /// (`Reader::move_to`).
    pub(super) static BEFORE_LOAD: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(super) fn after_publish() {
    // Taken out for the call, whose own publishes find nothing.
    let f = AFTER_PUBLISH.with(|b| b.borrow_mut().take());
    if let Some(mut f) = f {
        f();
        AFTER_PUBLISH.with(|b| *b.borrow_mut() = Some(f));
    }
}

#[cfg(test)]
pub(super) fn before_snapshots_load() {
    let f = BEFORE_LOAD.with(|b| b.borrow_mut().take());
    if let Some(f) = f {
        f();
    }
}

/// A look of a snapshot's handle at a word a publish replaces in place,
/// under a pin of its own (`Reader::reach`), given up at the drop.
pub(super) struct Reach<'a>(Option<&'a Reader>);

impl Drop for Reach<'_> {
    #[inline(always)]
    fn drop(&mut self) {
        if let Some(r) = self.0 {
            r.reach_end();
        }
    }
}

impl Reader {
    /// The state the writer last published. Valid for as long as the
    /// borrow of this handle: the writer frees a state only past every
    /// pinned reader, and never under its own handle.
    pub(super) fn state(&self) -> &State {
        debug_assert!(
            self.pin_slot.is_none() || self.depth.get() > 0,
            "the writer reads the state only inside an operation"
        );
        let held = self.held.load(AtomicOrdering::Relaxed);
        let p = if held.is_null() {
            self.shared.state.load(AtomicOrdering::Acquire)
        } else {
            held
        };
        // SAFETY: see above; the pointer is never null after `open`, and a
        // held one is pinned.
        unsafe { &*p }
    }

    /// The watermark the operation in progress walks the live memtable
    /// under; see `Isolation`.
    pub(super) fn wm(&self) -> u64 {
        self.wm.get()
    }

    /// The start of a read: under `Latest` and `Dirty` the handle's slot
    /// pins the epoch, so nothing the read walks is freed under it, the
    /// state is taken once and held for the read, so the writer's next
    /// publish cannot change the segments or the memtables under it
    /// midway, and the watermark is taken; under `Snapshot` all three
    /// were fixed at the snapshot. The writer's own handle pins nothing
    /// and holds nothing: it publishes nothing while a borrow of itself
    /// is out. The guard ends the read.
    ///
    /// The guard is made here, in the caller, of the handle the caller
    /// has, and the start itself answers nothing (`enter`): an operation
    /// begun under a move of the handle's isolation leaves the start by a
    /// jump (`enter_marked`), and a start that answered the guard either
    /// kept the handle across a call for it, a register saved and
    /// restored at every operation's start, or answered what the jump
    /// did, which each caller then took from the answer, an instruction
    /// an operation (`scripts/cost.sh`, read by instruction).
    #[inline(always)]
    pub(super) fn entered(&self) -> Entered<'_> {
        // The start's own guard given up unended: this one ends the
        // operation.
        std::mem::forget(self.enter());
        Entered { r: self }
    }

    /// `entered`'s start, out of line, which answers the guard: of the
    /// jump where the handle was moved (`enter_marked`), and of its own
    /// handle otherwise. A caller may take it from the answer or make it
    /// of the handle it has (`entered`), whichever keeps its registers
    /// as they were before a start could jump.
    #[inline(never)]
    pub(super) fn enter(&self) -> Entered<'_> {
        self.enter_by(1, true)
    }

    /// This handle's slot pinned at the epoch as it stands.
    #[inline(always)]
    fn pin_own(&self) {
        self.lent_by_pin(true);
        self.shared.readers.pin_at(self.own());
    }

    /// `pin_own`'s pin given up.
    #[inline(always)]
    fn unpin_own(&self) {
        self.lent_by_pin(false);
        self.shared.readers.unpin_at(self.own());
    }

    /// A pin of the store's own, in a store under a cipher, counted for the
    /// checked build's question of its waits (`pager::holds_nothing`).
    #[inline(always)]
    fn lent_by_pin(&self, _taken: bool) {
        #[cfg(debug_assertions)]
        if self.pin_slot.is_some() && self.shared.pager.is_some() {
            pager::debug_lent(_taken);
        }
    }

    /// `entered` for one of the writer's own operations (`Db::op`):
    /// deeper by `WRITER_OP`, which is how the handle knows it is in one,
    /// at the cost of the constant it adds and nothing counted beside it.
    /// The writer's handle is never moved (`move_to` is a handle's with a
    /// slot), and its operations take `&mut` of the store, so the one mark
    /// its start can find is that of a cursor its caller forgot
    /// (`std::mem::forget`), beside which it holds what it reads as beside
    /// one that stands (`enter_marked`).
    pub(super) fn enter_writer(&self) -> Entered<'_> {
        debug_assert!(
            self.depth_plain() + 1 + WRITER_OP < ENDED,
            "the writer's operations nested into the marks"
        );
        #[cfg(all(test, target_os = "linux", feature = "cipher"))]
        super::cipher_looks::nested(self.depth_plain() / WRITER_OP + 1);
        self.enter_by(1 + WRITER_OP, false)
    }

    /// An operation's start, `by` deep; `moves` where the handle may
    /// have been moved (`moved`). That, and whether a cursor of a store
    /// under a cipher stands, a nested start asks by the bits `depth`
    /// carries, in the branch only a nested start takes.
    #[inline(always)]
    pub(super) fn enter_by(&self, by: u32, moves: bool) -> Entered<'_> {
        let depth = self.depth.get();
        self.depth.set(depth + by);
        if depth > 0 {
            if depth >= RESTED {
                debug_assert!(moves || depth < MOVED, "the writer's handle is never moved");
                // A jump, and nothing kept across it (`entered`).
                return self.enter_marked(depth & !MARKS);
            }
            return Entered { r: self };
        }
        if self.pin_slot.is_some() {
            // The writer's own: pinned and held, and read as its latest,
            // with no watermark and no log bound.
            self.pin_own();
            let p = self.shared.state.load(AtomicOrdering::Acquire);
            self.held.store(p, AtomicOrdering::Relaxed);
        }
        debug_assert!(moves || self.slot.is_none(), "the writer's own handle");
        if moves && self.slot.is_some() {
            match self.isolation.get() {
                // The state was pinned when the snapshot was taken, and
                // stays so. What a read through it may be lent of the
                // files of a store under a cipher it says at its start
                // and its end, out of line (`paged_begin`, `end_slow`).
                Isolation::Snapshot => {}
                Isolation::Latest => {
                    self.pin_own();
                    let p = self.shared.state.load(AtomicOrdering::Acquire);
                    self.held.store(p, AtomicOrdering::Relaxed);
                    // SAFETY: pinned above, so not freed under this handle.
                    let mem = &unsafe { &*p }.mem;
                    // The log's length, the entry count and the
                    // watermark of one commit: see
                    // `MemTable::committed_at`. The count bounds every
                    // entry the read names, as the length bounds the log
                    // it reads: a snapshot over the table's raw length
                    // named the writer's staged keys, and a scan counted
                    // them against its limit with nothing to emit. Of a
                    // table every handle writes, asked in a jump, and
                    // nothing kept across it (`entered`).
                    if mem.shared.is_some() {
                        return self.enter_shared(mem);
                    }
                    let (log, len, wm) = mem.committed_at();
                    self.log_bound.set(log);
                    self.len_bound.set(len);
                    self.wm.set(wm);
                }
                // A jump, and nothing kept across it (`entered`).
                Isolation::Dirty => return self.enter_dirty(),
            }
        }
        Entered { r: self }
    }

    /// The end of an operation the guard ends (`Entered`, `Op`).
    pub(super) fn leave(&self) {
        self.leave_by(1, true, true);
    }

    /// `leave` for a read that has made the end's look itself, inline,
    /// since the look may change what the read answers (`Entered::finish`).
    pub(super) fn leave_looked(&self) {
        self.leave_by(1, false, true);
    }

    /// `leave` for one of the writer's own operations (`Db::op`), which
    /// stands deeper by `WRITER_OP` so that the handle knows it is in one.
    /// The one mark that can stand then is a forgotten cursor's
    /// (`enter_writer`), which nobody steps: the slot goes on holding from
    /// this operation's start, until the next moves it on.
    ///
    /// No ask to give the forms up stands past it (`Reader::abandon_forms`):
    /// a settle that met one stops short and answers `Ok`, for the pass it
    /// is in to drop what it left unfiled, and in a scan of the writer's
    /// nobody does. Asked where the upkeep is home: one that is lent is the
    /// pass's that has it.
    pub(super) fn leave_writer(&self) {
        debug_assert!(
            self.depth_plain() != 1 + WRITER_OP
                || !self.fs_home()
                || !self.abandon_pending()
                || std::thread::panicking(),
            "forms given up in an operation of the writer's, and not dropped at its end"
        );
        self.leave_by(1 + WRITER_OP, true, false);
    }

    /// An operation's end, `by` deep, with the census's look at an open
    /// window where `census` says it is still to make, and the marks
    /// `depth` may carry asked where `marks` says the end can meet them.
    /// Inlined into each of the three, so none is a test at run time.
    #[inline(always)]
    pub(super) fn leave_by(&self, by: u32, census: bool, marks: bool) {
        let depth = self.depth.get() - by;
        self.depth.set(depth);
        if depth > 0 && !marks {
            return;
        }
        if depth > 0 {
            // The depth read again, by a load of its own: tested on the
            // value just stored, the count was kept in a register for it
            // and every operation's end was a load, a decrement and a
            // store where it had been a decrement in place, two
            // instructions (`scripts/cost.sh`, read by instruction).
            // SAFETY: a read of a field of `self`, which is borrowed;
            // volatile only so that it is a load of its own.
            let depth = unsafe { std::ptr::read_volatile(self.depth.as_ptr()) };
            if depth >= ENDED {
                self.leave_marked(depth, by, census);
            }
            return;
        }
        if self.pin_slot.is_some() {
            self.held
                .store(std::ptr::null_mut(), AtomicOrdering::Relaxed);
            self.unpin_own();
            // The states this operation replaced waited for its own pin;
            // swept now rather than at the next publish, which a writer
            // gone quiet may never make, and which left the frozen
            // memtable a landing replaced held until then.
            if self.shared.retired.len() > 0 {
                self.sweep_retired_states();
            }
            // A form file retired by a settle waits for the same pins, and
            // the writer's next operation is the sweep a store between
            // publishes has; where the guarded sweep below runs, it sweeps
            // these too, on the retry span, since a sweep a reader's pin
            // holds walked the reader table at every operation's end for
            // as long as the pin stood -- a hot-raw release's two files
            // through a whole mix, 2% of E's thread at ten million keys.
            let guarded = (self.opts.forms_to_fit || self.fits_short())
                && self.opts.forms_fit_sweep
                && self.fs_home();
            if !guarded && self.shared.retired_z.len() > 0 {
                self.sweep_retired_z();
            }
            // The snapshots and forms a publish replaced during it, held
            // for the pin just dropped: a pass of scans publishes the
            // snapshots it extends and nothing else sweeps after it, so
            // the last of them waited for the next commit, tens of
            // megabytes at three million keys, beside a budget that
            // counts none of it (`Options::forms_fit_sweep`). Only by a
            // handle that holds its upkeep, as the commit's sweep is: a
            // writer that has lent it leaves the sweeping to the thread
            // that has it.
            if guarded {
                self.sweep_at_leave();
            }
        }
        // Asked in each arm of the handle's test and not before it: the
        // compare is a handle's, whose operation holds its state here, and
        // the writer's has given it up above. The slot's number is read
        // where it is used: kept across the call here, it took a register
        // saved and restored at every operation's end, five instructions.
        if self.slot.is_some() {
            if census
                && self.attn.get() != 0
                && self.attn_open.get() & (ATTN_ENDS | ATTN_LISTS) != 0
                && !self.lists_stand()
            {
                self.leave_slow();
            }
            if self.isolation.get() != Isolation::Snapshot {
                self.held
                    .store(std::ptr::null_mut(), AtomicOrdering::Relaxed);
                self.unpin_own();
            } else if self.snap_owed.get() {
                // A snapshot taken inside this operation: from here its
                // pin is the snapshot's alone.
                if let Some(slot) = self.slot {
                    self.snapshot_settle(slot);
                }
            }
        } else if census && self.attn_open.get() & ATTN_ENDS != 0 {
            // `attn` is not asked: neither bit is open with it zero, and
            // asked in both arms it was loaded before either, an
            // instruction a read.
            debug_assert!(self.attn.get() != 0, "a bit open that is not looked for");
            self.leave_slow();
        }
    }

    /// The slow half of a read's end, behind the two bytes
    /// (`Entered::finish`): the outermost operation's (`leave_slow`),
    /// where it has anything to do, and, in a store under a cipher, what
    /// the read's answer is to be -- the failure a file of the store has
    /// met, if one has (`pager::Pager::check`). A chunk that fails its tag
    /// reads as bytes that are not there, which to the index is a key that
    /// is not there, and an answer built on that is not one to give, at
    /// any depth.
    ///
    /// The answer goes through here and comes back: asked for a verdict
    /// alone and left to replace the answer itself, the read's end cost a
    /// plain store's read three instructions for a branch it never takes.
    #[inline(never)]
    pub(super) fn end_slow<T: Answer>(&self, r: Result<T>) -> Result<T> {
        // By the depth, cursors and all, and not by `outermost`: beside a
        // cursor the count open and the lists are the cursor's, which its
        // own end looks to, and the slot's word is `RESTED`'s to put back.
        if self.depth_plain() == 1
            && (self.page_snap.get() || self.attn_open.get() & (ATTN_COUNTING | ATTN_LISTS) != 0)
        {
            self.zcensus_walked(r.as_ref().map_or(0, Answer::keys));
            self.leave_slow();
        }
        self.stands(r)
    }

    /// `r`, or the failure of the store's that no answer stands beside: a
    /// piece of its key sections', or a file's under its cache.
    #[inline(always)]
    pub(super) fn stands<T>(&self, r: Result<T>) -> Result<T> {
        // A handle of a store whose open left pieces of its key sections to
        // its reads: the answer is the damage where a piece of this store's
        // failed, and the bit goes once none is left (`lazy_end`).
        let r = if self.attn.get() & ATTN_LAZY != 0 {
            self.lazy_end(r)
        } else {
            r
        };
        match self.shared.pager.as_ref() {
            Some(p) => p.check().and(r),
            None => r,
        }
    }

    /// The slow half of the outermost operation's end, behind the two
    /// bytes: the census's note of a window still counting, and, in a
    /// store under a cipher, a snapshot's handle saying that it holds
    /// nothing of a file again (`Slot::page`), pinned as it is for its
    /// life. Only where its read said that it held something
    /// (`paged_begin`), which the slot's own word says.
    #[inline(never)]
    pub(super) fn leave_slow(&self) {
        // A cursor that stands may walk by the lists still.
        if self.attn_open.get() & ATTN_LISTS != 0
            && self.cursors.get() == 0
            && self.fs().log_gen.get() != self.state().gen
        {
            self.lists_end();
        }
        if self.attn.get() & ATTN_CENSUS != 0 && self.attn_open.get() & ATTN_COUNTING != 0 {
            self.zcensus_end();
        }
        if self.page_snap.get()
            && self.slot.is_some()
            && !self.shared.readers.page_is_idle_at(self.own())
        {
            self.shared.readers.page_idle_at(self.own());
        }
        self.lists_looked();
    }

    /// This handle keeps an order of the unsealed keys from here
    /// (`ATTN_LISTS`).
    pub(super) fn keeps_list(&self) {
        if self.slot.is_some() {
            self.attn.set(self.attn.get() | ATTN_LISTS);
            self.attn_open.set(self.attn_open.get() | ATTN_LISTS);
            self.lists_looked();
        }
    }

    /// What the next end is to compare with (`Reader::lists_at`), once this
    /// one's look is made: the state in hand, where the lists are all there
    /// is to look at and no cursor held it off them (`Reader::leave_slow`).
    fn lists_looked(&self) {
        let open = self.attn_open.get() & (ATTN_ENDS | ATTN_LISTS);
        self.lists_at
            .set(if open == ATTN_LISTS && self.cursors.get() == 0 {
                self.state().gen
            } else {
                LISTS_LOOK
            });
    }

    /// Whether the outermost operation of a handle, at its end, read the
    /// state the handle's lists were last looked over at, and has nothing
    /// else to look at (`Reader::lists_at`).
    #[inline(always)]
    fn lists_stand(&self) -> bool {
        let held = self.held.load(AtomicOrdering::Relaxed);
        debug_assert!(!held.is_null(), "an operation of a handle holds its state");
        // SAFETY: the operation in progress holds the state pinned.
        let stand = unsafe { &*held }.gen == self.lists_at.get();
        debug_assert!(
            !stand || self.attn_open.get() & ATTN_ENDS == 0,
            "an end with more than the lists to look at"
        );
        stand
    }

    /// The end of the outermost operation over a state published since the
    /// orders of the unsealed keys this handle keeps were made: the
    /// handle's note moves to it as its next scan's log read would move it
    /// (`log_moved`), which keeps of them what stands there and drops the
    /// rest, the copies of the tables that have landed with it. Left to
    /// the next scan, a handle that made none held whole tables' copies
    /// for its life.
    ///
    /// The tables carried are given the bounds of the pieces landed since,
    /// which walks files of the store (`carry_tables`), and the slot may say
    /// that it holds nothing: of a snapshot's handle whose read has said so
    /// at its end and moved to another snapshot, and of one with a cursor
    /// that ends without a walk (`RESTED`). It holds from here, and says
    /// again what it did with the operation's end (`leave_slow`,
    /// `leave_marked`).
    #[cold]
    #[inline(never)]
    fn lists_end(&self) {
        if attn_paged(self.attn.get()) && self.shared.readers.page_is_idle_at(self.own()) {
            self.shared.readers.page_back_at(self.own());
        }
        self.log_moved(self.state());
        if self.fs().scan_keys.borrow().is_none() && self.fs().nested_keys.borrow().is_none() {
            self.attn.set(self.attn.get() & !ATTN_LISTS);
            self.attn_open.set(self.attn_open.get() & !ATTN_LISTS);
        }
    }

    /// The cipher's half of an operation's start, for the outermost read
    /// of a store under one, where there is anything to do (`begin_slow`):
    /// a snapshot's handle says from where it may be lent anything
    /// (`Slot::page`), and where the cache the store reads through is far
    /// past its budget (`pager::Pager::swamped`) the read waits a little
    /// for it first, holding nothing. Far past, and not at the line the
    /// store's own work waits at (`crowded`): a read waited there too at
    /// first, and every scan of a pass beside a merge slept through the
    /// merge's overshoot.
    #[cold]
    #[inline(never)]
    pub(super) fn paged_begin(&self, p: &pager::PagerRef, snap: bool) {
        let slot = self.slot.or(self.pin_slot);
        let Some(_) = slot else {
            return;
        };
        // A handle that is not a snapshot's holds from its pin, which its
        // slot's word has to leave to say: a word left at "nothing" by a
        // snapshot since released would have the cache give back under
        // this read.
        debug_assert!(
            snap || !self.shared.readers.page_is_idle_at(self.own()),
            "a read begins with its slot saying it holds nothing"
        );
        let idle = self.shared.readers.page_is_idle_at(self.own());
        if p.swamped() {
            if !idle {
                self.shared.readers.page_idle_at(self.own());
            }
            p.breathe_swamped();
            self.shared.readers.page_back_at(self.own());
        } else if idle {
            self.shared.readers.page_back_at(self.own());
        }
    }

    /// A handle's two bytes with the cipher's bit, where its store is
    /// under one: at each constructor's end.
    pub(super) fn paged_bits(mut self) -> Reader {
        let bits = self.shared.attn_bits.load(AtomicOrdering::Relaxed);
        if bits != 0 {
            *self.attn.get_mut() |= bits;
            self.attn_open.set(self.attn_open.get() | bits);
        }
        self
    }

    /// The writer's own handle, after `paged_bits`: in a store under a
    /// cipher its fills' looks are rests, and so are the understudy's,
    /// which is lent the same forms (`REST_HERE`).
    pub(super) fn writer_rests(mut self) -> Reader {
        if attn_paged(self.attn.get()) {
            self.looks = LOOKS_WRITER_RESTS;
            self.fs().abandoned.set(REST_HERE);
        }
        self
    }

    /// The forms' word for no ask to give them up (`FormsState::abandoned`).
    pub(super) fn not_asked(&self) -> u64 {
        if attn_paged(self.attn.get()) {
            REST_HERE
        } else {
            u64::MAX
        }
    }

    /// The blocks between two looks of a fill, as a mask of the block's
    /// number: sixty-four, and every block under a cipher, where the look
    /// is the fill's rest (`build_rest`) and sixty-four blocks built
    /// between two rests were sixty-four blocks' records the cache could
    /// not give back.
    pub(super) fn look_mask(&self) -> usize {
        if attn_paged(self.attn.get()) {
            0
        } else {
            63
        }
    }

    /// The census's hook at an operation's start (`ZWindow`): under the
    /// raw gate any window in progress is abandoned, since the census is
    /// FITS's to stop and a window across the gate's change would be of
    /// two forms; otherwise a window due to close is closed, one is opened
    /// where none is, and the operation is counted by its class. The
    /// handle's outermost operation alone: one begun inside it is part of
    /// it (`zcensus_outermost`).
    #[inline(always)]
    pub(super) fn zcensus_begin(&self, scan: bool) -> bool {
        self.read_begins::<false>(scan)
    }

    /// `zcensus_begin` of a read that may be a `CURSOR`'s making.
    #[inline(always)]
    pub(super) fn read_begins<const CURSOR: bool>(&self, scan: bool) -> bool {
        // The flag, the open word and the gate inlined into the operation
        // and the rest out of line: grown past what the compiler inlines,
        // the whole hook cost a read through the form seventeen
        // instructions of call and prologue under `Always`, counted, for a
        // flag that said no. The gate is asked here and not only out of
        // line, since FITS is the in-memory regime and the raw gate is
        // what every read under it finds: behind the flag alone a store
        // under `Auto` with nothing to count paid the call and the window's
        // copy out of its cell on every read, 56 instructions of a read's
        // 830 by callgrind, and the end's hook 38 more. Under the raw gate
        // the slow path is entered only to abandon a window still open
        // from a gate that has changed.
        //
        // The answer is the cipher's (`paged_begin`): whether this is the
        // outermost read of a store under one, which a scan asks so as to
        // walk with rests where it is long. Behind the same two bytes, so
        // a store under none is asked nothing more than it was; and never
        // yes in a build without the cipher, so that a scan there holds no
        // arm for it, whose call alone cost a scan nine instructions of
        // moves about its registers.
        self.looks_at_start() && self.begin_slow::<CURSOR>(scan) && cfg!(feature = "cipher")
    }

    /// Whether an operation has anything to look at as it starts
    /// (`begin_slow`): a kept list is its end's alone (`ATTN_LISTS`).
    #[inline(always)]
    pub(super) fn looks_at_start(&self) -> bool {
        self.attn.get() & !ATTN_LISTS != 0
            && (self.attn_open.get() & !ATTN_LISTS != 0 || self.shared.zgate.word() != ZGATE_RAW)
    }

    /// The slow half of an operation's start: the cipher's, whose answer
    /// this is -- whether this is the outermost read of a store under one
    /// (`paged_begin`) -- and the census's. A `CURSOR`'s, in a store under
    /// a cipher, marks the depth for as long as cursors stand (`RESTED`).
    #[inline(never)]
    pub(super) fn begin_slow<const CURSOR: bool>(&self, scan: bool) -> bool {
        // A read inside another holds what that one does, and neither
        // waits nor says anything; and the outermost has nothing to say
        // but for a snapshot's handle or a cache far past its budget,
        // which two loads tell.
        let mut outer = false;
        if attn_paged(self.attn.get()) {
            if self.outermost() {
                outer = true;
                if let Some(p) = self.shared.pager.as_ref() {
                    let snap = self.page_snap.get();
                    if snap || p.swamped() {
                        self.paged_begin(p, snap);
                    }
                    #[cfg(debug_assertions)]
                    if !snap && self.slot.is_some() {
                        debug_assert!(
                            !self.shared.readers.page_is_idle_at(self.own()),
                            "a read begins with its slot saying it holds nothing"
                        );
                    }
                }
            } else {
                debug_assert!(
                    self.slot.or(self.pin_slot).is_none()
                        || !self.shared.readers.page_is_idle_at(self.own()),
                    "a read inside another with its slot saying it holds nothing"
                );
            }
            if CURSOR && self.slot.or(self.pin_slot).is_some() {
                self.depth.set(self.depth.get() | RESTED);
            }
            // Every read of a store under a cipher comes here, for the
            // cipher's looks, so the census is asked here what the inline
            // test asks it for a store in the clear: a window open on the
            // handle, or the gate away from raw. Called for every read, it
            // was twenty-three instructions a point read in memory, where
            // the controller is in FITS and the call returns at once.
            if self.attn.get() & ATTN_CENSUS != 0
                && (self.attn_open.get() & ATTN_OPEN != 0 || self.shared.zgate.word() != ZGATE_RAW)
            {
                self.zcensus_begin_slow(scan);
            }
            return outer;
        }
        if self.attn.get() & ATTN_CENSUS != 0 {
            self.zcensus_begin_slow(scan);
        }
        outer
    }

    #[inline(never)]
    pub(super) fn zcensus_begin_slow(&self, scan: bool) {
        // An operation begun inside another -- a read in a scan's
        // callback, a read while a cursor stands -- is the outermost
        // one's, as its end is (`leave_slow`): counted, it was an
        // operation with a start and no end, and where it was stamped the
        // outermost's stamp was taken again at its start, so that the
        // outermost's end read the span since the last operation inside
        // it and the window divided that by all of them.
        // It wakes the segment work first, as any read does: a job of reads
        // beside one standing cursor is all the controller may hear of.
        if self.shared.idle_asleep.0.load(AtomicOrdering::Relaxed) {
            self.wake_idle_work();
        }
        if !self.zcensus_outermost() {
            return;
        }
        let gate = self.shared.zgate.load();
        // The writer's reads are counted while the controller decides, under
        // the census gate, and not while the form serves: the exits read
        // the handles' windows as they did before the writer's were counted,
        // and the count on every read cost the writer's mixes after the
        // install a twentieth to a quarter (`Options::zpages_writer_census`).
        if gate == zselect::GATE_RAW || (gate == zselect::GATE_Z && self.slot.is_none()) {
            // Under the raw gate the window in progress is abandoned, and
            // the footprint with it: nothing else is asked here, and the
            // window itself is not read, since FITS is the in-memory regime
            // and an operation under it reaches this only with a window to
            // abandon.
            if self.attn_open.get() & ATTN_OPEN != 0 {
                self.attn_open
                    .set(self.attn_open.get() & !(ATTN_OPEN | ATTN_COUNTING));
                self.zfootprint_track(false);
            }
            return;
        }
        let mut w = self.zwin.get();
        // E2's footprint: kept while the form serves and dropped, with the
        // word the tick reads, when it stops.
        self.zfootprint_track(gate == zselect::GATE_Z);
        if self.attn_open.get() & ATTN_OPEN != 0 {
            let ticks = self
                .shared
                .z
                .ticks
                .load(AtomicOrdering::Relaxed)
                .wrapping_sub(w.tick);
            if w.down == 0 || ticks >= ZWINDOW_TICKS {
                self.zwindow_close(&mut w, gate);
            }
        }
        if self.attn_open.get() & ATTN_OPEN == 0 {
            self.zwindow_open(&mut w, gate);
        }
        w.scan = scan;
        if scan {
            w.scans += 1;
        } else {
            w.reads += 1;
        }
        w.down -= 1;
        // The head's operations are stamped every one, and one in
        // `ZBUSY_STRIDE` of the tail's, drawn (`zdrawn`). A stamped
        // operation's thread's faults are read here and again at its end,
        // outside the two clocks' spans (`zstamp`).
        w.tail = w.head == 0;
        w.counting = if w.tail {
            let drawn = zdrawn(&mut w.draw, ZBUSY_STRIDE);
            w.sampled[usize::from(scan)] += u32::from(drawn);
            drawn
        } else {
            w.head -= 1;
            w.hops[usize::from(scan)] += 1;
            true
        };
        if w.counting {
            w.f0 = self.zcensus_faults().unwrap_or(u64::MAX);
            (w.c0, w.t0) = zstamp();
        }
        // A test's faults for this operation fall inside it: past the
        // reading at its start, whether it is stamped or not.
        if let Some(i) = self.opts.inject() {
            i.take_faults();
        }
        if w.counting {
            self.attn_open.set(self.attn_open.get() | ATTN_COUNTING);
            self.lists_at.set(LISTS_LOOK);
        } else {
            self.attn_open.set(self.attn_open.get() & !ATTN_COUNTING);
        }
        self.zwin.set(w);
    }

    /// Whether the operation that asks is the handle's outermost, at its
    /// start: a caller's, one deep, or one the writer's own operation
    /// makes, a conditional write's read, which stands deeper than any
    /// read in a callback does and under which no caller's callback runs
    /// (`WRITER_OP`). By the depth less its marks, which stand above
    /// `WRITER_OP`: a rest or a moved view makes no read the outermost.
    #[inline]
    pub(super) fn zcensus_outermost(&self) -> bool {
        let depth = self.depth_plain();
        depth == 1 || depth > WRITER_OP
    }

    /// The segment work woken from its sleep with no deadline
    /// (`Maint::fall_asleep`) by a read under the census, which found the raw
    /// gate's mark of it (`ZGate::sleep`) or reads the slow half under any
    /// other gate: the one that takes the flag down unparks the thread, so
    /// that the controller's steps follow the reads again; the reads after
    /// it find the raw gate and pay nothing.
    #[cold]
    #[inline(never)]
    pub(super) fn wake_idle_work(&self) {
        if self
            .shared
            .idle_asleep
            .0
            .swap(false, AtomicOrdering::SeqCst)
        {
            self.shared.zgate.wake();
            IdleCounts::add(&self.shared.idle.read_wakes);
            if let Some(t) = self.shared.maint_thread.get() {
                t.unpark();
            }
        }
    }

    /// The census's hook at an operation's end: the operation's wall goes
    /// onto the window's busy wall, its thread's CPU onto the window's
    /// CPU and its thread's major faults onto the window's faults, its
    /// class's, by what the start read (`zstamp`, `zcensus_faults`). Called
    /// behind the flag
    /// and the stamp word, which the begin hook sets for the operations
    /// the stride stamps and for no other.
    #[inline(never)]
    pub(super) fn zcensus_end(&self) {
        let mut w = self.zwin.get();
        debug_assert!(w.counting);
        let (cpu, wall, f1) = self.zcensus_since(w.c0, w.t0);
        // The operation that ends is the handle's outermost: one begun
        // inside it began nothing of the census's (`zcensus_outermost`).
        let (h, c) = (usize::from(w.tail), usize::from(w.scan));
        w.busy[h] = w.busy[h].saturating_add(wall.as_nanos().min(u64::MAX as u128) as u64);
        w.opcpu[h][c] = w.opcpu[h][c].saturating_add(cpu);
        // The operation's faults: its thread's at its end less its
        // thread's at its start, one thread's, since an operation holds
        // the handle from the one to the other. Unread at either end, the
        // window has a stamped operation whose faults nobody knows.
        match f1 {
            Some(f1) if w.f0 != u64::MAX => {
                let flt = f1.saturating_sub(w.f0);
                w.opflt[h][c] = w.opflt[h][c].saturating_add(flt);
                if flt > 0 && !w.scan {
                    let wall = wall.as_nanos().min(u64::MAX as u128) as u64;
                    let waited = match self.opts.inject().and_then(|i| i.fault_cost()) {
                        Some(cost) => flt.saturating_mul(cost.as_nanos() as u64),
                        None => wall.saturating_sub(cpu),
                    };
                    w.rwait[h] = w.rwait[h].saturating_add(waited);
                }
            }
            _ => w.lost = true,
        }
        w.counting = false;
        self.attn_open.set(self.attn_open.get() & !ATTN_COUNTING);
        self.zwin.set(w);
    }

    /// The operation just begun, a cursor's, stands idle in its caller's
    /// hands from here: its stamps are read up to now, and it is stamped
    /// again for each page it walks (`zcensus_again`), so that what the
    /// caller does between two values is no wait on a fault. Whether the
    /// census stamps it at all: not one made inside another operation,
    /// whose stamps stand.
    #[inline]
    pub(super) fn zcensus_lapse(&self) -> bool {
        let stamped = self.attn_open.get() & ATTN_COUNTING != 0 && self.zcensus_outermost();
        if stamped {
            self.zcensus_end();
        }
        stamped
    }

    /// A lapsed operation's work goes on (`zcensus_lapse`): its thread's
    /// faults and the two clocks read afresh, for the next end to add.
    #[inline(never)]
    pub(super) fn zcensus_again(&self) {
        let mut w = self.zwin.get();
        w.f0 = self.zcensus_faults().unwrap_or(u64::MAX);
        w.counting = true;
        self.attn_open.set(self.attn_open.get() | ATTN_COUNTING);
        (w.c0, w.t0) = zstamp();
        self.zwin.set(w);
    }

    /// The keys the census's operation in progress walked, as it ends, or
    /// as a cursor's page does (`Cursor::fill`): a stamped scan's, onto its window's sums (`ZWindow::skeys`), and no
    /// other's, so that they are of the operations their faults are.
    #[inline(never)]
    pub(super) fn zcensus_walked(&self, keys: u64) {
        if keys > 0 && self.attn_open.get() & ATTN_COUNTING != 0 {
            let mut w = self.zwin.get();
            let h = usize::from(w.tail);
            w.skeys[h] = w.skeys[h].saturating_add(keys);
            self.zwin.set(w);
        }
    }

    /// The slot the census's words go to: a handle's own, or the writer's
    /// engine slot where its reads are counted
    /// (`Options::zpages_writer_census`).
    #[inline]
    pub(super) fn zcensus_slot(&self) -> Option<usize> {
        self.slot
            .or(self.pin_slot.filter(|_| self.attn.get() & ATTN_CENSUS != 0))
    }

    /// The thread's major faults, from the seam where a test injects them
    /// and from the platform otherwise; `None` where the one asked has
    /// none, and a window with a stamped operation unread is dropped as
    /// moved.
    pub(super) fn zcensus_faults(&self) -> Option<u64> {
        match self.opts.inject() {
            Some(i) => i.faults(),
            None => zfile::thread_major_faults(),
        }
    }

    /// The thread's time on a core and the wall since the stamp of `c0` and
    /// `t0` (`zstamp`), from the seams where a test gives them, and the
    /// thread's faults as they stand after both.
    #[inline(always)]
    pub(super) fn zcensus_since(
        &self,
        c0: u64,
        t0: std::time::Instant,
    ) -> (u64, std::time::Duration, Option<u64>) {
        let (c1, t1) = zstamp();
        let faults = self.zcensus_faults();
        let cpu = match self.opts.inject().and_then(|i| i.op_cpu()) {
            Some(d) => d.as_nanos().min(u64::MAX as u128) as u64,
            None => c1.saturating_sub(c0),
        };
        let wall = match self.opts.inject().and_then(|i| i.op_wall()) {
            Some(d) => d,
            None => t1.saturating_duration_since(t0),
        };
        (cpu, wall, faults)
    }

    /// Opens a window at this operation.
    pub(super) fn zwindow_open(&self, w: &mut ZWindow, gate: u8) {
        let now = std::time::Instant::now();
        self.attn_open.set(self.attn_open.get() | ATTN_OPEN);
        if let Some(n) = self.opts.inject().and_then(|i| i.window_ops()) {
            w.n = n.clamp(ZWINDOW_MIN, ZWINDOW_MAX);
        }
        w.down = w.n;
        w.head = if w.n >= ZBUSY_SAMPLED_FROM {
            ZBUSY_HEAD
        } else {
            w.n
        };
        w.hops = [0; 2];
        w.sampled = [0; 2];
        w.reads = 0;
        w.scans = 0;
        w.gate = gate;
        w.tick = self.shared.z.ticks.load(AtomicOrdering::Relaxed);
        w.commit = (self.state().gen, self.mem().committed_log());
        w.lost = false;
        w.skeys = [0; 2];
        w.opened = now;
        w.busy = [0; 2];
        w.opcpu = [[0; 2]; 2];
        w.opflt = [[0; 2]; 2];
        w.rwait = [0; 2];
        w.t0 = now;
    }

    /// The footprint kept or dropped as the form starts or stops serving
    /// this handle: a switch of the memo's bitmap, and the slot's word
    /// cleared with it, since the tick sums the words. Begun again where
    /// the form stopped and started while the handle read nothing.
    #[inline]
    pub(super) fn zfootprint_track(&self, on: bool) {
        let stretch = self.shared.zgate.stretch();
        if self.zmemo.tracking() == on && (!on || self.zmemo.stretch() == stretch) {
            return;
        }
        self.zmemo.track(false);
        if on {
            self.zmemo.set_stretch(stretch);
            self.zmemo.track(true);
        }
        if !on && self.zcensus_slot().is_some() {
            self.own().zcpages.store(0, AtomicOrdering::Relaxed);
        }
    }

    /// Closes the window before this operation: its sums onto the slot's
    /// census words if it counted. The
    /// next window's length is this one's resized toward
    /// `ZWINDOW_TARGET` of wall.
    pub(super) fn zwindow_close(&self, w: &mut ZWindow, gate: u8) {
        self.attn_open.set(self.attn_open.get() & !ATTN_OPEN);
        let Some(_) = self.zcensus_slot() else {
            return;
        };
        let s = self.own();
        let bump = |c: &AtomicU64, n: u64| {
            c.store(
                c.load(AtomicOrdering::Relaxed).saturating_add(n),
                AtomicOrdering::Relaxed,
            )
        };
        let wall = w.opened.elapsed();
        let ops = u64::from(w.reads) + u64::from(w.scans);
        if ops > 0 {
            let target = ZWINDOW_TARGET.as_nanos() as f64;
            let scaled = f64::from(w.n) * target / (wall.as_nanos() as f64).max(1.0);
            w.n = (scaled as u32).clamp(ZWINDOW_MIN, ZWINDOW_MAX);
        }
        let moved = gate != w.gate || w.lost;
        if moved {
            bump(&s.zcmoved, 1);
            return;
        }
        // A window with no operation has nothing read and counts for
        // nothing; one with any has its first stamped (`ZBUSY_HEAD`).
        if ops == 0 {
            return;
        }
        // A sum over `of` stamped operations, scaled to the `to`
        // operations they stand for where the draws skipped some.
        let scale = |sum: u64, to: u64, of: u64| {
            if of > 0 && of < to {
                (u128::from(sum) * u128::from(to) / u128::from(of)).min(u128::from(u64::MAX)) as u64
            } else {
                sum
            }
        };
        // The tail's operations, by class and together, and its stamps:
        // what the window began less its head. The window's stamps are
        // the head's operations and the tail's stamps.
        let tops = [
            u64::from(w.reads - w.hops[0]),
            u64::from(w.scans - w.hops[1]),
        ];
        let tail = tops[0] + tops[1];
        let drawn = u64::from(w.sampled[0]) + u64::from(w.sampled[1]);
        let stamped = u64::from(w.hops[0]) + u64::from(w.hops[1]) + drawn;
        // By class, the operations and their faults: the head's, which
        // are read every one, and the tail's where the draws stamped any
        // of the class, its stamps' faults scaled to its operations. A
        // class's operations in a tail that stamped none of them have no
        // faults read and count for nothing; the window counts for the
        // rest, and is of both classes and counts for one where a class
        // had operations and none of them read.
        let by_class = |c: usize| {
            let of = u64::from(w.sampled[c]);
            let (n, flt) = if of == 0 {
                (0, 0)
            } else {
                (tops[c], scale(w.opflt[1][c], tops[c], of))
            };
            (u64::from(w.hops[c]) + n, w.opflt[0][c].saturating_add(flt))
        };
        let (rops, rflt) = by_class(0);
        let (sops, sflt) = by_class(1);
        // The keys the counted scans walked, as their faults.
        let drawn_scans = u64::from(w.sampled[1]);
        let skeys = w.skeys[0].saturating_add(scale(w.skeys[1], tops[1], drawn_scans));
        let partial = (w.reads > 0 && rops == 0) || (w.scans > 0 && sops == 0);
        // The handle's scans ask ahead from here on where this window's
        // scans, as it counted them, took a fault in `ZSCAN_AHEAD_PER` or
        // more, and ask nothing where they took fewer; a window that
        // counted no scan says nothing of them, and the word stands.
        if sops > 0 {
            self.zmemo
                .set_ahead(sflt.saturating_mul(ZSCAN_AHEAD_PER) >= sops);
        }
        // The stamped operations' sums over the window: the head's, and
        // the tail's scaled to its operations where the draws skipped
        // some. Their wall, their CPU and their faults alike, which are
        // of the same operations and so of the same span. The tail is
        // scaled of both classes together: a draw takes an operation
        // whatever its class, so the sum of the tail's stamps over their
        // count is the tail's mean, where a class with a few operations
        // and no stamp among them would have no mean of its own.
        let whole = |head: u64, of_tail: u64| head.saturating_add(scale(of_tail, tail, drawn));
        let both = |x: &[u64; 2]| x[0].saturating_add(x[1]);
        let flt = whole(both(&w.opflt[0]), both(&w.opflt[1]));
        // The CPU of the window's operations, and of nothing their thread
        // did between them: read over the window whole, it was the
        // caller's work too, and a store inside a server, whose query is
        // tens of microseconds around a read of one, priced a read that
        // hit at the query and a fault at nothing, the busy wall less a
        // CPU that was mostly not its own.
        let cpu = whole(both(&w.opcpu[0]), both(&w.opcpu[1]));
        // The busy wall, or, under the seam's price of a fault, what the
        // operations would have spent faulting at that price.
        let busy = match self.opts.inject().and_then(|i| i.fault_cost()) {
            Some(cost) => {
                cpu.saturating_add(flt.saturating_mul(cost.as_nanos().min(u64::MAX as u128) as u64))
            }
            None => whole(w.busy[0], w.busy[1]),
        };
        if partial {
            bump(&s.zcmixed, 1);
        }
        bump(&s.zcreads, rops);
        bump(&s.zcrflt, rflt);
        bump(&s.zcscans, sops);
        bump(&s.zcsflt, sflt);
        bump(&s.zcskeys, skeys);
        bump(&s.zcwindows, 1);
        bump(&s.zcstamped, stamped);
        if gate == zselect::GATE_Z {
            // The files a merge or a conversion has replaced since the last
            // look are no part of what the handle reads now.
            self.zmemo.footprint_of(self.state().gen, || {
                self.segs()
                    .iter()
                    .filter_map(|s| s.z.get())
                    .map(|z| z.id())
                    .collect()
            });
            s.zcpages.store(
                footprint_word(self.zmemo.stretch(), self.zmemo.footprint_pages()),
                AtomicOrdering::Relaxed,
            );
        }
        if (self.state().gen, self.mem().committed_log()) != w.commit {
            bump(&s.zccommit, 1);
        } else {
            bump(&s.zcfwall, busy);
            bump(&s.zcfcpu, cpu);
            bump(&s.zcfflt, flt);
        }
        // No price of a fault is read off reads a commit ran beside, but
        // what those that faulted waited is what they waited.
        let waited = w.rwait[0].saturating_add(scale(w.rwait[1], tops[0], u64::from(w.sampled[0])));
        if waited > 0 {
            zfile::ZEvents::add(&self.shared.z.read_waits, waited);
        }
        // The least CPU an operation took, by class: the class's stamps'
        // CPU over their count, which is the window's CPU over its
        // operations where it is of one class.
        for scan in [false, true] {
            let c = usize::from(scan);
            let (n, cpu) = (
                w.hops[c] + w.sampled[c],
                w.opcpu[0][c].saturating_add(w.opcpu[1][c]),
            );
            if n == 0 || cpu == 0 {
                continue;
            }
            let per = cpu as f64 * 1e-9 / f64::from(n);
            let word = match (gate == zselect::GATE_Z, scan) {
                (false, false) => &s.zchit,
                (false, true) => &s.zchitscan,
                (true, false) => &s.zcz,
                (true, true) => &s.zczscan,
            };
            let least = f64::from_bits(word.load(AtomicOrdering::Relaxed));
            if least == 0.0 || per < least {
                word.store(per.to_bits(), AtomicOrdering::Relaxed);
            }
        }
    }

    /// What this handle's reads see of the writer's work; `Latest` to
    /// begin with. Setting it releases a snapshot held. Called on a `Db`,
    /// whose reads are the writer's own and see all it wrote, this does
    /// nothing: take a handle (`Db::reader`).
    ///
    /// `Isolation::Snapshot` takes the snapshot at this call, not at the next
    /// read, as `snapshot` does. Set to the isolation the handle already
    /// reads under, it changes nothing, but for `Snapshot`, which lets the
    /// one held go and takes a new one.
    ///
    /// Changed from inside an operation of this handle's -- a read's
    /// callback, or while a cursor stands -- it is the isolation of every
    /// read begun after the call. Those inside the operation read the store
    /// as a read begun at the call would have. The operation in progress
    /// goes on as it began, and so do the reads inside it where the call
    /// changed nothing.
    pub fn set_isolation(&self, isolation: Isolation) {
        if self.slot.is_none() {
            // The writer's own handle reads its own writes, always.
            return;
        }
        if self.isolation_now() == Isolation::Snapshot {
            self.release();
        }
        // A snapshot is taken, pinned and held, as `snapshot` takes it: set
        // as a bare word it said `Snapshot` over no pin and no state held,
        // and the handle's reads walked the writer's latest state unpinned.
        if isolation == Isolation::Snapshot {
            self.snapshot();
            return;
        }
        if self.depth.get() > 0 {
            if isolation != self.isolation_now() {
                self.move_to(isolation);
            }
            return;
        }
        self.isolation_to(self.held_as(isolation));
        self.asked.set(isolation);
    }

    /// What a read under `asked` is held to: that, but in a store that takes
    /// each write by itself (`Atomicity::Write`), where nothing is staged, a
    /// read under `Isolation::Latest` is held to every write made, as one
    /// under `Isolation::Dirty` is. The handle keeps what was asked beside it
    /// (`isolation_now`), so no read of any store asks which it is in.
    #[inline]
    pub(super) fn held_as(&self, asked: Isolation) -> Isolation {
        if asked == Isolation::Latest && self.opts.atomicity == Atomicity::Write {
            Isolation::Dirty
        } else {
            asked
        }
    }

    /// What a read of this handle sees now (`set_isolation`).
    pub fn isolation(&self) -> Isolation {
        self.isolation_now()
    }

    /// The isolation the handle's caller last asked for: the handle's, or
    /// the one a call inside the operation in progress moved it to
    /// (`moved`).
    #[inline]
    pub(super) fn isolation_now(&self) -> Isolation {
        let asked = self.asked.get();
        debug_assert!(
            self.held_as(asked)
                == match self.moved.get() {
                    Some(to) => to.isolation,
                    None => self.isolation.get(),
                },
            "the isolation asked is the move's, or the handle's"
        );
        asked
    }

    /// What the handle reads under now, out of its cells.
    pub(super) fn view(&self) -> View {
        View {
            isolation: self.isolation.get(),
            held: self.held.load(AtomicOrdering::Relaxed),
            log: self.log_bound.get(),
            len: self.len_bound.get(),
            wm: self.wm.get(),
        }
    }

    pub(super) fn set_view(&self, v: View) {
        self.isolation_to(v.isolation);
        self.held.store(v.held, AtomicOrdering::Relaxed);
        self.log_bound.set(v.log);
        self.len_bound.set(v.len);
        self.wm.set(v.wm);
    }

    /// The handle's own isolation set to `to`, every change of it made
    /// here. Out of `Dirty`, the handle's forms are past where its reads
    /// read from here (`forms_past`).
    #[inline(always)]
    pub(super) fn isolation_to(&self, to: Isolation) {
        if self.isolation.get() == Isolation::Dirty && to != Isolation::Dirty {
            self.forms_past();
        }
        self.isolation.set(to);
    }

    /// The handle leaves `Dirty` for a view a commit bounds: what its
    /// block cache and its scan snapshot hold, and how far it says it
    /// read the log for them (`FormsState::log_seen`), are dropped at its
    /// next read of the log, which reads the log again from its start
    /// (`log_behind`).
    ///
    /// A read under `Dirty` is held to the last write logged where it
    /// begins (`MemTable::written_at`), and its watermark may take in the
    /// write after that one where both are of one key: a block it builds
    /// then holds a write past the position the forms name, and a commit
    /// that comes to end at that position does not hold it. Over a shared
    /// table it is held to nothing, and a block it builds after its
    /// callback holds every write made by then.
    ///
    /// Said where the isolation changes, outside every read's walk, and
    /// taken at the log's read (`sync_log`), which finds the forms ahead
    /// of any position it reads to: no read under one isolation pays for
    /// it. Out of line, as every change of isolation is.
    #[cold]
    #[inline(never)]
    pub(super) fn forms_past(&self) {
        if self.slot.is_some() {
            self.fs().log_seen.set(usize::MAX);
        }
    }

    /// The handle's caller moves what its reads see to `isolation`, from
    /// inside one of the handle's operations: the store as a read begun
    /// here under `isolation` would take it (`enter_by`), kept beside the
    /// operation in progress, which reads on under what it took
    /// (`moved`).
    ///
    /// The handle's cells are the operation's for its length. The move
    /// was once written into them where it was asked: a snapshot taken in
    /// a scan's callback gave the scan another state and another
    /// watermark for the rest of its walk, and a release left it the
    /// writer's latest state under the snapshot's watermark, as it left
    /// every read made after it inside the callback.
    #[cold]
    #[inline(never)]
    pub(super) fn move_to(&self, isolation: Isolation) {
        debug_assert!(self.slot.is_some() && self.depth.get() > 0);
        // A state published since the snapshot the operation may have begun
        // under, which the snapshot's end is short of: taken away until the
        // operation's end, where the move is made the handle's.
        let rd = &self.shared.readers;
        if self.moved.get().is_none() && self.upto.get() != u64::MAX {
            rd.reopen_at(self.own());
        }
        let held = self.held_as(isolation);
        let ((p, (log, len, wm)), pin) = rd.pin_over(|| {
            let p = self.shared.state.load(AtomicOrdering::Acquire);
            #[cfg(test)]
            before_snapshots_load();
            match held {
                Isolation::Dirty => self.dirty_at(),
                // SAFETY: inside an operation of this handle's its slot is
                // pinned from the operation's start, or from the snapshot it
                // began under, before this state was published: not freed
                // under this handle.
                Isolation::Latest => (p, unsafe { &*p }.mem.committed_at()),
                Isolation::Snapshot => self.snapshot_at(p),
            }
        });
        self.moved_pin
            .set((isolation == Isolation::Snapshot).then_some(pin));
        self.moved.set(Some(View {
            isolation: held,
            held: p,
            log,
            len,
            wm,
        }));
        self.asked.set(isolation);
        self.depth.set(self.depth.get() | MOVED);
    }

    /// The state a read under `Isolation::Dirty` begins at and where the
    /// writes made so far end in its live table (`MemTable::written_at`),
    /// for a handle whose slot is pinned.
    ///
    /// A run the writer is leaving has its staged writes cut from it
    /// before the table that has them is live (`MemTable::leaving`), so a
    /// position taken in it may be short of them: the state is read again
    /// until that table is, which is the writer's own few steps to its
    /// publish, none of which can fail or wait for a reader
    /// (`unless_leaving`, `cut_leaving`).
    ///
    /// Beside a batch being taken out of its table where it lies the
    /// position is the last commit's: the batch as it stood is no longer
    /// there to be read whole (`takes_staged`, `drop_unread`). Forms of the
    /// handle's that hold some of it name a later position than that one,
    /// and are dropped at the read's look at the log (`log_behind`).
    #[cold]
    #[inline(never)]
    fn dirty_at(&self) -> (*mut State, (usize, usize, u64)) {
        loop {
            let p = self.shared.state.load(AtomicOrdering::Acquire);
            // SAFETY: the handle's slot is pinned, from before this load,
            // so the state is not freed under it.
            let mem = &unsafe { &*p }.mem;
            let rd = &self.shared.readers;
            let now = rd.epoch.load(AtomicOrdering::SeqCst);
            // The store's own threads read under this isolation too, a table
            // that is frozen or what they correct by its log.
            let handle = self.slot.is_some_and(|s| s >= ENGINE_SLOTS);
            // Nothing of a store that takes each write by itself is taken
            // back (`Db::drop_staged`), so nothing is said of it.
            let batches = self.opts.atomicity == Atomicity::Batch;
            if batches && handle && !takes_staged(&rd.staged, now, &mem.dropping) {
                return (p, mem.committed_at());
            }
            if let Some(at) = unless_leaving(&mem.leaving, || mem.written_at()) {
                #[cfg(test)]
                super::dirty::look(super::dirty::At::Positioned);
                return (p, at);
            }
            #[cfg(test)]
            super::dirty::look(super::dirty::At::RunLeaving);
            crate::sync::spin_loop();
        }
    }

    /// An operation's start under `Isolation::Latest` over `mem`, the live
    /// table every handle writes, in a store whose commits are whole
    /// (`Options::shared_writers`), once its state is pinned and held.
    #[cold]
    #[inline(never)]
    fn enter_shared(&self, mem: &MemTable) -> Entered<'_> {
        let (log, len, wm) = mem.committed_at();
        self.log_bound.set(log);
        self.len_bound.set(len);
        self.wm.set(wm);
        // Through `black_box`, as `enter_marked` answers.
        Entered {
            r: std::hint::black_box(self),
        }
    }

    /// An operation's start under `Isolation::Dirty`: held to the writes
    /// made so far for its whole length, so that a page, a cursor's next
    /// page and a chain looked at twice all read to the one position
    /// (`MemTable::written_at`).
    #[cold]
    #[inline(never)]
    fn enter_dirty(&self) -> Entered<'_> {
        self.pin_own();
        let p = self.shared.state.load(AtomicOrdering::Acquire);
        // SAFETY: pinned above, so not freed under this handle.
        let mem = &unsafe { &*p }.mem;
        // A table every handle writes bounds nothing, and is no run a writer
        // leaves: where each write is by itself, `dirty_at`'s answer without
        // its asks, the start of every read and write of such a store.
        let whole = mem.shared.is_some() && self.opts.atomicity == Atomicity::Write;
        let (p, (log, len, wm)) = match whole {
            true => (p, (usize::MAX, usize::MAX, SEE_ALL)),
            false => self.dirty_at(),
        };
        debug_assert!(!whole || !mem.leaving.load(AtomicOrdering::Relaxed));
        self.held.store(p, AtomicOrdering::Relaxed);
        self.log_bound.set(log);
        self.len_bound.set(len);
        self.wm.set(wm);
        // Through `black_box`, as `enter_marked` answers.
        Entered {
            r: std::hint::black_box(self),
        }
    }

    /// An operation begun inside another while `depth` carries a mark;
    /// `depth` is the depth it began at.
    ///
    /// Under `RESTED`, where nothing but cursors is in progress, the slot
    /// says it holds nothing of the store's files, and this operation is
    /// lent what it reads: the slot holds from here, until the end of the
    /// last call in progress (`leave_marked`).
    ///
    /// Under `MOVED`, after the handle's caller moved what its reads see
    /// (`moved`), it reads under the move, and what the handle read under
    /// at its start is put aside for its end (`leave_marked`), under the
    /// calls in progress where it began (`cursors`). An operation begun
    /// where the handle reads under the move already puts nothing aside.
    #[cold]
    #[inline(never)]
    pub(super) fn enter_marked(&self, depth: u32) -> Entered<'_> {
        let calls = depth - self.cursors.get();
        if calls == 0 && self.depth.get() & RESTED != 0 {
            self.shared.readers.page_back_at(self.own());
        }
        if let Some(to) = self.moved.get() {
            let was = self.view();
            if was != to {
                self.moved_under.borrow_mut().push((calls, was));
                self.set_view(to);
            }
        }
        // Through `black_box`, so that the start answers what the jump
        // answers and leaves by it: known to be the handle, the answer
        // was the handle kept across a call, a register saved and
        // restored at every operation's start.
        Entered {
            r: std::hint::black_box(self),
        }
    }

    /// An operation's end while `depth` carries a mark, `depth` being
    /// what is left of it. Under `RESTED`, the end of the last call in
    /// progress leaves the cursors that stand, which hold nothing, and the
    /// slot says so; and the end of the last cursor leaves the slot holding
    /// from its pin, for the operation that begins next.
    /// Under `MOVED`, an operation's end gives back what it put aside at
    /// its start, and the outermost one's makes the move the handle's.
    /// Under `ENDED`, the outermost one's takes away the end a long scan
    /// gave the handle's pin, before the unpin, so that the slot's next pin
    /// is found with none, and before a move to a snapshot is made the
    /// handle's, whose end is its own.
    ///
    /// The outermost: the handle is put where a caller who had made the
    /// same calls outside any operation would have left it, through the
    /// code that serves those calls. Moved to a snapshot, the handle takes
    /// the snapshot's view, and the operation's pin, which is older than
    /// the snapshot's state, is the snapshot's from here
    /// (`snapshot_settle`, owed unless the operation began under a
    /// snapshot, whose pin and whose words it keeps). Moved from a
    /// snapshot to none, the operation ends under the snapshot it began
    /// under and the snapshot is released after it. Otherwise the
    /// operation ends as it began and the next begins under the new
    /// isolation.
    #[cold]
    #[inline(never)]
    pub(super) fn leave_marked(&self, depth: u32, by: u32, census: bool) {
        let plain = depth & !MARKS;
        if plain == 0 && depth & ENDED != 0 {
            self.shared.readers.reopen_at(self.own());
            self.upto.set(u64::MAX);
        }
        // The calls in progress once this one has ended: what each put
        // aside at its start is under the count it began at.
        let calls = plain.saturating_sub(self.cursors.get());
        if depth & RESTED != 0 {
            let idle = self.shared.readers.page_is_idle_at(self.own());
            if plain == 0 {
                self.depth.set(self.depth.get() & !RESTED);
                // A snapshot's handle holds nothing between its reads.
                if idle && !self.page_snap.get() {
                    self.shared.readers.page_back_at(self.own());
                }
            } else if calls == 0 && !idle {
                self.shared.readers.page_idle_at(self.own());
            }
        }
        if depth & MOVED == 0 {
            debug_assert!(
                self.moved_under.borrow().is_empty(),
                "a view put aside on a handle nothing has moved"
            );
            if plain == 0 {
                // The outermost operation's end, with the bit that hid it
                // gone.
                self.depth.set(by);
                self.leave_by(by, census, true);
                if depth & ENDED != 0 {
                    self.long_read_gone();
                }
            }
            return;
        }
        if plain > 0 {
            let mut under = self.moved_under.borrow_mut();
            if under.last().is_some_and(|&(at, _)| at == calls) {
                let (_, was) = under.pop().expect("just seen");
                self.set_view(was);
            }
            return;
        }
        // What a call that began beside nothing but cursors put aside, its
        // end the handle's last where they were ended inside it: given back
        // first, so that the move is made from what the handle's operations
        // began under. No other is left, since calls end in their order and
        // a cursor gives back at its making (`cursor_made_marked`).
        let left = self.moved_under.take();
        debug_assert!(
            left.len() <= 1 && left.iter().all(|&(at, _)| at == 0),
            "a call's end left what it put aside"
        );
        if let Some(&(_, was)) = left.first() {
            self.set_view(was);
        }
        // As it stood before this end, less the bit.
        self.depth.set(by);
        let Some(to) = self.moved.take() else {
            self.leave_by(by, census, true);
            return self.long_read_gone();
        };
        // The move taken: what was asked is the handle's own until the
        // arms below make the move so.
        let asked = self.asked.replace(self.isolation.get());
        match (self.isolation.get(), to.isolation) {
            (was, Isolation::Snapshot) => {
                self.set_view(to);
                self.asked.set(Isolation::Snapshot);
                self.snap_owed.set(was != Isolation::Snapshot);
                self.leave_by(by, census, true);
                if was == Isolation::Snapshot {
                    // From the pin and the end of the snapshot the
                    // operation began under to those of the one it is now.
                    self.snapshot_ends();
                }
            }
            (Isolation::Snapshot, _) => {
                self.leave_by(by, census, true);
                self.release();
                self.isolation.set(to.isolation);
                self.asked.set(asked);
            }
            _ => {
                self.isolation_to(to.isolation);
                self.asked.set(asked);
                self.leave_by(by, census, true);
            }
        }
        // The move took the end of a long scan away, or of a cursor whose
        // call this was, and left the pin holding all that was replaced from
        // there on.
        self.long_read_gone();
    }

    /// A cursor made (`cursor`): one more of the operations in progress
    /// that is no call (`cursors`). A cursor reads nothing at its making
    /// and reads each page under what it took here (`Cursor::view`), so
    /// what its start did as a call's start does -- put aside what the
    /// handle read under before a move (`enter_marked`), or say that the
    /// slot holds -- is given back here and not at its end, which comes
    /// when its caller likes: left for the end, the operation the cursor
    /// was made inside went on under the cursor's view, and under a cipher
    /// with the slot saying it held what the cursor did.
    #[inline]
    pub(super) fn cursor_made(&self) {
        if self.depth.get() >= CURSORS_MOST {
            self.cursor_made_marked();
        }
        self.cursors.set(self.cursors.get() + 1);
    }

    /// A cursor that is its handle's one operation in progress stands for as
    /// long as its caller likes, over the state it was made at, as a
    /// snapshot does: the handle's pin is given an end as a snapshot's is
    /// (`snapshot_ends`), so that it holds nothing published after. Every
    /// operation begun while it stands reads what the cursor reads, or
    /// moves the handle, which takes the end away (`move_to`). Not where the
    /// handle holds a snapshot, whose end stands, nor for a cursor made
    /// while anything else is in progress: a second cursor reads under the
    /// first's end, one made inside a long scan under the scan's
    /// (`scan_ends`), and one beside a move under none. Nor under
    /// `Isolation::Dirty`, where a pin with no end is what says that the
    /// writer's batch may be read (`Readers::reads_staged`).
    pub(super) fn cursor_ends(&self) {
        // Less the marks: under a cipher the cursor's own start has set one
        // (`RESTED`).
        if self.slot.is_some()
            && self.depth_plain() == 1
            && self.upto.get() == u64::MAX
            && self.isolation_now() != Isolation::Dirty
        {
            self.snapshot_ends();
            self.cursor_upto.set(true);
        }
    }

    /// A cursor counted out, before its read ends (`cursors`). The last of
    /// those that stand takes away the end the first gave the handle's pin,
    /// before the unpin, so that the slot's next pin is found with none. Not
    /// inside a call begun beside it, a scan whose callback drops it: the call
    /// reads under that end, and would keep all that is replaced from here on.
    /// The end is a long scan's from there, which goes with the handle's last
    /// operation (`ENDED`).
    pub(super) fn cursor_gone(&self) {
        let left = self.cursors.get() - 1;
        self.cursors.set(left);
        if !self.cursor_upto.get() {
            return;
        }
        if left == 0 && self.depth_plain() > 1 {
            self.cursor_upto.set(false);
            self.depth.set(self.depth.get() | ENDED);
        } else if cursor_end_gone(&self.shared.readers, self.own(), left) {
            self.cursor_upto.set(false);
            self.upto.set(u64::MAX);
        }
    }

    /// Whether the store has closed, or dropped (`Shared::ended`), or is about
    /// to. Read behind an unpin with no fence between them: the last sweep of
    /// the store's own comes its threads' joins after it says so.
    #[inline]
    pub(super) fn store_ended(&self) -> bool {
        self.shared.ended.load(AtomicOrdering::Relaxed)
    }

    /// Behind the end of a read that may have stood over its store's close, a
    /// cursor's or a long scan's. A live store's segment work looks again at what
    /// such a read held (`sweep_quiet_lists`); a store that has ended has no
    /// thread left to, and what the read held went with the last handle.
    #[inline]
    pub(super) fn long_read_gone(&self) {
        if self.depth.get() == 0 && self.store_ended() {
            self.sweep_behind();
        }
    }

    /// What waits swept behind this handle's own unpin, as a snapshot's release
    /// sweeps it (`release_and_sweep`).
    #[cold]
    #[inline(never)]
    pub(super) fn sweep_behind(&self) {
        fence_and_sweep(&self.shared.readers, &self.shared.quiet_lists());
        self.shared.trim_swept();
    }

    /// A long scan that is its handle's one operation in progress stands for
    /// as long as its keys and its caller's callback take, over the state it
    /// began at, as a cursor does: the handle's pin is given an end as a
    /// cursor's is (`cursor_ends`), and where a cursor's is given none
    /// neither is a scan's. `depth` says from here that a long scan is in
    /// progress (`ENDED`), and the end goes with the handle's last operation, a
    /// cursor the callback made and kept among them (`leave_marked`). Under
    /// `Isolation::Dirty` it says so with no end to take away, for what the
    /// scan's own end does over a store that has closed (`long_read_gone`);
    /// of the store's own handle, whose sweeps are the store's, it says
    /// nothing.
    ///
    /// The scan walks the published forms where they lie, and its caller's
    /// callback runs with one in hand, so its end holds the forms beside what
    /// a cursor's does (`IN_PLACE`): a walk under a look's pin for each
    /// (`reach`), over blocks of the handle's own, would be of sparse ones
    /// where the published are copies. The published scan snapshot it looks
    /// at as a cursor does (`reach`), and walks by an `Arc` of its own.
    ///
    /// Asked where a walk finds its scan long (`scan_walked`), which a scan
    /// of a few keys never does: it is over before much is replaced. A range
    /// is found long some pages in (`scan_below`), and its pin is given its
    /// end there. Late is as sound as at the start: all the scan follows is
    /// of the state it began at, which was published before this, and a form
    /// is the end's to hold whenever it was published.
    #[cold]
    #[inline(never)]
    pub(super) fn scan_ends(&self) {
        // The depth with its marks, so of a handle nobody has moved; and a
        // call's, not a cursor's at its next page.
        if self.depth.get() == 1 && self.cursors.get() == 0 {
            self.long_scan_ends();
        }
    }

    /// `scan_ends` asked by a range itself, between two of its pages
    /// (`range_long`): where it is its handle's one call in progress, whatever
    /// cursors stand that its callback made before it was found long. Those
    /// hold copies alone between their pages, and read the range's state. A
    /// walk cannot ask so, which may be a cursor's page inside a call that is
    /// no scan, a write's among them.
    #[cold]
    #[inline(never)]
    pub(super) fn range_ends(&self) {
        if self.depth.get() & MOVED == 0 && self.outermost() {
            self.long_scan_ends();
        }
    }

    /// `scan_ends` of a call that may be given an end.
    fn long_scan_ends(&self) {
        if self.slot.is_some() && self.upto.get() == u64::MAX {
            if self.isolation_now() != Isolation::Dirty {
                let rd = &self.shared.readers;
                self.upto.set(rd.close_holding(self.own(), IN_PLACE));
            }
            self.depth.set(self.depth.get() | ENDED);
        }
    }

    #[cold]
    #[inline(never)]
    pub(super) fn cursor_made_marked(&self) {
        assert!(
            self.depth_plain() < CURSORS_MOST,
            "a handle holds {CURSORS_MOST} cursors at the most"
        );
        let calls = self.depth_plain() - 1 - self.cursors.get();
        if calls == 0 && self.depth.get() & RESTED != 0 {
            self.shared.readers.page_idle_at(self.own());
        }
        let mut under = self.moved_under.borrow_mut();
        if under.last().is_some_and(|&(at, _)| at == calls) {
            let (_, was) = under.pop().expect("just seen");
            self.set_view(was);
        }
    }

    /// Whether every operation in progress on this handle is a cursor:
    /// then nothing the handle was lent of the store's files is held, a
    /// cursor holding its copies alone, and in a store under a cipher the
    /// handle's slot says so (`RESTED`). A cursor that steps inside a
    /// read's callback is not alone, and what the slot says is the read's.
    pub(super) fn only_cursors(&self) -> bool {
        self.depth_plain() == self.cursors.get()
    }

    /// Whether the operation that asks is a caller's read or scan with no
    /// other call of the handle's in progress, whatever cursors stand: one
    /// that may rest, since nothing the handle holds is another's.
    pub(super) fn outermost(&self) -> bool {
        self.depth_plain() - self.cursors.get() == 1
    }

    /// The handle's depth in its own operations, less what `depth`
    /// carries beside it (`MARKS`).
    pub(super) fn depth_plain(&self) -> u32 {
        self.depth.get() & !MARKS
    }

    /// Hold the store as it is now -- the segments, the memtables and
    /// the last commit -- for every read until `release`. A snapshot
    /// held keeps what it reads, the writer's replacements of it beside
    /// it, and nothing that was made after it and replaced since; and the
    /// writer never waits for it. Called on a `Db`,
    /// whose reads are the writer's own and see all it wrote, this holds
    /// nothing: take a handle (`Db::reader`). A handle that holds a
    /// snapshot already keeps that one: `release` it first, or set
    /// `Isolation::Snapshot` (`set_isolation`), for a new one.
    ///
    /// Taken inside an operation of this handle's (a read's callback, a
    /// write's, or while a cursor stands), the snapshot reads as of its
    /// taking, as one taken outside does: the store and the last commit at
    /// the call, for every read begun after it. The operation it was taken
    /// inside goes on as it began, and until it ends the handle keeps what
    /// the operation walks and what was made since beside the snapshot;
    /// from there the snapshot alone.
    ///
    /// In a store that takes each write by itself ([`Atomicity::Write`]) the
    /// snapshot is of every write that had returned when it was taken and of
    /// none begun after. The table the handles write is closed for it where
    /// anything was written to it, which costs the store a seal of that table,
    /// and a handle's write is answered `Ok(false)` from there until the
    /// writer's next `commit`.
    pub fn snapshot(&self) {
        let Some(slot) = self.slot else { return };
        if self.isolation_now() == Isolation::Snapshot {
            return;
        }
        // Inside an operation of this handle's the slot is pinned from the
        // operation's start, which holds the state it took and every state
        // published since: the snapshot stands on that pin until the
        // operation's end, which makes it the handle's and moves the pin up
        // to it (`move_to`, `snapshot_ends`).
        // Pinned again here, at the epoch of a publish since, the slot
        // held nothing of the operation's own state, which the next sweep
        // freed under it.
        if self.depth.get() > 0 {
            return self.move_to(Isolation::Snapshot);
        }
        self.pin_own();
        #[cfg(test)]
        before_snapshots_load();
        let p = self.shared.state.load(AtomicOrdering::Acquire);
        self.held.store(p, AtomicOrdering::Relaxed);
        let (p, (log, len, wm)) = self.snapshot_at(p);
        self.held.store(p, AtomicOrdering::Relaxed);
        self.log_bound.set(log);
        self.len_bound.set(len);
        self.wm.set(wm);
        self.isolation_to(Isolation::Snapshot);
        self.asked.set(Isolation::Snapshot);
        self.snapshot_settle(slot);
    }

    /// The state a snapshot is of and where it is bounded, `p` being the
    /// state now, pinned: the last commit in it. In a store that takes each
    /// write by itself (`Atomicity::Write`) it is of every write made, which
    /// the writer's own table bounds as it does for a read
    /// (`Reader::dirty_at`), and a table every handle writes, which bounds
    /// nothing, is closed for it (`still`).
    ///
    /// Unless no write has come to that table (`MemTable::unwritten`): the
    /// snapshot leaves the table out (`live_left_out`), whatever is written
    /// to it after. A snapshot that closed it too had handles that take one
    /// after another close each table the writer's commit had just installed
    /// for a write, before the write was made: the writes got nowhere.
    #[inline]
    fn snapshot_at(&self, p: *mut State) -> (*mut State, (usize, usize, u64)) {
        if self.opts.atomicity == Atomicity::Write {
            let (p, at) = self.dirty_at();
            // SAFETY: the handle's slot is pinned, from before this load, so
            // the state is not freed under it.
            let mem = &unsafe { &*p }.mem;
            let Some(st) = mem.shared.as_deref() else {
                return (p, at);
            };
            if mem.unwritten(st) {
                return (p, (0, 0, SEE_ALL));
            }
            self.still(mem, st);
            return (p, mem.committed_at());
        }
        // SAFETY: as above.
        (p, unsafe { &*p }.mem.committed_at())
    }

    /// `mem`, the live table every handle writes, closed for a snapshot and
    /// the writes in flight waited out, so that what the snapshot reads is
    /// written no more: as a scan closes it (`leave_idle`), and settled here.
    /// The store's next write takes a table of its own, a handle's once the
    /// writer has committed.
    ///
    /// The writes are waited for by their words and not by their pins
    /// (`write_is_out`), the writer's own among them: a pin is held by a read
    /// as well, whose callback may be what takes this snapshot, on this
    /// thread. A write's word is up for the write alone, in which nothing of
    /// a caller's runs, and which waits for nobody's pin: under a cipher its
    /// read below the table waits for the cache a breath at the most
    /// (`Pager::breathe_swamped`).
    #[cold]
    #[inline(never)]
    fn still(&self, mem: &MemTable, st: &SharedTable) {
        if mem.settled.load(AtomicOrdering::Acquire) || self.shared.forked.here() {
            return;
        }
        let rd = &self.shared.readers;
        let first = st
            .idle_tag
            .compare_exchange(0, u64::MAX, AtomicOrdering::AcqRel, AtomicOrdering::Relaxed)
            .is_ok();
        if first {
            let (now, _) = self.shared.handle_writes();
            st.idle_seen.store(now, AtomicOrdering::Relaxed);
        }
        let tag = close_to_writes(&mem.closed, rd);
        if first {
            st.idle_tag.store(tag, AtomicOrdering::Release);
        }
        let mut slots = self
            .shared
            .writer_slots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        slots.push(self.shared.writer_pin.load(AtomicOrdering::Acquire));
        for slot in slots {
            self.shared.write_out(slot, || {});
        }
        mem.advance_shared(st);
        debug_assert!(
            mem.shared_whole(),
            "a table closed for a snapshot, its length short of its claimed entries"
        );
        mem.mark_settled();
        // Where every table is shared (`Options::shared_writers`) no look at
        // the handles replaces a closed one: a commit replaces a full one, and
        // this one takes no more than that does.
        if !self.shared.shares {
            mem.full.store(true, AtomicOrdering::Release);
        }
    }

    /// The snapshot this handle holds is given its end (`Slot::upto`), or a
    /// pin that stands as one (`cursor_ends`, `pin_at`): the state it holds is
    /// loaded, no operation of the handle's is in progress, and what is
    /// published from here on is not the snapshot's.
    ///
    /// What the handle follows after this, and why each is held:
    ///
    /// - the state (`held`), its segments, its tables and its forms' slots:
    ///   published before the end;
    /// - what a word of that state holds, which a publish replaces in place
    ///   while the state is the current one -- a published form
    ///   (`State::forms`), the scan snapshot (`State::snap`): published at
    ///   any time, so looked at only under a pin of its own, an ordinary
    ///   read's (`reach`), for as long as it takes to clone the `Arc` the
    ///   word leads to;
    /// - what a word of one of its segments or tables holds, replaced in
    ///   place too -- a form file (`Seg::z`), a copy of the heads, a table's
    ///   index, its run's mapping, a recycled block or range: read with
    ///   nothing said, and retired as published when its segment or table
    ///   was (`Seg::born`, `MemTable::born`), which is before the end where
    ///   the snapshot reaches it;
    /// - the current state, where a call inside an operation moves the
    ///   handle to it: loaded with the end taken away (`move_to`), which
    ///   stands until the operation ends.
    pub(super) fn snapshot_ends(&self) {
        let (rd, s) = (&self.shared.readers, self.own());
        self.upto.set(match self.moved_pin.take() {
            // Taken inside the operation that has just ended, whose pin the
            // slot stands at with no end: what waits past the snapshot has
            // nobody else to sweep it in a store at rest.
            Some((epoch, upto)) => {
                move_and_sweep(rd, s, (epoch, upto), &self.shared.quiet_lists());
                upto
            }
            None => rd.close_at(s),
        });
    }

    /// Before a look at a word a publish replaces in place in the state this
    /// handle holds: where the handle's pin has an end, a
    /// pin at the epoch as it stands, in a slot of its own, for as long as
    /// the guard stands. An ordinary read's pin, which ends as one does:
    /// what was replaced under it is the quiet sweep's
    /// (`sweep_quiet_lists`). Nothing for any other handle, whose own pin
    /// has no end. No callback runs under it, so that a snapshot's scan
    /// holds what is replaced beside it for no longer than a load.
    #[inline(always)]
    pub(super) fn reach(&self) -> Reach<'_> {
        if self.upto.get() == u64::MAX {
            return Reach(None);
        }
        self.reach_begin();
        Reach(Some(self))
    }

    #[cold]
    #[inline(never)]
    pub(super) fn reach_begin(&self) {
        debug_assert!(!self.reaching.get(), "one look at a time");
        let rd = &self.shared.readers;
        let i = self.look_slot.get().unwrap_or_else(|| {
            // Kept for the handle's life. None only past more slots than
            // memory holds (`GROWN_CHUNKS`).
            let i = rd.claim().expect("a reader's slot for a look");
            self.shared.write_counts.reach(i);
            // It is lent nothing of the store's files.
            rd.page_set_at(&rd.slots[i], u64::MAX);
            self.look_slot.set(Some(i));
            i
        });
        rd.pin_at(&rd.slots[i]);
        self.reaching.set(true);
    }

    #[cold]
    #[inline(never)]
    pub(super) fn reach_end(&self) {
        self.reaching.set(false);
        if let Some(i) = self.look_slot.get() {
            let rd = &self.shared.readers;
            rd.unpin_at(&rd.slots[i]);
        }
    }

    /// Whether the handle may follow a word that holds a published form in
    /// the state it holds: a long scan's may beside a look's, its end being
    /// one that holds them (`IN_PLACE`). The loads of a canonical form and of
    /// a marker assert it; every other stands under a `reach` of its own.
    pub(super) fn reaches(&self) -> bool {
        self.upto.get() >= IN_PLACE || self.reaching.get()
    }

    /// What a snapshot held outside any operation of its handle's says of
    /// itself: to the quiet sweep's look (`sweep_quiet_lists`), a pin of no
    /// read in flight (`WriteCount`); to the store's cache of plaintext (`Slot::page`),
    /// holding nothing of any file until its next read. At the snapshot,
    /// or at the end of the operation it was taken inside. Out of line:
    /// an operation's end reaches it only where a snapshot is owed.
    #[cold]
    #[inline(never)]
    pub(super) fn snapshot_settle(&self, slot: usize) {
        self.snap_owed.set(false);
        self.snapshot_ends();
        self.shared.write_counts[slot]
            .snapshot
            .store(true, AtomicOrdering::SeqCst);
        if attn_paged(self.attn.get()) {
            self.page_snap.set(true);
            self.shared.readers.page_idle_at(self.own());
        } else {
            // The handle's from here and no thread's: a handle may be let
            // go on another thread than the one that pinned it.
            pager::debug_pinned(false);
        }
    }

    /// Hold a state under the mark `gen` (`State::forms_gen`) at the commit
    /// `at` names -- its watermark, log length and entry count -- named by
    /// the writer for its builder ahead, as `snapshot` holds the latest, with
    /// an end as a snapshot's: the builder holds it for as long as it builds,
    /// and nothing the writer publishes meanwhile. False, and nothing held,
    /// when the state has moved on already.
    pub(super) fn pin_at(&self, at: &AtCommit) -> bool {
        let AtCommit { gen, wm, log, len } = *at;
        let Some(_) = self.slot else { return false };
        if self.isolation.get() == Isolation::Snapshot {
            self.release();
        }
        self.pin_own();
        #[cfg(test)]
        before_snapshots_load();
        let p = self.shared.state.load(AtomicOrdering::Acquire);
        // SAFETY: pinned above, so not freed under this handle.
        if unsafe { &*p }.forms_gen != gen {
            self.unpin_own();
            return false;
        }
        self.held.store(p, AtomicOrdering::Relaxed);
        self.log_bound.set(log);
        self.len_bound.set(len);
        self.wm.set(wm);
        self.isolation.set(Isolation::Snapshot);
        self.asked.set(Isolation::Snapshot);
        // The state is loaded, and the commit's words are of its live table.
        self.snapshot_ends();
        true
    }

    /// Let the snapshot go: reads see the latest commit again. Called on a
    /// `Db`, which holds none, this does nothing.
    ///
    /// Inside an operation of this handle's, every read begun after the
    /// call sees the last commit before the call, and the operation in
    /// progress goes on as it began; the snapshot's pin is given up at
    /// the operation's end.
    pub fn release(&self) {
        let Some(slot) = self.slot else { return };
        if self.isolation_now() != Isolation::Snapshot {
            return;
        }
        // Inside an operation of this handle's the pin is that operation's
        // too, which walks what it took under it, a snapshot it began
        // under included: the handle reads under `Latest` from here
        // (`move_to`), and the operation's end releases what it began
        // under (`leave_marked`).
        if self.depth.get() > 0 {
            return self.move_to(Isolation::Latest);
        }
        let held = self
            .held
            .swap(std::ptr::null_mut(), AtomicOrdering::Relaxed);
        // The forms of a state that is no longer the current one, which go
        // with it: as many bytes as this release may free of the
        // allocator's at once, its tables' blocks being the store's own.
        let forms = if held.is_null() || held == self.shared.state.load(AtomicOrdering::Relaxed) {
            0
        } else {
            // SAFETY: the pin stands, and the snapshot's state under it.
            unsafe { &*held }.forms_bytes.load(AtomicOrdering::Relaxed)
        };
        self.isolation.set(self.held_as(Isolation::Latest));
        self.asked.set(Isolation::Latest);
        self.snap_owed.set(false);
        let snap = attn_paged(self.attn.get()) && self.page_snap.replace(false);
        if snap && self.shared.readers.page_is_idle_at(self.own()) {
            // The count the idle took back, for the unpin to take.
            self.shared.readers.held(self.own(), true);
        }
        #[cfg(debug_assertions)]
        if !attn_paged(self.attn.get())
            && self.shared.write_counts[slot]
                .snapshot
                .load(AtomicOrdering::Relaxed)
        {
            pager::debug_pinned(true);
        }
        // The slot's own goes with the unpin (`Readers::unpin_snapshot`).
        self.upto.set(u64::MAX);
        // Before the unpin: from here the slot's pin is an operation's.
        self.shared.write_counts[slot]
            .snapshot
            .store(false, AtomicOrdering::SeqCst);
        // The unpin and what the snapshot held swept by its end: a
        // handle's operations unpin and sweep nothing, and the segment
        // work, gone quiet with only snapshots' pins holding what waits,
        // sleeps on this (`sweep_quiet_lists`).
        release_and_sweep(&self.shared.readers, self.own(), &self.shared.quiet_lists());
        // Forms given up under the snapshot are free now, and nobody else
        // may look: the store's threads sleep on this release.
        self.shared.trim_swept();
        if forms > 0 {
            if forms >= self.opts.forms_trim_bytes {
                start_trimmer(&self.shared, &self.opts);
            }
            if self.fs_home() {
                self.freed(forms);
            }
        }
        // After the unpin: the slot's pin says it all again.
        if snap {
            self.shared.readers.page_set_at(self.own(), 0);
        }
    }

    /// Asserted in a checked build where a state is read off the store's
    /// pointer and not off an operation's (`state`): the caller is inside
    /// an operation, without which the state may be freed as it is read.
    #[inline(always)]
    pub(super) fn reads_pinned(&self) {
        debug_assert!(
            self.depth.get() > 0,
            "the store's state is read outside an operation"
        );
    }

    pub(super) fn segs(&self) -> &[std::sync::Arc<Seg>] {
        &self.state().segs
    }

    pub(super) fn mem(&self) -> &std::sync::Arc<MemTable> {
        &self.state().mem
    }

    /// Whether the state this operation holds is one a shared table
    /// stands in, in a store that shares on demand
    /// (`Atomicity::Write`, `State::sharing`): it is then read and
    /// written as a store opened with `Options::shared_writers` is, with
    /// what that option refuses stood down -- the block cache (`cache_on`),
    /// the upkeep's loan (`Db::commit`) and ordered ingest
    /// (`Db::append_pinned`). Every change of it is a publish, so
    /// whatever a handle keeps across its operations meets it as a new
    /// generation, where a handle drops its tables; the writer's own went
    /// as it began (`Db::share_begins`), and it makes none while this holds, so
    /// it has none to carry out of the stretch.
    ///
    /// It holds too for as long as a snapshot leaves the live table out,
    /// which a form would be made over once the table is settled.
    #[inline]
    pub(super) fn sharing(&self) -> bool {
        self.shared.shares && self.sharing_now()
    }

    /// `sharing` of a store that shares on demand: out of line, for the reads
    /// of every other.
    #[cold]
    #[inline(never)]
    fn sharing_now(&self) -> bool {
        let st = self.state();
        st.sharing() || (st.mem.shared.is_some() && self.live_left_out())
    }

    /// Whether this handle's reads leave out the live table, a shared one: a
    /// snapshot's, taken where no write had come to the table yet
    /// (`snapshot_at`), so that every write in it is one the snapshot does
    /// not see. By the count its reads of the table are held to, which every
    /// lookup but the lean one, and every walk, takes already.
    #[inline(always)]
    pub(super) fn live_left_out(&self) -> bool {
        self.len_bound.get() == 0
    }

    /// Sharing on demand: the shared live table closed by a scan where no
    /// handle writes it, so that the store reads with its block cache
    /// again without waiting for the writer, whose commit or seal is the
    /// only other way out (`Db::share_look`) and which may never come.
    /// The rent is the writer's own (`share_look`): this handle's scans
    /// since it first found no handle writing ask for as many entries as
    /// the table holds, so the store has done about the work in the form
    /// that suits it less that a seal and a merge of the table would cost
    /// when the writer next writes. A close leaves the table live:
    /// whichever write next meets it is answered as a full table's is,
    /// a handle's asking the writer's commit for a fresh shared table
    /// (`share_look`) and the writer's own sealing it for the one
    /// writer's (`Db::write_shared_own`), each by the paths it already
    /// has; and once every write that may have read it open is out, the
    /// table is settled, which nothing writes again, and no longer stands
    /// the block cache down (`State::sharing`).
    ///
    /// Nothing here waits: a scan may be the writer's own, or a handle's
    /// on the thread that holds a transaction of the writer's, so the
    /// close bumps the epoch and goes, and the scans after it settle the
    /// table once the pins it waits out have moved (`settle_idle`): the
    /// writer pins for each of its operations, which says when its own
    /// write is out.
    #[inline(never)]
    pub(super) fn leave_idle(&self) {
        let mem = self.mem();
        let Some(st) = mem.shared.as_deref() else {
            return;
        };
        if self.live_left_out() {
            return;
        }
        if mem.settled.load(AtomicOrdering::Acquire) {
            return;
        }
        let tag = st.idle_tag.load(AtomicOrdering::Acquire);
        if tag != 0 {
            if tag != u64::MAX {
                self.settle_idle(mem, st, tag);
            }
            return;
        }
        // The entries this scan asked for, taken out of `share_scanned`,
        // where the scan put them, and passed on for the writer's rent
        // (`share_passed`, `Db::share_look`). Read as what the cell gained
        // since the last scan, a cell a scan of everything saturated read
        // nothing gained for every scan after.
        let asked = self.share_scanned.take();
        self.share_passed
            .set(self.share_passed.get().saturating_add(asked));
        // The first scan of this table to find no handle has written since
        // the scan before: what came before may have been asked beside a
        // handle that wrote, so the rent starts here, at nothing. A handle
        // alive and idle stops the rent no more than a gone one does.
        let [uid, seen, rent] = self.idle_rent.get();
        let (now, _) = self.shared.handle_writes();
        if (uid, seen) != (st.uid, now) {
            self.idle_rent.set([st.uid, now, 0]);
            return;
        }
        let rent = rent.saturating_add(asked);
        self.idle_rent.set([uid, seen, rent]);
        if rent < mem.len() as u64 || (mem.unwritten(st) && self.shared.handle_waits()) {
            return;
        }
        if st
            .idle_tag
            .compare_exchange(0, u64::MAX, AtomicOrdering::AcqRel, AtomicOrdering::Relaxed)
            .is_err()
        {
            return;
        }
        st.idle_seen.store(now, AtomicOrdering::Relaxed);
        // As the writer's freeze closes a table (`Db::close_shared`): a
        // write reads `closed` after it has pinned, so one that read it
        // open pinned below the epoch bumped here, and one pinned at or
        // past it reads it closed.
        let rd = &self.shared.readers;
        let tag = close_to_writes(&mem.closed, rd);
        st.idle_tag.store(tag, AtomicOrdering::Release);
        self.shared.share_idle[0].fetch_add(1, AtomicOrdering::Relaxed);
        self.settle_idle(mem, st, tag);
    }

    /// A shared live table a scan closed (`leave_idle`) settled once no
    /// write that may have read it open is still in it: every pin a write
    /// of it holds -- each handle's that has written, and the writer's own
    /// -- unpinned or at or past `tag`, the epoch the close bumped. Then
    /// the table's length is carried over every entry claimed, as a
    /// freeze's close carries it, and the table is settled. Not yet, and
    /// nothing done, where a pin is still below: a later scan asks again.
    /// The writer's own close of the table may run beside this
    /// (`Db::close_shared`); both carry the length by compare-and-swap and
    /// store the same flag.
    pub(super) fn settle_idle(&self, mem: &MemTable, st: &SharedTable, tag: u64) {
        let rd = &self.shared.readers;
        let out = |slot: usize| {
            let e = rd.slots[slot].epoch.load(AtomicOrdering::SeqCst);
            e == 0 || e >= tag
        };
        let w = self.shared.writer_pin.load(AtomicOrdering::Acquire);
        if w != usize::MAX && !out(w) {
            return;
        }
        let handles_out = self
            .shared
            .writer_slots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .all(|&s| out(s));
        if !handles_out {
            return;
        }
        mem.advance_shared(st);
        debug_assert!(
            mem.shared_whole(),
            "a settled shared table's length short of its claimed entries"
        );
        if mem.mark_settled() {
            self.shared.share_idle[1].fetch_add(1, AtomicOrdering::Relaxed);
        }
    }

    /// Whether the block cache serves the operation in progress:
    /// `Options::scan_block_cache`, and no shared table that may still be
    /// written in the state it holds (`sharing`). A form is a copy of a block's values kept
    /// current from the one writer's log, and a handle's write is in no
    /// log, so over a shared table no form is built, kept, published or
    /// carried, and a scan merges its sources.
    #[inline]
    pub(super) fn cache_on(&self) -> bool {
        self.opts.scan_block_cache && !self.sharing()
    }

    /// The frozen tables, oldest first.
    pub(super) fn frozen(&self) -> &[std::sync::Arc<MemTable>] {
        &self.state().frozen
    }

    /// The form files' mappings advised for reads far apart, or left the
    /// kernel's advice while the page cache has room for what is read
    /// around them (`ADVICE_FILL`): by the segment work alone.
    pub(super) fn advise_forms(&self, random: bool) {
        for z in self.segs().iter().filter_map(|s| s.z.get()) {
            z.advise(random);
        }
    }

    /// Partition `pi` entered by a scan that has left the one before it:
    /// one test of the store's word, which says a phase of long scans.
    #[inline(always)]
    pub(super) fn scan_enter(&self, pi: usize) {
        if self.shared.advice.load(AtomicOrdering::Relaxed) & ADVICE_FAR == 0 {
            self.scan_enters(pi);
        }
    }

    /// The segments a long scan reads as it enters partition `pi`, left the
    /// kernel's advice: the partition, and the pieces over it. Each is
    /// opened advised for reads far apart, so a scan advises what it walks
    /// and lists it (`Shared::near`), and the point read that ends the phase
    /// puts the listed ones back (`far_again`): a change of phase asks the
    /// kernel of what the scans walked, whatever the store holds.
    ///
    /// The phase is read under the list's lock, which a point read takes
    /// after it has set the phase: a segment is listed before that read's
    /// last look at the list, or not advised at all.
    ///
    /// In a fill, which gives every segment the kernel's advice, they are
    /// listed and nothing is asked of the kernel: the fill may end under
    /// the scan, and leaves the listed ones their advice (`advise_fill`).
    #[cold]
    #[inline(never)]
    pub(super) fn scan_enters(&self, pi: usize) {
        if self.opts.read_advice != ReadAdvice::Adaptive {
            return;
        }
        let np = self.state().parts;
        let pieces = self.pieces_over(np, pi);
        let part = self.segs()[..np].get(pi);
        // Left it already, by this scan's word or another's: no lock. One
        // being put back meanwhile is so for a phase that has ended, and the
        // next long scan leaves it the advice again.
        let left = |s: &std::sync::Arc<Seg>| s.near.load(AtomicOrdering::Relaxed);
        if part.is_none_or(left) && pieces.iter().all(left) {
            return;
        }
        let mut near = self.shared.near();
        let word = self.shared.advice.load(AtomicOrdering::Relaxed);
        if word & ADVICE_FAR != 0 {
            return;
        }
        for s in part.into_iter().chain(pieces) {
            // Of a state the segment has been returned since: its mapping
            // is the one it was returned as's to list.
            let heir = s.lazy.as_deref().and_then(|l| l.heir.get());
            let heir = heir.and_then(|h| h.upgrade());
            let s = heir.as_ref().unwrap_or(s);
            if s.near.swap(true, AtomicOrdering::Relaxed) {
                continue;
            }
            if word & ADVICE_FILL == 0 {
                s.blob.advise_normal();
                zfile::ZEvents::add(&self.shared.z.seg_advices, 1);
            }
            list_seg(&mut near, s);
        }
    }

    /// Every segment a long scan left the kernel's advice (`scan_enters`)
    /// advised for reads far apart again, while the word says so: a scan
    /// that begins meanwhile keeps what is left of the list, and a fill has
    /// no use for either. One segment a hold of the lock, so that no other
    /// thread waits out more than one call of the kernel; and a segment
    /// whose last state went meanwhile, which ends here, ends with the lock
    /// given up.
    pub(super) fn far_again(&self) {
        while self.far_one().is_some() {}
    }

    /// One turn of `far_again`, `None` where nothing is left to do: the
    /// segment put back, for its caller to let go, or none where it had
    /// ended.
    pub(super) fn far_one(&self) -> Option<Option<std::sync::Arc<Seg>>> {
        let mut near = self.shared.near();
        if !advice_maps_random(self.shared.advice.load(AtomicOrdering::Relaxed)) {
            return None;
        }
        let s = near.pop()?.upgrade();
        if let Some(s) = &s {
            s.near.store(false, AtomicOrdering::Relaxed);
            s.blob.advise_random();
            zfile::ZEvents::add(&self.shared.z.seg_advices, 1);
        }
        Some(s)
    }

    /// Segment `s` and its form file left the kernel's advice for a stretch
    /// of commits with no read between (`Maint::quiet_look`): whether they
    /// were, and `quiet_ends` is owed. Not one a scan walked or a fill
    /// covers, which has it already.
    pub(super) fn quiet_begins(&self, s: &Seg) -> bool {
        let _near = self.shared.near();
        if !advice_maps_random(self.shared.advice.load(AtomicOrdering::Relaxed))
            || s.near.swap(true, AtomicOrdering::Relaxed)
        {
            return false;
        }
        s.blob.advise_normal();
        if let Some(z) = s.z.get() {
            z.advise(false);
        }
        zfile::ZEvents::add(&self.shared.z.seg_advices, 1);
        zfile::ZEvents::add(&self.shared.z.quiets, 1);
        true
    }

    /// The stretch over for `s`: advised for reads far apart again, its
    /// form file too; or, where a phase of scans began meanwhile, listed as
    /// one a scan walked; or left to the fill that has.
    pub(super) fn quiet_ends(&self, s: &std::sync::Arc<Seg>) {
        let mut near = self.shared.near();
        let word = self.shared.advice.load(AtomicOrdering::Relaxed);
        let filling = word & ADVICE_FILL != 0;
        if let Some(z) = s.z.get().filter(|_| !filling) {
            z.advise(true);
        }
        if word & ADVICE_FAR == 0 {
            list_seg(&mut near, s);
            return;
        }
        s.near.store(false, AtomicOrdering::Relaxed);
        if filling {
            return;
        }
        s.blob.advise_random();
        zfile::ZEvents::add(&self.shared.z.seg_advices, 1);
    }

    /// A fill begun or ended (`ADVICE_FILL`): the form files, and every
    /// segment of the state, left the kernel's advice or advised for reads
    /// far apart again. By the segment work alone, which also opens every
    /// segment published while the store runs, and asks the same of those it
    /// has opened and not published (`Maint::fill_asked`), so none is
    /// published under another word than it was asked by. The segments a phase of long scans
    /// has listed stay theirs at its end; at its beginning they are asked
    /// for with the rest, since a scan that lists one from here on leaves
    /// the asking to this.
    pub(super) fn advise_fill(&self, on: bool) {
        let word = &self.shared.advice;
        {
            let _near = self.shared.near();
            if on {
                word.fetch_or(ADVICE_FILL, AtomicOrdering::AcqRel);
            } else {
                word.fetch_and(!ADVICE_FILL, AtomicOrdering::AcqRel);
            }
        }
        self.advise_forms(!on);
        for s in self.segs() {
            let _near = self.shared.near();
            if !on && s.near.load(AtomicOrdering::Relaxed) {
                continue;
            }
            if on {
                s.blob.advise_normal();
            } else {
                s.blob.advise_random();
            }
            zfile::ZEvents::add(&self.shared.z.seg_advices, 1);
        }
        // The point reads that came in the fill put nothing back.
        self.far_again();
    }
}

impl Reader {
    /// The live set, in the order the manifest should record it.
    pub(super) fn live_names(&self) -> Vec<String> {
        self.segs().iter().map(|s| s.name.clone()).collect()
    }

    /// What a slot written now says of the partitions it names
    /// (`MANIFEST_CLEAN`): that none holds a record with no value, where no
    /// live partition does. A partition that does is one an open found
    /// (`Seg::bare`), and goes only by a merge, so the live set holds every
    /// one a slot written now could name.
    pub(super) fn parts_say(&self) -> u32 {
        let clean = !self.state().segs_bare && !self.shared.as_older.load(AtomicOrdering::Relaxed);
        if clean {
            MANIFEST_CLEAN
        } else {
            0
        }
    }

    /// Whether a live partition is due a merge with nothing over it
    /// (`merge_due`): one holds a record with no value, in a store that
    /// writes as this release does. A flush asks it beside its pieces: the
    /// piece it sealed may be a partition by the time its drain looks,
    /// promoted by link at its landing, and the drain that looked for what
    /// was due only where a piece stood left such a partition standing and
    /// its slots saying nothing of the partitions.
    pub(super) fn bare_due(&self) -> bool {
        self.state().segs_bare && !self.shared.as_older.load(AtomicOrdering::Relaxed)
    }

    /// Whether any source can end a key's older values. False for a store
    /// nothing was ever deleted from, which lets every read skip the
    /// newest-first pass tombstones require. True over a shared table of
    /// records (`MemTable::tombs`).
    pub(super) fn has_tombstones(&self) -> bool {
        self.state().has_tombstones()
    }

    /// Whether a read asks its sources for a tombstone, newest first, before
    /// it hands a value of any over: where the store holds one, and in a
    /// read of a live table that takes writes under it. A read bounded to a
    /// commit sees no tombstone the store lacked as it began, and the
    /// writer's own reads have its writes wait for them. A point read asks
    /// the second of a live table that holds a key alone.
    #[inline]
    pub(super) fn cuts(&self) -> bool {
        self.has_tombstones() || self.unbounded()
    }

    /// Whether a write may land in what this read sees while it reads: a
    /// handle's of a run under `Isolation::Dirty`, whose entries alone are
    /// bounded, and any of a shared table.
    #[inline]
    pub(super) fn unbounded(&self) -> bool {
        self.mem().shared.is_some() || (self.wm() == SEE_ALL && self.slot.is_some())
    }

    /// The fences a range merge should rewrite now, or `None` when the store
    /// is not partitioned yet (the first partitioning takes every key). A
    /// piece that is not aligned to a live range selects every range it
    /// overlaps: one whose seal cut it at the fences it found, where a
    /// merge that landed before the seal did has since split a partition
    /// under it -- at the first partitioning, and at every split under a
    /// load after it. The first such piece's ranges, a call: the trigger
    /// under a load takes them a piece at a time, each merge small beside
    /// the writes it runs with. A flush's drain asks for every such
    /// piece's at once (`every`, `Maint::drain_round`): taken a
    /// piece a round there, a flush over three thousand of them ran rounds
    /// by the thousand, each a merge and a landing, where the trigger
    /// taking them all at once under a load merged twice as often and
    /// wrote a tenth more before the flush (the suite's shuffled load at
    /// ten million keys). Otherwise a range is selected when it holds at
    /// least `threshold` pieces, or pieces whose deletes are a share of its
    /// partition's keys (`dead_due`). `maybe_compact` uses the trigger as
    /// the threshold; a flush uses one.
    ///
    /// `every` names the ranges of every piece aligned to no live range,
    /// and without it of the first such piece alone. One function under
    /// the one name: its instructions are counted against the base's
    /// (`scripts/cost.sh`, the merge and the landing).
    pub(super) fn merge_due(&self, threshold: usize, every: bool) -> Option<Vec<Fence>> {
        let segs = self.segs();
        let np = segs.partition_point(|s| s.level > 0);
        let parts = &segs[..np];
        if parts.is_empty() {
            return None;
        }
        Some(self.merge_due_in(parts, threshold, every))
    }

    /// `merge_due` over the partitions `parts` alone, in the keys' order,
    /// which are every partition a piece over one of them is over.
    #[inline]
    pub(super) fn merge_due_in(
        &self,
        parts: &[std::sync::Arc<Seg>],
        threshold: usize,
        every: bool,
    ) -> Vec<Fence> {
        let segs = self.segs();
        let l0 = &segs[segs.partition_point(|s| s.level > 0)..];
        // The pieces aligned to each partition and the deletes they hold,
        // and the partitions under the pieces aligned to none. Where
        // `parts` are all of them, which tile the keys, such a piece is
        // over one at least; of fewer, a piece aligned to one left out is
        // over none.
        let mut held = vec![(0usize, 0usize); parts.len()];
        let mut wide: Vec<std::ops::Range<usize>> = Vec::new();
        for s in l0 {
            match part_at(parts, &s.lo, &s.hi) {
                Some(i) => {
                    held[i].0 += 1;
                    held[i].1 += s.dels;
                }
                None => {
                    let under = fences_met(parts, &s.lo, &s.hi);
                    if under.is_empty() {
                        continue;
                    }
                    wide.push(under);
                    if !every {
                        break;
                    }
                }
            }
        }
        // A partition an older release left holding a record with no value
        // (`Seg::bare`) is due whatever stands over it: the merge leaves
        // such a key out, and the scans walk the store by merging until no
        // partition holds one.
        let mut due: Vec<bool> = if wide.is_empty() {
            let trigger = |(p, &(n, dels)): (&std::sync::Arc<Seg>, &(usize, usize))| {
                p.bare || n >= threshold || (dels > 0 && dead_due(dels, p.blob.keys()))
            };
            parts.iter().zip(&held).map(trigger).collect()
        } else {
            vec![false; parts.len()]
        };
        for under in wide {
            due[under].fill(true);
        }
        parts
            .iter()
            .zip(due)
            .filter(|(_, due)| *due)
            .map(|(p, _)| (p.lo.clone(), p.hi.clone()))
            .collect()
    }

    /// Whether a range is so far behind its merges that a landing plans the
    /// next whatever the store is doing: one that holds `deep` pieces, one
    /// due by its deletes, or one under a piece that holds deletes and is
    /// cut at no live range's fences, which any plan takes (`merge_due_in`).
    /// A store of no partition is one range (`whole_dead`). Out of line of
    /// the landings, which ask it only where nothing else has them plan.
    #[cold]
    #[inline(never)]
    pub(super) fn range_behind(&self, deep: usize) -> bool {
        if self.whole_dead() {
            return true;
        }
        let mut behind = false;
        let loose = self.each_range(|p, pieces, dels| {
            behind |= pieces >= deep || dead_due(dels, p.blob.keys());
        });
        behind || loose
    }

    /// Whether a store of no partition is due a merge by its deletes, as a
    /// partition is by those over it (`dead_due`): their count against the
    /// keys the pieces hold a value of. One piece alone holds none that is
    /// of a value beside it.
    #[cold]
    #[inline(never)]
    pub(super) fn whole_dead(&self) -> bool {
        let segs = self.segs();
        if segs.len() < 2 || segs.iter().any(|s| s.level > 0) {
            return false;
        }
        let dels = segs.iter().map(|s| s.dels).sum();
        let keys: usize = segs.iter().map(|s| s.blob.keys()).sum();
        dead_due(dels, keys.saturating_sub(dels))
    }

    /// `f` of each partition, with the count of the pieces cut at its
    /// fences and of the deletes they hold: one walk of the segments, each
    /// piece found among the partitions by its lower fence. Whether a piece
    /// that holds deletes is cut at the fences of none, where there is any.
    fn each_range(&self, mut f: impl FnMut(&Seg, usize, usize)) -> bool {
        let mut parts: Vec<(&Seg, usize, usize)> = self
            .segs()
            .iter()
            .filter(|s| s.level > 0)
            .map(|s| (&**s, 0, 0))
            .collect();
        debug_assert!(parts.windows(2).all(|w| w[0].0.lo < w[1].0.lo));
        let mut loose = false;
        for s in self.segs().iter().filter(|s| s.level == 0) {
            let at = parts.binary_search_by(|p| p.0.lo.cmp(&s.lo));
            match at.ok().filter(|&i| parts[i].0.hi == s.hi) {
                Some(i) => {
                    parts[i].1 += 1;
                    parts[i].2 += s.dels;
                }
                None => loose |= s.dels > 0 && !parts.is_empty(),
            }
        }
        for (p, pieces, dels) in parts {
            f(p, pieces, dels);
        }
        loose
    }

    /// The first of the partitions `segs[..np]` that may hold a key at or
    /// after `from`: they tile the key space in order, so it is the first
    /// whose upper fence is above `from`, and every partition after it may
    /// reach too. Found by galloping from the front and then a binary
    /// search over the bracket. A scan filtered every partition by its
    /// fence, a compare per partition below its start; a binary search
    /// over all of them was measured next and was slower on ycsb-E, whose
    /// Zipfian starts fall in the first few partitions, where the walk
    /// was one to three predictable compares and the search seven
    /// mispredicting ones. The gallop is one compare for a start in the
    /// first partition and logarithmic for a far one.
    pub(super) fn first_reaching(&self, np: usize, from: &[u8]) -> usize {
        let parts = &self.segs()[..np];
        let below = |i: usize| parts[i].hi.as_ref().is_some_and(|h| h.as_slice() <= from);
        let (mut lo, mut step) = (0usize, 1usize);
        while step <= np && below(step - 1) {
            lo = step;
            step *= 2;
        }
        let end = step.min(np);
        lo + parts[lo..end].partition_point(|s| s.hi.as_ref().is_some_and(|h| h.as_slice() <= from))
    }

    /// The level-0 pieces a read of a key in partition `at` consults
    /// (`State::pieces_over`).
    pub(super) fn pieces_over(&self, np: usize, at: usize) -> &[std::sync::Arc<Seg>] {
        self.state().pieces_over(np, at)
    }
}

impl State {
    /// Whether a shared table that may still be written stands in this
    /// state, live or frozen (`SharedTable`). A settled table is one
    /// nothing writes, as the one writer's frozen tables are: a freeze
    /// settles a table before it publishes it frozen (`Db::close_shared`),
    /// and a scan's close settles a live one no handle writes
    /// (`Reader::leave_idle`). So a frozen table stands while it is not
    /// settled, which no published one is, and the live one while it is
    /// not settled by a scan's close: a live table the writer's freeze has
    /// settled is still the state's for the moment until the freeze
    /// publishes, and a landing in that moment took the store for one no
    /// handle wrote and walked its pieces' bounds for forms nothing would
    /// make. Asked of the tables themselves, so that no publish can make a
    /// state that says otherwise of what it holds; a table goes from open
    /// to settled and never back, and no state a table stands in open
    /// holds a form (`Db::share_begins`), so every form a state takes once its
    /// tables have settled is made over what they hold for good. At most
    /// `FROZEN_CAP` tables beside the live one.
    pub(super) fn sharing(&self) -> bool {
        // The settling read first: a scan's close stores its tag before it
        // settles the table (`settle_idle`).
        let live = self.mem.shared.as_deref().is_some_and(|st| {
            !self.mem.settled.load(AtomicOrdering::Acquire)
                || st.idle_tag.load(AtomicOrdering::Acquire) == 0
        });
        live || self
            .frozen
            .iter()
            .any(|t| t.shared.is_some() && !t.settled.load(AtomicOrdering::Acquire))
    }

    pub(super) fn has_tombstones(&self) -> bool {
        self.segs_tombs || self.mem.tombs() > 0 || self.frozen.iter().any(|f| f.tombs() > 0)
    }

    /// `has_tombstones` of the sources below the live table.
    pub(super) fn older_tombstones(&self) -> bool {
        self.segs_tombs || self.frozen.iter().any(|f| f.tombs() > 0)
    }

    /// `replaced` for the state that replaces this one, with `old`, the
    /// live table, replaced as well when it is: the tables from
    /// `keep.from`, a value of `lives`, on, and of those the newest, at
    /// most `REPLACED_CAP` and while they take no more than `keep.bytes`
    /// (`Options::upkeep_keep_bytes`), one at least, since a look that has
    /// fallen further behind drops its tables anyway.
    pub(super) fn replaced_after(
        &self,
        old: Option<&std::sync::Arc<MemTable>>,
        keep: Option<Keep>,
    ) -> Vec<std::sync::Arc<MemTable>> {
        let Some(keep) = keep else {
            return Vec::new();
        };
        let replaced = self.replaced();
        let first = self.lives - replaced.len() as u64;
        let all: Vec<_> = replaced.iter().chain(old).collect();
        let mut skip = (keep.from.saturating_sub(first) as usize)
            .max(all.len().saturating_sub(REPLACED_CAP))
            .min(all.len());
        if keep.bytes != u64::MAX {
            let mut taken = 0u64;
            let mut held = 0usize;
            for t in all[skip..].iter().rev() {
                taken = taken.saturating_add(t.kept_bytes());
                if held > 0 && taken > keep.bytes {
                    break;
                }
                held += 1;
            }
            skip = all.len() - held;
        }
        all[skip..].iter().map(|t| (*t).clone()).collect()
    }

    /// `replaced` less the tables live before `from`, a value of `lives`:
    /// the ones a look that stands at `from` has read.
    pub(super) fn drop_replaced_before(&self, from: u64) {
        let mut replaced = self.replaced();
        let first = self.lives - replaced.len() as u64;
        let skip = (from.saturating_sub(first) as usize).min(replaced.len());
        replaced.drain(..skip);
    }

    /// Whether `replaced` keeps fewer tables than were live since the
    /// upkeep's look, which stands at `Shared::upkeep_lives`: the
    /// look is further behind than what was kept for it, and drops its
    /// tables when it comes. Asked of a state just published with `keep`,
    /// where that publish found a look to keep tables for.
    ///
    /// Judged by where the look stands after the publish, not by
    /// `keep.from`, the position the publish read before it made the
    /// state. A look can land between that read and the swap: it stores
    /// its position and drops the table it has read, and the swap trims
    /// the new state's list by the position it reads after (`swap_state`),
    /// so the list is short of `keep.from` while the look is no further
    /// behind than the list keeps. Judged by `keep.from`, that was an ask
    /// to give the forms up for a look that was current, and the upkeep
    /// thread's next step dropped every copy the store held.
    ///
    /// The list is read first and the position after it. Each trim of a
    /// list is made under the list's lock, after its maker stored or
    /// loaded a position at least the trim's bound: the look stores its
    /// position and then trims (`Reader::note_over`), and a publish loads
    /// it and then trims (`swap_state`). A list read after a trim is read
    /// after that store or load by the lock's order, so the position read
    /// next is at least the bound, and every table the trim dropped is
    /// one the look has read. A list read before a trim is the longer for
    /// it, which asks nothing more. So there is no fence here: the two
    /// sides are a message passed through the lock, not stores that each
    /// side makes and then reads the other's. A look's position only
    /// rises, except to `u64::MAX` where the forms were given up, which
    /// asks nothing, so a position read here is never behind `keep.from`
    /// and this asks only where the old judgement asked.
    ///
    /// A test can hold the writer between the two reads
    /// (`Db::look_inside_a_freeze`), where a look that lands there trims
    /// this state's list: read in the other order, the list was short of
    /// a position read before the look moved, and the ask came all the same.
    pub(super) fn keeps_short(&self, keep: Option<Keep>, shared: &Shared) -> bool {
        if !keep.is_some_and(|k| k.from != u64::MAX) {
            return false;
        }
        let kept = self.replaced_kept() as u64;
        if shared.kept_hold.load(AtomicOrdering::Relaxed) & KEPT_HOLD_ASK != 0 {
            Db::ask_held(shared, keep, self.lives);
        }
        let from = shared.upkeep_lives.load(AtomicOrdering::SeqCst);
        from != u64::MAX && self.lives.saturating_sub(from) > kept
    }

    /// The tables kept for the upkeep's look, under their lock. The lock
    /// is in the state, so its guard goes before the pin that keeps the
    /// state does.
    pub(super) fn replaced(&self) -> std::sync::MutexGuard<'_, Vec<std::sync::Arc<MemTable>>> {
        self.replaced.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// How many `replaced` holds, with no guard handed out.
    pub(super) fn replaced_kept(&self) -> usize {
        self.replaced().len()
    }

    /// Whether a level-0 piece stands: the last segment is one, or none is,
    /// the partitions sorting first (`sort_segs`).
    #[inline]
    pub(super) fn pieces_stand(&self) -> bool {
        self.segs.last().is_some_and(|s| s.is_piece())
    }

    /// The level-0 pieces a read of a key in partition `at` consults,
    /// oldest first: those whose range meets the partition's, and every
    /// piece where no partition stands. When every piece is aligned to a
    /// partition the pieces sort by lower fence and then by sequence, so one
    /// range's are consecutive, and two binary searches bound them.
    /// Otherwise the publish found them (`placed`), and one of them may
    /// reach past the partition's range on either side.
    #[inline]
    pub(super) fn pieces_over(&self, np: usize, at: usize) -> &[std::sync::Arc<Seg>] {
        let l0 = &self.segs[np..];
        // No piece at all is the store a drain left, and every read of
        // one paid the call and the two searches below to learn it: 49
        // instructions of a point read's 959, by callgrind.
        if l0.is_empty() || at >= np {
            return l0;
        }
        if !self.l0_aligned {
            return self.pieces_placed(at);
        }
        self.pieces_aligned_over(l0, at)
    }

    /// The place of the partition `seg` is, if this state holds it as one.
    pub(super) fn place_of(&self, seg: &Seg) -> Option<usize> {
        let parts = &self.segs[..self.parts];
        part_at(parts, &seg.lo, &seg.hi).filter(|&p| std::ptr::eq(parts[p].as_ref(), seg))
    }

    /// The pieces that meet partition `at`, by their places among the
    /// pieces and in their order: its run where every piece is aligned to
    /// a partition, and else a walk of them. For one partition; whoever
    /// asks it of every one takes `pieces_met`.
    pub(super) fn pieces_met_at(&self, at: usize) -> impl Iterator<Item = usize> + '_ {
        let (parts, l0) = self.segs.split_at(self.parts);
        let run = match self.piece_runs.get(at) {
            Some(&(from, to)) if self.l0_aligned => from as usize..to as usize,
            _ => 0..l0.len(),
        };
        run.filter(move |&j| fences_met(parts, &l0[j].lo, &l0[j].hi).contains(&at))
    }

    /// `pieces_over` for a store whose pieces are aligned to its
    /// partitions: the run of them over partition `at`.
    pub(super) fn pieces_aligned_over<'a>(
        &'a self,
        l0: &'a [std::sync::Arc<Seg>],
        at: usize,
    ) -> &'a [std::sync::Arc<Seg>] {
        let (from, to) = State::aligned_run(self.segs[at].lo.as_slice(), l0);
        &l0[from..to]
    }

    /// The run of `l0`, pieces each aligned to a partition, over the
    /// partition whose lower fence is `lo`: the one definition, which
    /// `pieces_aligned_over` asks at a read and `placing` at a publish.
    pub(super) fn aligned_run(lo: &[u8], l0: &[std::sync::Arc<Seg>]) -> (usize, usize) {
        // The first partition's lower fence is empty, and so is that of
        // every piece aligned to it; see `below_lo` for why an empty fence
        // is never handed to a compare.
        let before =
            |s: &std::sync::Arc<Seg>| !lo.is_empty() && (s.lo.is_empty() || s.lo.as_slice() < lo);
        let same = |s: &std::sync::Arc<Seg>| {
            s.lo.is_empty() == lo.is_empty() && (lo.is_empty() || s.lo.as_slice() == lo)
        };
        let from = l0.partition_point(before);
        (from, from + l0[from..].partition_point(same))
    }

    /// `parts`, `piece_runs`, `placed` and `fence_words` for sorted segments
    /// and their `l0_aligned`.
    #[allow(clippy::type_complexity)]
    pub(super) fn placing(
        segs: &[std::sync::Arc<Seg>],
        l0_aligned: bool,
    ) -> (
        usize,
        Vec<(u32, u32)>,
        std::sync::Arc<[std::sync::Arc<Seg>]>,
        std::sync::Arc<[(u128, u8)]>,
    ) {
        let np = segs.partition_point(|s| s.level > 0);
        let words = fence_words_of(segs[..np.saturating_sub(1)].iter().map(|p| p.hi.as_deref()));
        let l0 = &segs[np..];
        if l0.is_empty() || np == 0 {
            return (np, Vec::new(), Default::default(), words);
        }
        if !l0_aligned {
            // In the pieces' own order, which is by age here (`sort_segs`).
            let mut placed = Vec::with_capacity(l0.len());
            let runs = pieces_met(&segs[..np], l0)
                .iter()
                .map(|met| {
                    let from = placed.len() as u32;
                    placed.extend(met.map(|j| l0[j].clone()));
                    (from, placed.len() as u32)
                })
                .collect();
            return (np, runs, placed.into(), words);
        }
        let runs = segs[..np]
            .iter()
            .map(|p| {
                let (from, to) = State::aligned_run(p.lo.as_slice(), l0);
                (from as u32, to as u32)
            })
            .collect();
        (np, runs, Default::default(), words)
    }

    /// The partition whose range holds `key`: the first whose upper fence
    /// is above it. By the fences' words where the state has them, else by
    /// their bytes; the two agree for every fence a word holds
    /// (`fence_word`).
    #[inline(always)]
    pub(super) fn part_of(&self, key: &[u8]) -> usize {
        let np = self.parts;
        if np <= 1 {
            return 0;
        }
        part_by(Some(&*self.fence_words), np, key, || {
            self.segs[..np].partition_point(|s| s.hi.as_ref().is_some_and(|h| h.as_slice() <= key))
        })
    }

    /// `e`, met by a point read of `key` in the partition that holds it, with
    /// the segment named (`Seg::said`). By the key and not by the segment,
    /// whose address a read would have to keep through the read of it: an
    /// instruction a read, by `cost`, for a failure alone.
    #[cold]
    #[inline(never)]
    pub(super) fn part_read_failed(
        &self,
        key: &[u8],
        e: impl Into<std::io::Error>,
    ) -> std::io::Error {
        self.segs[self.part_of(key)].said("segment read", e)
    }

    /// `pieces_over(self.parts, at)` by the runs the publish took
    /// (`piece_runs`): a load where that is two searches of the pieces.
    #[inline(always)]
    pub(super) fn pieces_placed(&self, at: usize) -> &[std::sync::Arc<Seg>] {
        let l0 = &self.segs[self.parts..];
        match self.piece_runs.get(at) {
            Some(&(from, to)) => {
                let of = if self.l0_aligned { l0 } else { &self.placed };
                &of[from as usize..to as usize]
            }
            None => l0,
        }
    }
}

/// The smallest a `seal_max_pct` cap may make the seal, and
/// the variable the sweep turned on rather than the share.
///
/// At ten thousand keys the store is about 600 KB, so any floor below it
/// binds. With the floor at 64 KiB a tenth of the store is 64 KiB, the
/// memtable seals on nearly every commit, and ycsb-F reads 0.571x of the
/// uncapped arm (0/15, p=0.000); at 256 KiB, ycsb-E reads 0.792x and the
/// threaded scan mix 0.673x (0/9 and 1/9, p<=0.039). At a megabyte the
/// rung is clean -- every mix within noise -- and keeps a 1.755x on the
/// fully unmerged lag point, while a hundred thousand keys, whose store
/// clears the floor, keeps the whole win. So the floor is what makes the
/// cap a no-op on a store too small to have a lag problem.
pub(super) const SEAL_CAP_FLOOR: usize = 1 << 20;

/// The most a merge's cuts would hold of the keys it walks over `segs`
/// (`Slicer`): under given fences the keys of the fence it walks, at most
/// a partition's keys with those of every piece that meets it, and with
/// none every key; each at most `FENCE_MAX` bytes beside its offset. A
/// piece that meets two partitions is counted in each, and keys two
/// inputs share are counted twice: the most, never less. Read with the
/// room, once a table (`Options::room_top`).
///
/// And what the merges' writers hold of their outputs, `merges` of them at
/// once (`Options::merges_most`): the smaller of an output's blocks and its records
/// (`SegmentWriter::hold_records`), so of a range's the smaller of what its
/// inputs have, and half an output, `limit` bytes, at the most.
///
/// It leaves out inputs with no block whose runs join into runs a block
/// takes: the output's records are held then, with every run still inline
/// among them. Where all join that is a key and an extent each, about three
/// megabytes of a full partition of eight hundred bytes a key; where some
/// join and the others stay inline, half an output at the most. Nothing
/// known before the merge tells such inputs from those of any shuffled
/// load, whose merges hold nothing. What a writer holds is counted from
/// then on all the same: a reading of the platform taken while it stands
/// has it among the others' anonymous bytes (`Options::room_top`), and
/// what it grew by between two readings in the step (`Room::stepped`).
#[cold]
#[inline(never)]
pub(super) fn merge_reserve(segs: &[std::sync::Arc<Seg>], limit: usize, merges: usize) -> u64 {
    let np = segs.partition_point(|s| s.level > 0);
    let (parts, pieces) = segs.split_at(np);
    let of = |q: &std::sync::Arc<Seg>| {
        let blocks = q.blob.block_region_most();
        let recs = if blocks > 0 { q.blob.index_bytes() } else { 0 };
        (q.blob.keys() as u64, blocks, recs as u64)
    };
    let sum = |a: (u64, u64, u64), b: (u64, u64, u64)| (a.0 + b.0, a.1 + b.1, a.2 + b.2);
    let held = |(_, blocks, recs): (u64, u64, u64)| blocks.min(recs).min(limit as u64 / 2);
    let (keys, held) = if parts.is_empty() {
        let all = pieces.iter().map(of).fold((0, 0, 0), sum);
        (all.0, held(all))
    } else {
        let mut all: Vec<_> = parts.iter().map(of).collect();
        for q in pieces {
            let more = of(q);
            for a in &mut all[fences_met(parts, &q.lo, &q.hi)] {
                *a = sum(*a, more);
            }
        }
        all.into_iter()
            .map(|a| (a.0, held(a)))
            .fold((0, 0), |a, b| (a.0.max(b.0), a.1.max(b.1)))
    };
    keys.saturating_mul((FENCE_MAX + std::mem::size_of::<usize>()) as u64)
        .saturating_add(held * merges as u64)
}

/// The writer's tables that stand whatever the bounds on them
/// (`Options::room_top`): the live table, the one frozen table a freeze
/// lets through whatever it holds (`Options::frozen_bytes`), and the one
/// kept for the upkeep's look (`Options::upkeep_keep_bytes`).
pub(super) const TABLES_AT_THE_FLOORS: u64 = 3;

/// Data bytes per file byte, as a fraction, at the shape the seal rules
/// were tuned in: the store's size in their terms is its key and value
/// bytes scaled by the inverse, so the cadence stays where the tuning left
/// it for the records it was tuned with and does not move with the format.
/// Also the estimate for a segment that recorded no payload.
///
/// The suite's partitions in full records weigh 1.37-1.43 times the key
/// and value bytes they hold, ordered load or shuffled; the spread is the
/// index's hash capacity, which steps with the key count. Seven fifths
/// sits inside it, so at the rungs where the cap binds the threshold is
/// within a few percent of the file rule's. The whole directory's bytes
/// per byte, WAL and ordered index included, run higher: that is a
/// different quantity, and three halves taken from it moved the full
/// records' seal by a tenth at three hundred thousand keys.
pub(super) const DATA_PER_FILE: (u64, u64) = (5, 7);

/// The most a segment is taken to hold by the word its file gives for it
/// (`Seg::data`): past any file's, and far enough under a `u64` that a sum
/// over a store's segments does not pass one.
pub(super) const DATA_MOST: u64 = 1 << 48;
