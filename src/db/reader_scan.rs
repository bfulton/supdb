//! The walk of a scan over the block cache, the segments and the memtable.

use super::*;
use crate::blob::Values;

impl Reader {
    /// The rest of a block scan of `limit` whose walk stopped at a cut
    /// window with `seen` keys handed over, over the snapshot in hand:
    /// walked again from just above the window's last key
    /// (`FormsState::resume_key`), and again from where each walk stops,
    /// until one ends at its limit or the store's end. A walk stops short
    /// only at a window cut short of its sources (`Overlay::cut`), whose
    /// last key it has handed over, so each walk starts above the one
    /// before it. What a walk counts a scan -- its tick, and the scan it
    /// says happened -- is taken back here before each walk, so that the
    /// scan going on counts nothing twice.
    ///
    /// Once a walk has handed over less than half of a window, each walk's
    /// first window is twice the one before it, up to `WIDE_WINDOW`, whatever
    /// is left to hand over: with a window of what is left, a scan of one
    /// key made a walk for each dead key it met. Such a walk is a copy of
    /// its own (`scan_blocks`), one for every caller's callback; a scan of
    /// living keys longer than `WIDE_WINDOW` goes on in the walk it began.
    #[cold]
    #[inline(never)]
    pub(super) fn scan_blocks_resumed<F: FnMut(&[u8], &[u8])>(
        &self,
        limit: usize,
        mut seen: usize,
        unsealed: &Snapshot,
        f: &mut F,
    ) -> Result<usize> {
        let mut from = Vec::new();
        // What the walk before had left to hand over and what it did, and
        // the next window's floor: zero until a walk met mostly dead keys.
        let (mut left, mut got, mut width) = (limit, seen, 0usize);
        loop {
            let asked = left.min(WIDE_WINDOW);
            if got < asked.div_ceil(2) {
                width = (width.max(asked) * 2).min(WIDE_WINDOW);
            }
            left -= got;
            {
                let mut k = self.fs().resume_key.borrow_mut();
                debug_assert!(k.as_slice() > from.as_slice(), "a resumed walk moves on");
                std::mem::swap(&mut from, &mut k);
            }
            let cut = self.fs().walk_cut.replace(0);
            // A test's: the forms' position moved to this handle's between
            // the walk and the take-back, as the writer's settle moves it,
            // and put back after (`Reader::move_forms_at_resume`).
            let moved = (self.shared.resume_forms.load(AtomicOrdering::Relaxed))
                .then(|| self.forms_bound())
                .flatten()
                .map(|n| self.state().forms_at.swap(n, AtomicOrdering::AcqRel));
            self.uncount_scan(cut & 2 != 0);
            if let Some(was) = moved {
                self.state().forms_at.store(was, AtomicOrdering::Release);
            }
            let walked = if width > left {
                self.fs().window_least.set(width);
                let mut f: &mut dyn FnMut(&[u8], &[u8]) = &mut *f;
                self.scan_blocks::<_, true>(&from, left, unsealed, &mut f)
            } else {
                self.scan_blocks::<F, false>(&from, left, unsealed, f)
            };
            let again = match &walked {
                Ok(n) => {
                    self.note_walked(*n);
                    got = n & !WALK_CUT;
                    seen += got;
                    n & WALK_CUT != 0
                }
                Err(_) => false,
            };
            if !again {
                // The buffer back for the next resume, whatever the walk said.
                if self.fs().resume_key.borrow().capacity() < from.capacity() {
                    *self.fs().resume_key.borrow_mut() = from;
                }
                self.fs().walk_cut.set(0);
                return walked.map(|_| seen);
            }
        }
    }

    /// What a block walk counts a scan (`scan_blocks`), taken back ahead of
    /// a walk that is the same scan going on (`scan_blocks_resumed`): the
    /// tick, and where the store keeps forms beside its commits the scan
    /// the writer's own handle says happened and the look at the canonical
    /// forms, its hit where `hit` says the walk counted one -- the walk's
    /// own word (`FormsState::walk_cut`), since the forms' position may
    /// have moved since the walk read it, and a hit taken back that was
    /// never counted wraps the count. A handle with a slot says a scan once
    /// a commit, by compare, and is left to say none for the walk made
    /// again whatever committed meanwhile: the one scan was said.
    #[cold]
    pub(super) fn uncount_scan(&self, hit: bool) {
        let fs = self.fs();
        fs.scan_tick.set(fs.scan_tick.get().wrapping_sub(1));
        if !self.opts.commit_forms() {
            return;
        }
        let st = self.state();
        match self.slot {
            Some(_) => {
                self.signalled.set((st.gen, self.mem().committed_log()));
                let s = self.own();
                s.tried.fetch_sub(1, AtomicOrdering::Relaxed);
                if hit {
                    s.hit.fetch_sub(1, AtomicOrdering::Relaxed);
                }
            }
            None => {
                st.scans.fetch_sub(1, AtomicOrdering::Relaxed);
                self.shared.scans_life.fetch_sub(1, AtomicOrdering::Relaxed);
                if self.counted {
                    st.reader_scans.fetch_sub(1, AtomicOrdering::Relaxed);
                }
            }
        }
    }

    /// A test's: while `on`, the forms' position reads as this handle's own
    /// at a resumed walk's take-back and is put back after it, as where the
    /// writer's settle reaches the handle's position between a walk and
    /// the walk made again (`Reader::uncount_scan`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn move_forms_at_resume(&self, on: bool) {
        self.shared.resume_forms.store(on, AtomicOrdering::Relaxed);
    }

    /// Block `b` of partition `p` as published, for a snapshot's handle to
    /// file into its own table where it would build one, or none where the
    /// block is the handle's own to build. A snapshot's scan walks its own
    /// table alone, so that no callback runs with a published form in hand
    /// for a pin to hold: it takes the form's own `Arc`, under a look's pin
    /// (`reach`), or the clean form where the table is complete and holds
    /// none. The published forms are current to the handle's position once
    /// the table's has reached it: what was replaced since says the later
    /// position it was published at and is not taken, nor is a wide one,
    /// which names what its maker holds.
    pub(super) fn adopt_form(&self, p: usize, b: usize) -> Option<std::sync::Arc<Cached>> {
        if self.reaches() || !self.opts.commit_forms() {
            return None;
        }
        self.adopt_published(p, b)
    }

    /// `adopt_form` past its test, for a snapshot's handle alone.
    #[cold]
    #[inline(never)]
    fn adopt_published(&self, p: usize, b: usize) -> Option<std::sync::Arc<Cached>> {
        let bound = self.forms_bound()?;
        let _reach = self.reach();
        debug_assert!(self.reaches(), "a form followed past the snapshot's end");
        let st = self.state();
        let at = st.forms_at.load(AtomicOrdering::Acquire);
        if at == FORMS_AT_NONE || at < bound {
            return None;
        }
        // Read before the slot: a block published after this, with the word
        // it makes true, is not one that was empty for being clean.
        let complete = st.forms_complete.load(AtomicOrdering::Acquire);
        let e = st.forms.get(p)?.get(b)?.load(AtomicOrdering::Acquire);
        if e.is_null() {
            return complete.then(|| self.fs().clean.clone());
        }
        // SAFETY: loaded under the look's pin, and a form replaced in its
        // slot is freed only past every pin with no end, as the look's is.
        let e = unsafe { &*e };
        (e.at <= bound && !matches!(*e.form, Cached::Wide(_))).then(|| e.form.clone())
    }

    /// The scan over partitions and everything above them, block by block: a
    /// cached copy is walked, a clean block is walked in the partition, a
    /// sparse one with its deltas, and a block not yet seen is built first. A
    /// walk stops short of its limit at the store's end, or at a window cut
    /// short of its sources (`Overlay::cut`), where it says so
    /// (`FormsState::walk_cut`) and the scan goes on above the window's last
    /// key (`scan_blocks_resumed`).
    ///
    /// `WIDE` is such a walk whose window is wider than the keys it may still
    /// hand over (`Reader::window_least_or`). A copy of its own, so that no
    /// other scan is asked about it: as a test in the window's assembly it
    /// was five to nine instructions a scan, by the registers it took.
    pub(super) fn scan_blocks<F: FnMut(&[u8], &[u8]), const WIDE: bool>(
        &self,
        from: &[u8],
        limit: usize,
        unsealed: &Snapshot,
        f: &mut F,
    ) -> Result<usize> {
        let np = self.segs().partition_point(|s| s.level > 0);
        let l0 = &self.segs()[np..];
        let tick = {
            let t = self.fs().scan_tick.get().wrapping_add(1);
            self.fs().scan_tick.set(t);
            t
        };
        // The builder adopts the snapshot this walk holds, and started
        // without one it sorts every unsealed key itself: a lazy walk
        // that started it made four builds on the builder's core over
        // four passes at three hundred thousand keys that the eager
        // scan never made, twice what the lazy scans saved.
        // A builder over other sources is none of this state's: a
        // publish that leaves the builder running -- the segment work's,
        // or a freeze that leaves the upkeep away -- would otherwise keep
        // this state's one run from ever starting.
        let gen = self.state().forms_gen;
        if self.opts.scan_cache_ahead()
            && self
                .fs()
                .ahead
                .borrow()
                .as_ref()
                .is_none_or(|a| a.gen != gen)
            && self.ahead_scanned()
        {
            let t = self.tick_start();
            self.start_ahead();
            self.scan_tick(4, t);
        }
        {
            let t = self.tick_start();
            self.install_ahead(unsealed);
            self.scan_tick(5, t);
        }
        // A reader handle whose watermark is the commit the
        // canonical forms were maintained at walks them and builds
        // nothing; with the table complete, a block with no form is
        // clean. The writer's own handle holds those forms already, with
        // whatever it has staged since settled into them.
        let st = self.state();
        // The regime's signal: a scan happened over this state since the
        // last commit. The writer's own handle says so at every scan; a
        // handle says so once per commit -- the count is compared, not
        // read -- so four handles scanning do not bump one line a
        // thousand times a millisecond.
        if self.opts.commit_forms() {
            let now = (st.gen, self.mem().committed_log());
            let signal = self.slot.is_none() || self.signalled.replace(now) != now;
            if signal {
                st.scans.fetch_add(1, AtomicOrdering::Relaxed);
                self.shared.scans_life.fetch_add(1, AtomicOrdering::Relaxed);
                self.note_scanner();
                if self.counted {
                    st.reader_scans.fetch_add(1, AtomicOrdering::Relaxed);
                }
            }
        }
        let mut canonical = self.opts.commit_forms()
            && self
                .forms_bound()
                .is_some_and(|n| st.forms_at.load(AtomicOrdering::Acquire) == n);
        let hit = canonical;
        if self.opts.commit_forms() && self.forms_bound().is_some() {
            match self.slot {
                Some(_) => {
                    let s = self.own();
                    if canonical {
                        s.hit.fetch_add(1, AtomicOrdering::Relaxed);
                        // A snapshot's takes each into its own table
                        // (`adopt_form`) and none in place.
                        canonical = self.reaches();
                    }
                    s.tried.fetch_add(1, AtomicOrdering::Relaxed);
                }
                None => {
                    self.shared
                        .canon_tried
                        .fetch_add(1, AtomicOrdering::Relaxed);
                    if canonical {
                        self.shared.canon_hit.fetch_add(1, AtomicOrdering::Relaxed);
                    }
                }
            }
        }
        let complete = canonical && st.forms_complete.load(AtomicOrdering::Acquire);
        // One context for the scan: its tombstone flag is a walk over every
        // segment, which a context per block paid on every sparse walk.
        let mut ctx = self.build_ctx();
        ctx.asked = true;
        // The per-block bookkeeping is dead under the default
        // options -- the shed that reads `touched` returns at once with
        // no budget, and `dense` is written only by a promotion -- and
        // each of those is an array as long as the partition's blocks in
        // an allocation of its own, so reading one is a cold line of its
        // own on a scan that streams past the cache.
        let bookkeep = self.cache_binds();
        let mut seen = 0usize;
        let mut cursor: &[u8] = from;
        // The partitions tile the key space in order, so the first that
        // may reach the start is found by binary search and every one
        // after it may; filtering each in turn was a fence compare per
        // partition below the start, on every scan. No scan is of no key
        // (`Reader::scan_body`), so the limit is asked of as a partition is
        // left, and a scan of one is asked nothing about the next.
        debug_assert!(limit > 0);
        let first = self.first_reaching(np, from);
        for (pi, seg) in self.segs()[..np].iter().enumerate().skip(first) {
            let src = Sources { seg, l0 };
            // One cursor for the blocks this scan walks in the partition
            // (`Options::zpages_scan_cursor`); under the seam's off each
            // block places its own below.
            let mut shared = PartReader::new(self, seg);
            cursor = seg.cursor_from(cursor);
            // An empty partition has one block, over no record and
            // whatever the memtables and the pieces hold in its range:
            // the seek answers rank zero, the table's one block is
            // walked as the overlay alone.
            let keys = seg.blob.keys();
            let (mut rank, mut same, mut ask) = if shared.on {
                self.scan_seek_z(seg, cursor, limit - seen)
            } else {
                let (rank, same) = self.scan_seek(seg, cursor);
                (rank, same, zfile::ZAsk::NONE)
            };
            if same.is_none() {
                (rank, same) = self.start_past_lost(seg, cursor);
            }
            // Whether the rank is the cursor's. Beside a record that does not
            // read it may be a later one: a copy is searched for the cursor,
            // and so is the next where it has no key from it on, and a walk of
            // the records meets the lost one.
            let placed = same.is_some();
            let owner = if same == Some(true) {
                rank
            } else {
                rank.saturating_sub(1)
            };
            let nblocks = seg.blocks();
            let tables = self.fs().tables.borrow();
            let mut held = tables[pi].borrow_mut();
            if held.is_none() {
                // A table is made against the snapshot's bounds.
                *held = Some(self.make_table(seg, l0, unsealed)?);
                self.fs().cache_used.set(true);
            }
            let table = held.as_mut().expect("just made");
            if table.snap_gen != self.fs().snap_gen.get() {
                table.resnap(seg, unsealed, self.fs().snap_gen.get());
            }
            // Clean throughout is a statement about the snapshot's span
            // over the partition, which is re-taken above only with a
            // snapshot in hand: a carry leaves the span empty, so without
            // one the shortcut would walk the partition past every
            // unsealed key over it. The blocks below answer rightly
            // either way.
            if table.clean_throughout() && !canonical {
                // The suite's scan workload, and any store between a flush
                // and its next write: one walk from the seek, as the bulk
                // walk makes it. Measured through the blocks it was a
                // tenth slower, in first touches and bookkeeping.
                if rank < keys {
                    let want = (keys - rank).min(limit - seen);
                    self.ask_records(seg, rank, want);
                    seen += if shared.on {
                        self.scan_run_z(seg, &mut ask, rank, want, &mut *f)?
                    } else {
                        self.raw_run(seg, rank, want, &mut *f)?
                    };
                }
                match &seg.hi {
                    Some(h) => {
                        cursor = h.as_slice();
                        if seen >= limit {
                            break;
                        }
                        self.scan_enter(pi + 1);
                        continue;
                    }
                    None => break,
                }
            }
            let mut b = owner / CACHE_BLOCK;
            let mut first = true;
            let began = seen;
            // Whether the block this iteration walks was fetched by the
            // one before, as the next block it would cross into: the
            // same span from the same rank, issued twice.
            let mut fetched = false;
            let mut takes = 0u64;
            // The block in which the scan next asks for pages: at its first
            // record, before the walk comes to where the ask falls due.
            let mut upto = ask.at / CACHE_BLOCK;
            while seen < limit && b < nblocks {
                let lo = b * CACHE_BLOCK;
                let hi = ((b + 1) * CACHE_BLOCK).min(keys);
                if b >= upto {
                    self.ask_on(seg, &mut ask, rank.max(lo), limit - seen);
                    upto = ask.at / CACHE_BLOCK;
                }
                let mut own = (!self.opts.zpages_scan_cursor()).then(|| PartReader::new(self, seg));
                let pr: &mut PartReader<'_> = match own.as_mut() {
                    Some(p) => p,
                    None => &mut shared,
                };
                // What the scan still wants, exact here: the runs below
                // tell the cursor it is ahead of them.
                pr.wants(limit - seen);
                let from_key: &[u8] = if first { cursor } else { b"" };
                // A wide form is the handle's own to walk against its own
                // list of filed keys, so it is never taken from the
                // table; a reader that meets one builds as before.
                let canon: Option<&Cached> =
                    match canonical.then(|| self.canonical(pi, b)).flatten() {
                        Some(Cached::Wide(_)) => None,
                        Some(f) => {
                            takes += 1;
                            Some(f)
                        }
                        None if complete => Some(&Cached::Clean),
                        None => None,
                    };
                if canon.is_none() && table.slots[b].is_none() {
                    self.snap_ahead(pr, table, seg, unsealed)?;
                    self.build_slot(&ctx, src, None, table, pi, b, unsealed)?;
                }
                if bookkeep && canon.is_none() {
                    table.touched[b] = tick;
                }
                // A block wide by the covered rule is walked on its first
                // touch and copied on its second: the rule saves the copy
                // where a block is met once, which is the pass after a
                // burst, and a copy of the run is what a block read again
                // and again wants -- ycsb-E at a hundred thousand keys
                // read 0.58x with every touch assembling the window.
                // A block wide by its count is copied once its walks have
                // paid for the copy, and kept past the wide bound
                // (`Options::forms_copy_hot_wide`).
                let mut recopy = false;
                let mut wide_copy = false;
                let mut wide_rent: Option<u64> = None;
                let hot_wide = self.opts.forms_copy_hot_wide()
                    && matches!(table.slots[b].as_deref(), Some(Cached::Wide(w)) if !w.covered && !w.heavy);
                // The copy's merge: every source's run over the block and
                // the block's records.
                let entries = if hot_wide {
                    BuildCtx::overlay_sum(table, b) + ((b + 1) * CACHE_BLOCK).min(keys)
                        - b * CACHE_BLOCK
                } else {
                    0
                };
                let mut room = false;
                if let (None, Some(Cached::Wide(w))) = (canon, wide_mut(&mut table.slots[b])) {
                    w.walks = w.walks.saturating_add(1);
                    room = w.short && self.room_now();
                    wide_copy = hot_wide && self.wide_copy_pays(w, entries);
                    // No price asked of a covered block, which is under the wide
                    // bound in every source, and past it none is built without
                    // `wide_copy`.
                    recopy = wide_copy || w.covered && w.walks >= 2;
                }
                if room {
                    self.unlist(pi, b, table);
                    self.build_slot(&ctx, src, None, table, pi, b, unsealed)?;
                }
                if recopy {
                    self.recopy_slot(src, table, (pi, b), unsealed, wide_copy.then_some(entries))?;
                }
                let mut grew = 0;
                if let (None, Some(Cached::Wide(w))) = (canon, wide_mut(&mut table.slots[b])) {
                    // Filed since the order was made: sorted and merged in.
                    let filed = &table.added[b];
                    if filed.len() > w.seen {
                        let fresh = ctx.sorted_filed(&filed[w.seen..]);
                        let key_of = |slot: u32| self.mem().key_of(self.mem().entry(slot as usize));
                        let mut merged = Vec::with_capacity(w.sorted.len() + fresh.len());
                        let (mut i, mut j) = (0usize, 0usize);
                        while i < w.sorted.len() || j < fresh.len() {
                            let take_old = j >= fresh.len()
                                || (i < w.sorted.len()
                                    && key_of(w.sorted[i].0) <= key_of(fresh[j].0));
                            if take_old {
                                merged.push(w.sorted[i]);
                                i += 1;
                            } else {
                                merged.push(fresh[j]);
                                j += 1;
                            }
                        }
                        grew = (merged.len() - w.sorted.len()) * 8;
                        w.sorted = merged;
                        w.seen = filed.len();
                    }
                }
                if grew > 0 && table.listed[b] == u32::MAX {
                    self.list_built_bytes(pi, b, table, grew);
                } else if grew > 0 {
                    self.set_cache_bytes(self.fs().cache_bytes.get() + grew);
                }
                // This block's cold lines, and the next block's when the
                // scan will cross into it, fetched while this one walks.
                let ahead = limit - seen;
                // The choice, per read and per block: the copy when this
                // block is also held as one, the cheap form when it is
                // not. Both are current -- a write drops the copy and
                // patches the cheap form -- so the pick costs one load
                // and a branch.
                let form: &Cached = match canon {
                    Some(f) => f,
                    None => table.slots[b].as_deref().expect("just built"),
                };
                let start = if !first { lo } else { rank.max(lo) };
                // The kind the walk reads, for the conversion's credit after
                // it, which judges what was walked.
                let walked_kind: u8 = match form {
                    Cached::Block(_) => 0,
                    Cached::Sparse(_) => 1,
                    Cached::Clean => 2,
                    Cached::Wide(_) => 3,
                };
                self.fs().choices.add(3, 1);
                self.fs().walk_kinds.add(
                    match form {
                        Cached::Block(_) => 0,
                        Cached::Sparse(_) => 1,
                        _ => 2,
                    },
                    1,
                );
                let took_from = seen;
                // Whether a window this block's walk took was cut short of
                // its sources (`Overlay::cut`) with the limit not reached:
                // the scan resumes just above the window's last key, kept in
                // the handle's buffer where the cut is found
                // (`Reader::note_cut`). A word the turn carries, where a key
                // of its own was a vector each block made, tested and
                // dropped (`scripts/cost.sh`).
                let mut resumed = false;
                // The first block this turn walks: the clean run below may
                // take several, and the conversion's credit after the walk
                // is for a turn of one.
                let run_b0 = b;
                // The entry a copy's walk starts at, where the walk takes
                // it by rank: this block's start less its first rank.
                let copy_at = self.opts.copy_prefetch_span.then(|| start - lo);
                let copy_span = self.opts.copy_prefetch_span;
                // The entry a packed copy's walk starts at: the first of a
                // block after the scan's first, and in the first the
                // seek's rank less the block's, taken only by a copy whose
                // entries are the block's records.
                let packed_at = if !first {
                    Some((0, false))
                } else {
                    Some((start - lo, true))
                };
                if !fetched {
                    prefetch_block(
                        self.zc(seg).is_none().then(|| seg.raw()),
                        form,
                        copy_at,
                        start,
                        ahead,
                        // A block after the scan's first is walked from
                        // its first entry, whatever its copy holds.
                        copy_span.then_some(!first),
                        packed_at,
                    );
                }
                fetched = false;
                if hi - start < ahead && b + 1 < nblocks {
                    let next = match canonical.then(|| self.canonical(pi, b + 1)).flatten() {
                        Some(f) => {
                            takes += 1;
                            Some(f)
                        }
                        None if complete => Some(&Cached::Clean),
                        None => table.slots[b + 1].as_deref(),
                    };
                    if let Some(next) = next {
                        // In one burst at the block's start: paced through
                        // the walk of the block before, four lines of each
                        // buffer every sixteen entries, it read E 0.90x at
                        // ten million keys under 1.25 GiB in both reps.
                        prefetch_block(
                            self.zc(seg).is_none().then(|| seg.raw()),
                            next,
                            copy_at.map(|_| 0),
                            hi,
                            ahead - (hi - start),
                            copy_span.then_some(true),
                            Some((0, false)),
                        );
                        fetched = true;
                    }
                }
                match form {
                    Cached::Sparse(deltas) => {
                        seen += ctx.walk_deltas(
                            pr,
                            start..hi,
                            deltas,
                            from_key,
                            limit - seen,
                            &mut *f,
                        )?;
                    }
                    Cached::Clean => {
                        // Every clean block built after this one joins the
                        // run: on a store with nothing unsealed, a scan of
                        // a hundred entries is one walk, as the bulk walk
                        // makes it, not three block-sized ones.
                        let mut run_hi = hi;
                        let clean_at = |table: &BlockTable, b: usize| {
                            if canonical && complete {
                                st.forms[pi][b].load(AtomicOrdering::Acquire).is_null()
                            } else {
                                // With the canonical table incomplete a
                                // null form says nothing, and the block
                                // is this handle's slot's, as the walk
                                // above takes it.
                                (!canonical
                                    || st.forms[pi][b].load(AtomicOrdering::Acquire).is_null())
                                    && matches!(table.slots[b].as_deref(), Some(Cached::Clean))
                            }
                        };
                        // A block the run reaches with no form yet is built
                        // here, as the walk would build it at its next turn,
                        // and joins the run when it comes out clean: the
                        // cold partitions of a Zipfian mix are blocks no
                        // scan has visited, and a run that stopped at each
                        // paid the form file's dispatch per block. A walk
                        // without the snapshot cannot build, and stops as
                        // before.
                        while b + 1 < nblocks.min(upto) && run_hi - start < limit - seen {
                            let next = b + 1;
                            if table.slots[next].is_none()
                                && !(canonical && complete)
                                && (!canonical
                                    || st.forms[pi][next].load(AtomicOrdering::Acquire).is_null())
                            {
                                self.snap_ahead(pr, table, seg, unsealed)?;
                                self.build_slot(&ctx, src, None, table, pi, next, unsealed)?;
                            }
                            if !clean_at(table, next) {
                                break;
                            }
                            b += 1;
                            // The run took the block the next-block
                            // fetch was for; the block after it was not
                            // fetched.
                            fetched = false;
                            if bookkeep && !canonical {
                                table.touched[b] = tick;
                            }
                            run_hi = ((b + 1) * CACHE_BLOCK).min(keys);
                        }
                        if start < run_hi {
                            let want = (run_hi - start).min(limit - seen);
                            // The run through the scan's cursor, which
                            // stands where the last run ended; the
                            // dispatch afresh under the seam's off.
                            seen += if self.opts.zpages_scan_cursor() {
                                pr.scan(start, want, &mut *f)?
                            } else {
                                self.cache_scan(seg, start, want, &mut *f)?
                            };
                        }
                    }
                    Cached::Block(blk) => {
                        // The seek's rank is the entry when the copy's
                        // entries are the block's records; the cursor is
                        // above record `start - 1` and not above `start`,
                        // so no entry between them is skipped.
                        let at_rank = blk.identity_for(src.seg.keyseq) && placed;
                        let i = if !first {
                            0
                        } else if at_rank {
                            let i = (start - lo).min(blk.len());
                            // Of an index that is its segment's: one forged
                            // under a good checksum may begin a scan anywhere.
                            debug_assert!(
                                cfg!(supdb_guided)
                                    || i == blk.lower_bound(cursor)
                                    || seg.raw().seek(cursor) != rank,
                                "a copy's identity start disagrees with its search"
                            );
                            i
                        } else {
                            blk.lower_bound(cursor)
                        };
                        if first {
                            self.fs().copy_starts.add(usize::from(!at_rank), 1);
                        }
                        seen += blk.walk(i, limit - seen, &mut *f);
                    }
                    Cached::Wide(w) => {
                        // A hot wide block's walk pays the keys it merged
                        // toward the copy (`Reader::wide_copy_pays`).
                        let priced = self.opts.forms_copy_hot_wide() && !w.covered;
                        let window = match WIDE {
                            true => (from_key, self.window_least_or(limit - seen)),
                            false => (from_key, limit - seen),
                        };
                        let ov = ctx.overlay_window(src, table, b, unsealed, w, window)?;
                        seen += ctx
                            .walk_block(src, pr, start..hi, &ov, limit - seen, |_k| {}, &mut *f)?
                            .0;
                        resumed = ov.cut && seen < limit && self.note_cut(&ov);
                        let fs = self.fs();
                        fs.wide_walks.set(fs.wide_walks.get() + 1);
                        if priced {
                            wide_rent = Some(ov.over.len() as u64);
                        }
                    }
                }
                if let Some(merged) = wide_rent.take() {
                    if let (None, Some(Cached::Wide(w))) = (canon, wide_mut(&mut table.slots[b])) {
                        w.rent_keys = w.rent_keys.saturating_add(merged);
                    }
                }
                // A light sparse form's walk credits the block with what it
                // took, and the walk that takes it past the line has the
                // next fill visit the tables, where the upkeep thread
                // converts it (`Options::forms_convert_reads`).
                let conv = self.opts.forms_convert_reads;
                if conv > 0 && walked_kind == 1 && run_b0 == b && !canonical {
                    let light_from = match self.opts.forms_convert_from {
                        0 => CACHE_DENSE,
                        n => n,
                    };
                    if let Some(Cached::Sparse(sb)) = table.slots[b].as_deref() {
                        if (light_from..CACHE_DENSE).contains(&sb.ents.len()) {
                            let took = u32::try_from(seen - took_from).unwrap_or(u32::MAX);
                            let had = table.reads[b];
                            let now = had.saturating_add(took);
                            table.reads[b] = now;
                            if had < conv && now >= conv {
                                self.fs().tables_complete.set(false);
                            }
                        }
                    }
                }
                // A cut window walked to its last key short of the limit:
                // the rest of the scan from just above it, in a walk of its
                // own (`scan_body`).
                if resumed {
                    self.count_takes(takes);
                    self.fs().window_resumes.add(0, 1);
                    self.fs().walk_cut.set(1 | (u8::from(hit) << 1));
                    return Ok(seen | WALK_CUT);
                }
                b += 1;
                first = !placed && seen == began;
            }
            self.count_takes(takes);
            match &seg.hi {
                Some(h) => {
                    cursor = h.as_slice();
                    if seen >= limit {
                        break;
                    }
                    self.scan_enter(pi + 1);
                }
                None => break,
            }
        }
        Ok(seen)
    }

    /// A test's: which sources hold a record of `key`, whatever its values,
    /// for this handle -- the live or a frozen table, a level-0 piece, a
    /// partition.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn holders_of(&self, key: &[u8]) -> [bool; 3] {
        self.await_landing();
        let _e = self.entered();
        let unsealed = self.mem().slot_of(key, usize::MAX).is_some()
            || self
                .frozen()
                .iter()
                .any(|f| f.slot_of(key, usize::MAX).is_some());
        let mut held = [unsealed, false, false];
        for s in self.segs() {
            let r = s.ord.seek(key, |i| s.raw().key_at(i));
            if r < s.blob.keys() && s.raw().key_at(r) == Some(key) {
                held[if s.level > 0 { 2 } else { 1 }] = true;
            }
        }
        held
    }

    /// Where one key stands for this handle, for a test that found a scan
    /// answering it wrongly: its slots in the memtables, the handle's
    /// snapshot and bounds over it, what its block's table has filed and
    /// holds, and what is published for the block.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn debug_key(&self, key: &[u8]) -> String {
        self.await_landing();
        use std::fmt::Write as _;
        let entered = self.entered_home();
        // A read of the store's files as any: under a cipher a handle with a
        // snapshot holds the cache for one from here.
        self.zcensus_begin(false);
        let mut out = String::new();
        let held = self.slot.is_some() && !self.shared.readers.page_is_idle_at(self.own());
        let _ = write!(out, "cache held {held}; ");
        let mem = self.mem();
        let live = mem.slot_of(key, usize::MAX);
        let live_bound = mem.slot_of(key, self.len_bound.get());
        let _ = write!(
            out,
            "live slot {live:?} (within bound {live_bound:?}) mem.len {} len_bound {} log_len {} \
             log_bound {} wm {}; ",
            mem.len(),
            self.len_bound.get(),
            mem.log_len(),
            self.log_bound.get(),
            self.wm()
        );
        for (i, fr) in self.frozen().iter().enumerate() {
            let _ = write!(
                out,
                "frozen[{i}] slot {:?} len {}; ",
                fr.slot_of(key, usize::MAX),
                fr.len()
            );
        }
        let fs = self.fs();
        let _ = write!(
            out,
            "log_seen {} snap_entries {} snap_gen {} cache_used {} tables_complete {} \
             snap_added.len {}; ",
            fs.log_seen.get(),
            fs.snap_entries.get(),
            fs.snap_gen.get(),
            fs.cache_used.get(),
            fs.tables_complete.get(),
            fs.snap_added.borrow().len()
        );
        if let Some(slot) = live {
            let _ = write!(
                out,
                "snap_added has slot {} stale has {}; ",
                fs.snap_added.borrow().contains(&(slot as u32)),
                fs.snap_stale.borrow().contains(&(slot as u32))
            );
        }
        let np = self.segs().partition_point(|s| s.level > 0);
        for (what, held) in [("snapshot", &fs.scan_keys), ("order", &fs.order)] {
            let held = held.borrow();
            let Some((g, snap)) = held.as_ref() else {
                let _ = write!(out, "no {what}; ");
                continue;
            };
            let _ = write!(
                out,
                "{what} gen {g} live_len {} filed {} log_at {}: ",
                snap.live_len, snap.filed, snap.log_at
            );
            for (name, run) in [
                ("main", &snap.ents),
                ("side", &snap.side),
                ("fresh", &snap.fresh),
            ] {
                let at = snap.seek_in(run, key);
                let hit = run.get(at).filter(|e| snap.key_of(e) == key);
                let hit = hit.map(|e| (e.slot, e.run));
                let _ = write!(out, "{name} len {} seek {at} hit {hit:?}; ", run.len());
            }
            for (bi, base) in snap.bases.iter().enumerate() {
                let at = base.seek(key);
                let hit = base.get(at).filter(|(k, _)| *k == key);
                let hit = hit.map(|(_, e)| (e.slot, e.run));
                let _ = write!(out, "base[{bi}] len {} seek {at} hit {hit:?}; ", base.len());
            }
        }
        let st = self.state();
        for p in 0..np {
            let seg = &self.segs()[p];
            if seg.below_lo(key) || seg.hi.as_ref().is_some_and(|h| key >= h.as_slice()) {
                continue;
            }
            let (b, cut) = self.cache_owner_of(seg, key, 0);
            let _ = write!(
                out,
                "partition {p} blob {} block {b} cut {cut}: ",
                seg.blob.id()
            );
            // A handle that has walked no block holds no table for any
            // partition: indexed, this panicked for a store with the cache
            // off, in the one call made to find out what a handle holds.
            // No cell at all where the handle has made no table yet, or a
            // shared table has stood since it dropped them (`sharing`).
            let tables = fs.tables.borrow();
            let table = tables.get(p).map(|t| t.borrow());
            match table.as_ref().and_then(|t| t.as_ref()) {
                None => {
                    let _ = write!(out, "no table; ");
                }
                Some(t) => {
                    let kind = t.slots.get(b).and_then(|s| s.as_deref()).map(|c| match c {
                        Cached::Clean => "clean",
                        Cached::Sparse(_) => "sparse",
                        Cached::Block(_) => "copy",
                        Cached::Wide(_) => "wide",
                    });
                    let at = t.snap_at.get().map(|sb| (sb.live.at[b], sb.live.at[b + 1]));
                    let fat: Vec<(u32, u32)> = t
                        .snap_at
                        .get()
                        .iter()
                        .flat_map(|sb| sb.bases.iter().flatten())
                        .map(|sb| (sb.at[b], sb.at[b + 1]))
                        .collect();
                    let added: Vec<u32> = t
                        .added
                        .get(b)
                        .map(|l| l.iter().map(|&(s, _)| s).collect())
                        .unwrap_or_default();
                    let _ = write!(
                        out,
                        "table snap_gen {} blob {} pieces {} filed {} own form {kind:?} snap \
                         bounds {at:?} base bounds {fat:?} added {added:?}; ",
                        t.snap_gen,
                        t.blob,
                        t.pieces.len(),
                        t.filed
                    );
                }
            }
            let _reach = self.reach();
            let published = st.forms.get(p).and_then(|f| f.get(b)).map(|s| {
                let ptr = s.load(AtomicOrdering::Acquire);
                if ptr.is_null() {
                    "null"
                } else {
                    // SAFETY: this handle is pinned with no end (`reach`),
                    // and a form retired from a slot is freed only past
                    // every such pin.
                    match &*unsafe { &*ptr }.form {
                        Cached::Clean => "clean",
                        Cached::Sparse(_) => "sparse",
                        Cached::Block(_) => "copy",
                        Cached::Wide(_) => "marker",
                    }
                }
            });
            let _ = write!(
                out,
                "published {published:?} forms_at {} complete {} bound {:?}; ",
                st.forms_at.load(AtomicOrdering::Acquire),
                st.forms_complete.load(AtomicOrdering::Acquire),
                self.forms_bound()
            );
        }
        // The sources are asked for of a store that failed, too.
        let _ = entered.finish(Ok(()));
        out
    }

    /// This handle's block tables, for a count of what they hold. A table a
    /// scan's walk holds, where the count is asked from its callback, is
    /// left out.
    #[cfg(feature = "testing")]
    fn each_table(&self, mut f: impl FnMut(&BlockTable)) {
        for cell in self.fs().tables.borrow().iter() {
            if let Ok(Some(t)) = cell.try_borrow().as_deref().map(Option::as_ref) {
                f(t);
            }
        }
    }

    /// The cache's blocks by kind, for a measurement: clean, sparse, copies,
    /// wide.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn block_cache_kinds(&self) -> (usize, usize, usize, usize) {
        let _e = self.entered();
        let (mut clean, mut sparse, mut copies, mut wide) = (0usize, 0usize, 0usize, 0usize);
        self.each_table(|t| {
            for c in t.slots.iter().flatten() {
                match &**c {
                    Cached::Clean => clean += 1,
                    Cached::Sparse(_) => sparse += 1,
                    Cached::Block(_) => copies += 1,
                    Cached::Wide(_) => wide += 1,
                }
            }
        });
        (clean, sparse, copies, wide)
    }

    /// A test's: the writer's copies held as one stream of fixed-size
    /// records, and its copies (`Options::copy_packed`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn block_cache_packed(&self) -> (usize, usize) {
        let _e = self.entered();
        let (mut packed, mut copies) = (0usize, 0usize);
        self.each_table(|t| {
            for c in t.slots.iter().flatten() {
                if let Cached::Block(b) = &**c {
                    copies += 1;
                    packed += b.fixed.is_some() as usize;
                }
            }
        });
        (packed, copies)
    }

    /// A test's: the writer's copies that claim their entries are their
    /// partition's records, and of those the ones whose claim is of the
    /// partition their table now stands over (`CachedBlock::identity_for`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn block_cache_identity(&self) -> (usize, usize) {
        let _e = self.entered();
        let (mut claimed, mut holds) = (0usize, 0usize);
        self.each_table(|t| {
            for c in t.slots.iter().flatten() {
                if let Cached::Block(b) = &**c {
                    claimed += b.identity as usize;
                    holds += b.identity_for(t.keyseq) as usize;
                }
            }
        });
        (claimed, holds)
    }

    /// `Db::drop_forms`.
    #[cfg(feature = "testing")]
    pub(super) fn drop_forms(&mut self) {
        std::mem::forget(self.entered());
        let op = Op(self);
        self.drop_blocks_for(9);
        drop(op);
    }

    /// `Db::forget_forms_unretracted`.
    #[cfg(feature = "testing")]
    pub(super) fn forget_forms_unretracted(&mut self) {
        std::mem::forget(self.entered());
        let op = Op(self);
        for t in self.fs().tables.borrow().iter() {
            *t.borrow_mut() = None;
        }
        self.note_freed(self.fs().cache_bytes.get());
        self.set_cache_bytes(0);
        self.fs().built.borrow_mut().clear();
        self.fs().dirty_any.set(false);
        self.fs().dirty_blocks.borrow_mut().clear();
        self.fs().tables_complete.set(false);
        drop(op);
    }

    /// The cache's size, for a measurement: blocks held and bytes of keys and
    /// values in them.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn block_cache_size(&self) -> (usize, usize) {
        let _e = self.entered();
        let (mut blocks, mut bytes) = (0usize, 0usize);
        // The bytes the cache counts itself holding are the contents', or
        // with `Options::forms_to_fit` the buffers'; the walk adds up the
        // same by its own arithmetic.
        let fit = self.opts.counts_capacity();
        self.each_table(|t| {
            for c in t.slots.iter().flatten() {
                blocks += 1;
                match &**c {
                    Cached::Clean => {}
                    Cached::Sparse(b) => {
                        bytes += if fit {
                            b.keys.capacity() + b.ents.capacity() * 24 + b.vals.capacity()
                        } else {
                            b.keys.len() + b.ents.len() * 24 + b.vals.len()
                        };
                    }
                    Cached::Block(b) => {
                        bytes += if fit {
                            b.keys.capacity() + b.vals.capacity() + b.ents.capacity() * 16
                        } else {
                            b.keys.len() + b.vals.len() + b.ents.len() * 16
                        };
                    }
                    Cached::Wide(w) => {
                        bytes += if fit {
                            w.sorted.capacity() * 8
                        } else {
                            w.sorted.len() * 8
                        };
                    }
                }
            }
        });
        (blocks, bytes)
    }

    /// A test's: the shares of the partitions' record regions and of their
    /// ordered indexes that a read reaches with no fault of the page
    /// tables' now, asked of each one's source (`Bytes::mapped_share`), by
    /// bytes; `None` where the kernel will not say.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn raw_mapped_share(&self) -> Option<(f64, f64)> {
        self.await_landing();
        let _e = self.entered();
        let (mut recs_at, mut recs_of) = (0f64, 0f64);
        let (mut ord_at, mut ord_of) = (0f64, 0f64);
        for s in self.segs().iter().filter(|s| s.level > 0) {
            let raw = s.blob.for_zfile();
            if let Some((off, len)) = raw.record_region_place() {
                let share = crate::bytes::Bytes::mapped_share(raw.source(), off, len)?;
                recs_at += share * len as f64;
                recs_of += len as f64;
            }
            let ord = s.ord.file_bytes() as f64;
            ord_at += s.ord.mapped_share()? * ord;
            ord_of += ord;
        }
        (recs_of > 0.0 && ord_of > 0.0).then(|| (recs_at / recs_of, ord_at / ord_of))
    }

    /// Whether the store reads as far from point reads (`Shared::points_far`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn points_far(&self) -> bool {
        self.shared.points_far.load(AtomicOrdering::Acquire)
    }

    /// A test's: under a page-cache budget of `page_cache`, the raw
    /// records' place and what a copy of every unserved block comes to
    /// (`Reader::copies_place`), the room beside the raw form
    /// (`Reader::settle_room_bytes`), and the cache's budget as it stands.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn cache_place(&self, page_cache: u64) -> (u64, u64, i64, usize) {
        let _e = self.entered();
        let (place, copies) = self.copies_place(page_cache);
        (
            place,
            copies,
            self.settle_room_bytes(page_cache),
            self.cache_budget(),
        )
    }

    /// A test's: the memory's budget as the block cache reads it, less what
    /// the store holds and before what the others are promised is out of it
    /// (`Reader::cache_page_budget`), `None` where nothing says.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn cache_page(&self) -> Option<u64> {
        Some(self.shared.budget(&self.opts)?.budget)
    }

    /// A test's: `Db::build_kinds` of this handle's own builds.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn build_kinds(&self) -> ([u64; 4], u64, u64) {
        let _e = self.entered_home();
        let fs = self.fs();
        (fs.built_kinds.get(), fs.recopies.get(), fs.sheds.get())
    }

    /// The store's own cache budget as resolved at open, zero for none.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn auto_cache_bytes(&self) -> usize {
        self.shared.auto_cache_bytes.load(AtomicOrdering::Relaxed)
    }

    /// Whether the writer's block tables claim a form for every overlaid
    /// block, so that an empty slot is clean: for a test. Takes the upkeep
    /// home, as every read of the writer's tables does.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn forms_tables_complete(&self) -> bool {
        let _e = self.entered_home();
        self.fs().tables_complete.get()
    }

    /// The bytes this handle's block cache holds in the blocks it has built,
    /// which its budget (`Options::scan_cache_bytes`) is of.
    #[doc(hidden)]
    pub fn block_cache_bytes(&self) -> usize {
        let _e = self.entered_home();
        self.fs().cache_bytes.get()
    }

    /// Whether this handle's block cache is held to a budget: one given
    /// (`Options::scan_cache_bytes`), or the store's own once the cache
    /// has passed it (`bind_cache`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn block_cache_binds(&self) -> bool {
        let _e = self.entered();
        self.cache_binds()
    }

    /// The most bytes any one built block holds, the slack a budget allows
    /// since the block in hand is never shed.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn block_cache_largest(&self) -> usize {
        let _e = self.entered();
        let mut most = 0;
        self.each_table(|t| {
            for c in t.slots.iter().flatten() {
                most = most.max(self.fbytes(c));
            }
        });
        most
    }

    /// The bytes of the runs settles have written into the store's forms,
    /// and the values builds and settles read of a run past what a form
    /// holds, for a test to hold a write's cost and a build's to a bound.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn form_bounds(&self) -> (u64, u64) {
        let ld = |c: &AtomicU64| c.load(AtomicOrdering::Relaxed);
        (
            ld(&self.shared.settle_run_bytes),
            ld(&self.shared.forms_refused),
        )
    }

    /// How many blocks the cache holds as wide, for a test to hold the count
    /// that makes one to its definition.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn block_cache_wide(&self) -> usize {
        self.block_cache_kinds().3
    }

    /// A census of what the process holds for this handle's forms and for
    /// what stands beside them, by capacity, in the order the question
    /// "what holds the memory the budget does not count" asks it: the
    /// handle's tables by the form's kind, with the bytes the budget
    /// counts in a form beside the bytes its buffers have allocated; the
    /// forms published in the state, those a table shares and those only
    /// the state holds; the forms in the retired lists, which wait for a
    /// reader to leave; the scan snapshots; the memtables, live, frozen,
    /// settled from, kept for the upkeep's look and retired; the handle's
    /// memo of decoded groups; and the derived caches on the segments. A
    /// name ending `_n` is a count and
    /// every other is bytes. Each structure is counted once, by the first
    /// owner reached, so `census_cap` is a figure to hold against the
    /// allocator's bytes in use; what it leaves out is the segment work's
    /// own, the threads' stacks and every handle but this one.
    #[doc(hidden)]
    pub fn memory_census(&self) -> Vec<(String, u64)> {
        self.memory_census_with(&[])
    }

    /// A probe of the block cache by partition, for a question the census
    /// by kind cannot answer -- which partitions the forms' bytes stand over
    /// and whether the page cache holds those partitions' own pages: for
    /// each partition in key order, the segment's id and level, whether its
    /// table was built over this very segment, the forms by kind with their
    /// buffers' bytes, the blocks with no form, and the share of its records
    /// and of its ordered index resident. It takes the writer's upkeep home
    /// as the census does, so it is read where a pass is not timed, or
    /// where the pass it precedes is a probe's.
    #[doc(hidden)]
    pub fn forms_by_partition(&self) -> Vec<String> {
        self.await_landing();
        let _e = self.entered_home();
        let segs = self.segs();
        let np = segs.partition_point(|s| s.level > 0);
        let fs = self.fs();
        let tables = fs.tables.borrow();
        let mut out = Vec::new();
        for (i, s) in segs[..np].iter().enumerate() {
            let id = Db::name_id(&s.name).unwrap_or(0);
            let ord = s.ord.resident_share();
            let rec = s.records_resident();
            let Some(cell) = tables.get(i) else {
                out.push(format!("p{i} id {id} notable rec {rec:.2} ord {ord:.2}"));
                continue;
            };
            // A table a scan's walk holds, where the listing is asked from
            // its callback.
            let Ok(held) = cell.try_borrow() else {
                out.push(format!("p{i} id {id} walked rec {rec:.2} ord {ord:.2}"));
                continue;
            };
            let Some(t) = held.as_ref() else {
                out.push(format!("p{i} id {id} none rec {rec:.2} ord {ord:.2}"));
                continue;
            };
            let mut tally = FormTally::default();
            let mut empty = 0u64;
            for a in t.slots.iter() {
                match a {
                    Some(a) => tally.add(a),
                    None => empty += 1,
                }
            }
            out.push(format!(
                "p{i} id {id} own {} blocks {} copy {}/{:.1}MB sparse {}/{:.1}MB clean {} wide {} empty {empty} rec {rec:.2} ord {ord:.2}",
                t.blob == s.blob.id(),
                t.slots.len(),
                tally.n[2],
                tally.cap[2] as f64 / 1e6,
                tally.n[1],
                tally.cap[1] as f64 / 1e6,
                tally.n[0],
                tally.n[3],
            ));
        }
        out.push(format!("pieces {}", segs.len() - np));
        out
    }

    pub(super) fn memory_census_with(
        &self,
        handed: &[std::sync::Arc<MemTable>],
    ) -> Vec<(String, u64)> {
        let _e = self.entered_home();
        let st = self.state();
        let fs = self.fs();
        let mut seen = CensusSeen::default();
        let mut out: Vec<(String, u64)> = Vec::new();
        let put = |out: &mut Vec<(String, u64)>, k: &str, v: u64| {
            if v > 0 {
                out.push((k.to_string(), v));
            }
        };
        // The tables: the forms by kind, and apart from them the vectors
        // that stand beside every block.
        let (mut tab, mut shared, mut dense) = (
            FormTally::default(),
            FormTally::default(),
            FormTally::default(),
        );
        let (mut tables, mut blocks) = (0u64, 0u64);
        let mut aux = fs.dirty_blocks.borrow().capacity() as u64 * 8;
        for cell in fs.tables.borrow().iter() {
            // A table a scan's walk holds, where the census is taken from
            // its callback (`scan_body`), is not counted: tried, where a
            // borrow ended the process.
            let Ok(held) = cell.try_borrow() else {
                continue;
            };
            let Some(t) = held.as_ref() else { continue };
            tables += 1;
            blocks += t.slots.len() as u64;
            aux += (t.slots.capacity() * 8
                + t.dense.capacity() * 8
                + t.reads.capacity() * 4
                + t.touched.capacity() * 4
                + t.listed.capacity() * 4
                + t.dirty.capacity()
                + t.last_key.capacity()
                + t.pieces.capacity() * std::mem::size_of::<(usize, std::sync::Arc<Vec<u32>>)>()
                + t.piece_ranks.capacity() * 8
                + t.added.capacity() * 24
                + t.added.iter().map(|l| l.capacity() * 8).sum::<usize>())
                as u64;
            for (list, tally_own) in [(&t.slots, false), (&t.dense, true)] {
                for a in list.iter().flatten() {
                    if matches!(**a, Cached::Clean) {
                        tab.add(a);
                    } else if seen.forms.insert(std::sync::Arc::as_ptr(a) as usize) {
                        let into = if tally_own {
                            &mut dense
                        } else if std::sync::Arc::strong_count(a) > 1 {
                            &mut shared
                        } else {
                            &mut tab
                        };
                        into.add(a);
                    }
                }
            }
        }
        // Every handle's tables, this one's among them: the threads' are
        // in no handle's census but their own.
        put(
            &mut out,
            "tab_all",
            self.shared.own().block_tables.load(AtomicOrdering::Relaxed),
        );
        // The tables' blocks, every table the store has made and not yet
        // freed, and the top the live table was made with
        // (`Options::room_top`), absent where it has none.
        put(
            &mut out,
            "mem_charged",
            self.shared
                .table_pool
                .1
                .as_ref()
                .map_or(0, |t| t.load(AtomicOrdering::Relaxed)) as u64,
        );
        let top = st.mem.charge.top();
        if top != usize::MAX {
            put(&mut out, "room_top", top as u64);
            put(&mut out, "room_reserve", st.mem.charge.reserve());
        }
        // The trims the room's landings asked for, and what every trim
        // gave back of the resident bytes beyond the allocator's use.
        put(
            &mut out,
            "room_trim_asks_n",
            self.shared.room_trim_asks.load(AtomicOrdering::Relaxed),
        );
        put(
            &mut out,
            "trims_n",
            self.shared.trims.load(AtomicOrdering::Relaxed),
        );
        // The jobs' large mappings standing now, by site, process-wide.
        for (site, bytes) in blocks::big_live() {
            put(
                &mut out,
                &format!("big_{}", site.replace(' ', "_")),
                bytes as u64,
            );
        }
        put(
            &mut out,
            "trim_returned",
            self.shared.trim_returned.load(AtomicOrdering::Relaxed),
        );
        // The room as the store keeps it: its readings, the reach the last
        // left, what the other owners and the kernel held at it and the
        // most that grew between two; and the seals' copies standing and
        // at their most.
        if let Some(room) = self.shared.table_pool.2.as_ref() {
            let reads = room.reads.load(AtomicOrdering::Relaxed);
            put(&mut out, "room_reads_n", reads);
            if reads > 0 && room.top.load(AtomicOrdering::Relaxed) != usize::MAX {
                put(
                    &mut out,
                    "room_reach",
                    room.reach.load(AtomicOrdering::Relaxed) as u64,
                );
                put(
                    &mut out,
                    "room_held",
                    room.held.load(AtomicOrdering::Relaxed),
                );
                put(
                    &mut out,
                    "room_step",
                    room.step.load(AtomicOrdering::Relaxed),
                );
            }
            put(
                &mut out,
                "room_read_us_n",
                room.read_ns.load(AtomicOrdering::Relaxed) / 1000,
            );
            put(
                &mut out,
                "room_read_us_max_n",
                room.read_ns_max.load(AtomicOrdering::Relaxed) / 1000,
            );
            // The pieces: the allowance, the store's own estimate of a
            // piece beside the constant the allowance uses, the readings
            // under the floor, and the writer's waits on the merges.
            let allow = room.piece_allow.load(AtomicOrdering::Relaxed);
            if allow != usize::MAX {
                put(&mut out, "room_piece_allow_n", allow as u64);
            }
            // What two merges give back, about, and what a piece takes them
            // (`Room::merged`).
            put(
                &mut out,
                "room_piece_gives_n",
                room.merged_pieces.load(AtomicOrdering::Relaxed),
            );
            put(&mut out, "room_piece_took_ns_n", room.piece_ns());
            put(
                &mut out,
                "room_piece_asks_n",
                room.plan_asks.load(AtomicOrdering::Relaxed),
            );
            put(&mut out, "room_piece_bytes_n", room.piece_estimate());
            put(&mut out, "room_piece_const_n", room.piece_bytes);
            put(&mut out, "room_pieces_n", pieces_standing(&st.segs) as u64);
            put(
                &mut out,
                "room_under_floor_n",
                room.under_floor.load(AtomicOrdering::Relaxed),
            );
            put(
                &mut out,
                "room_piece_waits_n",
                room.piece_waits.load(AtomicOrdering::Relaxed),
            );
            put(
                &mut out,
                "room_piece_wait_ms_n",
                room.piece_wait_ns.load(AtomicOrdering::Relaxed) / 1_000_000,
            );
            put(
                &mut out,
                "room_piece_wait_max_ms_n",
                room.piece_wait_ns_max.load(AtomicOrdering::Relaxed) / 1_000_000,
            );
            for (name, v) in [
                ("room_copies", &room.copies),
                ("room_copies_n", &room.copies_n),
                ("room_copies_peak", &room.copies_peak),
                ("room_copies_peak_n", &room.copies_n_peak),
            ] {
                put(&mut out, name, v.load(AtomicOrdering::Relaxed) as u64);
            }
        }
        // The slots a state keeps for its partitions' forms, a word a
        // block.
        put(
            &mut out,
            "form_slots",
            (st.forms.iter().map(|f| f.len()).sum::<usize>() * std::mem::size_of::<usize>()) as u64,
        );
        let misc = (fs.pending.borrow().capacity() * 16
            + fs.snap_added.borrow().capacity() * 4
            + fs.snap_stale.borrow().bits.capacity() * 8
            + fs.built.borrow().capacity() * 8
            + fs.settle_run.borrow().capacity()
            + fs.settle_offs.borrow().capacity() * 8
            + fs.emit_offs.borrow().capacity() * 8
            + fs.pending_frozen
                .borrow()
                .iter()
                .map(|(_, w)| w.capacity() * 16)
                .sum::<usize>()) as u64;
        // The scan snapshots: the handle's own, the state's, the retired
        // and the ones the tables keep, each counted once.
        let mut snaps = [[0u64; 6]; 4];
        for held in [&fs.scan_keys, &fs.order, &fs.nested_keys] {
            if let Some((_, s)) = held.borrow().as_ref() {
                if seen.snaps.insert(std::sync::Arc::as_ptr(s) as usize) {
                    s.census(&mut seen, &mut snaps[0]);
                }
            }
        }
        if let Some((_, s)) = fs.nested_keys.borrow().as_ref() {
            if seen.snaps.insert(std::sync::Arc::as_ptr(s) as usize) {
                s.census(&mut seen, &mut snaps[0]);
            }
        }
        let _reach = self.reach();
        let sp = self.snap_of(st);
        if !sp.is_null() && seen.snaps.insert(sp as usize) {
            // SAFETY: published into the state, which this read holds
            // with no end (`reach`), and freed only past every such pin.
            unsafe { &*sp }.census(&mut seen, &mut snaps[1]);
        }
        // The published forms: those a table shares, and those only the
        // state holds, which a shed or a patch left standing.
        let mut pubf = FormTally::default();
        let (mut pub_n, mut pub_shared) = (0u64, 0u64);
        for slot in st.forms.iter().flat_map(|f| f.iter()) {
            let p = slot.load(AtomicOrdering::Acquire);
            if p.is_null() {
                continue;
            }
            // SAFETY: as in `canonical`.
            let cf = unsafe { &*p };
            pub_n += 1;
            if seen.forms.insert(std::sync::Arc::as_ptr(&cf.form) as usize) {
                pubf.add(&cf.form);
            } else {
                pub_shared += 1;
            }
        }
        // What the retired lists hold: forms a publish replaced, states,
        // and snapshots, each waiting for the readers pinned before its
        // retirement to leave.
        let mut retf = FormTally::default();
        let (mut retf_n, mut retf_shared) = (0u64, 0u64);
        let rd = &self.shared.readers;
        self.shared.retired_forms.census(rd, |rf| {
            retf_n += 1;
            // SAFETY: held by the list until a sweep drops it.
            let cf = unsafe { &*rf.0 };
            if seen.forms.insert(std::sync::Arc::as_ptr(&cf.form) as usize) {
                retf.add(&cf.form);
            } else {
                retf_shared += 1;
            }
        });
        // The memtables, labelled by the first owner that reaches each:
        // live, frozen, settled from (`pending_frozen`), kept for the
        // upkeep's look (`State::replaced`), retired with a state, handed
        // to a seal.
        const LABELS: [&str; 6] = ["live", "frozen", "pending", "replaced", "retired", "handed"];
        let mut mems: Vec<(usize, std::sync::Arc<MemTable>)> = vec![(0, st.mem.clone())];
        mems.extend(st.frozen.iter().map(|m| (1, m.clone())));
        mems.extend(
            fs.pending_frozen
                .borrow()
                .iter()
                .map(|(m, _)| (2, m.clone())),
        );
        mems.extend(st.replaced().iter().map(|m| (3, m.clone())));
        let mut rets = FormTally::default();
        let mut rets_n = 0u64;
        // Acquire, as of the state in place: a thread pinned at a state may
        // publish into it past its retirement.
        let mut of_state = |seen: &mut CensusSeen, forms: &[Box<[AtomicPtr<CanonicalForm>]>]| {
            for slot in forms.iter().flat_map(|f| f.iter()) {
                let p = slot.load(AtomicOrdering::Acquire);
                if p.is_null() {
                    continue;
                }
                // SAFETY: held by the retired state until it is freed, or by
                // what it handed over of itself (`State::hand_parts`).
                let cf = unsafe { &*p };
                if seen.forms.insert(std::sync::Arc::as_ptr(&cf.form) as usize) {
                    rets.add(&cf.form);
                }
            }
        };
        rd.freer
            .states
            .census(rd, |f| of_state(&mut seen, &f.forms.0));
        self.shared.retired.census(rd, |b| {
            rets_n += 1;
            of_state(&mut seen, &b.forms);
            let sp = b.snap.load(AtomicOrdering::Acquire);
            if !sp.is_null() && seen.snaps.insert(sp as usize) {
                // SAFETY: as the state's forms above.
                unsafe { &*sp }.census(&mut seen, &mut snaps[2]);
            }
            mems.push((4, b.mem.clone()));
            mems.extend(
                b.frozen
                    .iter()
                    .chain(b.replaced().iter())
                    .map(|m| (4, m.clone())),
            );
        });
        self.shared.retired_snaps.census(rd, |rs| {
            if seen.snaps.insert(rs.0 as usize) {
                // SAFETY: the list holds the reference it was published with.
                unsafe { &*rs.0 }.census(&mut seen, &mut snaps[2]);
            }
        });
        mems.extend(handed.iter().map(|m| (5, m.clone())));
        let mut memt = [[0u64; 6]; 6];
        for (label, m) in &mems {
            if !seen.mems.insert(std::sync::Arc::as_ptr(m) as usize) {
                continue;
            }
            let c = m.census();
            let row = &mut memt[*label];
            row[0] += 1;
            for (r, v) in row[1..].iter_mut().zip(c) {
                *r += v;
            }
            for s in [m.snaps.sorted.get(), m.snaps.copied.get(), m.order.stands()]
                .into_iter()
                .flatten()
            {
                if seen.snaps.insert(std::sync::Arc::as_ptr(&s) as usize) {
                    s.census(&mut seen, &mut snaps[3]);
                }
            }
        }
        // What the segments derive and keep in memory.
        let (mut seg_ranks, mut seg_bounds, mut seg_bloom) = (0u64, 0u64, 0u64);
        let mut seg_heads = 0u64;
        let mut z_resident = 0u64;
        for s in &st.segs {
            s.ranks
                .each(|v: &Vec<u32>| seg_ranks += v.capacity() as u64 * 4);
            s.bounds
                .each(|v: &Vec<u32>| seg_bounds += v.capacity() as u64 * 4);
            if let Some(b) = &s.bloom {
                seg_bloom += b.blocks.capacity() as u64 * 64;
            }
            seg_heads += s.heads_bytes() as u64;
            // The form file's resident part, its fence and its filter.
            if let Some(z) = s.z.get() {
                z_resident += z.resident_bytes() as u64;
            }
        }
        // The allocations the forms are behind: an `Arc` a distinct form,
        // a box a published one.
        let arcs = seen.forms.len() as u64 * (16 + std::mem::size_of::<Cached>()) as u64;
        let boxes = (pub_n + retf_n) * std::mem::size_of::<CanonicalForm>() as u64;
        tab.put(&mut out, "tab");
        shared.put(&mut out, "tabshared");
        dense.put(&mut out, "dense");
        pubf.put(&mut out, "pub");
        retf.put(&mut out, "retf");
        rets.put(&mut out, "rets");
        put(&mut out, "tab_tables", tables);
        put(&mut out, "tab_blocks", blocks);
        put(&mut out, "tab_aux", aux);
        put(&mut out, "fs_misc", misc);
        put(&mut out, "arc_boxes", arcs + boxes);
        put(&mut out, "pub_n", pub_n);
        put(&mut out, "pub_shared_n", pub_shared);
        put(&mut out, "retf_n", retf_n);
        put(
            &mut out,
            "forms_over",
            self.shared.own().forms_over.load(AtomicOrdering::Relaxed) as u64,
        );
        put(&mut out, "retf_shared_n", retf_shared);
        put(&mut out, "rets_n", rets_n);
        let mut cap_total = tab.cap_total()
            + shared.cap_total()
            + dense.cap_total()
            + pubf.cap_total()
            + retf.cap_total()
            + rets.cap_total()
            + aux
            + misc
            + arcs
            + boxes
            + seg_ranks
            + seg_bounds
            + seg_bloom;
        for (name, s) in ["fs", "state", "retired", "tables"].iter().zip(&snaps) {
            put(&mut out, &format!("snap_{name}_n"), s[0]);
            put(&mut out, &format!("snap_{name}_used"), s[1] + s[3]);
            put(&mut out, &format!("snap_{name}_cap"), s[2] + s[4] + s[5]);
            cap_total += s[2] + s[4] + s[5];
        }
        for (name, m) in LABELS.iter().zip(&memt) {
            put(&mut out, &format!("mem_{name}_n"), m[0]);
            put(&mut out, &format!("mem_{name}_used"), m[1] + m[3]);
            put(&mut out, &format!("mem_{name}_cap"), m[2] + m[4] + m[5]);
            cap_total += m[2] + m[4] + m[5];
        }
        let memo = self.zmemo.census();
        put(&mut out, "memo_used", memo[0]);
        put(&mut out, "memo_cap", memo[1]);
        cap_total += memo[1];
        put(&mut out, "seg_ranks", seg_ranks);
        put(&mut out, "seg_bounds", seg_bounds);
        put(&mut out, "seg_bloom", seg_bloom);
        put(&mut out, "seg_heads", seg_heads);
        put(&mut out, "z_resident", z_resident);
        put(&mut out, "census_cap", cap_total);
        out
    }

    /// The partitions walked in bulk, with the unsealed keys laid over them.
    ///
    /// The caller has checked there is no level-0 piece, so the sources are
    /// the partitions, which tile the key space in order, and the two
    /// memtables, whose keys `unsealed` holds as one sorted array. Each
    /// partition is walked by `Blob::scan_at` -- one record decode an entry
    /// -- up to the next unsealed key that falls inside the walk. That key
    /// is then emitted as `scan_merged` would emit it, and the walk resumes
    /// after it. Unsealed keys beyond the last partition come out at the
    /// end, in order.
    ///
    /// Before this, the bulk walk ran only when no unsealed key was at or
    /// after `from`. YCSB's inserts land past the end of the loaded range,
    /// so after the first one every scan failed that test for keys it never
    /// reached and paid the merge: on one store in one process, a 5% insert
    /// past the end with no seal cost 100-entry scans 2.8x, and a flush gave
    /// it back.
    ///
    /// Whether the next unsealed key cuts a walk is decided by one key read,
    /// the last key the walk would reach, and only when it does is its rank
    /// found -- by a binary search over the walk's window, not the ordered
    /// index over the whole partition. A scan that meets no unsealed key
    /// pays one key read a partition for the question.
    pub(super) fn scan_partitions<F: FnMut(&[u8], &[u8])>(
        &self,
        from: &[u8],
        limit: usize,
        mut mc: SnapCursor,
        unsealed: &Snapshot,
        mut f: F,
    ) -> Result<usize> {
        // `sort_segs` orders by level descending then by `lo`, and this
        // runs only when every segment is a partition, so they are already
        // in key order here. Collecting them into a `Vec` to sort them
        // again repeated work the store had done -- and the collect, the
        // sort and the three `Vec` clones around the cursor measured 391ns
        // of a 648ns seek, six times what the ordered index saved. A scan
        // is a read; it allocates nothing until a memtable chain is walked.
        debug_assert!(
            self.segs()
                .windows(2)
                .all(|w| w[0].level != w[1].level || w[0].lo <= w[1].lo),
            "partitions are not in key order, so this walk would skip one"
        );
        // Whether any source holds a tombstone is asked of every segment,
        // and only an emitted unsealed key needs the answer, so a scan that
        // meets none never asks.
        let mut tombs: Option<bool> = None;
        let mut scratch: Vec<usize> = Vec::new();
        let mut seen = 0usize;
        let mut cursor: &[u8] = from;
        // Every segment is a partition here, and the first that may reach
        // the start is found by binary search; see `first_reaching`.
        debug_assert!(limit > 0);
        let first = self.first_reaching(self.segs().len(), from);
        for (pi, seg) in self.segs().iter().enumerate().skip(first) {
            cursor = seg.cursor_from(cursor);
            // A covered partition walks through a cursor that keeps its
            // group across the unsealed keys it meets
            // (`zfile::ZCursor::walk_until`).
            if self.z_on() && seg.z.get().is_some() {
                let ask = self.ask_seek(seg, cursor, limit - seen);
                if let PWalk::Z(c) = self.pwalk_seek(seg, cursor) {
                    // Copies are lent and not the walk's own: a value whose
                    // address is lent stays in memory, and the loops below
                    // would read and write theirs there at every key, in
                    // walks that meet no covered partition too.
                    let mut lent = (mc, tombs, std::mem::take(&mut scratch));
                    seen = self.scan_partition_cursor(
                        seg,
                        c,
                        ask,
                        limit,
                        seen,
                        &mut lent.0,
                        unsealed,
                        &mut lent.1,
                        &mut lent.2,
                        &mut f,
                    )?;
                    (mc, tombs, scratch) = lent;
                    match &seg.hi {
                        Some(h) => {
                            cursor = h.as_slice();
                            if seen >= limit {
                                break;
                            }
                            self.scan_enter(pi + 1);
                        }
                        None => break,
                    }
                    continue;
                }
                // The form could not seek (a fallback, counted): the walk
                // below, through the raw form.
            }
            let keys = seg.blob.keys();
            // The ordered index answers the seek this partition starts
            // with; the walk after it is the reader's own. That split is
            // the whole point of the index -- the seek was the entire
            // measured deficit and the walk was already competitive.
            let mut rank = self.part_seek_z(seg, cursor);
            while seen < limit {
                // The walk reaches the limit or the partition's end, cut
                // where the next unsealed key falls inside it. A rank that
                // does not resolve sorts as "not less", the rule the seek
                // uses, and the cut that lands on one is the damage.
                let end = rank.saturating_add(limit - seen).min(keys);
                let next = unsealed.peek(mc);
                let (bound, at_bound) = match next {
                    Some((uk, _)) if end > rank => self.part_cut_z(seg, rank, end, uk),
                    _ => (end, Ordering::Greater),
                };
                if bound > rank {
                    let got = self.part_scan_z(seg, rank, bound - rank, &mut f)?;
                    if got < bound - rank {
                        // A rank below the key count that the walk could
                        // not resolve. The seek above would have widened
                        // past it; the walk cannot, and saying nothing
                        // would drop every key after it.
                        return Err(seg.stopped_short());
                    }
                    seen += got;
                    rank += got;
                    if seen >= limit {
                        break;
                    }
                }
                // The walk stands at the unsealed key's cut, or at the end
                // of this partition's keys. The partition's own key is
                // below its fence by construction, so only another key is
                // asked whether it belongs past the fence, to the next
                // partition, or past the last partition's last key, to the
                // tail below.
                let Some((uk, sk)) = next else { break };
                let same = rank < keys && at_bound == Ordering::Equal;
                if !same {
                    // Ahead of the fence's word: the keys past a record that
                    // does not read are this partition's, whatever `uk` is.
                    if at_bound == Ordering::Less {
                        lost_at(seg, rank)?;
                    }
                    if seg.hi.as_ref().is_some_and(|h| uk >= h.as_slice()) {
                        break;
                    }
                    if rank >= keys && seg.hi.is_none() {
                        break;
                    }
                }
                let tombs = *tombs.get_or_insert_with(|| self.cuts());
                let answered = self.emit_unsealed(
                    &mut f,
                    &mut scratch,
                    tombs,
                    (uk, &sk),
                    same.then_some(PartVals::Rank(seg, rank)),
                    unsealed,
                )?;
                if same {
                    rank += 1;
                }
                unsealed.advance(&mut mc);
                seen += usize::from(answered);
            }
            match &seg.hi {
                Some(h) => {
                    cursor = h.as_slice();
                    if seen >= limit {
                        break;
                    }
                    self.scan_enter(pi + 1);
                }
                None => break,
            }
        }
        // Unsealed keys after every partition, in order.
        while seen < limit {
            let Some((uk, sk)) = unsealed.peek(mc) else {
                break;
            };
            let tombs = *tombs.get_or_insert_with(|| self.cuts());
            let answered =
                self.emit_unsealed(&mut f, &mut scratch, tombs, (uk, &sk), None, unsealed)?;
            unsealed.advance(&mut mc);
            seen += usize::from(answered);
        }
        Ok(seen)
    }

    /// `scan_partitions`' walk of one covered partition through a cursor:
    /// the cursor stands where the seek
    /// left it, walks to each unsealed key inside the window emitting the
    /// partition's keys below it (`ZCursor::walk_until`), lends the record
    /// under it to the emit when the key is the partition's too, and steps
    /// on; its group is held across all of it, so an unsealed key costs the
    /// records between, not a seek, a walk start and a read that each open
    /// the group again. Answers the keys seen so far, the cursor's counts
    /// filed as it leaves the partition.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn scan_partition_cursor<F: FnMut(&[u8], &[u8])>(
        &self,
        seg: &Seg,
        mut c: zfile::ZCursor<'_>,
        mut ask: zfile::ZAsk,
        limit: usize,
        mut seen: usize,
        mc: &mut SnapCursor,
        unsealed: &Snapshot,
        tombs: &mut Option<bool>,
        scratch: &mut Vec<usize>,
        f: &mut F,
    ) -> Result<usize> {
        // Whether the record under the cursor was handed over with an unsealed
        // key: stepped past once a key more is wanted, and what the step may
        // read asked for first, as the merged scan's step (`scan_merged`).
        let mut step = false;
        while seen < limit {
            let at = c.rank() + usize::from(step);
            if at >= ask.at {
                self.ask_on(seg, &mut ask, at, limit - seen);
            }
            if std::mem::take(&mut step) {
                c.advance();
            }
            let next = unsealed.peek(*mc);
            // To the scan's limit, or to where it asks for more pages.
            let run = (limit - seen).min(ask.at - c.rank());
            let (n, at) = c.walk_until(next.map(|(uk, _)| uk), run, f)?;
            seen += n;
            if seen >= limit {
                break;
            }
            if n == run {
                continue;
            }
            // The walk stands at the unsealed key's place, or at the end of
            // this partition's keys: the same rule as the walk by rank for
            // which partition the key belongs to.
            let Some((uk, sk)) = next else { break };
            let same = at == Ordering::Equal;
            if !same {
                if seg.hi.as_ref().is_some_and(|h| uk >= h.as_slice()) {
                    break;
                }
                if c.key().is_none() && seg.hi.is_none() {
                    break;
                }
            }
            let tombs = *tombs.get_or_insert_with(|| self.cuts());
            let answered = self.emit_unsealed(
                f,
                scratch,
                tombs,
                (uk, &sk),
                same.then_some(PartVals::Cursor(&c)),
                unsealed,
            )?;
            step = same;
            unsealed.advance(mc);
            seen += usize::from(answered);
        }
        self.pwalk_close(Some(PWalk::Z(c)));
        Ok(seen)
    }

    /// One unsealed key, emitted as `scan_merged` emits it with no level-0
    /// piece in the way: the partition's values first when `part` names an
    /// equal key, then the frozen memtables', then the live one's, each
    /// older source cut by a tombstone in a newer. Sources are numbered
    /// partition 0, the frozen tables 1.. oldest first, live after them;
    /// `start` is the oldest one whose values are live. Whether a value was
    /// handed over: a key a delete left none of is no key of the scan's.
    pub(super) fn emit_unsealed<F: FnMut(&[u8], &[u8])>(
        &self,
        f: &mut F,
        scratch: &mut Vec<usize>,
        tombs: bool,
        entry: (&[u8], &UKey),
        part: Option<PartVals<'_, '_>>,
        snap: &Snapshot,
    ) -> Result<bool> {
        let (key, uk) = entry;
        let mut answered = false;
        let mut f = |k: &[u8], v: &[u8]| {
            answered = true;
            f(k, v)
        };
        let frozen = self.frozen();
        debug_assert_eq!(snap.bases.len(), frozen.len(), "a base a frozen table");
        let nf = frozen.len();
        // The stale list is borrowed for the one look and no longer: held
        // to the function's end it stood across the caller's callback,
        // which may read through this handle, and it was a value kept
        // live through every value this emits.
        let live_run = uk.mem != u32::MAX
            && uk.lrun != NO_RUN
            && !self.fs().snap_stale.borrow().contains(&uk.mem);
        let look = (uk.mem != u32::MAX && !live_run)
            .then(|| self.mem().look(self.mem().entry(uk.mem as usize)));
        let mut start = 0usize;
        if tombs {
            let live_tomb = match &look {
                Some(l) => self.mem().look_tomb(l, self.wm()),
                None => live_run && snap.run_has_tomb(uk.lrun, self.wm()),
            };
            if live_tomb {
                start = 1 + nf;
            } else {
                // The frozen tables newest first: the newest holding a
                // tombstone is the cut.
                for i in (0..nf).rev() {
                    let (slot, run) = uk.fz[i];
                    let tomb = slot != u32::MAX
                        && if run != NO_RUN {
                            snap.frozen_run_has_tomb(i, run, SEE_ALL)
                        } else {
                            frozen[i].has_tomb(frozen[i].entry(slot as usize), SEE_ALL)
                        };
                    if tomb {
                        start = 1 + i;
                        break;
                    }
                }
            }
        }
        if start == 0 {
            match part {
                Some(PartVals::Rank(seg, rank)) => {
                    self.part_values_z(seg, rank, &mut |v: &[u8]| f(key, v))?;
                }
                Some(PartVals::Cursor(c)) => {
                    c.values(&mut |v: &[u8]| f(key, v))?;
                }
                None => {}
            }
        }
        for (i, fr) in frozen.iter().enumerate() {
            let (slot, run) = uk.fz[i];
            if slot == u32::MAX || 1 + i < start {
                continue;
            }
            if run != NO_RUN {
                snap.frozen_run_values(i, run, SEE_ALL, |v| f(key, v));
            } else {
                let e = fr.entry(slot as usize);
                fr.live_offs_into(e, scratch, SEE_ALL);
                for &off in scratch.iter() {
                    f(key, fr.value_at(off));
                }
            }
        }
        if let Some(l) = &look {
            self.mem().look_values(l, self.wm(), scratch, |v| f(key, v));
        } else if live_run {
            snap.run_values(uk.lrun, self.wm(), |v| f(key, v));
        }
        Ok(answered)
    }

    /// The merge over every source, a partition's range after another's: one
    /// cursor walking the disjoint partitions in order, one cursor for each
    /// piece over the range the walk is in, and the unsealed snapshot with
    /// each key's entries in hand. Every cursor's key is resolved once per
    /// emitted key. Sources are ordered oldest to newest -- the partition,
    /// level 0 oldest first, the frozen memtables oldest first, the live one
    /// -- and a tombstone in the newest source that holds the key cuts
    /// everything older, as in `read_all`.
    ///
    /// Under `STOPS`, which a walk of a store under a cipher asks for, it
    /// ends at a key as well once it has passed `SCAN_REST_BYTES` of
    /// records, a deleted key's among them, and leaves the least key above
    /// the last it passed where the walk goes on (`FormsState::stopped`).
    /// From `merge::ORDERED` level-0 cursors on it keeps them in the order of
    /// their keys, as a merge of as many does, and compares at a key the ones
    /// that advanced and not all of them.
    pub(super) fn scan_merged<F: FnMut(&[u8], &[u8]), const STOPS: bool>(
        &self,
        from: &[u8],
        limit: usize,
        mut mc: SnapCursor,
        unsealed: &Snapshot,
        mut f: F,
    ) -> Result<usize> {
        let np = self.segs().partition_point(|s| s.level > 0);
        let parts = &self.segs()[..np];
        struct Cur<'a> {
            seg: &'a Seg,
            rank: usize,
            key: Option<&'a [u8]>,
            /// The first rank past the range the walk is in: a piece cut at
            /// other fences goes on there with the next one.
            end: usize,
            /// The number of the least key its key was found to be this turn
            /// (`least` below), or `u32::MAX`.
            at: u32,
        }
        impl Cur<'_> {
            /// Whether the piece has no key left in the range: one whose
            /// record does not read is none that is spent.
            fn spent(&self) -> bool {
                self.key.is_none() && self.rank >= self.end
            }

            /// The failed read of the record it stands at, its segment named.
            /// By the cursor, which the walk keeps, and not by the segment,
            /// which a scan would have to keep beside it for a failure alone.
            #[cold]
            #[inline(never)]
            fn failed(&self, e: crate::Error) -> std::io::Error {
                self.seg.said("segment scan read", e)
            }
        }
        // The level-0 cursors: the pieces over the range the walk is in,
        // seeked to its start there and re-seeked when it crosses into the
        // next range; a range is left once its partition and its pieces
        // are both exhausted, since a piece can hold keys above its
        // partition's last. A piece that reaches past the range ends in it
        // at the range's upper fence, sought once here, which is where the
        // next range's seek finds it. With no partition, every piece.
        let aligned = self.state().l0_aligned;
        // Where the search stops at a record that does not read, the ones
        // behind it may be below the fence too: no end then, so that the
        // walk comes to that record in this range and refuses it.
        let range_end = |s: &Seg, to: &[u8]| {
            let key_at = |r| s.raw().key_at(r);
            match s.ord.seek_exact(s.cursor_from(to), key_at) {
                (rank, None) if key_at(rank).is_none() => s.blob.keys(),
                (rank, _) => rank,
            }
        };
        let seek_l0 = |pi: usize, from: &[u8]| -> Vec<Cur> {
            let to = parts.get(pi).and_then(|p| p.hi.as_deref());
            let to = to.filter(|_| !aligned);
            self.pieces_over(np, pi)
                .iter()
                .filter(|s| s.may_reach(from))
                .map(|s| {
                    let seek = |at| s.ord.seek(s.cursor_from(at), |r| s.raw().key_at(r));
                    let rank = seek(from);
                    let end = match to {
                        Some(to) if s.may_reach(to) => range_end(s, to),
                        _ => s.blob.keys(),
                    };
                    Cur {
                        seg: s,
                        rank,
                        key: if rank < end {
                            s.raw().key_at(rank)
                        } else {
                            None
                        },
                        end,
                        at: u32::MAX,
                    }
                })
                .collect()
        };
        // The partition cursor: the first partition whose fence can reach
        // `from`, then each following one from its first key. Through the
        // partition's form file where it has one in service and the raw
        // form's rank and key otherwise (`PWalk`), its counts filed as it
        // leaves each partition. The walk advances at the top of the turn
        // after the one that emitted its key, since the key it lends is in
        // use until that turn's end.
        let mut pi = self.first_reaching(np, from);
        let mut pw: Option<PWalk> = None;
        let mut ask = zfile::ZAsk::NONE;
        if let Some(s) = parts.get(pi) {
            ask = self.ask_seek(s, s.cursor_from(from), limit);
            let w = self.pwalk_seek(s, s.cursor_from(from));
            w.stands()?;
            if w.rank() >= ask.at {
                self.ask_on(s, &mut ask, w.rank(), limit);
            }
            pw = Some(w);
        }
        let mut l0: Vec<Cur> = seek_l0(pi.min(np), from);
        // The cursors by the key each stands at and then by age, the least
        // last, and those the turn took from there, oldest first: every one
        // of them at a seek. Both empty where the turn compares them all.
        let (mut order, mut took): (Vec<usize>, Vec<usize>) = Default::default();
        let mut ordered = STOPS && super::merge::walks_ordered(l0.len());
        if ordered {
            took = (0..l0.len()).collect();
        }
        let tombs = self.cuts();
        let mut scratch: Vec<usize> = Vec::new();
        let mut seen = 0usize;
        let mut padv = false;
        // Under `STOPS`: the bytes passed, and what a record that handed
        // over nothing may have held in line beside its key.
        let mut passed = 0u64;
        let unseen = self.opts.inline_bytes as u64;
        while seen < limit {
            if padv {
                padv = false;
                if let Some(w) = pw.as_mut() {
                    if w.rank() + 1 >= ask.at {
                        self.ask_on(&parts[pi], &mut ask, w.rank() + 1, limit - seen);
                    }
                    w.advance()?;
                }
            }
            while pw.as_ref().is_none_or(|w| w.key().is_none())
                && pi + 1 < np
                && l0.iter().all(Cur::spent)
            {
                pi += 1;
                self.scan_enter(pi);
                self.pwalk_close(pw.take());
                ask = self.ask_seek(&parts[pi], &parts[pi].lo, limit - seen);
                let w = self.pwalk_at(&parts[pi], 0);
                w.stands()?;
                pw = Some(w);
                l0 = seek_l0(pi, parts[pi].lo.as_slice());
                if STOPS {
                    // Every cursor of the range left is spent.
                    debug_assert!(order.is_empty());
                    ordered = super::merge::walks_ordered(l0.len());
                    if ordered {
                        took = (0..l0.len()).collect();
                    }
                }
            }
            let nc = l0.len();
            let pkey: Option<&[u8]> = pw.as_ref().and_then(|w| w.key());
            // Each source's key is compared once a turn: a source keeps the
            // number of the least key it was found at, and those at the last
            // number hold the turn's key. The partition's is number 0.
            let mut next: Option<&[u8]> = pkey;
            let mut least = 0u32;
            if ordered {
                for i in took.drain(..) {
                    l0[i].at = u32::MAX;
                    let c = &l0[i];
                    if c.key.is_some() {
                        let before = |&j: &usize| l0[j].key.cmp(&c.key).then(j.cmp(&i)).is_gt();
                        order.insert(order.partition_point(before), i);
                    } else if !c.spent() {
                        lost_at(c.seg, c.rank)?;
                    }
                }
                let first = order.last().and_then(|&i| l0[i].key);
                if let Some(k) = first.filter(|k| next.is_none_or(|n| *k <= n)) {
                    least = u32::from(next != Some(k));
                    next = first;
                    while let Some(i) = order.pop_if(|i| l0[*i].key == first) {
                        l0[i].at = least;
                        took.push(i);
                    }
                }
            }
            // The cursors that may stand at the turn's key, `lo..hi`: from the
            // oldest it took to the newest, or all of them, which a walk not
            // under `STOPS` names without a bound to check.
            let (lo, hi) = match (took.first(), took.last()) {
                _ if !STOPS => (0, 0),
                _ if !ordered => (0, nc),
                (Some(&lo), Some(&hi)) => (lo, hi + 1),
                _ => (0, 0),
            };
            let every = if STOPS && ordered {
                &mut []
            } else {
                &mut l0[..]
            };
            for c in every {
                let Some(k) = c.key else {
                    c.at = u32::MAX;
                    if !c.spent() {
                        // Asked at the turn that needs the record: the scan whose
                        // limit the key before it reached is whole.
                        lost_at(c.seg, c.rank)?;
                    }
                    continue;
                };
                c.at = match next.map_or(Ordering::Less, |n| k.cmp(n)) {
                    Ordering::Less => {
                        next = Some(k);
                        least += 1;
                        least
                    }
                    Ordering::Equal => least,
                    Ordering::Greater => u32::MAX,
                };
            }
            let snap = unsealed.peek(mc);
            let mut in_unsealed = false;
            if let Some((k, _)) = snap {
                match next.map_or(Ordering::Less, |n| k.cmp(n)) {
                    Ordering::Less => {
                        next = Some(k);
                        least += 1;
                        in_unsealed = true;
                    }
                    Ordering::Equal => in_unsealed = true,
                    Ordering::Greater => {}
                }
            }
            let Some(key) = next else { break };
            let in_part = least == 0 && pkey.is_some();
            let snap = snap.map(|(_, sk)| sk);

            // Source indices: partition 0, level 0 at 1..=nc, the frozen
            // tables at nc+1.. oldest first, live after them. `start` is the
            // oldest source whose values are live.
            let frozen = self.frozen();
            let nf = frozen.len();
            let look = snap
                .filter(|sk| in_unsealed && sk.mem != u32::MAX)
                .map(|sk| self.mem().look(self.mem().entry(sk.mem as usize)));
            let mut start = 0usize;
            // The record the look for a tombstone read last, whose values are
            // handed over from there.
            let mut read = None;
            if tombs {
                if let Some(sk) = snap.filter(|_| in_unsealed) {
                    if look
                        .as_ref()
                        .is_some_and(|l| self.mem().look_tomb(l, self.wm()))
                    {
                        start = nc + 1 + nf;
                    } else {
                        for i in (0..nf).rev() {
                            let slot = sk.fz[i].0;
                            if slot != u32::MAX
                                && frozen[i].has_tomb(frozen[i].entry(slot as usize), SEE_ALL)
                            {
                                start = nc + 1 + i;
                                break;
                            }
                        }
                    }
                }
                if start == 0 {
                    let held = if STOPS { &l0[lo..hi] } else { &l0[..] };
                    for (j, c) in held.iter().enumerate().rev() {
                        let j = lo + j;
                        if c.seg.tombs && c.at == least {
                            if let Some((values, cuts)) = c.seg.raw().read_once(c.rank) {
                                read = Some((j, values));
                                if cuts {
                                    start = j + 1;
                                    break;
                                }
                            } else {
                                // Its own read below says so, before a value
                                // it may have deleted is handed over.
                                start = j + 1;
                                break;
                            }
                        }
                    }
                }
            }

            // A key counts toward the limit once a value of it is handed
            // over, as in the merge over rank cursors.
            let mut answered = false;
            let mut emit = |v: &[u8]| {
                answered = true;
                if STOPS {
                    passed += v.len() as u64;
                }
                f(key, v)
            };
            let mut over = 0u64;
            if in_part {
                if STOPS {
                    over += 1;
                }
                if start == 0 {
                    if let Some(w) = pw.as_ref() {
                        w.values(&mut emit)?;
                    }
                }
                padv = true;
            }
            let held = if STOPS { &mut l0[lo..hi] } else { &mut l0[..] };
            for (j, c) in held.iter_mut().enumerate() {
                let j = lo + j;
                if c.at == least {
                    if STOPS {
                        over += 1;
                    }
                    if j + 1 >= start {
                        let handed = match &read {
                            Some((at, Values::One(v))) if *at == j => {
                                emit(v);
                                Ok(1)
                            }
                            Some((at, Values::Runs(exts, tail))) if *at == j => {
                                c.seg.raw().read_ranked(c.rank, exts, tail, &mut emit)
                            }
                            _ => c.seg.raw().values_at(c.rank, &mut emit),
                        };
                        if let Err(e) = handed {
                            return Err(c.failed(e));
                        }
                    }
                    c.rank += 1;
                    c.key = match c.rank < c.end {
                        true => c.seg.raw().key_at(c.rank),
                        false => None,
                    };
                }
            }
            if let Some(sk) = snap.filter(|_| in_unsealed) {
                for (i, fr) in frozen.iter().enumerate() {
                    let slot = sk.fz[i].0;
                    if slot != u32::MAX && nc + 1 + i >= start {
                        let e = fr.entry(slot as usize);
                        fr.live_offs_into(e, &mut scratch, SEE_ALL);
                        for &off in &scratch {
                            emit(fr.value_at(off));
                        }
                    }
                }
                if let Some(l) = &look {
                    self.mem()
                        .look_values(l, self.wm(), &mut scratch, &mut emit);
                }
                unsealed.advance(&mut mc);
            }
            if answered {
                seen += 1;
            }
            if STOPS {
                passed += over * (key.len() as u64 + unseen);
                if passed >= SCAN_REST_BYTES || seen == limit {
                    let mut on = Vec::with_capacity(key.len() + 1);
                    on.extend_from_slice(key);
                    on.push(0);
                    self.fs().stopped.set(Some(on));
                    break;
                }
            }
        }
        self.pwalk_close(pw.take());
        Ok(seen)
    }

    /// Values of `key` across every source. O(extents) per segment touched:
    /// each extent carries its record count (`Ext::count`, format v5), so no
    /// block is read. The memtable keeps a live count per key.
    pub fn count(&self, key: &[u8]) -> crate::Result<u64> {
        let entered = self.entered();
        let r = self.count_in(key);
        entered.finish(r).map_err(crate::Error::from)
    }

    #[inline(always)]
    pub(super) fn count_in(&self, key: &[u8]) -> Result<u64> {
        // A count resolves one key, so it is a point read for advice
        // purposes even though it returns no bytes (`F28`: 94 ns, a lookup).
        self.advise(true);
        self.note_read(false);
        self.zcensus_begin(false);
        let st = self.state();
        let (segs, mem) = (&st.segs, &*st.mem);
        let mem_empty = mem.holds_none();
        // One hash for every source and their first lines asked for
        // together, as the read takes them.
        let kw = Reader::table_word(st, mem_empty, key);
        let hash = match kw {
            Some(kw) if !mem_empty => mem.prefetch_hashed(mem.hash_with(key, kw)),
            _ => 0,
        };
        let np = segs.partition_point(|s| s.level > 0);
        let at = st.part_of(key);
        // Each segment's word once, as the read takes it (`SegWord`).
        let mut part_word = None;
        let part = segs[..np]
            .get(at)
            .filter(|s| s.may_hold_lazy(key, &mut part_word));
        let raw_count = |s: &Seg, w: SegWord| {
            s.raw()
                .count_hashed(key, s.bits(w))
                .map_err(|e| vault::context(std::io::Error::from(e), "segment count"))
        };
        let l0 = st.pieces_over(np, at);
        let part_z = self.opts.zpages != ZPages::Off && self.z_on();
        let tombs = st.has_tombstones() || (!mem_empty && self.unbounded());
        #[cfg(test)]
        super::shared_table::count_asked();
        let mut words = PieceWords::unasked();
        words.ask_all(l0, key);
        if !part_z && tombs {
            if let Some(seg) = part {
                let w = part_word.unwrap_or_else(|| seg.word(key));
                seg.prefetch_slot(w);
                part_word = Some(w);
            }
        }
        let fr_ix = 1 + l0.len();
        let mem_ix = fr_ix + st.frozen.len();
        // The live table first and once: a tombstone there ends the key.
        let (mut n, mut ended) = (0, false);
        if !mem_empty {
            if let Some(l) = mem
                .get_with(hash, key, self.len_bound.get())
                .map(|e| mem.look(e))
            {
                (n, ended) = match &l.copy {
                    Some(c) => (c.0.len() as u64, c.1),
                    None => mem.chain_counted(hash, key, l.e, self.wm()),
                };
            }
        }
        // The newest-first pass tombstones require, and what it found of
        // each source it probed.
        let (start, probed) = if ended {
            (mem_ix, Probed::default())
        } else if tombs {
            self.tomb_below::<true>(st, l0, key, kw, &words, Probed::default())
        } else {
            (0, Probed::default())
        };
        if start == 0 {
            if let Some(seg) = part {
                // As the read's dispatch: the gate asked here, so that the
                // raw gate takes the raw count without the call.
                if part_z {
                    n += self.part_count_z(seg, key)?;
                } else {
                    n += raw_count(seg, part_word.unwrap_or_else(|| seg.word(key)))?;
                }
            }
        }
        #[cfg(test)]
        race_held::count_of_partition();
        for (i, seg) in l0.iter().enumerate() {
            if 1 + i < start {
                continue;
            }
            // As the read: what the tombstone pass found of the piece, or
            // its fences and its filter asked now, by the word its ask
            // took.
            let j = l0.len() - 1 - i;
            let w = match probed.piece(i) {
                Some(false) => None,
                Some(true) => Some(words.of(j, seg, key)),
                None => words.held(j, seg, key),
            };
            let Some(w) = w else {
                continue;
            };
            n += raw_count(seg, w)?;
        }
        for (i, fr) in st.frozen.iter().enumerate() {
            if fr_ix + i < start {
                continue;
            }
            let got = match probed.frozen.get(i) {
                Some(&Some(got)) => got,
                _ => fr.get_with(Reader::frozen_hash(fr, key, kw), key, MemTable::ALL),
            };
            if let Some(e) = got {
                n += u64::from(e.values());
            }
        }
        Ok(n)
    }

    /// Keys held by the unsealed sources: the live memtable and, while a
    /// seal is in flight, the frozen one. A key in both counts twice, and a
    /// key only a dropped batch wrote not at all. Waits for the segment of a
    /// flush already answered (`Db::flush`).
    pub fn unsealed_keys(&self) -> usize {
        self.await_landing();
        let _entered = self.entered();
        self.mem().entries_held()
            + self
                .frozen()
                .iter()
                .map(|f| f.entries_held())
                .sum::<usize>()
    }

    /// The partitions and the level-0 pieces, once the segment of a flush
    /// already answered is among them (`Db::flush`).
    pub fn levels(&self) -> (usize, usize) {
        self.await_landing();
        let _entered = self.entered();
        (self.segs().len() - self.l0_len(), self.l0_len())
    }

    /// A test's: the joins of a seal's thread begun (`Maint::land_front`),
    /// from any handle, so a thread other than the writer's knows a flush is
    /// at the seal a hold keeps from its fsyncs: that wait is the thread's
    /// join, and no park of a wait that wakes end.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn seal_joins_begun(&self) -> u64 {
        self.shared.seal_joins_begun.load(AtomicOrdering::Acquire)
    }

    /// A test's: `Db::hold_seal_durable` from a handle, so a thread other
    /// than the writer's can lift the hold while the writer waits in a
    /// flush for the seal it holds.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn hold_seal_durable_from_handle(&self, on: bool) {
        if on {
            self.shared
                .seal_hold
                .fetch_or(SEAL_HOLD_DURABLE, AtomicOrdering::AcqRel);
        } else {
            self.shared
                .seal_hold
                .fetch_and(!SEAL_HOLD_DURABLE, AtomicOrdering::AcqRel);
        }
    }

    /// A test's: while `on`, the writer waits once it has handed a run
    /// that closed loose to its seal and before it notes the run loose
    /// (`Db::note_loose_run`), so the seal's thread may fail the file's
    /// sync first: the window in which a handle on the run's file opened
    /// at the note would hear nothing of that failure. Set and lifted from
    /// any handle.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn hold_loose_note(&self, on: bool) {
        if on {
            self.shared
                .seal_hold
                .fetch_or(SEAL_HOLD_LOOSE, AtomicOrdering::AcqRel);
        } else {
            self.shared
                .seal_hold
                .fetch_and(!SEAL_HOLD_LOOSE, AtomicOrdering::AcqRel);
        }
    }

    /// A test's: whether the seal queue has stopped (`Db::seals_wedged`),
    /// read from a handle.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn seal_queue_stopped(&self) -> bool {
        self.shared.seal_wedged.load(AtomicOrdering::Acquire)
    }

    /// A test's: whether a fault set by `Db::fail_next_seal_sync` or
    /// `Db::fail_next_seal_dir_sync` is still waiting for the sync it fails.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn seal_sync_fault_pending(&self) -> bool {
        self.shared.fail_seal_sync.load(AtomicOrdering::Acquire)
            || self.shared.fail_seal_dir_sync.load(AtomicOrdering::Acquire)
    }

    /// A test's: whether the presync's hold is armed (`hold_presync`),
    /// and whether the writer's presync is waiting at it now, so a test's
    /// thread knows the writer is held there and not merely late.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn presync_hold_state(&self) -> (bool, bool) {
        let b = self.shared.presync_seam.load(AtomicOrdering::Acquire);
        (b & PRESYNC_HOLD != 0, b & PRESYNC_WAITING != 0)
    }

    /// A test's: the inode of the run's file and the bytes on it when the
    /// injected presync failed -- what a power cut after the failure may
    /// have lost, every page of it below that length not written again.
    /// A handle reads it as the store does, so a test's thread can look
    /// while the writer is held.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn failed_presync_extent(&self) -> Option<(u64, u64)> {
        *self
            .shared
            .failed_presync
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// A test's: the next flush's presync of a direct run's records
    /// fails, as a device error in the fdatasync would; armed while the
    /// writer's presync is held (`hold_presync`), it is the held presync's.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn fail_next_presync(&self) {
        self.shared
            .presync_seam
            .fetch_or(PRESYNC_FAIL, AtomicOrdering::AcqRel);
    }

    /// A test's: while `on`, the writer's presync of a closing run's
    /// records waits before it syncs, so a handle on another thread can
    /// hold the writer's flush there while the seal thread finishes.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn hold_presync(&self, on: bool) {
        if on {
            self.shared
                .presync_seam
                .fetch_or(PRESYNC_HOLD, AtomicOrdering::AcqRel);
        } else {
            self.shared
                .presync_seam
                .fetch_and(!PRESYNC_HOLD, AtomicOrdering::AcqRel);
        }
    }

    /// A test's: the holds `Db::hold_seal_landing` and
    /// `Db::hold_merge_landing` set, lifted from a handle, so a watchdog on
    /// another thread lets a test whose writer waits on a held seal or
    /// merge go on to its own failure instead of hanging.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn lift_landing_holds_from_handle(&self) {
        self.shared
            .seal_hold
            .fetch_and(!SEAL_HOLD_LANDING, AtomicOrdering::AcqRel);
        Db::set_hold(&self.shared.merge_hold, MERGE_HOLD_LANDING, false);
    }

    /// A test's: the seals waiting now at a hold of `Db::hold_seal_landing`,
    /// each having written nothing, or of `Db::hold_seal_sync`, each with its
    /// segments in place and unsynced, and the segment work at one of
    /// `Db::hold_ords_behind`. A handle's, and so the writer's: a test
    /// whose writer closes a run at the hold reads it from a thread beside
    /// it.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn seals_at_landing_hold(&self) -> usize {
        self.shared.seals_at_landing.load(AtomicOrdering::Acquire)
    }

    /// A test's hold of a sweep with the list taken: a sweep of the retired
    /// states on the upkeep thread -- its quiet sweep, or the sweep at an
    /// operation's end -- waits past its read of the pins, before it frees
    /// anything or puts back what it keeps, while `on`. A sweep of the list
    /// meanwhile finds it taken and leaves its part to this one
    /// (`Db::retired_found_taken`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn hold_sweep_taken(&self, on: bool) {
        let h = &self.shared.retired.taken_hold;
        if on {
            h.fetch_or(TAKEN_HOLD, AtomicOrdering::AcqRel);
        } else {
            h.fetch_and(!TAKEN_HOLD, AtomicOrdering::AcqRel);
        }
    }

    /// Whether a sweep waits at `hold_sweep_taken` with the list taken.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn sweep_taken_holding(&self) -> bool {
        self.shared.retired.taken_hold.load(AtomicOrdering::Acquire) & TAKEN_HOLDING != 0
    }

    /// A test's hold: the segment work's quiet sweep (`Shared::sweep_quiet`,
    /// `seam`; the upkeep thread's is not held) waits between
    /// its sweep past the barrier and its look at the pins that hold what
    /// is left, while `on`.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn hold_quiet_sweep(&self, on: bool) {
        Db::set_hold_bit(&self.shared.kept_hold, KEPT_HOLD_QUIET, on);
    }

    /// Whether a quiet sweep waits at `hold_quiet_sweep`: for a test.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn quiet_sweep_holding(&self) -> bool {
        self.shared.kept_holding.load(AtomicOrdering::Acquire) & KEPT_HOLD_QUIET != 0
    }

    /// The store's threads at rest, counted, from any handle of the store
    /// and from the writer: see `IdleWakes`.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn idle_counts(&self) -> IdleWakes {
        self.shared.idle.get(&self.shared.upkeep)
    }

    /// The waits that wakes end, counted, from any handle of the store
    /// and from the writer: see `WakeCounts`. A test's thread that holds a
    /// handle reads a wait's parks here to know the wait is parked.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn wake_counts(&self) -> WakeCounts {
        let sh = &self.shared;
        WakeCounts {
            seal: sh.seal_wakers.counts(),
            room: sh.room_wakers.counts(),
            merge: sh.merge_wakers.counts(),
            owed: sh.owed_wakers.counts(),
            z_finish: sh.z_finish_wakers.counts(),
            z_job: sh.z_job_wakers.counts(),
        }
    }

    /// A test's: while `on`, a form file build on the builder's thread waits
    /// before its first write, so a test can land what it likes with a
    /// build in flight; lifted before any settle of the form or the close,
    /// which wait for the build. `hold_zpage_rename` holds a build before
    /// its rename instead, past its last look at its cancel flag. Set and
    /// lifted from any handle, so a test's thread can lift it while the
    /// writer waits in a settle.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn hold_zpage_build(&self, on: bool) {
        Db::set_zhold(&self.shared.zbuild_hold, ZHOLD_START, on);
    }

    /// A test's: `why` left for the writer as the segment work's own
    /// error, as a merge's or a plan's failure leaves it
    /// (`Shared::put_maint_err`), with the seal queue going on. From any
    /// handle, so a test's thread can post it while the writer waits.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn put_segment_work_err(&self, why: &str) {
        self.shared.put_maint_err(err(why));
    }

    /// A test's: while `on`, a warm of an attached form file
    /// (`Options::zpages_warm`) waits before it reads anything, as
    /// `hold_zpage_build` holds a build; set and lifted from any handle,
    /// lifted before a settle of the form or the close, which wait for it.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn hold_zpage_warm(&self, on: bool) {
        Db::set_zhold(&self.shared.zbuild_hold, ZHOLD_WARM, on);
    }

    /// A test's: while `on`, the thread named waits before it does
    /// anything -- a sample of the live partitions before it reads one, a
    /// rewarm before it trims or asks -- as `hold_zpage_build` holds a
    /// build: a job of the controller's in flight for as long as the test
    /// says. Set and lifted from any handle. A thread a crash finds held
    /// stays `leave` longer before it ends, so that a test can read
    /// whether the crash waited for it (`Life`): nothing, for a test that
    /// asks no such thing.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn hold_zpage_thread(&self, which: ZThread, on: bool, leave: std::time::Duration) {
        self.shared
            .zthread_leave
            .store(leave.as_micros() as u64, AtomicOrdering::Release);
        Db::set_zhold(&self.shared.zthread_hold, which.bit(), on);
    }

    /// Whether the thread named is parked at its hold with the hold still
    /// set, as `zpage_build_held` says of a build.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn zpage_thread_held(&self, which: ZThread) -> bool {
        let h = self.shared.zthread_hold.load(AtomicOrdering::Acquire);
        (h >> ZHOLD_WAITING) & h & which.bit() != 0
    }

    /// A test's: the floor every wait that a wake ends parks on
    /// (`Wakers`), `MAINT_POLL` unless set. A test that asks whether a
    /// wake fires sets it past its deadline before it causes the wait, so
    /// that the wait's one way out is its wake: at the default floor, a
    /// timeout that lands between the change and the wake's read of the
    /// slot ends the wait unwoken, as it may, and the test reads no wake.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn set_wait_floor(&self, floor: std::time::Duration) {
        self.shared.set_wait_floor(floor);
    }

    /// A test's: `Db::hold_merge_landing` and `Db::hold_merge_plan` set
    /// together from a handle, for a test whose writer is parked.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn hold_merges_from_handle(&self, landing: bool, plan: bool) {
        // What is set before what is let go, so that neither hold is
        // passed between the two.
        if plan {
            Db::set_hold(&self.shared.plan_hold, PLAN_HOLD, true);
        }
        Db::set_hold(&self.shared.merge_hold, MERGE_HOLD_LANDING, landing);
        if !plan {
            Db::set_hold(&self.shared.plan_hold, PLAN_HOLD, false);
        }
    }

    /// A test's: whether a merge's thread has written and dir-fsynced its
    /// outputs and waits at `Db::hold_merge_landing`. A handle's, and so
    /// the writer's: a test whose writer is parked on the merge reads it
    /// from a thread beside it.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn merge_waits_at_landing(&self) -> bool {
        self.shared.merge_hold.load(AtomicOrdering::Acquire) & MERGE_HOLD_WAITING != 0
    }

    /// A test's: `Db::merge_plan_waits` and `Db::retired_states` from a
    /// handle, read without entering, so that the read is not an
    /// operation whose end sweeps.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn plan_waits_and_retired_from_handle(&self) -> (bool, usize) {
        (
            self.shared.plan_hold.load(AtomicOrdering::Acquire) & PLAN_HOLD_WAITING != 0,
            self.shared.retired.len(),
        )
    }
    /// A test's: `Db::hold_readable_landing` from a handle.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn hold_readable_landing_from_handle(&self, on: bool) {
        if on {
            self.shared
                .seal_hold
                .fetch_or(SEAL_HOLD_READABLE, AtomicOrdering::AcqRel);
        } else {
            self.shared
                .seal_hold
                .fetch_and(!SEAL_HOLD_READABLE, AtomicOrdering::AcqRel);
        }
    }
}
