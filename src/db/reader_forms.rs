//! The forms a reader keeps beside the records -- the overlay's snapshot and
//! the block cache -- built, brought up to date and given up.

use super::*;
use crate::bytes::misread;

/// The partition of `parts` table `t`, which stood at place `p`, is over:
/// at that place still, or where its last key says; none where a merge or
/// a promotion rewrote it, or it holds no key.
fn place_of_table(parts: &[std::sync::Arc<Seg>], p: usize, t: &BlockTable) -> Option<usize> {
    let is = |at: usize| parts.get(at).is_some_and(|s| s.blob.id() == t.blob);
    if is(p) {
        return Some(p);
    }
    if t.last_key.is_empty() {
        return None;
    }
    let at = parts
        .partition_point(|s| !s.below_lo(&t.last_key))
        .checked_sub(1)?;
    is(at).then_some(at)
}

/// The partition of `st` that shares the blocks of table `t`, which stood at
/// place `p` in the state it was last carried to: found by its last key where
/// it stands elsewhere, and none where a merge gave its keys other blocks.
fn place_of_layout(st: &State, p: usize, t: &BlockTable) -> Option<usize> {
    let is = |at: usize| st.layout.get(at) == Some(&t.layout);
    if is(p) {
        return Some(p);
    }
    let at = st.segs[..st.parts]
        .partition_point(|s| !s.below_lo(&t.last_key))
        .checked_sub(1)?;
    is(at).then_some(at)
}

#[cfg(test)]
thread_local! {
    /// A test's: the blocks this thread's publishes of the forms asked for
    /// their mark.
    pub(super) static DIRTY_ASKED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// A test's: the blocks this thread has made tables for.
    pub(super) static BLOCKS_TABLED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// A test's turn at each key this thread files into a table it makes
    /// (`Reader::make_table`).
    pub(super) static KEY_TABLED: std::cell::RefCell<Option<Box<dyn FnMut()>>> =
        const { std::cell::RefCell::new(None) };
    /// The next install of a part of the builder ahead's that fails here, at
    /// making the partition's table or at its bounds, as a read of the
    /// segment that failed would.
    pub(super) static INSTALL_FAILS: std::cell::Cell<Option<InstallStep>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(test)]
fn key_tabled() {
    KEY_TABLED.with(|f| {
        if let Some(f) = f.borrow_mut().as_mut() {
            f();
        }
    });
}

/// The steps of an install that read the partition's segment
/// (`Reader::table_ahead`).
#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum InstallStep {
    Table,
    Bounds,
}

/// A test's failure of `step`, if the next is to fail (`INSTALL_FAILS`).
#[cfg(test)]
fn install_fails_at(step: InstallStep) -> Result<()> {
    if INSTALL_FAILS.get() != Some(step) {
        return Ok(());
    }
    INSTALL_FAILS.set(None);
    Err(std::io::Error::other("a test's install"))
}

/// Where a table stood or stands, `at`, by what names it, `of`, in whose
/// order a list of these is searched.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Stood {
    of: u64,
    at: u32,
}

/// A cache's budget `grown` past the store's own when that was `was`, now
/// that it is `own`: less by what the memory the store may have has come
/// down by since (`Db::limit_moved`), and back when that is. The growth is
/// kept, since a cache asks for none while it is bound.
fn grown_under(own: usize, was: usize, grown: usize) -> usize {
    grown.saturating_sub(lost_since(own, was))
}

/// What the store's room has lost since its cache's own budget was `was`,
/// now that it is `own`: eight times it (`Db::resolve_auto_cache`).
fn lost_since(own: usize, was: usize) -> usize {
    was.saturating_sub(own).saturating_mul(8)
}

#[cfg(test)]
thread_local! {
    /// A test's: this thread's next settle of a write or more given up at
    /// its first look and failed past it.
    pub(super) static SETTLE_FAILS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// A test's: the cache pressed from this thread's next check of
    /// a publish on, and the bounds of its snapshot's run the check's to walk.
    pub(super) static CHECK_PRESSED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

impl Reader {
    /// The memtables of `st` noted as the ones this handle's upkeep is
    /// now current over; see `FormsState::over`.
    pub(super) fn note_over(&self, st: &State) {
        *self.fs().over.borrow_mut() = Some(SyncedOver {
            mem: std::sync::Arc::downgrade(&st.mem),
            frozen: st.frozen.iter().map(std::sync::Arc::downgrade).collect(),
            lives: st.lives,
        });
        if self.slot.is_none() {
            Db::kept_held(&self.shared, 2);
            if self.understudy
                && self.shared.kept_hold.load(AtomicOrdering::Acquire) & KEPT_HOLD_LOOK_STORE != 0
                && self.shared.upkeep_lives.load(AtomicOrdering::Acquire) < st.lives
            {
                // Once, until the freeze that read the look behind waits.
                Db::set_hold_bit(&self.shared.kept_hold, KEPT_HOLD_LOOK_STORE, false);
                Db::freeze_chain_wait(&self.shared, KEPT_HOLD_LOOK_STORE, |_, holding| {
                    holding & (KEPT_HOLD_FREEZE | KEPT_HOLD_ASK) != 0
                });
            }
            // The tables kept for this look are read: dropped, with the
            // snapshot copies they hold, between the store and the read,
            // and not at the next publish. And from the state a publish
            // swapped in since this look took its own: that publish copied
            // the list before the store, and its own trim after its swap
            // may have come before it too. Whichever of the two came second
            // sees the other (`look_stands`).
            let cur_p = look_stands(
                &self.shared.upkeep_lives,
                st.lives,
                || st.replaced().clear(),
                &self.shared.state,
            );
            if !std::ptr::eq(cur_p, st) {
                // SAFETY: the look runs inside a pinned operation, and a
                // state is freed only past every pinned slot.
                unsafe { &*cur_p }.drop_replaced_before(st.lives);
            }
            if self.understudy
                && self.shared.kept_hold.load(AtomicOrdering::Acquire) & KEPT_HOLD_LOOK_TRIMMED != 0
                && self.shared.kept_holding.load(AtomicOrdering::Acquire)
                    & (KEPT_HOLD_FREEZE | KEPT_HOLD_ASK)
                    != 0
            {
                // Until the test lets it go (`Db::let_the_look_go`).
                Db::freeze_chain_wait(&self.shared, KEPT_HOLD_LOOK_TRIMMED, |hold, _| {
                    hold & KEPT_HOLD_LOOK_TRIMMED == 0
                });
            }
        }
    }

    /// The writer's tables carried to `st`, a state published over the
    /// same live memtable since this handle last read its log -- a
    /// seal's landing, a merge, a promotion -- where a
    /// handle drops them. A publish no longer carries them itself, since
    /// the thread that publishes may not be the writer's: the forms it
    /// published are copied into the new state by the publish
    /// (`State::carry_published`), and the writer's own copies, which it
    /// alone may touch, are carried here, at its first look at the log
    /// after it, whenever that is and however many publishes it missed.
    ///
    /// Each table goes to the partition of its layout (`State::layout`)
    /// wherever that partition now stands, and a table whose layout is
    /// gone goes with it. Across a rewrite over the same blocks -- a new
    /// blob under the same layout -- a sparse form splices at ranks in
    /// the old records and goes, as does every wide form, which names
    /// slots of a snapshot that may be gone. The pieces' bounds are
    /// walked again against `st`'s pieces. The snapshot stands where the
    /// frozen table does, and goes where it landed, as the writer's own
    /// carry drops it there; the lists of keys past it go with it. The
    /// writes read from the log and not yet settled stay, to settle into
    /// the carried tables under `st`, whose sources resolve them.
    ///
    /// The writer's "published" marks named the old state's slots, and a
    /// pass may have published into it after the publish copied them: a
    /// block is marked dirty unless `st`'s slot holds the very form this
    /// table does. Returns whether it was done; when not, the caller
    /// drops everything as a handle does.
    ///
    /// Out of line: it runs once a state, and inlined into `sync_log` its
    /// move of the tables left the vector registers' upper halves in use
    /// on the way to the log's loop, which then cleared them before each
    /// entry's calls.
    #[inline(never)]
    pub(super) fn rebase_tables(&self, st: &State) -> bool {
        if self.slot.is_some()
            || !(self.opts.commit_forms() && self.opts.scan_block_cache)
            || !self.fs().cache_used.get()
        {
            return self.refuse_rebase(1);
        }
        let Some(over) = self.fs().over.borrow_mut().take() else {
            return self.refuse_rebase(2);
        };
        // The live table is the one the log position is of, or freezes
        // that leave their carry to the look (`Options::freeze_settles`
        // off) and landings have replaced it since,
        // and the table of the look and every one live after it are the
        // back of `State::replaced`, oldest first, landed or not. A look
        // fallen further behind than it keeps drops the tables. The
        // ordered table a direct run opens over an empty one the writer
        // makes itself and carries at once (`carry_switch`).
        let changes = match st.lives.checked_sub(over.lives) {
            Some(d) => d as usize,
            None => return self.refuse_rebase(3),
        };
        let k = st.frozen.len();
        let read_from: Vec<std::sync::Arc<MemTable>> = if changes == 0 {
            if !std::ptr::eq(over.mem.as_ptr(), std::sync::Arc::as_ptr(&st.mem)) {
                return self.refuse_rebase(4);
            }
            Vec::new()
        } else {
            // The settling freeze carries the tables itself, so a change
            // of the live table since the look is none it left to it.
            #[cfg(feature = "testing")]
            if self.opts.freeze_settles() {
                return self.refuse_rebase(5);
            }
            let replaced = st.replaced();
            let Some(at) = replaced.len().checked_sub(changes) else {
                return self.refuse_rebase(6);
            };
            if !std::ptr::eq(over.mem.as_ptr(), std::sync::Arc::as_ptr(&replaced[at])) {
                return self.refuse_rebase(7);
            }
            replaced[at..].to_vec()
        };
        let froze = !read_from.is_empty();
        // The frozen tables older than the table of the look: the list up
        // to the first table read from, which is all of it when that
        // table and every one after it have landed.
        let before = &st.frozen[..st
            .frozen
            .iter()
            .position(|f| read_from.iter().any(|t| std::sync::Arc::ptr_eq(t, f)))
            .unwrap_or(k)];
        let same_frozen = same_tables(&over.frozen, before);
        // Landings retire the front of the list, so a list that lost its
        // oldest tables and kept the rest is one the landings made.
        let landed = before.len() < over.frozen.len()
            && same_tables(&over.frozen[over.frozen.len() - before.len()..], before);
        if !same_frozen && !landed {
            return self.refuse_rebase(8);
        }
        let np = st.segs.partition_point(|s| s.level > 0);
        if np == 0 || st.layout.len() != np || st.forms.len() < np {
            return self.refuse_rebase(9);
        }
        // Everything that can fail first, so a failure leaves the tables
        // as they were for the caller to drop.
        let l0 = &st.segs[np..];
        let ctx = self.build_ctx();
        let mut bounds = Vec::with_capacity(np);
        for (seg, met) in st.segs[..np]
            .iter()
            .zip(pieces_met(&st.segs[..np], l0).iter())
        {
            match ctx.table_bounds(seg, l0, met) {
                Ok(b) => bounds.push(b),
                Err(_) => return self.refuse_rebase(11),
            }
        }
        drop(ctx);

        // Across a freeze, the writes this handle has read and not settled,
        // the rest of the frozen table's log, and the logs of any table
        // frozen after it, all kept to settle through their own tables:
        // nothing in a frozen table is staged, so each is read to its end.
        if froze {
            let mut carried = std::mem::take(&mut *self.fs().pending_frozen.borrow_mut());
            for (k, table) in read_from.iter().enumerate() {
                let mut writes = if k == 0 {
                    std::mem::take(&mut *self.fs().pending.borrow_mut())
                } else {
                    Vec::new()
                };
                let from = if k == 0 { self.fs().log_seen.get() } else { 0 };
                for i in from..table.log_len() {
                    let (id, _) = table.log_at(i);
                    let e = table.entry(id);
                    // By the slot, as the live log's read folds them.
                    match writes.last() {
                        Some(last) if last.3 == id as u32 => {}
                        _ => writes.push((e.key_off, e.key_len(), false, id as u32)),
                    }
                }
                for w in &mut writes {
                    w.2 = false;
                }
                if !writes.is_empty() {
                    carried.push((table.clone(), writes));
                }
            }
            *self.fs().pending_frozen.borrow_mut() = carried;
            self.fs().snap_added.borrow_mut().clear();
            self.fs().snap_stale.borrow_mut().clear();
            self.fs().log_seen.set(0);
            // The snapshot carried as the freeze would have carried it, its
            // live entries made the frozen table's own, over the bases the
            // landings left: across one freeze; across more, built again.
            let held = self.fs().scan_keys.borrow_mut().take();
            let one = changes == 1 && before.len() + 1 == k;
            let carried = held
                .filter(|_| self.opts.snapshot_carry && one)
                .map(|(_, s)| {
                    let retired = over.frozen.len() - before.len();
                    if landed && s.bases.len() == over.frozen.len() {
                        std::sync::Arc::new(s.with_bases(s.bases[retired..].to_vec()))
                    } else {
                        s
                    }
                })
                .filter(|s| s.bases.len() == before.len())
                .and_then(|s| self.carry_snapshot(s, &read_from[0], before, st));
            match carried {
                Some(s) => {
                    self.fs().snap_entries.set(s.live_len);
                    *self.fs().scan_keys.borrow_mut() = Some((st.gen, s));
                }
                None => self.fs().snap_entries.set(0),
            }
        }

        // The snapshot stands with the frozen tables it names, and its
        // live runs without the bases of the tables the landings sealed:
        // they are the live table's, which is the one standing.
        let keep_snap = (same_frozen || landed) && !froze;
        if froze {
            // Carried above, or gone.
        } else if !keep_snap {
            *self.fs().scan_keys.borrow_mut() = None;
            self.fs().snap_entries.set(0);
            self.fs().snap_added.borrow_mut().clear();
        } else if let Some((g, snap)) = self.fs().scan_keys.borrow_mut().as_mut() {
            *g = st.gen;
            if landed {
                let retired = over.frozen.len() - st.frozen.len();
                if snap.bases.len() == over.frozen.len() {
                    *snap = std::sync::Arc::new(snap.with_bases(snap.bases[retired..].to_vec()));
                } else {
                    debug_assert!(
                        snap.bases.is_empty(),
                        "a snapshot holds a base a frozen table"
                    );
                }
            }
        }
        let kept = self
            .fs()
            .scan_keys
            .borrow()
            .as_ref()
            .map(|(_, s)| s.clone());

        // The fills' list goes with the tables it names, by what no scan has
        // walked since, which the carry below forgets.
        self.keep_unwalked();
        let listed = std::mem::take(&mut *self.fs().settle_built_at.borrow_mut());
        let mut listed_now = Vec::with_capacity(listed.len());
        let old = std::mem::take(&mut *self.fs().tables.borrow_mut());
        let tables = Db::tables_for(st.segs.len());
        // By the layout, which no two partitions of a state share.
        let mut held: Vec<Stood> = Vec::with_capacity(old.len());
        for (i, c) in old.iter().enumerate() {
            held.extend(c.borrow().as_ref().map(|t| Stood {
                of: t.layout,
                at: i as u32,
            }));
        }
        held.sort_unstable();
        for (p, (cell, want)) in tables.iter().zip(&st.layout[..np]).enumerate() {
            if let Ok(i) = held.binary_search_by_key(want, |h| h.of) {
                let was = held[i].at;
                *cell.borrow_mut() = old[was as usize].take();
                let from = listed.partition_point(|e| e.0 < was);
                let of = listed[from..].iter().take_while(|e| e.0 == was);
                listed_now.extend(of.map(|&(_, b, tick)| (p as u32, b, tick)));
            }
        }
        *self.fs().settle_built_at.borrow_mut() = listed_now;
        // The tables of partitions the state has rewritten.
        for cell in old {
            if let Some(t) = cell.into_inner() {
                self.leave_table(usize::MAX, &t);
            }
        }

        // Every overlaid block holds a form only where every partition has
        // a table: one a publish added -- a promotion's -- has none yet.
        // Across a freeze the state carried no form at all, not even the
        // mark of a block this handle holds none for, so an empty slot
        // there says nothing until the fill has made the table whole
        // again: called clean, a handle read the last block of a store
        // without a key the frozen table held for it.
        let was_complete = self.fs().tables_complete.get();
        let mut complete =
            was_complete && !froze && tables.iter().take(np).all(|c| c.borrow().is_some());
        let mut dirty = Vec::new();
        let mut cache_bytes = 0usize;
        let mut dense_bytes = 0u64;
        let mut built = Vec::new();
        for (p, (pieces, piece_ranks)) in bounds.into_iter().enumerate() {
            let mut held = tables[p].borrow_mut();
            let Some(t) = held.as_mut() else { continue };
            let seg = &st.segs[p];
            let rebased = t.blob != seg.blob.id();
            if froze {
                // A freeze carries no slot, so what was marked is not, and
                // the fill after it forms every block with a key over it.
                t.marked.fill(false);
            }
            for b in 0..t.slots.len() {
                let mut sparse = matches!(t.slots[b].as_deref(), Some(Cached::Sparse(_)));
                let wide = matches!(t.slots[b].as_deref(), Some(Cached::Wide(_)));
                // A sparse form of a partition rewritten over the same
                // blocks keeps its deltas, each cut resolved again against
                // the records as they stand: the runs it holds are the
                // keys' whole runs, newer than anything the merge folded
                // in, and only the ranks they are spliced at moved. Dropped
                // instead, every such block was built a second time -- a
                // full rewrite at three million keys under 1.25 GiB built
                // a hundred thousand forms where its blocks are forty-seven
                // thousand whenever its merges landed inside the burst,
                // the second builds sized for an overlay twice the block
                // -- and the blocks a late landing left with few keys since
                // stood sparse at the pass, their walks reading records the
                // merge had just written and the bound had pushed out
                // (`Options::rebase_recuts_sparse`).
                if rebased
                    && sparse
                    && self.opts.rebase_recuts_sparse()
                    && self.recut_sparse(seg, (p, b), t.slots[b].as_mut().expect("a sparse form"))
                {
                    sparse = false;
                }
                if (rebased && sparse) || wide {
                    if sparse {
                        complete = false;
                    }
                    if let Some(f) = t.slots[b].take() {
                        let bytes = self.uncount(&f);
                        if std::sync::Arc::strong_count(&f) > 1 {
                            self.leave_form(p, b, &f);
                        }
                        self.note_freed(bytes);
                    }
                    t.dirty[b] = false;
                    t.marked[b] = true;
                }
                if let Some(d) = t.dense[b].take() {
                    dense_bytes += self.fbytes(&d) as u64;
                }
                t.listed[b] = u32::MAX;
                let published = st.forms[p][b].load(AtomicOrdering::Acquire);
                // SAFETY: the caller's state is held and pinned, and a
                // form retired from it is freed only past every pin.
                let published = (!published.is_null()).then(|| &unsafe { &*published }.form);
                match (t.slots[b].as_ref(), published) {
                    (Some(form), published) => {
                        let bytes = self.fbytes(form);
                        cache_bytes += bytes;
                        // As where a form is made (`list_built_bytes`).
                        if bytes > 0 {
                            t.listed[b] = built.len() as u32;
                            built.push((p as u32, b as u32));
                        }
                        if !published.is_some_and(|f| std::sync::Arc::ptr_eq(f, form)) {
                            t.dirty[b] = true;
                        }
                    }
                    // A form this table dropped after the publish copied
                    // it -- a pass shedding or widening the block over the
                    // old state, or the writer dropping it in an operation
                    // that holds the old state while a landing carries the
                    // forms out of it -- stands in the new one as the block,
                    // where the table vouches for none: replaced by a marker
                    // here. And where the publish copied an empty slot, the
                    // marker of the drop went to the old state alone, and
                    // the new one is given its own: the tables may be called
                    // complete, and an empty slot under them is a clean
                    // block. Left for the next publish, the form stood
                    // through the settle that follows this look, which holds
                    // that a block with no form has none published, and
                    // through every publish of an arm that builds no forms
                    // at a commit (`commit_forms_build` off), whose publish
                    // moves `forms_at` past the dirty blocks without
                    // publishing them.
                    (None, published) if t.marked[b] || published.is_some() => {
                        t.dirty[b] = false;
                        self.publish_marker(p, b);
                    }
                    (None, _) => {}
                }
                if t.dirty[b] {
                    dirty.push((p as u32, b as u32));
                }
            }
            t.pieces = pieces;
            t.piece_ranks = piece_ranks;
            // Found damaged over the pieces and the records there were.
            t.unbuildable.clear();
            if rebased {
                t.blob = seg.blob.id();
                t.keyseq = seg.keyseq;
                // The keys filed since the snapshot carry the cut each
                // resolved to -- its rank in the partition -- and the
                // rewrite the carry crosses keeps the block boundaries
                // (`same_blocks`) and not the ranks between them: a key
                // the merge folded in or dropped inside a block moves
                // every rank after it. A build from the kept cut put a
                // filed key's delta at the wrong record, and a scan
                // emitted the record the delta was to mask, then the key
                // itself after its successors. Each filed key is resolved
                // again against the partition as it stands; its block is
                // the same, since the boundaries are.
                t.unplaced.clear();
                if keep_snap {
                    let filed: Vec<u32> = t
                        .added
                        .iter_mut()
                        .flat_map(|l| l.drain(..).map(|(slot, _)| slot))
                        .collect();
                    for slot in filed {
                        let key = st.mem.key_of(st.mem.entry(slot as usize));
                        let (b, cut) = self.filed_owner(seg, key, &mut t.unplaced);
                        if let Some(list) = t.added.get_mut(b) {
                            list.push((slot, cut));
                        }
                    }
                }
            }
            if landed && !froze {
                // The retired bases went with the tables they named, and
                // the rest moved to the front.
                match &kept {
                    Some(snap) => t.unbase(seg, snap),
                    None => {
                        t.snap_at = std::cell::OnceCell::new();
                        t.fsnap_span = Default::default();
                    }
                }
            }
            if keep_snap && !rebased {
                continue;
            }
            t.snap_at = std::cell::OnceCell::new();
            t.snap_span = (0, 0);
            t.fsnap_span = Default::default();
            t.snap_gen = u64::MAX;
            t.reads.fill(0);
            t.touched.fill(0);
            if !keep_snap {
                t.unfile();
            }
        }
        // A partition this handle carries no table to holds no form of
        // its own, so whatever `st` publishes for it is withdrawn, as the
        // loop above withdraws a form a carried table holds none for. A
        // drop withdraws from the state its operation holds, and the
        // upkeep thread's pass may have published into a later one -- a
        // landing's, which the writer's operation had not reached when its
        // look was refused and dropped -- or a landing carried the forms
        // on from it: this look then rebased with every table gone and
        // kept them, and a handle took them as the blocks once the next
        // publish moved the forms' position past them.
        for (p, cell) in tables.iter().take(np).enumerate() {
            if cell.borrow().is_some() {
                continue;
            }
            let Some(forms) = st.forms.get(p) else {
                continue;
            };
            for (b, slot) in forms.iter().enumerate() {
                if !slot.load(AtomicOrdering::Acquire).is_null() {
                    self.publish_marker(p, b);
                }
            }
        }
        // Dirty whatever was marked: `st` vouches for no commit until
        // this handle publishes into it, and a publish with nothing
        // marked dirty stamps nothing.
        let any = tables.iter().any(|c| c.borrow().is_some());
        *self.fs().tables.borrow_mut() = tables;
        *self.fs().built.borrow_mut() = built;
        self.set_cache_bytes(cache_bytes);
        self.fs().dirty_any.set(!dirty.is_empty() || any);
        *self.fs().dirty_blocks.borrow_mut() = dirty;
        self.fs().tables_complete.set(complete);
        self.fs().choices.sub_sat(4, dense_bytes);
        // The log position stands: the live table is the one it is of.
        self.fs().log_gen.set(st.gen);
        self.fs().scans_seen.set(0);
        self.note_over(st);
        true
    }

    /// `bytes` of forms freed, counted toward the next look at what the
    /// allocator holds free (`Options::forms_trim_bytes`): asked of the
    /// trim thread, which makes the look and the trim on a thread of its
    /// own whoever freed. A store that trims nothing (the stride zero, or
    /// the option off) is asked nothing, and one whose thread is gone is
    /// asked in vain.
    pub(super) fn note_freed(&self, bytes: usize) {
        if self.opts.forms_to_fit || self.fits_short() {
            self.freed(bytes);
        }
    }

    /// `note_freed` whatever the forms are kept to: what a snapshot's
    /// release frees too (`Reader::release`).
    pub(super) fn freed(&self, bytes: usize) {
        let stride = self.opts.forms_trim_bytes;
        if stride == 0 || bytes == 0 {
            return;
        }
        let total = self.fs().freed.get() + bytes;
        if total < stride {
            self.fs().freed.set(total);
            return;
        }
        self.fs().freed.set(0);
        self.shared.ask_trim();
    }

    /// The writer's forms dropped until a scan takes them back, and their
    /// memory given to the system: nothing builds into it meanwhile,
    /// whether or not the store reads as short (`Reader::fits_short`),
    /// which counts what the forms held as memory the records cannot have.
    /// Asked once the published copies are free, which is when the reads
    /// that could be walking one have ended (`Shared::trim_swept`): a trim
    /// at the drop ran before the frees and nothing asked again, and a
    /// cache of 350 MB given up under 1 GiB stayed with the allocator while
    /// the records were read from the device.
    pub(super) fn give_up_blocks(&self, why: usize) {
        let bytes = self.fs().cache_bytes.get();
        self.drop_blocks_for(why);
        self.shared
            .room_given
            .fetch_add(bytes as u64, AtomicOrdering::Relaxed);
        self.trim_given_up(bytes);
    }

    /// Forms given up that a landing had carried into the state it
    /// published meanwhile (`State::carry_published`), dropped from there
    /// too: the giving up drops from the state its pass is pinned to. For
    /// the thread at its pass's end, inside the operation, and for a commit
    /// that keeps the upkeep (`Db::answer_ask`): a landing past this look is
    /// the next pass's, which the next commit lends, or that commit's own.
    pub(super) fn give_up_carried(&self) {
        if !self.shared.outran() {
            return;
        }
        let p = self.shared.state.load(AtomicOrdering::Acquire);
        // SAFETY: published, and this operation is pinned.
        let bytes = unsafe { &*p }.forms_bytes.load(AtomicOrdering::Relaxed);
        if bytes == 0 {
            return;
        }
        if !self.held.load(AtomicOrdering::Relaxed).is_null() {
            self.held.store(p, AtomicOrdering::Relaxed);
        }
        self.retract_published();
        self.trim_given_up(bytes);
    }

    /// The trim owed for `bytes` of forms given up, where they come to the
    /// stride: asked once no copy of them stands (`Shared::trim_swept`).
    fn trim_given_up(&self, bytes: usize) {
        let stride = self.opts.forms_trim_bytes;
        if stride > 0 && bytes >= stride {
            start_trimmer(&self.shared, &self.opts);
            self.shared.owe_trim(bytes);
            self.shared.trim_swept();
        }
    }

    /// A caller's handle's forms and its memo gone with it. Their bytes are
    /// counted over every handle that goes, the memos' by themselves too
    /// (`Shared::memos_freed`), and once they are half of a trim's stride
    /// the segment work is woken to look (`Maint::trim_ask`), where it
    /// sleeps: what a dead thread's arena holds nothing takes again. Freed
    /// before they are counted, and counted before the sleep is read, which
    /// is the sleeper's order the other way about (`Maint::fall_asleep`).
    pub(super) fn leave_forms(&self) {
        let memo = self.zmemo.let_go();
        let bytes = self.fs().cache_bytes.get() + memo;
        if bytes == 0 {
            return;
        }
        // While they are counted among the store's.
        self.shared.own_bytes();
        drop(std::mem::take(&mut *self.fs().tables.borrow_mut()));
        self.set_cache_bytes(0);
        self.shared
            .memos_freed
            .fetch_add(memo, AtomicOrdering::Relaxed);
        self.shared
            .handles_freed
            .fetch_add(bytes, AtomicOrdering::SeqCst);
        if self.shared.handles_freed_due(self.opts.forms_trim_bytes) {
            self.shared.owe();
        }
    }

    /// The requests for a look the trim thread has taken up, a test's
    /// to wait on (`Db::hold_trim`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn forms_trims_begun(&self) -> u64 {
        self.shared.trim_begun.load(AtomicOrdering::Acquire)
    }

    /// Whether the upkeep thread's fill (`Reader::complete_forms`) is left
    /// for a later pass: the writer has posted a newer commit. The fill
    /// walks every block of every partition at every pass a table is
    /// incomplete, a millisecond a pass at three million keys, and a
    /// burst's passes come a few batches apart; left while a commit is
    /// posted, the burst held the writer for nothing
    /// (`docs/measurements.md`, "The fill gives the upkeep back"). A fill
    /// left is owed to the next pass (`FormsState::fill_owed`), which is
    /// due by it whatever its commit added to the log.
    pub(super) fn fill_deferred(&self) -> bool {
        self.understudy && self.shared.upkeep.state.load(AtomicOrdering::Acquire) & LEND_POSTED != 0
    }

    /// Whether a commit waits for the thread to file its writes
    /// (`Db::hold_within`): asked by the fill before each block it builds,
    /// which leaves the rest of the fill owed, so that the commit waits for
    /// a block's build and the pass over its own writes.
    pub(super) fn commit_waits(&self) -> bool {
        // What is filed is this thread's own word.
        let lend = &self.shared.upkeep;
        self.understudy
            && lend.filed.load(AtomicOrdering::Relaxed) < lend.paced.load(AtomicOrdering::Relaxed)
    }

    /// Whether the fill stops before the block it would build next, for a
    /// commit that waits: counted, and owed to the pass that files the
    /// commit's writes, as one a posted commit put off is (`fill_deferred`).
    /// That pass is due by it where nothing else makes it due: a batch below
    /// the backlog's bound, where not every write is filed at its commit
    /// (`Options::forms_settle_every`).
    fn fill_left(&self) -> bool {
        Reader::upkeep_held(&self.shared, 64);
        if !self.commit_waits() {
            return false;
        }
        self.shared
            .fill_deferred
            .fetch_add(1, AtomicOrdering::Relaxed);
        self.fs().fill_owed.set(true);
        true
    }

    /// Whether the writer wants its upkeep back while this pass's fill
    /// holds it: asked at the fill's blocks, so that the writer waits for a
    /// block's build and not for the fill, the settle before it standing and
    /// the pass published; the fill goes on at the thread's next pass. Waited
    /// out, the fill built 143 forms a pass at ten million keys under
    /// 1.25 GiB, and E's scans waited 735 ms of 6.7 s on them (`docs/measurements.md`, "The fill gives the upkeep
    /// back"). Off the thread, never.
    pub(super) fn fill_wanted(&self) -> bool {
        self.understudy && self.shared.upkeep.state.load(AtomicOrdering::Acquire) & LEND_WANT != 0
    }

    /// The settle's look between the blocks it applies
    /// (`Reader::settle_each`): the test's hold where this is the thread's
    /// pass (`Shared::upkeep_held`), and whether the writer has asked the
    /// pass to give its forms up, counted, for the apply to stop there.
    #[cold]
    #[inline(never)]
    pub(super) fn apply_heard(&self) -> bool {
        if self.understudy {
            Reader::upkeep_held(&self.shared, 4);
        }
        if self.opts.settle_apply_looks && self.abandon_asked() {
            self.shared
                .apply_abandons
                .fetch_add(1, AtomicOrdering::Relaxed);
            return true;
        }
        false
    }

    /// Whether a step of the upkeep thread's pass is to stop and give
    /// the forms up, checked where the steps
    /// loop: an ask found now is noted in `FormsState::abandoned`, and one
    /// noted before still holds. Three things ask. The writer, where it
    /// drops every form the pass makes and waits for it to end
    /// (`Reader::bring_fs_home_to_drop`). The writer, where a
    /// publish kept fewer tables than the look is behind
    /// (`Db::ask_abandon`), for an ask no scan has made stale -- a stale
    /// one is cleared. And the pass's own pin, where the tables landed
    /// since it pinned, each held by nobody but the pass, cost more than
    /// `Options::upkeep_keep_bytes`: out of core a pass that resolves a
    /// key a major fault runs for seconds, and the look stays current
    /// while every table a landing retires waits behind its pin. Only on
    /// the thread, since the writer's own look drops what was not kept
    /// for it and its operations pin for one operation.
    ///
    /// In a store under a cipher every look is a rest as well
    /// (`abandon_slow`), and neither of the two tests a plain store's look
    /// makes is one more for it: a handle that looks for nothing says so
    /// in the byte the understudy's test read (`Reader::looks`), and the
    /// forms' own word for "not asked" is another under a cipher
    /// (`REST_HERE`), which sends the look out of line where an ask found
    /// does.
    ///
    /// The byte is asked where the look is made and the rest is a call: a
    /// handle that looks for nothing, the writer's in a plain store at
    /// every look of its own fills, pays the one test and no call.
    #[inline]
    pub(super) fn abandon_asked(&self) -> bool {
        self.looks != LOOKS_NONE && self.abandon_look()
    }

    /// `abandon_asked` for a handle that looks.
    #[inline(never)]
    pub(super) fn abandon_look(&self) -> bool {
        if self.fs().abandoned.get() != u64::MAX {
            return self.abandon_slow();
        }
        let now = self.shared.scans_all();
        self.abandon_by_writer(now) || self.abandon_by_pin(now)
    }

    /// `abandon_asked` where the forms' word is not "not asked": an ask a
    /// step noted before, which still holds, or the word of a store under
    /// a cipher (`REST_HERE`), where the look is a rest (`build_rest`).
    /// The writer's own fill, inside one of its operations, rests as
    /// long as its commit may and then gives its forms up
    /// (`writer_rest`). The thread's pass rests between the writer's ask
    /// and its own pin's, and a cache crowded past the rest and a wait is
    /// one something else holds: the pass gives its forms up as it does
    /// for the tables behind its pin. Every look is between two blocks or
    /// two keys of the pass, where it holds nothing it was lent.
    #[cold]
    #[inline(never)]
    pub(super) fn abandon_slow(&self) -> bool {
        if self.fs().abandoned.get() < REST_HERE {
            return true;
        }
        if !self.understudy {
            if self.depth_plain() >= WRITER_OP {
                return self.writer_rest();
            } else if self.outermost() {
                self.rest_ahead();
            }
            return false;
        }
        let now = self.shared.scans_all();
        if self.abandon_by_writer(now) {
            return true;
        }
        if self.build_rest() {
            self.fs().abandoned.set(now);
            return true;
        }
        self.abandon_by_pin(now)
    }

    /// A look's rest inside one of the writer's own operations, in a store
    /// under a cipher: `build_rest`, while the writer has worked off what
    /// its fills have rested (`WriterRests`). Past that, with the cache
    /// crowded still, and wherever the cache is full of what others leave of
    /// a room (`pager::Pager::pressed`), the forms are given up as the
    /// thread's pass gives its own (`abandon_forms`): the caller's commit
    /// waits for them, and the reads can do without. Whether they are. The
    /// first look of a fill comes ahead of the first block it reads.
    ///
    /// Without the rest a commit that files over every block reads the
    /// store into the cache under its one pin; without the bound it waits
    /// at each block for as long as the readers beside it keep the cache
    /// full. What a fill given up has not filed reads as filed nowhere:
    /// the writer's tables go, every form the state publishes as a block
    /// becomes the mark that says to build it, and neither the forms'
    /// position nor their completeness moves. A scan builds what it walks,
    /// and the first commit a scan precedes fills again, or lends its batch
    /// to the upkeep thread, whose waits no commit pays.
    pub(super) fn writer_rest(&self) -> bool {
        let Some(p) = self.shared.pager.as_ref() else {
            return false;
        };
        let pressed = p.pressed();
        if !pressed && !p.crowded() {
            // The hold taken anew, and no wait should one come due here.
            let _ = self.build_rest_unless(|| true);
            return false;
        }
        let mut rests = self.fs().rests.get().look();
        let give_up = pressed || rests.spent();
        if give_up {
            p.gave_up();
            self.fs().abandoned.set(self.shared.scans_all());
        } else {
            let _ = self.build_rest_unless(|| false);
            rests.rest();
        }
        self.fs().rests.set(rests);
        give_up
    }

    /// A look's rest inside a read, in a store under a cipher: where the
    /// read is its handle's outermost (`outermost`), a snapshot's as any.
    /// Every look a read reaches falls ahead of the read's walk -- the
    /// settle of what was written since the handle last looked
    /// (`settle_each`), the install of the builder ahead's forms
    /// (`install_ahead`) -- where the read has lent its caller nothing and
    /// holds nothing it was lent itself, each key resolved being asked for
    /// and done with. A read inside another read's callback is lent what
    /// that read is, and rests nothing; and so is a cursor's walk there.
    ///
    /// Without it a read's settle was one pin as long as the backlog: the
    /// first scan after write mixes that had left fifty thousand
    /// scattered writes unfiled resolved each through the store's cache,
    /// an index's stride and a record a key, and the cache, which gives
    /// nothing back that a pinned reader could hold, took in a hundred
    /// and thirty megabytes in half a second and was killed at its
    /// group's limit. A caller's read waits at the cache's second line
    /// (`pager::Pager::swamped`), as a long scan does between two walks.
    #[cold]
    pub(super) fn rest_ahead(&self) {
        if self.slot.or(self.pin_slot).is_some() {
            self.read_rest();
        }
    }

    /// A rest before a key a bounds walk reads in a store under a cipher
    /// (`piece_bounds_rested`, `snap_bounds_rested`). The walk reads a key a
    /// block of the partition, and any number of a source's, and is done
    /// with each before the next: under one hold it held a table's making
    /// whole, the store's keys over a partition. Its callers hold nothing
    /// lent across it. A builder's rest for the upkeep thread's pass and the
    /// writer's operation, a caller's read's for a handle's outermost and at
    /// its end, counted out and pinned still (`Reader::lists_end`), and none
    /// inside a read's callback, which is lent what that read is.
    ///
    /// A walk of the writer's whose fill is given up waits for the evictor no
    /// longer, so what the cache holds past its budget meanwhile is bounded by
    /// how long the evictor is held up and not in bytes: by a reader's hold,
    /// by a fill begun before the unit was marked, whose chunk may come from
    /// the device, or by the last mapping of a removed file, dropped there.
    pub(super) fn bounds_rest(&self) {
        #[cfg(all(test, target_os = "linux", feature = "cipher"))]
        super::cipher_looks::bounds_read();
        if self.understudy {
            let _ = self.build_rest();
        } else if self.depth_plain() >= WRITER_OP {
            // Given up already, the walk goes on to its end, holding
            // nothing between two keys and waiting at none.
            if self.abandon_pending() || self.writer_rest() {
                let _ = self.build_rest_unless(|| true);
            }
        } else if (self.outermost() || self.depth_plain() == 0)
            && self.slot.or(self.pin_slot).is_some()
        {
            self.read_rest();
        }
    }

    /// A caller's read rested, at a point where it holds nothing it was lent:
    /// `slot` holds from here, and where the read has taken the cache well
    /// past its budget it waits for it first, holding nothing
    /// (`pager::Pager::breathe_swamped`). Between two walks of a long scan
    /// (`scan_rested`) and at a look ahead of a read's walk (`rest_ahead`).
    pub(super) fn read_rest(&self) {
        if let Some(p) = self.shared.pager.as_ref().filter(|p| p.swamped()) {
            self.shared.readers.page_idle_at(self.own());
            p.breathe_swamped();
            self.shared.readers.page_back_at(self.own());
        } else {
            self.shared.readers.page_pin_at(self.own());
        }
    }

    /// The writer's ask, where no scan has made it stale (`abandon_asked`).
    #[inline(always)]
    pub(super) fn abandon_by_writer(&self, now: u64) -> bool {
        let at = self.shared.abandon_at.load(AtomicOrdering::Acquire);
        if at != u64::MAX {
            if at == now || at == DROP_ASKED {
                self.fs().abandoned.set(at);
                return true;
            }
            let _ = self.shared.abandon_at.compare_exchange(
                at,
                u64::MAX,
                AtomicOrdering::AcqRel,
                AtomicOrdering::Relaxed,
            );
        }
        false
    }

    /// What a table landed behind the pass's pin costs, taken once a pass
    /// from the tables standing (`FormsState::pass_unit`). Out of line: it
    /// is asked once a pass, and written into the look it was a frame and
    /// a register the look paid for at every block.
    #[cold]
    #[inline(never)]
    pub(super) fn pass_unit_measured(&self) -> u64 {
        let st = self.state();
        let unit = st
            .frozen
            .iter()
            .chain(std::iter::once(&st.mem))
            .map(|t| t.kept_bytes())
            .max()
            .unwrap_or(0)
            .max(1);
        self.fs().pass_unit.set(unit);
        unit
    }

    /// The pass's own pin's ask (`abandon_asked`).
    #[inline(always)]
    pub(super) fn abandon_by_pin(&self, now: u64) -> bool {
        let keep = self.shared.keep_bytes.load(AtomicOrdering::Relaxed);
        if keep == u64::MAX {
            return false;
        }
        let landed = self
            .shared
            .tables_landed
            .load(AtomicOrdering::Acquire)
            .saturating_sub(self.fs().pass_landed.get());
        if landed == 0 {
            return false;
        }
        let mut unit = self.fs().pass_unit.get();
        if unit == 0 {
            unit = self.pass_unit_measured();
        }
        if landed.saturating_mul(unit) > keep {
            self.fs().abandoned.set(now);
            self.fs().abandon_pinned.set(true);
            return true;
        }
        false
    }

    /// A test's hold (`Db::hold_upkeep_pass`, `Db::hold_upkeep_pinned`,
    /// `Db::hold_upkeep_applying`): the upkeep thread waits here while `bit`
    /// is set.
    pub(super) fn upkeep_held(shared: &Shared, bit: u8) {
        // `Db::hold_upkeep_unwanted`'s ends once the writer asks for its
        // upkeep, and so does the one inside a settle, which a close that
        // lifts every hold leaves standing until its own ask.
        let set = || shared.upkeep_hold_at.load(AtomicOrdering::Acquire) & bit != 0;
        let held = || {
            (bit == 16 || set())
                && (bit < 8 || shared.upkeep.state.load(AtomicOrdering::Acquire) & LEND_WANT == 0)
        };
        if !set() || !held() {
            return;
        }
        shared.upkeep_holding.store(true, AtomicOrdering::Release);
        while held() {
            // The upkeep thread's, a counted one (`Life::held_while`).
            shared.life.held_while(held);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        shared.upkeep_holding.store(false, AtomicOrdering::Release);
    }

    /// Whether a step has found the ask and the forms are still to be
    /// given up: every caller up to the pass returns.
    pub(super) fn abandon_pending(&self) -> bool {
        self.fs().abandoned.get() < REST_HERE
    }

    /// The forms given up on the ask a step noted, if one did, with
    /// nothing borrowed: the tables, the
    /// backlog and the scan snapshot dropped as a change of generation
    /// drops them, the builder stopped, the look forgotten so that no
    /// publish keeps tables for it, and the store marked outrun at the
    /// scan count the ask was made at, which nothing files into forms
    /// past until a scan moves it. Not so on the ask of a writer that drops
    /// the forms whatever they hold (`DROP_ASKED`): that one marks nothing
    /// and is the writer's to withdraw. Whether it did.
    pub(super) fn abandon_forms(&self) -> bool {
        let at = self.fs().abandoned.get();
        if at >= REST_HERE {
            return false;
        }
        self.fs().abandoned.set(self.not_asked());
        self.stop_ahead();
        *self.fs().scan_keys.borrow_mut() = None;
        self.fs().snap_added.borrow_mut().clear();
        self.fs().snap_stale.borrow_mut().clear();
        self.give_up_blocks(7);
        self.shared
            .upkeep_lives
            .store(u64::MAX, AtomicOrdering::Relaxed);
        if at != DROP_ASKED {
            let _ = self.shared.abandon_at.compare_exchange(
                at,
                u64::MAX,
                AtomicOrdering::AcqRel,
                AtomicOrdering::Relaxed,
            );
            self.shared.outran_at.store(at, AtomicOrdering::Release);
        }
        self.shared.abandons.fetch_add(1, AtomicOrdering::Relaxed);
        if self.fs().abandon_pinned.replace(false) {
            self.shared
                .abandons_pinned
                .fetch_add(1, AtomicOrdering::Relaxed);
        }
        true
    }

    /// A handle's tables carried to `st`, a state its snapshot stands in
    /// (`Reader::snapshot_stands`): published since by a landing or a merge
    /// and by no freeze, so a block over the same partition holds what it
    /// held, its keys in a piece now or in fewer of them. Each table is
    /// found its partition and the pieces over it, and nothing is made; one
    /// whose partition was rewritten goes, with its forms. Dropped whole at
    /// every publish instead, a handle's next scan made a table of every
    /// block of each partition it reached, whatever the publish was of.
    pub(super) fn carry_tables(&self, st: &State) {
        let (parts, l0) = st.segs.split_at(st.parts);
        let fs = self.fs();
        // Where each table goes, with its pieces: `None` for one that goes.
        let ctx = self.build_ctx();
        let mut to = Vec::new();
        for (p, cell) in fs.tables.borrow().iter().enumerate() {
            if let Some(t) = cell.borrow().as_ref() {
                let place = place_of_table(parts, p, t).and_then(|at| {
                    // Not to be read, it is made again where a scan needs
                    // it, and answers the failure there.
                    let of = ctx.table_bounds(&parts[at], l0, st.pieces_met_at(at));
                    of.ok().map(|(pieces, ranks)| (at, pieces, ranks))
                });
                to.push((p, place));
            }
        }
        drop(ctx);
        let snap = fs.scan_keys.borrow().as_ref().map(|(_, s)| s.clone());
        let mut tables = fs.tables.borrow_mut();
        let still = tables.len() == st.segs.len()
            && to
                .iter()
                .all(|(p, t)| t.as_ref().is_some_and(|t| t.0 == *p));
        let held: Vec<_> = to
            .iter()
            .map(|(p, _)| tables[*p].borrow_mut().take().expect("read above"))
            .collect();
        if tables.len() != st.segs.len() {
            *tables = Db::tables_for(st.segs.len());
        }
        // In the order of the places the tables stood at.
        let mut now: Vec<Stood> = Vec::with_capacity(held.len());
        for (mut t, (p, place)) in held.into_iter().zip(to) {
            let Some((at, pieces, ranks)) = place else {
                continue;
            };
            now.push(Stood {
                of: p as u64,
                at: at as u32,
            });
            t.pieces = pieces;
            t.piece_ranks = ranks;
            t.unbuildable.clear();
            t.layout = st.layout.get(at).copied().unwrap_or(t.blob);
            if let Some(snap) = &snap {
                t.unbase(&parts[at], snap);
            }
            *tables[at].borrow_mut() = Some(t);
        }
        if still {
            return;
        }
        // The list of forms names each by its partition's place, and the
        // bytes counted are those of the forms that stand.
        let mut bytes = 0;
        let mut built = fs.built.borrow_mut();
        let mut kept = Vec::with_capacity(built.len());
        for &(p, b) in built.iter() {
            let Ok(i) = now.binary_search_by_key(&u64::from(p), |n| n.of) else {
                continue;
            };
            let at = now[i].at;
            if let Some(t) = tables[at as usize].borrow_mut().as_mut() {
                t.listed[b as usize] = kept.len() as u32;
                bytes += t.slots[b as usize].as_ref().map_or(0, |f| self.fbytes(f));
            }
            kept.push((at, b));
        }
        *built = kept;
        self.note_freed(fs.cache_bytes.get().saturating_sub(bytes));
        self.set_cache_bytes(bytes);
    }

    /// A refusal of `rebase_tables`, counted by where it was made
    /// (`Stats::forms_drops`), for the caller to drop everything on.
    pub(super) fn refuse_rebase(&self, at: usize) -> bool {
        self.shared.rebase_refusals[at.min(15)].fetch_add(1, AtomicOrdering::Relaxed);
        false
    }

    /// `drop_blocks`, counted by the site that asked (`Stats::forms_drops`).
    pub(super) fn drop_blocks_for(&self, why: usize) {
        self.shared.drop_reasons[why.min(15)].fetch_add(1, AtomicOrdering::Relaxed);
        self.drop_blocks();
    }

    /// Every cached block dropped, and the flag that says a write need not
    /// look.
    pub(super) fn drop_blocks(&self) {
        self.shared.forms_events[0].fetch_add(1, AtomicOrdering::Relaxed);
        let bytes = self.fs().cache_bytes.get();
        // Before what others keep of them is counted as theirs, so that no
        // form is in both (`StoreBytes::unfilled`).
        self.set_cache_bytes(0);
        let mut tables = Vec::new();
        for (p, t) in self.fs().tables.borrow().iter().enumerate() {
            let held = t.borrow_mut().take();
            if let (Some(t), None) = (&held, self.slot) {
                self.leave_table(p, t);
            }
            tables.extend(held);
        }
        // Handed over before a look at the allocator is asked for, so that
        // the look finds them freed (`trim_loop`).
        self.shared.readers.freer.take_tables(tables, bytes);
        self.note_freed(bytes);
        // The writer's forms go, and with them what the state publishes
        // of them: a block the writer holds no form for has none
        // published as the block. Left standing, the copies were the
        // block for every handle once the writer's next publish moved the
        // forms' position past them, current to nothing it filed after
        // the drop -- the look whose rebase is refused drops here, and a
        // handle's scan read a key's value from before its last write
        // while the point read beside it, through the memtable, was right.
        if self.slot.is_none() && self.opts.commit_forms() {
            self.retract_published();
        }
        self.fs().dirty_any.set(false);
        self.fs().dirty_blocks.borrow_mut().clear();
        self.fs().tables_complete.set(false);
        self.fs().cache_used.set(false);
        self.fs().fill_owed.set(false);
        self.fs().built.borrow_mut().clear();
        self.fs().settle_built_at.borrow_mut().clear();
        self.fs().pending.borrow_mut().clear();
        self.fs().pending_frozen.borrow_mut().clear();
    }

    /// What the builder ahead has posted, put into the tables, with the keys
    /// written since spliced in. A part that cannot be put there is counted
    /// (`form_not_made`) and its blocks are left to the walks.
    pub(super) fn install_ahead(&self, unsealed: &Snapshot) {
        let mut ahead = self.fs().ahead.borrow_mut();
        let Some(a) = ahead.as_mut() else {
            return;
        };
        if a.done.get() || !a.posted.swap(false, std::sync::atomic::Ordering::AcqRel) {
            return;
        }
        let np = self.segs().partition_point(|s| s.level > 0);
        let l0 = &self.segs()[np..];
        let mut since = a.since.borrow_mut();
        since.settle();
        let mut done = false;
        loop {
            // What is not installed waits in the channel; given up, the
            // builder is stopped and the channel goes with it.
            if self.abandon_asked() {
                a.posted.store(true, std::sync::atomic::Ordering::Release);
                break;
            }
            let mut built = match a.rx.try_recv() {
                Ok(b) => b,
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    done = true;
                    break;
                }
            };
            // A publish of the segment work's leaves the builder running,
            // and the scan after it starts another (`scan_blocks`); a look
            // between the two finds forms of partitions, pieces or tables
            // that are no longer the state's.
            if built.gen != self.state().forms_gen {
                self.shared.forms_events[10].fetch_add(1, AtomicOrdering::Relaxed);
                continue;
            }
            let Some(pi) = self.segs()[..np].iter().position(|s| s.name == built.name) else {
                continue;
            };
            let seg = &self.segs()[pi];
            let tables = self.fs().tables.borrow();
            let mut held = tables[pi].borrow_mut();
            let table = match self.table_ahead(&mut held, seg, l0, unsealed) {
                Ok(t) => t,
                // The part goes and the install goes on: whoever installs
                // answers for what it reads, and what else the builder made
                // is told of once.
                Err(e) => {
                    self.form_not_made(&e);
                    continue;
                }
            };
            for AheadForm {
                block: b,
                bytes,
                form,
                bounds: (lo, hi),
            } in built.forms
            {
                let b = b as usize;
                if b >= table.slots.len() || BuildCtx::overlay_count(table, b) > WIDE {
                    continue;
                }
                if table.lost_over(b).is_some() {
                    continue;
                }
                // A form the writer holds stands.
                if table.slots[b].is_some() {
                    self.shared.forms_events[11].fetch_add(1, AtomicOrdering::Relaxed);
                    continue;
                }
                if self.held_forms_past() {
                    continue;
                }
                // The form as built, current to the builder's commit, is
                // every handle's at that position; this handle's copy is
                // spliced below, which makes it its own.
                let form = std::sync::Arc::new(form);
                table.slots[b] = Some(form);
                built.made.taken(bytes);
                self.shared.forms_events[3].fetch_add(1, AtomicOrdering::Relaxed);
                self.list_built_bytes(pi, b, table, bytes);
                self.shed(pi, b, table);
                // The keys written since the builder's watermark that fall
                // in the block, spliced in as a settle splices a write: the
                // block's range runs from its first key, or the partition's
                // lower fence for the first block, to the next block's
                // first key, or the upper fence for the last. Keys past the
                // partition's last key fall in its last block alone, which
                // is where every key a mix inserts past the end goes, and
                // any other block learns so by one compare.
                if since.is_empty() {
                    continue;
                }
                let past_all = b + 1 < table.slots.len()
                    && !table.last_key.is_empty()
                    && since.first().is_some_and(|k| k > table.last_key.as_slice());
                if past_all {
                    continue;
                }
                let (lo, hi) = (lo.as_deref(), hi.as_deref());
                if since.meets(lo, hi) {
                    for i in since.range(lo, hi) {
                        let k = since.at(i);
                        let cut = self.cache_owner_of(seg, k, 0).1;
                        // The list carries keys and not slots, so this
                        // path probes for the one the settle carries.
                        let slot = self
                            .mem()
                            .slot_of(k, self.len_bound.get())
                            .map_or(u32::MAX, |i| i as u32);
                        let tombs = self.cuts();
                        if let Err(e) =
                            self.patch_block(pi, b, table, k, cut, (self.mem(), slot, tombs))
                        {
                            // Short of the write, the form is not the
                            // block: a walk builds its own.
                            self.form_not_made(&e);
                            self.unlist(pi, b, table);
                            break;
                        }
                    }
                }
            }
        }
        if done {
            // Every form the builder made is installed or dropped, and the
            // thread is joined; the builder stays, as the mark that this
            // state has had one and the length its forms covered, and the
            // keys since are nobody's to splice.
            *since = Since::default();
            drop(since);
            a.done.set(true);
            if let Some(h) = a.handle.take() {
                self.join_builder(h);
            }
        }
    }

    /// The table the builder's forms of `seg` go into, made where there is
    /// none, with its bounds over `unsealed`.
    fn table_ahead<'t>(
        &self,
        held: &'t mut Option<BlockTable>,
        seg: &Seg,
        l0: &[std::sync::Arc<Seg>],
        unsealed: &Snapshot,
    ) -> Result<&'t mut BlockTable> {
        if held.is_none() {
            #[cfg(test)]
            install_fails_at(InstallStep::Table)?;
            *held = Some(self.make_table_kept_up(seg, l0, unsealed)?);
            self.fs().cache_used.set(true);
        }
        let table = held.as_mut().expect("just made");
        if table.snap_gen != self.fs().snap_gen.get() {
            table.resnap(seg, unsealed, self.fs().snap_gen.get());
        }
        #[cfg(test)]
        install_fails_at(InstallStep::Bounds)?;
        table.snap_at(self, seg, unsealed)?;
        Ok(table)
    }

    /// An empty canonical forms table over `segs`: a slot per
    /// block of every partition, none for a piece.
    pub(super) fn forms_for(segs: &[std::sync::Arc<Seg>]) -> Vec<Box<[AtomicPtr<CanonicalForm>]>> {
        segs.iter()
            .take_while(|s| s.level > 0)
            .map(|s| {
                (0..s.blocks())
                    .map(|_| AtomicPtr::new(std::ptr::null_mut()))
                    .collect()
            })
            .collect()
    }

    /// The log position a canonical form must have been
    /// settled at for this handle to read it, or none where the handle
    /// may not read one at all. A handle with a slot holds the position
    /// of the commit its watermark names, and at `Isolation::Dirty` the
    /// greatest there is, where no form is kept (`FORMS_AT_NONE`); the
    /// writer reads none, since it maintains them.
    pub(super) fn forms_bound(&self) -> Option<usize> {
        self.slot.map(|_| self.log_bound.get())
    }

    pub(super) fn forms_position_held(&self) -> bool {
        self.shared
            .forms_position_hold
            .load(AtomicOrdering::Acquire)
    }

    /// The scan snapshot published in `st`, or null: a word a publish
    /// replaces in place, so a handle whose pin has an end, a long scan's
    /// among them, loads it under a pin of the look's own (`reach`).
    #[inline(always)]
    pub(super) fn snap_of(&self, st: &State) -> *mut Snapshot {
        debug_assert!(
            self.upto.get() == u64::MAX || self.reaching.get(),
            "a scan snapshot followed past the pin's end"
        );
        st.snap.load(AtomicOrdering::Acquire)
    }

    /// The canonical form of block `b` of partition `p`, for a
    /// reader at the table's position; none where the slot is empty.
    pub(super) fn canonical(&self, p: usize, b: usize) -> Option<&Cached> {
        debug_assert!(self.reaches(), "a form followed past the snapshot's end");
        let st = self.state();
        let e = st.forms.get(p)?.get(b)?.load(AtomicOrdering::Acquire);
        if e.is_null() {
            return None;
        }
        // SAFETY: a canonical form is freed only with its state or, once
        // replaced, past every pin older than the replacement that has no
        // end or one that holds the forms (`IN_PLACE`), and this handle's is
        // such (`reaches`, asserted by the load) or it is the writer's own,
        // which frees nothing while it reads.
        let e = unsafe { &*e };
        // A form published past the position this read is at holds
        // writes the read must not see: the block is the reader's own to
        // build, as for a mark. A reader that found the table at its
        // position found every form published up to it, so a form at or
        // before it is the block as of that position.
        if self.forms_bound().is_some_and(|n| e.at > n) {
            return Some(&NEWER_FORM);
        }
        Some(&e.form)
    }

    /// The forms a scan took, counted once at its end: counted at each
    /// take it was an atomic add per block on a scan of two or three.
    pub(super) fn count_takes(&self, n: u64) {
        if n == 0 {
            return;
        }
        match self.slot {
            Some(_) => {
                self.own().takes.fetch_add(n, AtomicOrdering::Relaxed);
            }
            None => {
                self.shared.form_takes.fetch_add(n, AtomicOrdering::Relaxed);
            }
        }
    }

    /// A snapshot of the live memtable up to `to`, over this
    /// state, got the cheapest way that is correct: carried forward from
    /// `have` when it is a run of the same state that stops short of
    /// `to`, and sorted from nothing when it is not. Whatever comes back
    /// is offered to the state.
    ///
    /// A block the arena cannot be given is the error, with nothing
    /// published.
    pub(super) fn snapshot_to(
        &self,
        to: usize,
        have: Option<std::sync::Arc<Snapshot>>,
    ) -> std::io::Result<std::sync::Arc<Snapshot>> {
        // With no run of this state to carry, the frozen table's own
        // snapshot is one -- of the frozen table and none of the live --
        // and carrying it forward merges the live keys alone, where a
        // build sorts the frozen table again with them.
        let carry = have
            .filter(|s| s.live_len <= to && s.side.is_empty() && s.fresh.is_empty())
            .map(Ok)
            .or_else(|| self.frozen_base().transpose())
            .transpose()?;
        let snap = match carry {
            Some(s) if s.live_len == to => return Ok(s),
            Some(s) => {
                self.shared
                    .snap_extends
                    .fetch_add(1, AtomicOrdering::Relaxed);
                std::sync::Arc::new(s.extend(self.mem(), to, false)?)
            }
            None => std::sync::Arc::new(self.build_snapshot(to)?),
        };
        self.publish_snapshot(&snap);
        Ok(snap)
    }

    /// The frozen table's own snapshot (`FrozenSnaps`): the one whoever
    /// sorted the table first set on it, and otherwise sorted here, alone,
    /// by the build a scan would make, and set for whoever comes next.
    pub(super) fn frozen_snapshot(
        &self,
        fr: &MemTable,
    ) -> std::io::Result<std::sync::Arc<Snapshot>> {
        if !self.opts.share_snapshot {
            // Each its own, sorted from nothing: what those arms price.
            return Ok(std::sync::Arc::new(self.build_over(None, Some(fr), 0)?));
        }
        if let Some(s) = fr.snaps.best() {
            return Ok(s);
        }
        let s = std::sync::Arc::new(self.build_over(None, Some(fr), 0)?);
        self.shared
            .frozen_sorts
            .fetch_add(1, AtomicOrdering::Relaxed);
        let cell = if s.runs {
            &fr.snaps.copied
        } else {
            &fr.snaps.sorted
        };
        Ok(if cell.set(s.clone()) {
            s
        } else {
            cell.get().expect("set by whoever won")
        })
    }

    /// A snapshot of no live entry over the frozen tables' own, the
    /// start an extension carries forward with the live keys, where
    /// snapshots are shared: unshared, each handle builds its own from
    /// nothing, which is that arm's meaning.
    pub(super) fn frozen_base(&self) -> std::io::Result<Option<std::sync::Arc<Snapshot>>> {
        if !self.opts.share_snapshot || self.frozen().is_empty() {
            return Ok(None);
        }
        let bases: Vec<std::sync::Arc<Snapshot>> = self
            .frozen()
            .iter()
            .map(|fr| self.frozen_snapshot(fr))
            .collect::<std::io::Result<_>>()?;
        let runs = bases.iter().all(|b| b.runs);
        Ok(Some(std::sync::Arc::new(Snapshot::over_bases(bases, runs))))
    }

    /// `s` over the frozen tables' copies with every chain, where a base
    /// is an order without them and the seal or a reader has set the
    /// table's copy since: the live runs and their bounds stand, and each
    /// frozen key is read from its run instead of through the table's
    /// chains.
    pub(super) fn upgrade_base(&self, s: std::sync::Arc<Snapshot>) -> std::sync::Arc<Snapshot> {
        if !self.opts.share_snapshot
            || s.bases.len() != self.frozen().len()
            || s.bases.iter().all(|b| b.runs)
        {
            return s;
        }
        let mut swapped = false;
        let bases = s
            .bases
            .iter()
            .zip(self.frozen())
            .map(|(b, fr)| match fr.snaps.copied.get().filter(|_| !b.runs) {
                Some(c) => {
                    swapped = true;
                    c
                }
                None => b.clone(),
            })
            .collect();
        if swapped {
            std::sync::Arc::new(s.with_bases(bases))
        } else {
            s
        }
    }

    /// This state's published snapshot, cloned. Called under
    /// a pin, which is what holds the pointee across the clone: a swap
    /// beside it retires the old reference rather than dropping it. None
    /// with keys filed into it, whatever it says it covers: they may be of
    /// no commit (`publish_snapshot`).
    pub(super) fn adopt_snapshot(&self) -> Option<std::sync::Arc<Snapshot>> {
        if !self.opts.share_snapshot {
            return None;
        }
        let _reach = self.reach();
        let p = self.snap_of(self.state());
        if p.is_null() {
            return None;
        }
        // SAFETY: published into the state this handle has pinned, and a
        // swap frees what it replaces only past every pin with no end,
        // which `_reach` makes this one.
        let s = unsafe {
            std::sync::Arc::increment_strong_count(p);
            std::sync::Arc::from_raw(p as *const Snapshot)
        };
        Some(s).filter(|s| s.filed == 0)
    }

    /// Offer a snapshot to the state for the handles that
    /// come after. Kept only when it ranks above the one there
    /// (`Snapshot::rank`): with the frozen runs where that one lacks
    /// them, or else covering more of the live memtable, or as much with
    /// its runs copied at a later log position, so the pointer only moves
    /// forward and two handles racing cannot leave the shorter one
    /// published.
    ///
    /// Never one with keys filed into it, which are its handle's alone: a
    /// handle under `Isolation::Dirty`, and the writer, file staged keys,
    /// and nothing in an ordered run says of its entry that it is staged but
    /// the count a reader is held to, which `live_len` answers for the
    /// built run and not for what is filed beside it.
    pub(super) fn publish_snapshot(&self, snap: &std::sync::Arc<Snapshot>) -> bool {
        if !self.opts.share_snapshot || snap.filed > 0 {
            return false;
        }
        let _reach = self.reach();
        let st = self.state();
        let mut cur = self.snap_of(st);
        loop {
            if !cur.is_null() {
                // SAFETY: as in `adopt_snapshot`.
                let c = unsafe { &*cur };
                if c.rank() >= snap.rank() {
                    return false;
                }
            }
            let new = std::sync::Arc::into_raw(snap.clone()) as *mut Snapshot;
            match st.snap.compare_exchange_weak(
                cur,
                new,
                AtomicOrdering::AcqRel,
                AtomicOrdering::Acquire,
            ) {
                Ok(_) => {
                    if !cur.is_null() {
                        // The epoch moved past the retirement before its
                        // push, as every retirement's (`retire_in`), so a
                        // handle that pins from here on is not one that
                        // could hold the replaced snapshot, the sweep can
                        // free it once the ones before leave, and a quiet
                        // sweep the push wakes counts a pin that holds it
                        // (`Readers::read_in_flight`). Left to the writer's
                        // own bumps, the keeper's versions between two seals
                        // were freed by none of them and held every run
                        // they had copied.
                        retire_bumped(
                            &self.shared.readers,
                            &self.shared.retired_snaps,
                            REACHED_OPEN,
                            RetiredSnap(cur),
                        );
                        self.shared.owe();
                        self.sweep_retired_snaps();
                    }
                    return true;
                }
                Err(now) => {
                    // SAFETY: ours, and no other handle was given it.
                    drop(unsafe { std::sync::Arc::from_raw(new as *const Snapshot) });
                    cur = now;
                }
            }
        }
    }

    /// The snapshots a publish replaced, freed past every pin that
    /// follows a word replaced in place, as the canonical forms are. Called
    /// by whichever handle retired one rather than by the writer alone:
    /// a store between seals never reaches the writer's sweep, and a
    /// retired snapshot holds the key bytes of everything unsealed. A
    /// sweep before every reader has left simply leaves them for the
    /// next.
    pub(super) fn sweep_retired_snaps(&self) {
        if self.shared.retired_snaps.len() == 0 {
            return;
        }
        // Replaced in the state; one is dropped, and so freed, once every
        // handle that could be between the load and the clone has left.
        self.shared.retired_snaps.sweep(&self.shared.readers);
    }

    /// The replaced states no pinned reader can still be walking.
    // Out of line: `leave` asks at every operation's end and one in
    // thousands sweeps, and inlined there the sweep's frame was thirteen
    // instructions of every read's end.
    #[inline(never)]
    pub(super) fn sweep_retired_states(&self) {
        if self.shared.readers.blocks(&self.shared.retired) {
            return;
        }
        self.shared.retired.sweep(&self.shared.readers);
    }

    /// The form files taken out of their cells that no pinned reader can
    /// still be walking, freed.
    // Out of line: `leave` asks at every operation's end and one in
    // thousands sweeps, and inlined there the sweep's frame was thirteen
    // instructions of every read's end.
    #[inline(never)]
    pub(super) fn sweep_retired_z(&self) {
        let z = &self.shared.retired_z;
        if z.len() == 0 || self.shared.readers.blocks(z) {
            return;
        }
        self.shared.retired_z.sweep(&self.shared.readers);
    }

    /// Free the replaced canonical forms no pinned reader can
    /// still be walking: those retired at an epoch every pinned slot is
    /// past. The epoch is bumped first, so a form retired under the
    /// current epoch can be freed once its readers leave.
    pub(super) fn sweep_retired_forms(&self) {
        self.sweep_retired_snaps();
        self.sweep_retired_z();
        if self.shared.retired_forms.len() == 0 {
            self.shared.trim_swept();
            return;
        }
        self.shared.readers.bump();
        // Replaced by the writer and unreachable since; one is dropped,
        // and so freed, once every reader that could hold it has left.
        self.shared.retired_forms.sweep(&self.shared.readers);
        self.shared.trim_swept();
    }

    /// The sweep at the end of an operation (`Options::forms_fit_sweep`):
    /// when the number waiting is not the number the last sweep left, and
    /// otherwise at the first end after `FIT_SWEEP_RETRY` have skipped it.
    /// A sweep that a reader's pin held leaves the same number waiting,
    /// and the same number at the next end says that nothing was retired
    /// since and nothing of whether the pin is still there: a sweep that
    /// waited for the number to move waited for a publish, which a thread
    /// that reads and writes no more never makes, and what was retired
    /// stood for as long as that. The number is a hint and not an
    /// identity -- some freed and as many retired since read the same --
    /// and the retry bounds what that costs. A call is a few relaxed
    /// loads, and a sweep one in the span of a retry.
    // Out of line: `leave` asks at every operation's end and one in
    // thousands sweeps, and inlined there the sweep's frame was thirteen
    // instructions of every read's end.
    #[inline(never)]
    pub(super) fn sweep_at_leave(&self) {
        let sh = &self.shared;
        let waiting = sh.fit_waiting();
        if waiting == 0 {
            // The count a later sweep compares with is of this list, not
            // of one that has emptied since.
            if sh.fit_swept.load(AtomicOrdering::Relaxed) != 0 {
                sh.fit_swept.store(0, AtomicOrdering::Relaxed);
            }
            return;
        }
        let skips = sh.fit_skips.load(AtomicOrdering::Relaxed);
        if waiting == sh.fit_swept.load(AtomicOrdering::Relaxed) && skips < FIT_SWEEP_RETRY {
            sh.fit_skips.store(skips + 1, AtomicOrdering::Relaxed);
            return;
        }
        self.sweep_retired_forms();
        sh.fit_swept
            .store(sh.fit_waiting(), AtomicOrdering::Relaxed);
        sh.fit_skips.store(0, AtomicOrdering::Relaxed);
    }

    /// The snapshots and the forms a publish replaced that wait for a
    /// reader to leave, for a test: read without entering, so that the
    /// read is not an operation whose end sweeps.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn retired_waiting(&self) -> (usize, usize) {
        (
            self.shared.retired_snaps.len(),
            self.shared.retired_forms.len(),
        )
    }

    /// A read or a scan over a store with pieces and no partition, for the
    /// segment work to partition it by (`Options::adaptive_shape`): on the
    /// handle's own line, as its other statistics are, and nothing at all
    /// without the option.
    pub(super) fn count_unshaped(&self) {
        if self.shared.read_asks.load(AtomicOrdering::Relaxed) == 0 {
            return;
        }
        self.merge_asked();
    }

    /// A read over the table of a flush answered ahead of its segments' syncs:
    /// the handle's `COPY_ASKS`th has the segment work give the readers the
    /// segments from a copy in memory (`Maint::open_front`), where the rest
    /// would go on over the table for as long as the device takes. A load
    /// nobody reads after asks for none and pays for none.
    #[cold]
    #[inline(never)]
    pub(super) fn ask_copy(&self) {
        let n = self.copy_reads.get() + 1;
        self.copy_reads.set(n % COPY_ASKS);
        if n < COPY_ASKS {
            return;
        }
        let ask = &self.shared.read_asks;
        let was = ask.load(AtomicOrdering::Relaxed);
        if was & COPY_BITS != COPY_OPEN {
            return;
        }
        let asked = ask.compare_exchange(
            was,
            was & !COPY_BITS | COPY_ASKED,
            AtomicOrdering::AcqRel,
            AtomicOrdering::Relaxed,
        );
        if let (Ok(_), Some(t)) = (asked, self.shared.maint_thread.get()) {
            t.unpark();
        }
    }

    /// What `count_unshaped` asks of a scan the block cache did not serve,
    /// out of line: the shared form's way out with no commit
    /// (`leave_idle`), asked of the scans it serves by a merge, and the
    /// partitioning a store with pieces and no partition asks for.
    #[inline(never)]
    pub(super) fn merge_asked(&self) {
        let asks = self.shared.read_asks.load(AtomicOrdering::Relaxed);
        // The seal of a flush that is answered ahead of its syncs makes the
        // store's first partition, so every read it is asked for by is here.
        if asks & COPY_BITS == COPY_OPEN {
            self.ask_copy();
        }
        if asks & MERGE_ASKS_SHARE != 0 && self.opts.scan_block_cache && self.sharing() {
            self.leave_idle();
        }
        if asks & MERGE_ASKS_SHAPE == 0 {
            return;
        }
        match (self.counted, self.slot) {
            (true, Some(slot)) => {
                self.shared.write_counts[slot]
                    .unshaped
                    .fetch_add(1, AtomicOrdering::Relaxed);
            }
            _ => SealCounts::add(&self.shared.seal_counts.unshaped, 1),
        }
        // The first such read since the thread last looked wakes it; the
        // rest find the flag set and cost nothing. A wake is a futex call,
        // so one per read would have been the read's whole cost again.
        if !self.shared.unshaped_wake.load(AtomicOrdering::Relaxed) {
            self.shared
                .unshaped_wake
                .store(true, AtomicOrdering::Release);
            if let Some(t) = self.shared.maint_thread.get() {
                t.unpark();
            }
        }
    }

    /// Whether this scan takes the merge path with no forms kept
    /// (`Options::scan_forms_off_unreused`), the window's share taken at
    /// its start: forms given up where recent scans' start blocks recur
    /// under an eighth of the time out of core, and taken back where they
    /// recur over a quarter or the store is back in core.
    #[inline]
    pub(super) fn forms_off_scan(&self, from: &[u8]) -> bool {
        // The writer's own scans alone, and only while no handle the
        // caller holds is live: the forms are published for those that scan,
        // whose reads of one block across threads are a reuse no handle's
        // own starts show (the threaded scans beside the mixes read 0.85x
        // with every handle keeping none). The test is in the scan and
        // the rest out of line: called whole, the scan paid the call.
        // A caller's handle claimed past the block cache's budget keeps
        // none for its life (`Reader::tables_refused`), and no handle
        // goes off by the reuse below.
        if self.slot.is_some() {
            return self.forms_off_now.get();
        }
        if !self.opts.scan_forms_off_unreused {
            return false;
        }
        // Out of the compact form's gate with the forms kept, the answer is
        // no and nothing is left to do: the store in core, every scan.
        if !self.shared.zgate.is_z() && !self.forms_off_now.get() {
            return false;
        }
        self.forms_off_scan_writer(from)
    }

    /// The regime flipped at the end of every window whatever the share
    /// (`Options::scan_forms_off_flip`, a test's seam), so that a test
    /// reaches every switch: whether this scan goes forms-off. In the
    /// tests' build alone.
    #[cfg(feature = "testing")]
    pub(super) fn forms_off_flipped(&self) -> bool {
        let off = self.fs().forms_off.get();
        let (n, _) = self.fs().reuse.get();
        if n + 1 < self.opts.scan_forms_off_window().max(1) {
            self.fs().reuse.set((n + 1, 0));
        } else {
            self.fs().reuse.set((0, 0));
            if off {
                self.forms_off_leave();
            } else {
                self.forms_off_enter();
            }
        }
        self.fs().forms_off.get()
    }

    #[inline(never)]
    pub(super) fn forms_off_scan_writer(&self, from: &[u8]) -> bool {
        let off = self.forms_off_now.get();
        // Inside a scan's callback the regime stands: the scan it is inside
        // walks by the snapshot and the tables a turn of it drops, and
        // holds the first as borrowed, by which this one knows it
        // (`scan_body`). It is not counted in the window either, whose
        // starts are of scans that could turn it.
        if self.fs().scan_keys.try_borrow_mut().is_err() {
            return off;
        }
        // The flip a test asks for reaches the writer off beside a live
        // handle too, which a claim makes until the writer's next commit.
        if !self.shared.zgate.is_z()
            || (self.shared.table_handles.load(AtomicOrdering::Relaxed) > 0
                && !self.opts.scan_forms_off_flip())
        {
            if off {
                self.forms_off_leave();
            }
            return false;
        }
        #[cfg(feature = "testing")]
        if self.opts.scan_forms_off_flip() {
            return self.forms_off_flipped();
        }
        let np = self.segs().partition_point(|s| s.level > 0);
        let pi = self.first_reaching(np, from).min(np - 1);
        let seg = &self.segs()[pi];
        let Some(b) = seg.ord.floor_stride(from) else {
            return off;
        };
        let bits = self.opts.scan_forms_off_ghost_bits().clamp(1, 20);
        let id = (seg.blob.id() << 32) ^ b as u64;
        let slot = (id.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> (64 - bits)) as usize;
        let hit = {
            let mut ghost = self.fs().reuse_ghost.borrow_mut();
            if ghost.len() != 1 << bits {
                *ghost = vec![u64::MAX; 1 << bits];
            }
            std::mem::replace(&mut ghost[slot], id) == id
        };
        // A start in a block whose form is built already is a walk that
        // costs no build (`Options::scan_forms_off_counts_built`).
        let hit = hit || (self.opts.scan_forms_off_counts_built && self.block_built(pi, b));
        let (n, hits) = self.fs().reuse.get();
        let (n, hits) = (n + 1, hits + u32::from(hit));
        if n < self.opts.scan_forms_off_window().max(1) {
            self.fs().reuse.set((n, hits));
            return off;
        }
        self.fs().reuse.set((0, 0));
        if !off && hits * 8 < n {
            self.forms_off_enter();
        } else if off && hits * 4 > n {
            self.forms_off_leave();
        }
        self.fs().forms_off.get()
    }

    /// Whether the writer's table for partition `pi` holds a form for block
    /// `b` -- a copy, a sparse form or a wide one, not a clean mark, which
    /// stands for a block with nothing to fold and so for no build at all.
    pub(super) fn block_built(&self, pi: usize, b: usize) -> bool {
        let tables = self.fs().tables.borrow();
        let Some(cell) = tables.get(pi) else {
            return false;
        };
        let held = cell.borrow();
        held.as_ref().is_some_and(|t| {
            t.blob == self.segs()[pi].blob.id()
                && t.slots
                    .get(b)
                    .is_some_and(|a| a.as_ref().is_some_and(|a| !matches!(**a, Cached::Clean)))
        })
    }

    /// The forms given up for the merge path, as a change of generation
    /// drops them: the builder stopped, the tables, the backlog and the
    /// scan snapshot dropped, and the upkeep's look forgotten so that no
    /// publish keeps tables for it.
    pub(super) fn forms_off_enter(&self) {
        self.stop_ahead();
        self.forms_drop_all(true);
        self.fs().forms_off.set(true);
        self.forms_off_now.set(true);
        self.shared
            .writer_forms_off
            .store(true, AtomicOrdering::Release);
        self.shared
            .forms_off_entries
            .fetch_add(1, AtomicOrdering::Relaxed);
        self.forms_off_trace("off");
    }

    pub(super) fn forms_off_trace(&self, what: &str) {
        if switch!("SUPDB_ZPAGES_TRACE") {
            eprintln!(
                "zformsoff {what} scans {} writes {}",
                self.shared.scans_life.load(AtomicOrdering::Relaxed),
                self.mem().log_len()
            );
        }
    }

    /// The forms taken back: the merge path's snapshot, which has filed
    /// the keys created since it into side runs the block path does not
    /// read, dropped with everything else, so the block path builds its
    /// own from the memtables as they stand.
    ///
    /// At a commit as at a scan, so with the upkeep home first, which the
    /// commit before may have lent: its pass may be resting for the cache,
    /// whose evictor waits for what this handle holds of it (`fs_back`).
    pub(super) fn forms_off_leave(&self) {
        self.fs_back();
        self.forms_drop_all(false);
        self.fs().forms_off.set(false);
        self.forms_off_now.set(false);
        self.shared
            .writer_forms_off
            .store(false, AtomicOrdering::Release);
        self.shared
            .forms_off_exits
            .fetch_add(1, AtomicOrdering::Relaxed);
        self.forms_off_trace("on");
    }

    /// Everything a change of generation drops, and for the writer, every
    /// form it published in the state marked as every reader's own to
    /// build: a block the writer holds no form for has none published as
    /// the block, since the writer's next write into it would leave the
    /// published one standing short of the write.
    /// Given up (`up`), their memory goes back to the system.
    pub(super) fn forms_drop_all(&self, up: bool) {
        *self.fs().scan_keys.borrow_mut() = None;
        self.fs().snap_added.borrow_mut().clear();
        self.fs().snap_stale.borrow_mut().clear();
        if up {
            self.give_up_blocks(8);
        } else {
            self.drop_blocks_for(8);
        }
        if self.slot.is_none() {
            self.shared
                .upkeep_lives
                .store(u64::MAX, AtomicOrdering::Relaxed);
            self.retract_published();
        }
    }

    /// Every form the state publishes as a block, replaced by the mark
    /// that says to build it: for the writer, whose forms they were, once
    /// it holds none of them.
    pub(super) fn retract_published(&self) {
        let st = self.state();
        for (p, forms) in st.forms.iter().enumerate() {
            for (b, slot) in forms.iter().enumerate() {
                if !slot.load(AtomicOrdering::Acquire).is_null() {
                    self.publish_marker(p, b);
                }
            }
        }
        self.shared
            .own()
            .forms_over
            .store(0, AtomicOrdering::Relaxed);
    }

    /// The blocks a scan of `seen` entries walked, counted toward what the
    /// forms save (`Unscanned`): kept by the handle and added to the
    /// store's count `WALKED_SAID` at a time, the writer's at its commit.
    /// `seen` may carry `WALK_CUT`, which the walk's going on is left to
    /// drop.
    #[inline(always)]
    pub(super) fn note_walked(&self, seen: usize) {
        let n = self.walked.get() + ((seen & !WALK_CUT) / CACHE_BLOCK) as u64 + 1;
        self.walked.set(n);
        if n >= WALKED_SAID {
            self.say_walked();
        }
    }

    #[cold]
    #[inline(never)]
    pub(super) fn say_walked(&self) {
        self.shared
            .blocks_walked
            .fetch_add(self.walked.take(), AtomicOrdering::Relaxed);
    }

    /// This handle's first scan: one the forms are published for from here.
    pub(super) fn note_scanner(&self) {
        if self.counted && !self.scanned.replace(true) {
            self.shared
                .scan_handles
                .fetch_add(1, AtomicOrdering::Relaxed);
        }
    }

    /// A scan said to the regimes that follow scans, as the block path
    /// says it (`scan_blocks`): once a commit for a handle, at every scan
    /// for the writer.
    pub(super) fn signal_scan(&self) {
        if !self.opts.commit_forms() {
            return;
        }
        let st = self.state();
        let now = (st.gen, self.mem().committed_log());
        if self.slot.is_none() || self.signalled.replace(now) != now {
            st.scans.fetch_add(1, AtomicOrdering::Relaxed);
            self.shared.scans_life.fetch_add(1, AtomicOrdering::Relaxed);
            self.note_scanner();
            if self.counted {
                st.reader_scans.fetch_add(1, AtomicOrdering::Relaxed);
            }
        }
    }

    /// A scan the block path did not serve, counted for the seals
    /// (`Shared::scans_merged`): the writer's at every scan, a handle's
    /// once per commit, by the mark the block path keeps for its own
    /// count, since a scan takes one path or the other within a state.
    pub(super) fn note_merged_scan(&self) {
        if self.slot.is_some() {
            let now = (self.state().gen, self.mem().committed_log());
            if self.signalled.replace(now) == now {
                return;
            }
            self.note_scanner();
        }
        self.shared
            .scans_merged
            .fetch_add(1, AtomicOrdering::Relaxed);
    }

    /// `count_built`, with the kind of the form built kept for the counts
    /// (`Db::build_kinds`): copy, sparse, wide, clean.
    pub(super) fn count_built_kind(&self, built: &Cached) {
        self.count_built();
        let i = match built {
            Cached::Block(_) => 0,
            Cached::Sparse(_) => 1,
            Cached::Wide(_) => 2,
            Cached::Clean => 3,
        };
        self.fs().built_kinds.add(i, 1);
    }

    /// One block materialised, charged to whoever built it.
    pub(super) fn count_built(&self) {
        match (self.counted, self.slot) {
            (true, Some(_)) => {
                self.own().built.fetch_add(1, AtomicOrdering::Relaxed);
            }
            _ => {
                self.shared.blk_engine.fetch_add(1, AtomicOrdering::Relaxed);
                if self.understudy {
                    self.shared.blk_upkeep.fetch_add(1, AtomicOrdering::Relaxed);
                }
            }
        }
    }

    /// The mark, in a block's canonical slot, that the block
    /// is every reader's own to build: what the writer publishes for a
    /// block it holds wide or holds no form for, since a reader takes a
    /// published form as the block and, with the table complete, an
    /// empty slot as clean. Before this a block gone wide kept whatever
    /// form was published before it went wide -- the writer drops its
    /// own and builds it wide, a form it never publishes -- and a handle
    /// taking the forms read the last block of a store short of every
    /// key inserted past the end since: three hundred of five hundred in
    /// the test that found it. A wide form is what a reader already
    /// treats as "build your own", so the mark is an empty one.
    pub(super) fn publish_marker(&self, p: usize, b: usize) {
        let st = self.state();
        let Some(slot) = st.forms.get(p).and_then(|f| f.get(b)) else {
            return;
        };
        debug_assert!(self.reaches(), "a form followed past the snapshot's end");
        let cur = slot.load(AtomicOrdering::Acquire);
        // SAFETY: as in `canonical`.
        if !cur.is_null() && matches!(*unsafe { &*cur }.form, Cached::Wide(_)) {
            return;
        }
        let marker = std::sync::Arc::new(Cached::Wide(WideBlock {
            sorted: Vec::new(),
            seen: 0,
            covered: false,
            walks: 0,
            rent_keys: 0,
            heavy: false,
            short: false,
            counted_by: CountedBy::new(),
        }));
        // A mark is every reader's to build at any position, so its own
        // position is no reader's business.
        self.publish_form(p, b, &marker, 0);
    }

    /// Whether the forms are published now: always when `force`d, else
    /// only for a handle that has scanned and that the caller holds: the
    /// forms are there for scans, and one nobody scans is published for
    /// nobody, as it is kept for nobody (`Db::unscanned_look`). A publish
    /// is an `Arc` clone of the writer's own form, so every patch after it
    /// copies the block first: for handles that only get, a rewrite would
    /// copy a block a write. With no handle that scans the writer settles
    /// and leaves the forms dirty, and a claim files the backlog and
    /// publishes every dirty form, for the scan the handle may be for.
    pub(super) fn publishing(&self, force: bool) -> bool {
        force || self.shared.scan_handles.load(AtomicOrdering::Relaxed) > 0
    }

    /// Every block this handle built or patched since the
    /// last publish, published: its form, or the mark for a block it
    /// holds wide or no longer holds. Returns whether the table is
    /// current to this handle's tables afterwards, which it is not when
    /// nobody is publishing for and the blocks are left dirty.
    pub(super) fn publish_dirty(&self, force: bool, at: usize) -> bool {
        if !self.publishing(force) {
            return false;
        }
        if !self.opts.commit_forms_build || !self.fs().dirty_any.get() {
            return true;
        }
        let past = self.held_forms_past();
        let mut owed = Vec::new();
        let tables = self.fs().tables.borrow();
        for (p, b) in self.fs().dirty_blocks.borrow_mut().drain(..) {
            #[cfg(test)]
            DIRTY_ASKED.with(|n| n.set(n.get() + 1));
            let (p, b) = (p as usize, b as usize);
            // A table dropped since, or made again, has no such mark.
            let mut held = match tables.get(p) {
                Some(cell) => cell.borrow_mut(),
                None => continue,
            };
            let Some(t) = held.as_mut() else { continue };
            if !t.dirty.get(b).is_some_and(|d| *d) {
                continue;
            }
            let form = t.slots[b]
                .as_ref()
                .filter(|f| !matches!(***f, Cached::Wide(_)));
            // A form past the bound is still owed, for the first publish
            // within it, and stays on the list. A block with none is owed
            // no more than its marker.
            t.dirty[b] = past && form.is_some();
            if t.dirty[b] {
                owed.push((p as u32, b as u32));
            }
            match form {
                Some(form) if !past => self.publish_form(p, b, form, at),
                _ => self.publish_marker(p, b),
            }
        }
        #[cfg(debug_assertions)]
        for cell in tables.iter() {
            if let Some(t) = cell.borrow().as_ref() {
                debug_assert!(past || !t.dirty.contains(&true), "a dirty block in no list");
            }
        }
        self.fs().dirty_any.set(!owed.is_empty());
        *self.fs().dirty_blocks.borrow_mut() = owed;
        self.shared
            .own()
            .forms_over
            .store(0, AtomicOrdering::Relaxed);
        true
    }

    /// Whether a claim brings the snapshot current for the handle it makes.
    /// Only while scans are near, since a handle that never scans adopts
    /// none, and only once the keys created past the longest run there is
    /// are an eighth of that run and of the partitions' blocks: a refresh
    /// copies the run whole and looks at the tables' every block, so it
    /// comes to a few steps for each key created, however often a handle
    /// is claimed. Short of that a handle that scans carries the published
    /// run forward itself.
    ///
    /// And once a state where the writer has none of it and calls its tables
    /// complete, as a landing leaves it that carries no snapshot
    /// (`Options::snapshot_carry`): the claim publishes the forms, and what
    /// an empty slot under complete tables says is counted over a snapshot
    /// (`check_empty_slots`).
    pub(super) fn claim_extends(&self, st: &State) -> bool {
        let own = match self.fs().scan_keys.borrow().as_ref() {
            Some((g, s)) if *g == st.gen => Some(s.live_len),
            _ => None,
        };
        if own.is_none() && self.opts.commit_forms() && self.fs().tables_complete.get() {
            return true;
        }
        if !self.shared.scans_near() {
            return false;
        }
        let published = self.adopt_snapshot().map_or(0, |s| s.live_len);
        let held = own.unwrap_or(0).max(published);
        let added = self.mem_len().saturating_sub(held);
        added > 0 && added.saturating_mul(8) >= held + st.part_totals.blocks
    }

    /// Whether the forms kept for pins alone come to more than a quarter of
    /// the cache's budget, as given or as the store opened with and not as
    /// it has grown since into room that comes and goes
    /// (`grow_auto_budget`), or, where there is none, of what the writer's
    /// cache holds and no less than `HELD_FORMS_LEAST`: the replaced ones
    /// that wait, those a replaced state was left with among them
    /// (`leave_form`), and, where a caller's pin stands that will hold
    /// them, the published ones the writer has replaced in its own table
    /// since its last publish (`StoreBytes::forms_over`), which that publish
    /// retires. Past it nothing is made beside a form a pin may hold: a
    /// pass drops the block it would copy to write into (`copy_refused`),
    /// or whose clean form the write would grow; a publish marks a block
    /// and leaves its form owed; no sparse form becomes a copy; and a block
    /// with no form is walked from its sources (`short_of_room`). So a pin
    /// that stands, a cursor's or a long scan's, costs that and the forms
    /// it found, however long it stands beside commits, and nobody waits
    /// for it.
    pub(super) fn held_forms_past(&self) -> bool {
        let auto = self.shared.auto_cache_bytes.load(AtomicOrdering::Relaxed);
        let given = self.opts.scan_cache_bytes.max(auto);
        let most = match given {
            0 => HELD_FORMS_LEAST.max(self.fs().cache_bytes.get() / 4),
            given => given / 4,
        };
        let retired = self
            .shared
            .retired_forms
            .bytes
            .load(AtomicOrdering::Relaxed);
        let over = self.shared.own().forms_over.load(AtomicOrdering::Relaxed);
        retired + over > most && self.pins_hold_past(most, over)
    }

    /// `held_forms_past` once the counts are past `most`: whether they are
    /// without what no pin holds, which is the trim thread's to free. Out of
    /// line, being asked at every write filed.
    #[cold]
    #[inline(never)]
    fn pins_hold_past(&self, most: usize, over: usize) -> bool {
        let kept = self.shared.retired_forms.waiting();
        kept + over > most && (kept > most || self.shared.readers.a_caller_stands())
    }

    /// `form`, the writer's own for block `b` of partition `p`, about to be
    /// replaced by a copy while the state, or a reader, holds it: refused
    /// past the bound (`held_forms_past`), and counted toward it otherwise,
    /// until the publish that retires it, or as retired here where the
    /// state publishes another or none. A caller's handle's copies are its
    /// own share's.
    #[cold]
    #[inline(never)]
    pub(super) fn copy_refused(&self, p: usize, b: usize, form: &std::sync::Arc<Cached>) -> bool {
        if self.slot.is_some() || !self.opts.commit_forms() {
            return false;
        }
        if self.held_forms_past() {
            return true;
        }
        if !self.leave_form(p, b, form) {
            self.shared
                .own()
                .forms_over
                .fetch_add(self.fbytes(form), AtomicOrdering::Relaxed);
        }
        false
    }

    /// `form`, which the writer lets go of and others hold, retired where
    /// the state does not publish it for block `b` of partition `p`: a
    /// freeze's state publishes no form, and one that lands a merge none of
    /// the partitions it rewrote, so what is left is a replaced state's
    /// alone and no publish retires it. False where the state publishes it.
    #[cold]
    #[inline(never)]
    pub(super) fn leave_form(&self, p: usize, b: usize, form: &std::sync::Arc<Cached>) -> bool {
        let at = self.state().forms.get(p).and_then(|f| f.get(b));
        let at = at.map_or(std::ptr::null_mut(), |s| s.load(AtomicOrdering::Acquire));
        // SAFETY: as in `canonical`.
        if !at.is_null() && std::sync::Arc::ptr_eq(&unsafe { &*at }.form, form) {
            return false;
        }
        let left = Box::into_raw(Box::new(CanonicalForm {
            form: form.clone(),
            bytes: self.fbytes(form),
            at: 0,
        }));
        self.retire_form(left);
        true
    }

    /// `old`, a form no state publishes any more, retired. A reader pinned
    /// before the bump may have loaded it before it was replaced; one pinned
    /// after cannot. Bumped before the push, as every retirement is
    /// (`retire_in`): a quiet sweep counts a pin as holding what waits by
    /// its being below the epoch the sweep began at
    /// (`Readers::read_in_flight`), which a push at the epoch past the
    /// current one, before its bump, is not.
    pub(super) fn retire_form(&self, old: *mut CanonicalForm) {
        if let Some(slot) = self.pin_slot {
            let forms = &self.shared.retired_forms;
            forms.retired_in(slot, &self.shared.readers);
        }
        retire_bumped(
            &self.shared.readers,
            &self.shared.retired_forms,
            IN_PLACE,
            RetiredForm(old),
        );
        #[cfg(test)]
        AT_RETIRED.with_borrow(|f| f.iter().for_each(|f| f(&self.shared)));
        self.shared.owe();
    }

    /// The forms published for a handle just claimed, when
    /// they were left dirty for want of one: the backlog filed so they
    /// are current to the whole log, and every dirty block published at
    /// the log's length. Only when nothing is staged -- the writer's own
    /// scans settle staged writes into its tables, and a handle must not
    /// find those -- and otherwise at the commit after the handle's scan. So
    /// too where the claim is made inside the callback of a scan of the
    /// writer's: the scan walks by the snapshot and the tables this would
    /// move, and holds the first as borrowed, by which this one knows it;
    /// and it was counted before it walked, which makes the next commit's
    /// maintenance due (`settle_due`).
    pub(super) fn publish_for_handle(&self) {
        if self.slot.is_some() || !self.cache_on() {
            return;
        }
        self.fs_back();
        let st = self.state();
        let mem = self.mem();
        if mem.log_len() != mem.committed_log() {
            return;
        }
        // The log read and the batch settled first, which is the order a
        // snapshot may move in; then the snapshot brought current and
        // published, so the handle adopts it, where the claim is to
        // (`claim_extends`).
        if self.fs().scan_keys.try_borrow_mut().is_err() {
            return;
        }
        let moved = self.sync_log();
        let failed = moved && self.settle_pending().is_err();
        if self.abandon_forms() || failed {
            return;
        }
        // A snapshot the arena cannot be given a block for is none
        // published (`refresh_snapshot_to`): the handle's next read that
        // takes the cache answers the refusal.
        if self.segs().first().is_some_and(|s| s.level > 0) && self.claim_extends(st) {
            self.refresh_snapshot_to(st.gen, true, moved, true);
        }
        if !self.opts.commit_forms()
            || !self.fs().dirty_any.get()
            || self.fs().log_gen.get() != st.gen
        {
            return;
        }
        let at = mem.committed_log();
        if self.publish_dirty(true, at) && !self.forms_position_held() {
            #[cfg(debug_assertions)]
            self.check_published(st, at);
            st.forms_complete
                .store(self.fs().tables_complete.get(), AtomicOrdering::Release);
            st.forms_at.store(at, AtomicOrdering::Release);
        }
    }

    /// A publish of the forms' position, held in a checked build to what
    /// it vouches for. Every form the state holds as a block is the form
    /// the writer holds for that block, since a reader at the position
    /// takes it as the block: a form the writer dropped and left standing
    /// is current to nothing it filed after the drop. And an empty slot
    /// under tables called complete means a count of zero taken over every
    /// base this state has, since a reader takes it as the partition's
    /// records and no more (`check_empty_slots`).
    #[cfg(debug_assertions)]
    pub(super) fn check_published(&self, st: &State, at: usize) {
        // The check's own asks, which a release build does not make, are no
        // part of what a test counts of a commit or a scan.
        #[cfg(test)]
        let asked = crate::blob::KEYS_ASKED.with(|n| n.get());
        #[cfg(all(test, target_os = "linux", feature = "cipher", feature = "testing"))]
        if CHECK_PRESSED.take() {
            self.shared.pager.as_ref().expect("a cipher").press();
            if let Some((_, snap)) = self.fs().scan_keys.borrow().as_ref() {
                snap.bounds.forget();
            }
        }
        let tables = self.fs().tables.borrow();
        for (p, slots) in st.forms.iter().enumerate() {
            for (b, s) in slots.iter().enumerate() {
                let cur = s.load(AtomicOrdering::Acquire);
                if cur.is_null() {
                    continue;
                }
                // SAFETY: the caller's state is held and pinned.
                let cf = unsafe { &*cur };
                if matches!(*cf.form, Cached::Wide(_)) {
                    continue;
                }
                let held = tables.get(p).map(|c| c.borrow());
                let own = held
                    .as_ref()
                    .and_then(|h| h.as_ref())
                    .and_then(|t| t.slots.get(b))
                    .and_then(|f| f.as_ref());
                assert!(
                    own.is_some_and(|o| std::sync::Arc::ptr_eq(o, &cf.form)),
                    "a publish at {at} vouches for the form of block ({p}, {b}) published at {}, \
                     which the writer does not hold",
                    cf.at
                );
            }
        }
        drop(tables);
        if self.fs().tables_complete.get() {
            self.check_empty_slots(st, at);
        }
        #[cfg(test)]
        crate::blob::KEYS_ASKED.with(|n| n.set(asked));
    }

    /// A copy's count of its dead bytes held to the sum over its entries'
    /// runs, at one patch in as many as it has entries: at each, a scanner
    /// of a tail that grows by patches spent its time in the sum.
    #[cfg(debug_assertions)]
    pub(super) fn check_dead(&self, blk: &CachedBlock) {
        let owed = self.fs().dead_owed.get() + 1;
        if owed < blk.ents.len() {
            return self.fs().dead_owed.set(owed);
        }
        self.fs().dead_owed.set(0);
        assert_eq!(
            blk.vals.len() - blk.dead,
            blk.ents.iter().map(|e| e[3] as usize).sum::<usize>(),
            "a copy's dead bytes disagree with its entries' runs"
        );
    }

    /// `check_published`, of a state that took its forms from the one it
    /// replaced (`State::carry_published`), once this handle's tables are
    /// carried to it as well.
    #[cfg(debug_assertions)]
    pub(super) fn check_carried(&self, st: &State) {
        if st.forms_complete.load(AtomicOrdering::Acquire) {
            self.check_published(st, st.forms_at.load(AtomicOrdering::Acquire));
        }
    }

    /// The snapshot of `st`'s unsealed keys made for a check alone, counted
    /// nowhere and kept by nobody: what tables carried without theirs are
    /// held to.
    #[cfg(debug_assertions)]
    fn unsealed_of(&self, st: &State) -> std::io::Result<Snapshot> {
        let live = self.build_over(Some((&st.mem, st.mem.len())), None, 0)?;
        let base = |f| self.build_over(None, Some(f), 0).map(std::sync::Arc::new);
        let bases = st
            .frozen
            .iter()
            .map(|f| base(f))
            .collect::<std::io::Result<Vec<_>>>()?;
        Ok(live.with_bases(bases))
    }

    /// `check_published`'s second half: the overlay of every block `st`
    /// publishes nothing for, counted from the snapshot and the pieces as
    /// they stand and not from what the tables keep of them, with no write
    /// read from the log and not yet filed. A partition whose bounds cannot
    /// be read is counted (`FormsState::unchecked`).
    #[cfg(debug_assertions)]
    pub(super) fn check_empty_slots(&self, st: &State, at: usize) {
        let cache = self.fs().scan_keys.borrow();
        let own;
        let snap: &Snapshot = match cache.as_ref() {
            Some((_, s)) => s,
            None => match self.unsealed_of(st) {
                Ok(s) => {
                    own = s;
                    &own
                }
                Err(_) => return self.fs().unchecked.set(self.fs().unchecked.get() + 1),
            },
        };
        assert_eq!(
            snap.bases.len(),
            st.frozen.len(),
            "a snapshot under complete tables has a base a frozen table"
        );
        assert!(
            self.fs().pending.borrow().is_empty() && self.fs().pending_frozen.borrow().is_empty(),
            "a publish at {at} calls complete tables with writes read and not filed"
        );
        let np = st.segs.partition_point(|s| s.level > 0);
        let ctx = self.build_ctx();
        let tables = self.fs().tables.borrow();
        for (p, slots) in st.forms.iter().enumerate() {
            let held = tables[p].borrow();
            let t = held
                .as_ref()
                .expect("complete tables are every partition's");
            // The bounds are the runs' own and the pieces' own, kept by
            // each, so the walk is made once a run and partition.
            let seg = &st.segs[p];
            let (Ok(sb), Ok((over, _))) = (
                TableBounds::of(self, seg, slots.len(), snap),
                ctx.table_bounds(seg, &st.segs[np..], st.pieces_met_at(p)),
            ) else {
                self.fs().unchecked.set(self.fs().unchecked.get() + 1);
                continue;
            };
            for (b, slot) in slots.iter().enumerate() {
                if !slot.load(AtomicOrdering::Acquire).is_null() {
                    continue;
                }
                let live = sb.live.over(b);
                let bases: usize = sb.bases.iter().flatten().map(|f| f.over(b)).sum();
                let pieces: u32 = over.iter().map(|(_, a)| a[b + 1] - a[b]).sum();
                assert_eq!(
                    (live, bases, t.added[b].len(), pieces),
                    (0, 0, 0, 0),
                    "a publish at {at} calls complete tables whose block ({p}, {b}) has keys \
                     above the partition -- live, frozen, filed, in pieces -- and nothing \
                     published"
                );
            }
        }
    }

    /// The writer installs `form` as block `b` of partition
    /// `p`'s canonical form, retiring the one it replaces.
    pub(super) fn publish_form(
        &self,
        p: usize,
        b: usize,
        form: &std::sync::Arc<Cached>,
        at: usize,
    ) {
        let st = self.state();
        let Some(slot) = st.forms.get(p).and_then(|f| f.get(b)) else {
            return;
        };
        let bytes = self.fbytes(form);
        let new = Box::into_raw(Box::new(CanonicalForm {
            form: form.clone(),
            bytes,
            at,
        }));
        let old = slot.swap(new, AtomicOrdering::AcqRel);
        st.forms_bytes.fetch_add(bytes, AtomicOrdering::Relaxed);
        if !old.is_null() {
            // SAFETY: as in `canonical`; the pointee is read only to
            // count its bytes out, and freed by a sweep past its retirement
            // below.
            let old_bytes = unsafe { &*old }.bytes;
            st.forms_bytes.fetch_sub(old_bytes, AtomicOrdering::Relaxed);
            self.retire_form(old);
        }
    }

    /// `leave_form` for every form of a table the writer drops whole, the
    /// one of partition `p` in the state or of none: where a caller's pin
    /// stands, since with none no pin keeps what a replaced state holds. Each
    /// is out of the writer's count before it is in the other
    /// (`Reader::uncount`).
    pub(super) fn leave_table(&self, p: usize, t: &BlockTable) {
        if !self.opts.commit_forms() || !self.shared.readers.a_caller_stands() {
            return;
        }
        for (b, form) in t.slots.iter().enumerate() {
            if let Some(form) = form {
                if std::sync::Arc::strong_count(form) > 1 && !matches!(**form, Cached::Clean) {
                    // Of a cache given up whole nothing is left to take off.
                    if self.fs().cache_bytes.get() > 0 {
                        self.uncount(form);
                    }
                    self.leave_form(p, b, form);
                }
            }
        }
    }

    /// `form`, which the writer lets go of, out of the bytes of its cache:
    /// before it is counted as kept by others, so that whoever sums the two
    /// meanwhile finds it in neither and never in both
    /// (`StoreBytes::unfilled`).
    pub(super) fn uncount(&self, form: &Cached) -> usize {
        let bytes = self.fbytes(form);
        self.set_cache_bytes(self.fs().cache_bytes.get() - bytes);
        bytes
    }

    /// Where a key's block stands: its partition, its block,
    /// whether the block is held as a copy too, the entries reads have
    /// taken from it since it was written, and the cheap form's shape.
    /// `None` where this handle holds no table for the partition, and for
    /// the partition a scan is walking, asked from inside its callback,
    /// which has the forms in hand.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn block_state(&self, key: &[u8]) -> Option<(usize, usize, bool, u32, &'static str)> {
        self.await_landing();
        let _e = self.entered_home();
        // The records of the partition are read below, which a store under
        // a cipher is told at a read's start.
        if attn_paged(self.attn.get()) {
            self.zcensus_begin(false);
        }
        let np = self.segs().partition_point(|s| s.level > 0);
        let at = self.segs()[..np]
            .partition_point(|s| s.hi.as_ref().is_some_and(|h| h.as_slice() <= key));
        let seg = self.segs()[..np].get(at)?;
        let (b, _) = self.cache_owner_of(seg, key, 0);
        let tables = self.fs().tables.try_borrow().ok()?;
        let held = tables.get(at)?.try_borrow().ok()?;
        let t = held.as_ref()?;
        if b >= t.slots.len() {
            return None;
        }
        let kind = match t.slots[b].as_deref() {
            None => "unbuilt",
            Some(Cached::Clean) => "clean",
            Some(Cached::Sparse(_)) => "sparse",
            Some(Cached::Block(_)) => "copy",
            Some(Cached::Wide(_)) => "wide",
        };
        Some((at, b, t.dense[b].is_some(), t.reads[b], kind))
    }

    /// For a test: the block `key` falls in dropped from this handle's
    /// table with nothing published in its place, the state a drop leaves
    /// when a publish from the segment work copied the form into the state
    /// that replaces the one the drop's marker went to. Whether the table
    /// held a form for the block.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn forget_form_unretracted(&self, key: &[u8]) -> bool {
        self.await_landing();
        let _e = self.entered();
        let np = self.segs().partition_point(|s| s.level > 0);
        let at = self.segs()[..np]
            .partition_point(|s| s.hi.as_ref().is_some_and(|h| h.as_slice() <= key));
        let Some(seg) = self.segs()[..np].get(at) else {
            return false;
        };
        let (b, _) = self.cache_owner_of(seg, key, 0);
        let tables = self.fs().tables.borrow();
        let Some(cell) = tables.get(at) else {
            return false;
        };
        let mut held = cell.borrow_mut();
        let Some(t) = held.as_mut() else {
            return false;
        };
        if b >= t.slots.len() || t.slots[b].is_none() {
            return false;
        }
        self.unlist_as(at, b, t, false);
        true
    }

    /// For a test: the kind of form published in the state for the block
    /// `key` falls in -- "clean", "sparse", "copy" or "wide", a marker
    /// being a wide form -- or `None` for none.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn published_kind(&self, key: &[u8]) -> Option<&'static str> {
        self.await_landing();
        let _e = self.entered();
        let np = self.segs().partition_point(|s| s.level > 0);
        let at = self.segs()[..np]
            .partition_point(|s| s.hi.as_ref().is_some_and(|h| h.as_slice() <= key));
        let seg = self.segs()[..np].get(at)?;
        let (b, _) = self.cache_owner_of(seg, key, 0);
        let _reach = self.reach();
        Some(match self.canonical(at, b)? {
            Cached::Clean => "clean",
            Cached::Sparse(_) => "sparse",
            Cached::Block(_) => "copy",
            Cached::Wide(_) => "wide",
        })
    }

    /// Block walks that stopped at the last key of a window cut short of
    /// its sources, keys a delete left no value of among the window's, and
    /// resumed the scan above it (`Overlay::cut`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn window_resumes(&self) -> u64 {
        self.fs().window_resumes.get()[0]
    }

    /// The canonical forms table's size: forms held, their
    /// bytes, how many walks took one, and whether the table is complete.
    #[doc(hidden)]
    pub fn canonical_forms(&self) -> (usize, usize, usize, bool) {
        let _e = self.entered();
        let st = self.state();
        let forms = st
            .forms
            .iter()
            .flat_map(|f| f.iter())
            .filter(|s| !s.load(AtomicOrdering::Relaxed).is_null())
            .count();
        (
            forms,
            st.forms_bytes.load(AtomicOrdering::Relaxed),
            (self.shared.form_takes.load(AtomicOrdering::Relaxed)
                + self.shared.readers.stat(|s| &s.takes)) as usize,
            st.forms_complete.load(AtomicOrdering::Relaxed),
        )
    }

    /// The bytes the state's published forms are recorded at, and the
    /// same walked, for a test that holds the record to the forms: the
    /// counter `canonical_forms` reports, the sum of the bytes each
    /// published form carries, and the sums of the contents and of the
    /// buffers of the forms themselves, in that order.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn published_form_bytes(&self) -> [usize; 4] {
        let _e = self.entered();
        let st = self.state();
        let (mut recorded, mut len, mut cap) = (0, 0, 0);
        let _reach = self.reach();
        for slot in st.forms.iter().flat_map(|f| f.iter()) {
            let p = slot.load(AtomicOrdering::Acquire);
            if p.is_null() {
                continue;
            }
            // SAFETY: as in `canonical`.
            let cf = unsafe { &*p };
            recorded += cf.bytes;
            len += cf.form.bytes();
            cap += cf.form.cap_bytes();
        }
        [
            st.forms_bytes.load(AtomicOrdering::Relaxed),
            recorded,
            len,
            cap,
        ]
    }

    /// A built form behind an `Arc`: the shared clean one for `Clean`,
    /// which holds nothing, and a fresh one for a form with contents.
    pub(super) fn share_form(&self, form: Cached) -> std::sync::Arc<Cached> {
        match form {
            Cached::Clean => self.fs().clean.clone(),
            form => std::sync::Arc::new(form),
        }
    }

    /// The keys the window of a resumed walk takes from each source: the
    /// `limit` left, or what `scan_blocks_resumed` said, which is taken, so
    /// that a scan made inside the callback starts at its own.
    #[cold]
    #[inline(never)]
    pub(super) fn window_least_or(&self, limit: usize) -> usize {
        self.fs().window_least.replace(0).max(limit)
    }

    /// A cut window's resume key, just above its last key, kept in the
    /// forms state's buffer for the walk its turn ends
    /// (`Reader::scan_blocks`); false where the window holds no key.
    #[cold]
    #[inline(never)]
    pub(super) fn note_cut(&self, ov: &Overlay) -> bool {
        let Some(o) = ov.over.last() else {
            return false;
        };
        let mut k = self.fs().resume_key.borrow_mut();
        k.clear();
        k.extend_from_slice(o.key);
        k.push(0);
        true
    }

    /// The deltas from which a fill converts a sparse form to a copy
    /// (`Options::forms_convert_from`): a line under `CACHE_DENSE` on the
    /// upkeep thread alone, whose conversions yield to the writer, since
    /// the writer's inline fill of a burst's first batch converted every
    /// light form the burst had made, two milliseconds of a ten-percent
    /// burst of five at thirty thousand keys, for walks the pass after it
    /// would have taken either way.
    /// Under `Options::forms_convert_reads` the line holds on either thread,
    /// since a light form converts there only once the walks have read it
    /// and a burst's writes have halved its count.
    #[inline]
    pub(super) fn convert_from(&self) -> usize {
        match self.opts.forms_convert_from {
            0 => CACHE_DENSE,
            n if n >= CACHE_DENSE || self.understudy || self.opts.forms_convert_reads > 0 => n,
            _ => CACHE_DENSE,
        }
    }

    /// The build context over this store's own state.
    pub(super) fn build_ctx(&self) -> BuildCtx<'_> {
        BuildCtx {
            rd: self,
            wm: self.wm(),
            mem: self.mem(),
            frozen: self.frozen(),
            tombs: self.has_tombstones(),
            dense_from: CACHE_DENSE,
            stale: self.fs().snap_stale.borrow(),
            offs: Some(&self.fs().emit_offs),
            copy_dense: false,
            wide_copy: false,
            fit: self.fits(),
        }
    }

    /// The scan snapshot, current: what the scan preamble held inline
    /// before a commit needed the same. `gen` is the state's, `moved`
    /// whether the log or the state has moved since this handle looked.
    pub(super) fn refresh_snapshot(&self, gen: u64, use_cache: bool, moved: bool) {
        self.refresh_snapshot_to(gen, use_cache, moved, false)
    }

    /// The error a snapshot's build was refused with, taken where a read
    /// found the cache it left empty (`refresh_snapshot_to`).
    #[cold]
    #[inline(never)]
    pub(super) fn snapshot_refused(&self) -> std::io::Error {
        self.fs().snap_refused.take().unwrap_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::OutOfMemory,
                "scan snapshot: a block refused",
            )
        })
    }

    /// Whether the state's published snapshot carries the frozen table's
    /// runs while this handle's own over the
    /// same state, `mine` with the generation it was made at, does not:
    /// then the handle's is stale whatever else says, since every scan
    /// through it reads each frozen key through the memtable's chains.
    /// Asked at every scan, so the common answers are cheap: no seal in
    /// flight, or a snapshot that has them already.
    pub(super) fn seal_snapshot_ahead(
        &self,
        gen: u64,
        mine: Option<&(u64, std::sync::Arc<Snapshot>)>,
    ) -> bool {
        let st = self.state();
        if st.frozen.is_empty() {
            return false;
        }
        let Some((g, mine)) = mine else {
            return false;
        };
        if *g != gen || mine.frozen_copied() {
            return false;
        }
        let _reach = self.reach();
        let p = self.snap_of(st);
        // SAFETY: as in `adopt_snapshot`: published into the state this
        // handle has pinned, and freed only past every pin with no end.
        !p.is_null() && unsafe { &*p }.frozen_copied()
    }

    /// `refresh_snapshot`, and with `current` a snapshot short of the live
    /// memtable is stale whatever the rule below says: what the writer
    /// does at a handle's claim, so the handle adopts a snapshot instead
    /// of building one. The writer's own rule keeps a snapshot until the
    /// keys since outnumber it, filing them by block meanwhile, and that
    /// is right for the writer, whose tables carry those keys; a handle
    /// has no such tables and could only build. At ten thousand keys the
    /// published snapshot was the empty one the drained scan pass built,
    /// and every handle claimed after the mixes built its own from
    /// nothing: 70 µs of a first scan of 120, in a pass of a hundred
    /// scans that take two each.
    ///
    /// A block the snapshot's arena cannot be given leaves the cache empty
    /// and the refusal kept, for the read that finds it empty to answer
    /// (`snapshot_refused`): a snapshot it had might not be current, and
    /// the read takes the cache in a test it makes already.
    pub(super) fn refresh_snapshot_to(
        &self,
        gen: u64,
        use_cache: bool,
        moved: bool,
        current: bool,
    ) {
        if let Err(e) = self.refresh_snapshot_try(gen, use_cache, moved, current) {
            self.refuse_snapshot(e);
        }
    }

    /// The cache emptied and `e` kept for the read that finds it so.
    #[cold]
    #[inline(never)]
    pub(super) fn refuse_snapshot(&self, e: std::io::Error) {
        *self.fs().scan_keys.borrow_mut() = None;
        self.fs().snap_refused.set(Some(e));
    }

    /// `refresh_snapshot_to`'s work, a refusal its error.
    #[inline(always)]
    pub(super) fn refresh_snapshot_try(
        &self,
        gen: u64,
        use_cache: bool,
        moved: bool,
        current: bool,
    ) -> std::io::Result<()> {
        // Nothing moved, but the seal has published the frozen table's
        // snapshot with its runs since this handle built or carried one
        // without them: switch, or every scan for the rest of the seal
        // reads each frozen key through the memtable's chains.
        let switch = !moved
            && !current
            && self.seal_snapshot_ahead(gen, self.fs().scan_keys.borrow().as_ref());
        if !moved && !current && !switch {
            return Ok(());
        }
        let mut cache = self.fs().scan_keys.borrow_mut();
        if current {
            let short = cache
                .as_ref()
                .is_none_or(|(g, s)| *g != gen || s.live_len < self.mem_len());
            if !short {
                return Ok(());
            }
        }
        // What a snapshot may lack before it is worth building again:
        // the keys created since it was built, against the keys it has.
        let behind = |held: usize, added: usize| {
            if use_cache {
                added > held.max(4096)
            } else {
                added > (held / 8).max(4096)
            }
        };
        // A snapshot of this state holds a base for each frozen table it
        // has, or none: a landing that retires one trims its base where
        // the snapshot stands (`Reader::snapshot_stands`, `rebase_tables`), and a
        // base left behind would hold the landed table for the
        // snapshot's life while every read took the tables as they are.
        debug_assert!(
            cache.as_ref().is_none_or(|(g, s)| *g != gen
                || s.bases.is_empty()
                || s.bases.len() == self.frozen().len()),
            "a snapshot's bases are its state's frozen tables"
        );
        let mut stale = current || switch || cache.as_ref().is_none_or(|(g, _)| *g != gen);
        if !stale {
            let held = cache.as_ref().map_or(0, |(_, s)| s.len());
            let added = self.fs().snap_added.borrow().len();
            stale = behind(held, added);
        }
        if !stale && moved {
            // The log moved and the seal's snapshot is published: the
            // switch above asks only when nothing moved.
            stale = self.seal_snapshot_ahead(gen, cache.as_ref());
        }
        if !stale && !use_cache {
            let (_, snap) = cache.as_mut().expect("not stale");
            let added = self.fs().snap_added.borrow();
            if added.len() > snap.filed {
                // A snapshot this handle adopted is shared, and filing
                // its own keys into it is the handle's business alone:
                // the copy is taken here and not by every reader.
                let snap = std::sync::Arc::make_mut(snap);
                snap.file(self.mem(), &added[snap.filed..])?;
                snap.filed = added.len();
            }
        }
        if stale {
            let live_len = self.mem_len();
            // The state's, when it covers enough of the memtable, and
            // this handle's own otherwise. Adopting is the whole of the
            // saving: the sort is of every unsealed key, and a handle
            // that scans a store someone else is already scanning would
            // otherwise repeat it in full.
            // What this handle holds already, when it is a run over this
            // same state: carrying that forward is a merge of the batch
            // written since, where building is a sort of everything.
            let have = cache
                .as_ref()
                .filter(|(g, _)| *g == gen)
                .map(|(_, s)| s.clone());
            // Only a published snapshot within this handle's commit: one
            // past it -- published at a later commit, or by the writer
            // over what it has staged -- names keys the commit does not
            // hold, which the walk would count against the limit with
            // nothing to emit. The builder ahead and the keeper refuse
            // one for the same reason.
            let published = self.adopt_snapshot().filter(|s| s.live_len <= live_len);
            let snap = match published {
                Some(s) if s.live_len == live_len => s,
                // Short of current: carry the longer of the two runs
                // forward rather than sort everything again. Taking it
                // as it stands would leave the keys past it in the added
                // list; sorting afresh throws away a run that is nearly
                // all of the answer -- at a hundred thousand keys each
                // updated once, the state's run stopped 1,480 keys short
                // and the build that replaced it cost 9.5 ms where the
                // merge costs 2.
                published => {
                    // This handle's own over the table's copy where the
                    // copy is set since: its live runs stand.
                    let have = have.map(|s| self.upgrade_base(s));
                    let base = match (have, published) {
                        (Some(a), Some(b)) if b.rank() > a.rank() => Some(b),
                        (Some(a), _) => Some(a),
                        (None, b) => b,
                    };
                    self.snapshot_to(live_len, base)?
                }
            };
            // The keys the snapshot has are not added keys; an adopted
            // one may stop short of the memtable's end, and the slots
            // past where it stops are the added list for the tables. The
            // list is made from the slots themselves, every one from the
            // snapshot's end to this handle's: a slot is created once, in
            // log order, so that range is what a read of the log past the
            // snapshot would list -- and a handle on its first scan, with
            // no snapshot yet, reads no log at all (`sync_log`), so the
            // list it trimmed here was empty, and a snapshot adopted short
            // lost every key created
            // past it: the newest keys, in one run of a hundred under
            // load, whenever the upkeep thread had made no pass to publish
            // a longer one.
            self.fs().snap_entries.set(snap.live_len);
            {
                let mut added = self.fs().snap_added.borrow_mut();
                added.clear();
                added.extend((snap.live_len..live_len).map(|slot| slot as u32));
            }
            // The stale set is the log from the runs' copy to where this
            // handle has read it; what it reads on is added as it goes.
            {
                let mem = self.mem();
                let mut stale = self.fs().snap_stale.borrow_mut();
                stale.clear();
                for i in snap.log_at..self.fs().log_seen.get().min(mem.log_len()) {
                    stale.insert(mem.log_at(i).0 as u32);
                }
            }
            *cache = Some((gen, snap));
            self.keeps_list();
            // Every key created since the old snapshot is in the new one:
            // the lists that held them are emptied, and the bounds each
            // table walked are walked again on its next touch.
            self.fs()
                .snap_gen
                .set(self.fs().snap_gen.get().wrapping_add(1));
            let np = self.segs().partition_point(|s| s.level > 0);
            let tables = self.fs().tables.borrow();
            for p in 0..np {
                if let Some(t) = tables[p].borrow_mut().as_mut() {
                    t.unfile();
                    for b in 0..t.slots.len() {
                        if matches!(t.slots[b].as_deref(), Some(Cached::Wide(_))) {
                            self.unlist(p, b, t);
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// The writer's commit keeps the canonical forms current.
    /// The builder's forms are installed and the batch's keys settled
    /// into the writer's own copies, and every copy touched since the
    /// last commit is swapped into the state's table; each form is then
    /// current to this commit, so a reader under `Latest` walks it
    /// instead of building one. Every write the copies hold is committed
    /// by the time they are published, which is what makes them a
    /// reader's to walk at all.
    ///
    /// The table is complete once the builder ahead is done and the keys
    /// written while it ran have forms: from then on a block with no
    /// form is clean, and the writer builds one for any block a write
    /// lands in. Under a cache budget it is never complete, since a form
    /// may be shed.
    ///
    /// A failure of it fails nothing: the forms are copies of what the
    /// store holds elsewhere, and a read that needs what could not be read
    /// here reads it itself and answers its own error (`form_not_made`).
    pub(super) fn maintain_forms(&self) {
        self.hold_budget_look();
        if self.settle_due(true) != Some(true) {
            return;
        }
        // Ahead of the first key resolved, which reads the key index: the
        // thread's pass has made this look before it came here.
        if !self.understudy && self.abandon_asked() {
            self.abandon_forms();
            return;
        }
        if let Err(e) = self.fill_forms() {
            self.form_not_made(&e);
            // It may have been given up before it failed.
            self.abandon_forms();
        }
    }

    /// A form, or a pass of them, that could not be made: counted, and no
    /// commit's to answer, since nothing the store holds was lost with it.
    /// What the forms are left as is right without it: a settle that failed
    /// has dropped them all, and a block with no form is built by the read
    /// that walks it, which answers what it meets. Whether the failure is of
    /// the bytes read, which the next pass would read again to the same end.
    /// A walk the pass gave up (`build::BoundsLook`) failed at nothing, and is
    /// not counted.
    #[cold]
    #[inline(never)]
    pub(super) fn form_not_made(&self, e: &std::io::Error) -> bool {
        if e.kind() == std::io::ErrorKind::Interrupted && self.abandon_pending() {
            return false;
        }
        self.shared
            .forms_not_made
            .fetch_add(1, AtomicOrdering::Relaxed);
        e.kind() == std::io::ErrorKind::InvalidData
    }

    /// Block `b`'s form not made by a fill (`form_not_made`): a block that
    /// is damaged is remembered, and no fill builds it again while its
    /// table stands. Whether the fill goes on past it: another failure may
    /// be every block's, and ends the fill until the next.
    #[cold]
    #[inline(never)]
    pub(super) fn block_not_made(
        &self,
        table: &mut BlockTable,
        b: usize,
        e: &std::io::Error,
    ) -> bool {
        let damaged = self.form_not_made(e);
        if damaged {
            table.unbuildable.push(b as u32);
        }
        damaged
    }

    /// Whether this commit's maintenance files its writes, by the rules
    /// below; none where the store keeps no forms to file them into.
    /// `consume` takes the one-shot reasons with the answer, which only
    /// the maintenance that acts on it does: the upkeep's hand-over asks
    /// the same question without acting.
    pub(super) fn settle_due(&self, consume: bool) -> Option<bool> {
        if !(self.opts.commit_forms() && self.cache_on()) {
            return None;
        }
        // No forms kept while this handle's scans take the merge path
        // (`Options::scan_forms_off_unreused`): stopping is safe at any
        // commit, as the regime's below.
        if self.fs().forms_off.get() {
            self.settle_refuse(consume, 0);
            return None;
        }
        // The regime, asked of the store rather than set for it: the
        // forms cost the writer at every commit and are read by whoever
        // holds a handle, so they pay where several do and lose where the
        // writer reads its own store. Stopping is safe at any commit --
        // `forms_at` stops advancing, and a reader trusts the forms only
        // where it matches the log position the reader holds, so it
        // builds its own from the next one.

        let st = self.state();
        if st.reader_scans.load(AtomicOrdering::Relaxed) < self.opts.forms_from_reader_scans as u64
        {
            return None;
        }
        if st.forms.is_empty() || self.segs().first().is_none_or(|s| s.level == 0) {
            return None;
        }
        // Nothing to maintain where nothing has been scanned since the
        // last commit: the structure is for range reads, and a run of
        // writes with no read between them pays nothing for it. What is
        // published stays where it was, so a reader past it builds its
        // own, and the blocks touched meanwhile are published by the
        // first commit a scan precedes.
        let scans = st.scans.load(AtomicOrdering::Relaxed);
        // The writes not yet filed into the forms: everything the log holds
        // past the position this handle last read it to.
        let log_len = self.log_end();
        let backlog = log_len.saturating_sub(self.fs().log_seen.get());
        // The store's keys are the partitions': a level-0 piece sealed
        // from a burst of updates holds keys a partition holds already,
        // and counted again the bound grew with every seal. At thirty
        // thousand keys, three pieces into the lag sweep's burst, two
        // percent of the store was 1,040 writes against the 600 it meant,
        // and a commit of a thousand stopped crossing it.
        let keys: usize = self.state().part_totals.keys;
        // The bound is a share of the store's keys and not a count, for
        // the reason the seal cap's floor is: a count that is free at one
        // rung is five settles at the next.
        // Every write filed at its commit only where the fill may build what
        // it files into (`SettleRoom`): filing alone cost F and D a tenth
        // and bought E nothing, and with no room to build that is all a
        // commit's filing would be.
        let every =
            self.opts.forms_settle_every && (!self.opts.forms_settle_builds || self.settle_room());
        let bound = if every {
            1
        } else if self.opts.forms_settle_backlog_pct() == 0 {
            usize::MAX
        } else {
            (keys / 100 * self.opts.forms_settle_backlog_pct()).max(1)
        };
        // The writes since the last scan over the store, through whichever
        // handle: the log's growth since this handle last counted it, the
        // whole log where the live table has changed since. By the table
        // (`State::lives`) and not by the state's generation: a landing
        // from the segment work publishes a new generation over the same
        // live table, and counted by the generation every landing added
        // the table's whole log again -- over a full rewrite, a seal's two
        // landings and a merge's every hundred commits, the count passed
        // two stores' worth with one written, the store read as far from
        // reads for the burst's last few percent, and the first scan after
        // it settled what nothing had filed.
        let table = st.lives;
        let (table_counted, len_counted) = self.fs().log_counted.get();
        let grew = if table_counted == table {
            log_len.saturating_sub(len_counted)
        } else {
            log_len
        };
        self.fs().log_counted.set((table, log_len));
        let writes = self.fs().writes_seen.get() + grew as u64;
        self.fs().writes_seen.set(writes);
        let life = self.shared.scans_life.load(AtomicOrdering::Relaxed);
        if life != self.fs().scans_life_seen.get() {
            self.fs().scans_life_seen.set(life);
            self.fs().writes_at_scan.set(writes);
        }
        // A burst is settled by its backlog only near a scan: far from one,
        // what it would file is more likely discarded at the next seal
        // than read. Under the idle seals a commit in a stretch nobody reads, with
        // no scan near, files no backlog: they put partitions under a load
        // from its first megabyte, and every commit of a load nobody reads
        // filed its batch into forms the next seal replaced, which took a
        // shuffled load at three hundred thousand keys to a quarter of its
        // rate. A window of recency did the same for the load and left the
        // point-read mixes' writes unfiled for the scans after them,
        // ycsb-E at 0.79-0.94x. A burst near a scan files as it would
        // without them: left to the upkeep's hold, the lag sweep's last
        // burst at ten thousand keys had its forms built on the thread,
        // and the scans after it ran at 0.74x.
        // Outrun since the last scan, the upkeep gave its forms up: far,
        // whatever the count of writes.
        let outran = self.shared.outran();
        let far = outran || !reads_around(life, writes - self.fs().writes_at_scan.get(), keys);
        // Far from any scan nothing is filed unless the hand-over forces
        // it: what a commit files here is dropped at the next landing
        // before anything reads it, and the one-shot reasons below keep
        // until a scan comes around, when the commit after it files the
        // lot. Filed, the shuffled load at three million keys had the
        // upkeep thread copying every block into forms dropped and built
        // again at every landing, anonymous memory of the store's own
        // size, which killed the load under a gibibyte where the shape
        // that filed nothing ran in a third of the memory.
        // Forms given up are not filed into even then: made again with no
        // scan since, they would stand published from tables the giving up
        // takes for gone (`give_up_carried`).
        if outran || (far && !self.force_due.get()) {
            self.settle_refuse(consume, 1);
            return Some(false);
        }
        // A burst's batch on the upkeep thread is filed at once: the bound
        // below is for a mix's small commits and for a commit that files on
        // its own path.
        let burst =
            self.understudy && !far && self.fs().pass_batch.get() >= UPKEEP_WAKE_WRITES as u64;
        // Forms the builder has posted are installed now, and the batch
        // settled with them, so the first read after finds them in
        // place.
        let posted =
            self.fs().ahead.borrow().as_ref().is_some_and(|a| {
                !a.done.get() && a.posted.load(std::sync::atomic::Ordering::Acquire)
            });
        // A freeze since the last look that left the tables to be carried
        // across it (`Options::freeze_settles` off), with the frozen table's
        // writes to settle: the look's to make, near a scan, as a burst's
        // backlog is.
        let froze =
            !self.opts.freeze_settles()
                && self.fs().cache_used.get()
                && self.fs().over.borrow().as_ref().is_some_and(|o| {
                    !std::ptr::eq(o.mem.as_ptr(), std::sync::Arc::as_ptr(&st.mem))
                });
        // A fill a pass left for a later one is that later pass's to make,
        // on the thread it was left on (`FormsState::fill_owed`): the pass
        // for a commit that added nothing to the log has no backlog to be
        // due by.
        let owed = self.understudy && self.fs().fill_owed.get();
        let other = self.force_due.get()
            || scans != self.fs().scans_seen.get()
            || backlog >= bound
            || burst
            || posted
            || (froze && !far);
        if owed && !other && consume {
            self.shared
                .fill_owed_due
                .fetch_add(1, AtomicOrdering::Relaxed);
        }
        let due = other || owed;
        if !due {
            let no_room = self.opts.forms_settle_every && !every && backlog > 0;
            self.settle_refuse(consume, if no_room { 2 } else { 3 });
        }
        Some(due)
    }

    /// A commit's maintenance that files nothing, counted by its clause
    /// (`FormsState::settle_refused`): the maintenance's own ask alone,
    /// not the hand-over's of the same commit.
    pub(super) fn settle_refuse(&self, consume: bool, why: usize) {
        if consume {
            self.fs().settle_refused.add(why, 1);
        }
    }

    /// The commit's maintenance, once `settle_due` says it files.
    pub(super) fn fill_forms(&self) -> Result<()> {
        let st = self.state();
        let scans = st.scans.load(AtomicOrdering::Relaxed);
        self.fs().scans_seen.set(scans);
        self.fs().cache_used.set(true);
        let gen = st.gen;
        let t_pass = std::time::Instant::now();
        let moved = self.sync_log() || self.fs().scan_keys.borrow().is_none();
        // Settle before the snapshot moves, which is the order the scan
        // path takes and the reason it was never wrong. A pending write
        // carries the flag `sync_log` gave it -- created since the
        // snapshot, or in it already -- and that flag is about the
        // snapshot standing when the log was read. Settled after a
        // refresh that carried the snapshot past those keys, every one of
        // them is filed into the block it lands in as new while the
        // snapshot holds it too, and the overlay merge meets the same
        // live slot twice: `a live key was created twice`, with slot 1000
        // on both sides of it and a snapshot 8,000 entries long. This was
        // here before the snapshot was ever carried forward -- a rebuild
        // moves it just as far -- and it never fired because nothing
        // maintained the forms by default, so nothing reached this line.
        if moved {
            self.settle_pending()?;
        }
        let t_settled = std::time::Instant::now();
        self.shared.pass_ns[0].fetch_add(
            (t_settled - t_pass).as_nanos() as u64,
            AtomicOrdering::Relaxed,
        );
        self.shared
            .fill_passes
            .fetch_add(1, AtomicOrdering::Relaxed);
        if self.abandon_forms() {
            return Ok(());
        }
        self.refresh_snapshot(gen, true, moved);
        {
            let cache = self.fs().scan_keys.borrow();
            let Some((_, unsealed)) = cache.as_ref() else {
                return Err(self.snapshot_refused());
            };
            let unsealed: &Snapshot = unsealed;
            self.install_ahead(unsealed);
            // The first batch after a scan filed in the commit leaves the
            // blocks it filed into with no form to the first walk that
            // meets them, which builds a block over its filed keys as it
            // builds any (`Options::forms_settle_builds_filed`); the next
            // settle starts the list afresh.
            if moved
                && self.opts.forms_settle_builds
                && (self.opts.forms_settle_builds_filed || !self.filing.get())
                && !self.abandon_pending()
            {
                let blocks = std::mem::take(&mut *self.fs().settle_blocks.borrow_mut());
                if !blocks.is_empty() && self.settle_room() {
                    self.build_settled(&blocks, unsealed);
                }
            }
        }
        self.shared.pass_ns[1].fetch_add(
            t_settled.elapsed().as_nanos() as u64,
            AtomicOrdering::Relaxed,
        );
        if self.abandon_forms() {
            return Ok(());
        }
        // A form for every overlaid block, once per state: from here on
        // the writer builds one for any block a write lands in, so a
        // block without one is clean. Under a cache budget a form may be
        // shed, so the table is never called complete.
        //
        // The fill itself belongs to the builder ahead, on a core the
        // writer is not using: filling it from the commit put the whole
        // overlay of the mixes before E into E's own window, and E read
        // 0.70x-0.81x of the arm without forms where a table already
        // filled read 1.01x-1.33x. The builder declines a store too
        // small for one, and there the commit fills it, which at ten
        // thousand keys is a few hundred blocks.
        // Nor does a commit fill that files a burst's first batch
        // (`filing`): the table stays incomplete and the walks after build
        // what they meet (`Options::forms_settle_builds_filed`).
        if self.opts.commit_forms_build
            && !self.cache_binds()
            && !self.fs().tables_complete.get()
            && (self.opts.forms_settle_builds_filed || !self.filing.get())
        {
            if self.opts.scan_cache_ahead() && self.fs().ahead.borrow().is_none() {
                self.start_ahead();
            }
            let filling = self
                .fs()
                .ahead
                .borrow()
                .as_ref()
                .is_some_and(|a| !a.done.get());
            if !filling {
                // What the pass was lent for is done here, and a commit that
                // waits for it waits for no more: the forms it filed into
                // published, and it told so. The fill then has a writer
                // beside it, for whose next commit it stops
                // (`fill_deferred`).
                let lent = self.fs().pass_lent.get();
                if lent > 0 {
                    self.publish_settled(st);
                    self.shared.upkeep.tell_filed(lent);
                    Reader::upkeep_held(&self.shared, 32);
                }
                let cache = self.fs().scan_keys.borrow();
                let unsealed: &Snapshot = &cache.as_ref().expect("scan snapshot").1;
                let whole = self.complete_forms(unsealed);
                drop(cache);
                // A fill cut short is no table to call complete, nor one
                // that stopped for the writer, and nor is one that reached
                // the budget.
                if self.abandon_forms() {
                    return Ok(());
                }
                if whole && !self.cache_binds() {
                    self.fs().tables_complete.set(true);
                }
            }
        }
        self.publish_settled(st);
        Ok(())
    }

    /// The forms published at the commit they are settled to. Inlined: the
    /// settle's own end, counted as its part (`cost`).
    #[inline(always)]
    fn publish_settled(&self, st: &State) {
        // The table's position and completeness move with a publish and
        // only then: a handle at an older commit finds the forms of that
        // commit until someone is here to take newer ones.
        // On the upkeep thread, the commit it was named: the writer may
        // have committed past it meanwhile, and forms stamped with a
        // later position would be taken by a reader there without the
        // writes between.
        // By the commit named and not by the table's mark, which a commit
        // that syncs writes only once its sync has returned
        // (`Db::commit`): the thread files such a commit through the
        // barrier, and forms stamped at the mark before it would be the
        // commit before's, with this one's writes in them.
        let at = self.commit_at().0;
        if self.publish_dirty(false, at) && !self.forms_position_held() {
            #[cfg(debug_assertions)]
            {
                self.check_published(st, at);
                // The check walks bounds, whose rests may give up the forms
                // of a store under a cipher (`writer_rest`).
                if self.abandon_forms() {
                    return;
                }
            }
            st.forms_complete
                .store(self.fs().tables_complete.get(), AtomicOrdering::Release);
            st.forms_at.store(at, AtomicOrdering::Release);
        }
    }

    /// The blocks the settle filed into that held no form, built as a
    /// scan's first walk would build them and counted against the cache's
    /// budget (`Options::forms_settle_builds`). A block a scan or an
    /// earlier build has formed since, or with nothing over it now, is
    /// left; the table's completeness is not claimed, since the blocks no
    /// write landed in are as they were.
    pub(super) fn build_settled(&self, blocks: &[(u32, u32)], unsealed: &Snapshot) {
        if blocks.is_empty() {
            return;
        }
        self.prune_settle_built();
        let np = self.segs().partition_point(|s| s.level > 0);
        let l0 = &self.segs()[np..];
        let ctx = self.build_ctx();
        for &(pi, b) in blocks {
            if self.abandon_asked() || self.fill_wanted() {
                return;
            }
            let (pi, b) = (pi as usize, b as usize);
            if pi >= np {
                continue;
            }
            let seg = &self.segs()[pi];
            let tables = self.fs().tables.borrow();
            let mut held = tables[pi].borrow_mut();
            let Some(table) = held.as_mut() else { continue };
            if table.snap_gen != self.fs().snap_gen.get() {
                table.resnap(seg, unsealed, self.fs().snap_gen.get());
            }
            if b >= table.slots.len() || table.slots[b].is_some() || table.is_unbuildable(b) {
                continue;
            }
            if let Err(e) = table.snap_at(self, seg, unsealed) {
                self.form_not_made(&e);
                return;
            }
            if !table.overlaid(b) {
                continue;
            }
            let src = Sources { seg, l0 };
            let built = match ctx.materialize(src, None, table, b, unsealed) {
                Ok(form) => self.share_form(form),
                Err(e) if self.block_not_made(table, b, &e) => continue,
                Err(_) => return,
            };
            self.count_built_kind(&built);
            let bytes = self.fbytes(&built);
            table.slots[b] = Some(built);
            self.list_built_bytes(pi, b, table, bytes);
            self.shed(pi, b, table);
            self.fs().settle_built.set(self.fs().settle_built.get() + 1);
            self.fs().settle_built_at.borrow_mut().push((
                pi as u32,
                b as u32,
                self.fs().scan_tick.get(),
            ));
        }
    }

    /// The list of the forms the fills built (`settle_built_at`) kept to
    /// what a shed could still take: the entries whose block holds a form
    /// no scan has walked since, one a block. A build lists its form and
    /// only a shed emptied the list, so in a store whose room never goes
    /// -- any store in memory -- it grew by an entry a build for the
    /// store's life, twelve bytes each, the forms it named long walked,
    /// rebuilt or gone with their state. Pruned once it holds twice the
    /// store's blocks, which no shed could take more than one each of, so
    /// a prune leaves at most half of what calls the next.
    pub(super) fn prune_settle_built(&self) {
        let blocks = self.state().part_totals.blocks;
        if self.fs().settle_built_at.borrow().len() > SETTLE_BUILT_LIST.max(2 * blocks) {
            self.keep_unwalked();
        }
    }

    /// The list (`settle_built_at`) cut to what a shed could take, by the
    /// tables its places are of, and sorted by them.
    pub(super) fn keep_unwalked(&self) {
        let mut list = self.fs().settle_built_at.borrow_mut();
        let tables = self.fs().tables.borrow();
        list.retain(|&(pi, b, tick)| {
            let table = tables[pi as usize].borrow();
            table.as_ref().is_some_and(|t| {
                let b = b as usize;
                b < t.slots.len() && t.slots[b].is_some() && t.touched[b] <= tick
            })
        });
        list.sort_unstable();
        list.dedup_by_key(|e| (e.0, e.1));
    }

    /// When a look at the memory was made, for the asks of the period after
    /// it to go by: never, in a store that is counted (`Options::idle_sleep`
    /// off), which so looks at each ask, since how many fall within a period
    /// follows the machine.
    fn looked_at(&self, now: std::time::Instant) -> Option<std::time::Instant> {
        self.opts.idle_sleep.then_some(now)
    }

    /// Whether the fill may build the blocks its settle filed into
    /// (`SettleRoom`): the group's file refaults read at most every
    /// `SETTLE_ROOM_PERIOD` -- from the platform, or the rate a test has
    /// set through the seam -- and no build within `SETTLE_ROOM_QUIET` of
    /// one seen grow. Where the room goes, the forms the fills built that
    /// no scan has walked since are shed, since they are what took it.
    pub(super) fn settle_room(&self) -> bool {
        let now = std::time::Instant::now();
        let mut r = self.fs().settle_room.get();
        let was = r.room;
        let inject = self.opts.inject();
        if let Some(rate) = inject.and_then(|i| i.refault_rate()) {
            r.room = rate <= zselect::PRESSURE_REFAULTS_PER_S
                && inject
                    .and_then(|i| i.budget())
                    .is_none_or(|b| self.settle_room_bytes(b) > 0);
        } else if r
            .checked
            .is_none_or(|t| now.duration_since(t) >= SETTLE_ROOM_PERIOD)
        {
            let platform = self.shared.budget(&self.opts);
            let refaults = platform.and_then(|b| b.refaults);
            if let (Some(n), Some(n0), Some(t0)) = (refaults, r.refaults, r.checked) {
                let (grew, over) = (n.saturating_sub(n0), now.duration_since(t0));
                let moved = refaults_moved(grew, over);
                if moved {
                    r.faulted = Some(now);
                }
                if grew > 0 && switch!("SUPDB_ZPAGES_TRACE") {
                    eprintln!(
                        "zsettleroom refaults +{grew} over {:.0} ms moved {moved} room {}",
                        over.as_secs_f64() * 1e3,
                        platform.map_or(0, |b| self.settle_room_bytes(b.budget))
                    );
                }
            }
            r.refaults = refaults;
            r.checked = self.looked_at(now);
            let budget = self.cache_page_budget();
            r.room = r
                .faulted
                .is_none_or(|t| now.duration_since(t) >= SETTLE_ROOM_QUIET)
                && budget.is_none_or(|b| self.settle_room_bytes(b) > 0);
        }
        self.fs().settle_room.set(r);
        if was && !r.room {
            // Shed only where nothing builds the forms again: while the
            // budget is not bound the fill that follows this builds every
            // overlaid block that holds no form, the shed ones first among
            // them. A shed there built every form it took a second time:
            // forty thousand of the store's forty-seven thousand at three
            // million keys under 1.25 GiB, the burst a sixth longer.
            let refilled = self.opts.commit_forms_build && !self.cache_binds();
            if refilled {
                self.fs().settle_built_at.borrow_mut().clear();
                self.shared
                    .settle_sheds_declined
                    .fetch_add(1, AtomicOrdering::Relaxed);
            } else {
                self.shed_settle_built();
            }
        }
        r.room
    }

    /// The page cache the bound leaves past what the reads need resident,
    /// bytes, which a form the fill builds would take: `budget` -- the
    /// limit less the process's anonymous memory and the model's margin --
    /// less each partition's served form file and, where its raw pages are
    /// not dropped behind the form (`Options::zpages_drop_raw`) or it has no
    /// form, its key section and ordered index, which stay resident: the
    /// raw key section the open's checksum check maps whole and the index
    /// beside it, 120 MiB of the 500 a store of five million keys held under
    /// 640 MiB. Negative where the reads' own pages do not fit.
    pub(super) fn settle_room_bytes(&self, budget: u64) -> i64 {
        let np = self.segs().partition_point(|s| s.level > 0);
        let mut need = 0u64;
        for s in &self.segs()[..np] {
            let z = s.z.get();
            if let Some(z) = z {
                need += z.file_bytes();
            }
            if z.is_none() || !self.opts.zpages_drop_raw {
                need += s.blob.index_bytes() as u64 + s.ord.file_bytes();
            }
        }
        // The most a budget comes to is every bit of its type.
        i64::try_from(budget)
            .unwrap_or(i64::MAX)
            .saturating_sub_unsigned(need)
    }

    /// The forms the fills built that no scan has walked since, shed: the
    /// room they were built in has gone. The commit that finds it gone asks
    /// before it reads the log, so a landing may have published a state the
    /// tables are not carried to yet: the list's places are the tables', and
    /// what is published of a form is withdrawn at the place its partition
    /// has in the state now.
    pub(super) fn shed_settle_built(&self) {
        self.keep_unwalked();
        let list = std::mem::take(&mut *self.fs().settle_built_at.borrow_mut());
        let tables = self.fs().tables.borrow();
        let st = self.state();
        for (pi, b, _) in list {
            let (pi, b) = (pi as usize, b as usize);
            let mut held = tables[pi].borrow_mut();
            let table = held.as_mut().expect("kept with its table");
            let now = place_of_layout(st, pi, table).unwrap_or(usize::MAX);
            if let Some((form, _)) = self.unlist_kept(pi, b, table, false) {
                self.let_go(now, b, &form, table);
                self.fs().settle_shed.set(self.fs().settle_shed.get() + 1);
            }
        }
    }

    /// A form for every block any unsealed key overlays,
    /// after which a block with none is clean and the table is
    /// complete. The tables know where the overlay falls already --
    /// each piece's and the snapshot's block bounds, and the keys filed
    /// since -- so this counts rather than walks keys, and builds only
    /// the blocks with a count and no form. It is the work the builder
    /// ahead does on a spare core, done here for the store the builder
    /// declined (too small) or has not reached.
    ///
    /// Whether it made the table whole. A form it could not make
    /// (`form_not_made`) leaves it short, since a block with no form is
    /// then not known to be clean.
    pub(super) fn complete_forms(&self, unsealed: &Snapshot) -> bool {
        // The fill's walk and its builds apart, on the thread's clock, for
        // `Stats::pass_us`, recorded at every exit.
        struct FillStamp<'a> {
            ns: &'a [AtomicU64; 4],
            walked_ctr: &'a AtomicU64,
            t: std::time::Instant,
            build_ns: u64,
            walked: u64,
        }
        impl Drop for FillStamp<'_> {
            fn drop(&mut self) {
                let total = self.t.elapsed().as_nanos() as u64;
                self.ns[2].fetch_add(total.saturating_sub(self.build_ns), AtomicOrdering::Relaxed);
                self.ns[3].fetch_add(self.build_ns, AtomicOrdering::Relaxed);
                self.walked_ctr
                    .fetch_add(self.walked, AtomicOrdering::Relaxed);
            }
        }
        let mut stamp = FillStamp {
            ns: &self.shared.pass_ns,
            walked_ctr: &self.shared.fill_walked,
            t: std::time::Instant::now(),
            build_ns: 0,
            walked: 0,
        };
        if self.fill_deferred() {
            self.shared
                .fill_deferred
                .fetch_add(1, AtomicOrdering::Relaxed);
            self.fs().fill_owed.set(true);
            return false;
        }
        // This fill is the one a pass before may have left
        // (`FormsState::fill_owed`); left again below, it is owed again.
        self.fs().fill_owed.set(false);
        let mut whole = true;
        let every = self.look_mask();
        let np = self.segs().partition_point(|s| s.level > 0);
        let l0 = &self.segs()[np..];
        for pi in 0..np {
            if self.abandon_asked() {
                return false;
            }
            if self.fill_deferred() {
                self.shared
                    .fill_deferred
                    .fetch_add(1, AtomicOrdering::Relaxed);
                self.fs().fill_owed.set(true);
                return false;
            }
            if self.fill_wanted() {
                self.shared.fill_cuts.fetch_add(1, AtomicOrdering::Relaxed);
                return false;
            }
            let seg = &self.segs()[pi];
            let tables = self.fs().tables.borrow();
            let mut held = tables[pi].borrow_mut();
            if held.is_none() {
                match self.make_table_kept_up(seg, l0, unsealed) {
                    Ok(t) => *held = Some(t),
                    Err(e) => {
                        self.form_not_made(&e);
                        return false;
                    }
                }
            }
            let table = held.as_mut().expect("just made");
            if table.snap_gen != self.fs().snap_gen.get() {
                table.resnap(seg, unsealed, self.fs().snap_gen.get());
            }
            if table.clean_throughout() {
                continue;
            }
            if let Err(e) = table.snap_at(self, seg, unsealed) {
                self.form_not_made(&e);
                return false;
            }
            let src = Sources { seg, l0 };
            let ctx = BuildCtx {
                copy_dense: true,
                ..self.build_ctx()
            };
            for b in 0..table.slots.len() {
                stamp.walked += 1;
                if b & every == every && self.abandon_asked() {
                    return false;
                }
                // The writer wants its upkeep back: the fill stops here,
                // at a block,
                // the table not called complete, the settle before it
                // standing and the pass published; the fill goes on at the
                // thread's next pass (`Reader::fill_wanted`). A
                // scan waited the whole fill out before: at ten million keys
                // under 1.25 GiB the fill built 143 forms a pass over the
                // store's blocks in order, 684 ms of E's 832 passes, for
                // the scans that waited 735 ms on them.
                if self.fill_wanted() {
                    self.shared.fill_cuts.fetch_add(1, AtomicOrdering::Relaxed);
                    return false;
                }
                // The store's own budget reached: it binds, and what the
                // fill has not built is left to the scans that want it.
                if self.cache_over_binds() {
                    return false;
                }
                // An empty slot with an overlay, or a form the patches
                // grew to what a build would have copied -- the latter, on
                // the upkeep thread, only while the writer does not want
                // the upkeep back: a conversion repays only through later
                // walks, and a pass that converted every dense form of a
                // burst ran ten to fifteen milliseconds, which the
                // writer's next freeze or scan waited out
                // (`Options::forms_convert_yield`). Not one whose block a
                // fill found damaged: the form reads none of the block's
                // records, so a scan makes it again after each conversion
                // that failed on them. Nor one whose copy came to more than
                // a form holds, and would again.
                let dense = matches!(
                    table.slots[b].as_deref(),
                    Some(Cached::Sparse(sb)) if sb.ents.len() >= self.convert_from()
                        && (sb.ents.len() >= CACHE_DENSE
                            || (table.reads[b] >= self.opts.forms_convert_reads
                                && !self.burst_pass()
                                && self.shared.zgate.is_raw()))
                        && !sb.copy_refused()
                ) && !table.is_unbuildable(b);
                if dense {
                    if self.held_forms_past() {
                        return false;
                    }
                    // The writer's wait yields; a posted commit does not.
                    let state = self.shared.upkeep.state.load(AtomicOrdering::Acquire);
                    let yielding =
                        self.opts.forms_convert_yield && self.understudy && state & LEND_WANT != 0;
                    if yielding {
                        continue;
                    }
                    if self.fill_left() {
                        return false;
                    }
                    let t_total = std::time::Instant::now();
                    // From the form itself where it can be: every delta's
                    // run is in it, resolved, so the copy is a merge of the
                    // form with the block's records and reads no source.
                    let from_form = self.unlist_to_copy(pi, b, table);
                    let t_build = std::time::Instant::now();
                    let built = if let Some(form) = from_form {
                        let Cached::Sparse(sb) = &*form else {
                            unreachable!("a dense form is a sparse one")
                        };
                        let lo = b * CACHE_BLOCK;
                        let hi = ((b + 1) * CACHE_BLOCK).min(seg.blob.keys());
                        let copied = match ctx.copy_from_deltas(src, lo..hi, sb) {
                            Ok(copied) => copied,
                            Err(e) if self.block_not_made(table, b, &e) => continue,
                            Err(_) => return false,
                        };
                        #[cfg(test)]
                        super::table_ends::form_copied(seg.raw().key_at(lo));
                        // Held to a copy built from the sources, whatever
                        // the overlay's size there: a form kept across its
                        // partition's rewrite
                        // (`Options::rebase_recuts_sparse`) is dense with
                        // deltas the sources no longer overlay, the merge
                        // having folded them in, and holds an entry of no
                        // values for a key the merge dropped, which the
                        // sources have no key for at all; such a copy is
                        // held to what the two emit. Nor where a batch the
                        // pass filed was dropped meanwhile, which the form
                        // holds and the sources no longer do
                        // (`Reader::batch_dropped_in`).
                        #[cfg(debug_assertions)]
                        if let Some(copied) = &copied {
                            let again = ctx.copy_of_sources(src, table, b, unsealed);
                            assert!(misread() || again.is_ok(), "the block just read");
                            let again = again.unwrap_or_default();
                            debug_assert!(
                                misread()
                                    || copied.agrees(&again)
                                    || (self.opts.rebase_recuts_sparse() && copied.emits_as(&again))
                                    || self.batch_dropped_in(seg, b),
                                "a copy from the form disagrees with the build from the sources: block {b}, {}",
                                copied.disagreement(&again)
                            );
                        }
                        self.shared.forms_events[12].fetch_add(1, AtomicOrdering::Relaxed);
                        match copied {
                            Some(copied) => Cached::Block(copied),
                            // More bytes than a form holds: the block is
                            // its sources' to walk, or its deltas', which
                            // no later fill copies again as they are.
                            None => match ctx.materialize(src, None, table, b, unsealed) {
                                Ok(mut form) => {
                                    if let Cached::Sparse(sb) = &mut form {
                                        sb.refuse_copy();
                                    }
                                    form
                                }
                                Err(e) if self.block_not_made(table, b, &e) => continue,
                                Err(_) => return false,
                            },
                        }
                    } else {
                        self.shared.forms_events[5].fetch_add(1, AtomicOrdering::Relaxed);
                        // Past the wide bound, where the block's own bytes
                        // are not read: no damage of the block's to pass by.
                        match ctx.materialize(src, None, table, b, unsealed) {
                            Ok(form) => form,
                            Err(e) => {
                                self.form_not_made(&e);
                                return false;
                            }
                        }
                    };
                    stamp.build_ns += t_build.elapsed().as_nanos() as u64;
                    self.shared
                        .convert_build_ns
                        .fetch_add(t_build.elapsed().as_nanos() as u64, AtomicOrdering::Relaxed);
                    let built = std::sync::Arc::new(built);
                    self.count_built_kind(&built);
                    let bytes = self.fbytes(&built);
                    table.slots[b] = Some(built);
                    self.list_built_bytes(pi, b, table, bytes);
                    self.shared
                        .convert_total_ns
                        .fetch_add(t_total.elapsed().as_nanos() as u64, AtomicOrdering::Relaxed);
                    continue;
                } else if table.slots[b].is_some() || !table.overlaid(b) || table.is_unbuildable(b)
                {
                    continue;
                }
                if self.fill_left() {
                    return false;
                }
                self.shared.forms_events[6].fetch_add(1, AtomicOrdering::Relaxed);
                let t_build = std::time::Instant::now();
                let built = match ctx.materialize(src, None, table, b, unsealed) {
                    Ok(form) => self.share_form(form),
                    Err(e) if self.block_not_made(table, b, &e) => continue,
                    Err(_) => return false,
                };
                stamp.build_ns += t_build.elapsed().as_nanos() as u64;
                self.count_built_kind(&built);
                let bytes = self.fbytes(&built);
                table.slots[b] = Some(built);
                self.list_built_bytes(pi, b, table, bytes);
            }
            // A block passed by above is on the table's list of the damaged
            // (`block_not_made`): asked once a table, and not at each block.
            whole &= table.unbuildable.is_empty();
        }
        whole
    }

    /// Whether this is the upkeep thread's pass over a burst's batch, as
    /// `settle_due` tells one from a mix's: a light conversion waits for a
    /// pass that is not, since the burst's pace holds the writer to the
    /// thread and the copies repay only through the walks after it. A
    /// ten-percent burst at a hundred thousand keys converted 1,146 light
    /// forms in eight milliseconds and read 0.56x.
    pub(super) fn burst_pass(&self) -> bool {
        self.understudy && self.fs().pass_batch.get() >= UPKEEP_WAKE_WRITES as u64
    }

    /// The block cache's budget: the one given (`scan_cache_bytes`), or
    /// the store's own (`scan_cache_auto`), zero for none; and of it, for a
    /// caller's handle, its share (`share_of`), and for the writer, what the
    /// forms only pins keep and the ones being made leave it: the three are
    /// held to the one budget.
    pub(super) fn cache_budget(&self) -> usize {
        let budget = self.whole_budget();
        if self.counted && budget > 0 {
            self.share_of(budget)
        } else {
            // Never nothing, which would read as no budget.
            budget
                .saturating_sub(self.others_bytes())
                .max(budget.min(1))
        }
    }

    pub(super) fn whole_budget(&self) -> usize {
        if self.opts.scan_cache_bytes > 0 {
            return self.opts.scan_cache_bytes;
        }
        let own = self.shared.auto_cache_bytes.load(AtomicOrdering::Relaxed);
        let fs = self.fs();
        let grown = grown_under(own, fs.auto_own.get(), fs.auto_grown.get());
        let grown = grown.saturating_sub(fs.auto_cut.get());
        let own = match self.opts.memory_budget {
            Some(_) => self.granted(own),
            None => own,
        };
        own.max(grown)
    }

    /// Of the store's own budget `own`, what a stated memory grants this
    /// handle's cache, the writer's or the callers' together
    /// (`StoreBytes::grant`): asked for again where the cache comes near it
    /// and somebody has not taken what is left. Never nothing, which would
    /// read as no budget.
    #[cold]
    #[inline(never)]
    fn granted(&self, own: usize) -> usize {
        let bytes = self.shared.own();
        // A grant is half of what is left, the writer's cache's first and the
        // handles' of the rest: under so many steps left, a reading would
        // leave the grant as near as it was, and be asked for at every call.
        // The forms beside the writer's cache are of its grant too.
        let (held, beside, grant, steps) = if self.counted {
            (&bytes.handles, 0, &bytes.cache_grants[1], 4)
        } else {
            let beside = bytes.forms_beside(own);
            (&bytes.writers, beside, &bytes.cache_grants[0], 2)
        };
        let grant = || grant.load(AtomicOrdering::Relaxed);
        // At half a step: a reading leaves a whole one, and asked at that the
        // room was read at every block built.
        let held = held.load(AtomicOrdering::Relaxed) + beside;
        let near = held + bytes.cache_seed() as usize / 2 > grant();
        if own > 0 && near && grant() < own {
            let left = self.shared.budget(&self.opts).map_or(0, |b| b.budget);
            if left >= steps * bytes.cache_seed() {
                self.regrant();
            }
        }
        own.min(grant().max(1))
    }

    /// The room read again for this cache's grant, and the live table's top
    /// set to what is left (`room_regrant`): of the state published as it is
    /// read, which a freeze may have put over the one this handle holds. A
    /// pin with an end reaches nothing published past it, so a reading under
    /// one is of the grants alone, and the tables' top waits for the next
    /// landing or table.
    #[cold]
    #[inline(never)]
    fn regrant(&self) {
        if self.upto.get() == u64::MAX {
            let live = || {
                let p = self.shared.state.load(AtomicOrdering::Acquire);
                // SAFETY: this handle is in an operation, whose pin has no
                // end: what is published as it stands is not freed under it.
                unsafe { &*p }
            };
            room_regrant(&self.opts, &self.shared, &live);
        } else if let Some(memory) = self.opts.memory_budget {
            self.shared.own().grant(memory, false);
        }
    }

    /// A caller's handle's share of `budget`: what the other callers'
    /// handles leave of it, or an even part of it where they leave less,
    /// so that a handle that scans has room beside ones that filled the
    /// cache and scan no more. Those keep what they built until they build
    /// again, or drop, so the handles hold past the budget then: never past
    /// twice it, since the even part is given out of the second only, and a
    /// handle that comes to nothing of either merges (`no_room`). Without
    /// that bound, handles that filled one after another each held its part
    /// of the count at its time, whose sum has no bound. Never nothing,
    /// which would read as no budget: the block in hand stands whatever is
    /// left (`shed`).
    #[cold]
    #[inline(never)]
    fn share_of(&self, budget: usize) -> usize {
        let others = self.others_bytes();
        let even = budget
            / self
                .shared
                .table_handles
                .load(AtomicOrdering::Relaxed)
                .max(1);
        let second = budget.saturating_mul(2).saturating_sub(others);
        budget.saturating_sub(others).max(even.min(second)).max(1)
    }

    /// Whether a block with keys over it is walked in its sources
    /// (`WideBlock::short`), as with the cache off, for want of room for its
    /// form: where the other handles leave this one a part of the budget
    /// that is fewer than `SHARE_BLOCKS` blocks, by what a block of the
    /// store's keys takes, none is built; and where it holds its part
    /// already, one in `SHARE_TURNS` is, in place of what is shed for it. A
    /// form built at every visit over a set of blocks larger than the part
    /// is shed before a scan comes back to it, which costs more than the
    /// walk it saves; one in a few follows a set that moves. A budget
    /// too small with no other handle in it is the caller's own choice, and
    /// every block is built into it.
    #[cold]
    #[inline(never)]
    pub(super) fn no_room(&self) -> bool {
        let turns = &self.fs().short_turns;
        // A walk's ask has counted its own turn (`room_now`).
        let walk = turns.get() == SHARE_TURNS;
        if walk {
            turns.set(SHARE_TURNS - 1);
        }
        let turn = turns.get() + 1;
        let block = CACHE_BLOCK * self.state().mean_key_bytes;
        let short = || {
            let budget = self.whole_budget();
            let share = self.share_of(budget);
            if share == budget
                || share >= SHARE_BLOCKS * block && self.fs().cache_bytes.get() + block <= share
            {
                return false;
            }
            let none = share < SHARE_BLOCKS * block || turn < SHARE_TURNS;
            if none || !walk {
                turns.set(turn % SHARE_TURNS);
            }
            none
        };
        // The store's own budget grows first where the memory has the room.
        if self.whole_budget() == 0 || !short() || self.grow_auto_budget() && !short() {
            return false;
        }
        if !self.cache_binds() {
            self.bind_cache();
        }
        true
    }

    /// `short_of_room` asked again for a block walked for want of room: by a
    /// caller's handle at one walk in `SHARE_TURNS`, which the sum over the
    /// handles is made at. The build that takes the room asks as any build
    /// does, so the turn it was given at is left for it: an ask of the turn
    /// after would refuse it. The writer has no share, and counts no turn.
    pub(super) fn room_now(&self) -> bool {
        if self.counted {
            let turn = self.fs().short_turns.get() + 1;
            self.fs().short_turns.set(turn);
            if turn < SHARE_TURNS {
                return false;
            }
        }
        !self.short_of_room()
    }

    /// Whether a block about to be built is walked from its sources
    /// instead: a caller's handle with no room of its share (`no_room`),
    /// the writer past what may stand beside the forms pins hold
    /// (`held_forms_past`).
    pub(super) fn short_of_room(&self) -> bool {
        if self.counted {
            self.no_room()
        } else {
            self.slot.is_none() && self.held_forms_past()
        }
    }

    /// Whether an engine's handle's cache is within the budget given, or the
    /// store's own, or what a stated memory has granted of it: the common
    /// case of every question of the budget, answered without what the
    /// handle's has grown to. A caller's asks its share.
    #[inline(always)]
    pub(super) fn cache_within_own(&self) -> bool {
        if self.counted {
            return false;
        }
        let (own, bytes) = (self.cache_own(), self.shared.own());
        let beside = bytes.forms_beside(own);
        if self.opts.memory_budget.is_some() {
            return bytes.within_grant(own, beside);
        }
        self.fs().cache_bytes.get() + beside <= own
    }

    /// The store's own budget for the block cache, before it has grown: the
    /// one given, or an eighth of the memory.
    #[inline(always)]
    pub(super) fn cache_own(&self) -> usize {
        match self.opts.scan_cache_bytes {
            0 => self.shared.auto_cache_bytes.load(AtomicOrdering::Relaxed),
            given => given,
        }
    }

    /// What the other callers' handles hold in built blocks, bytes; and to a
    /// handle of the engine's, whose forms are not shed on the callers'
    /// account, the canonical forms beside its cache
    /// (`StoreBytes::forms_beside`).
    pub(super) fn others_bytes(&self) -> usize {
        if !self.counted {
            return self.shared.own().forms_beside(self.cache_own());
        }
        self.shared
            .own()
            .handles
            .load(AtomicOrdering::Relaxed)
            .saturating_sub(self.fs().cache_bytes.get())
    }

    /// The bytes of this handle's built blocks, and with them the store's
    /// count of them, the callers' handles' or the engine's
    /// (`StoreBytes::handles`, `StoreBytes::writers`): moved where a form is
    /// built, grown or shed, never by a walk.
    #[inline(never)]
    pub(super) fn set_cache_bytes(&self, now: usize) {
        let was = self.fs().cache_bytes.replace(now);
        if now != was {
            let own = self.shared.own();
            let of = if self.counted {
                &own.handles
            } else {
                &own.writers
            };
            // One add of the difference, which wraps where it is a loss.
            of.fetch_add(now.wrapping_sub(was), AtomicOrdering::Relaxed);
            if self.fs().auto_grown.get() > 0 {
                self.unfilled_moved();
            }
        }
    }

    /// This cache granted to hold `bytes`, or with zero no more than the
    /// store's own budget: what it lacks of them is out of every other
    /// cache's room until it holds them or is granted less.
    pub(super) fn grant_to(&self, bytes: usize) {
        self.fs().granted_to.set(bytes);
        self.unfilled_moved();
    }

    /// The store's sum brought to what this cache lacks of its grant, or,
    /// of the writer's, the budget as it is said to every other thread.
    #[cold]
    #[inline(never)]
    fn unfilled_moved(&self) {
        let fs = self.fs();
        let own = self.shared.auto_cache_bytes.load(AtomicOrdering::Relaxed);
        let of = |grown: usize| {
            let grown = grown_under(own, fs.auto_own.get(), grown);
            grown.saturating_sub(fs.auto_cut.get())
        };
        if !self.counted {
            let grown = of(fs.auto_grown.get());
            let said = &self.shared.own().writer_grown;
            if said.load(AtomicOrdering::Relaxed) != grown {
                said.store(grown, AtomicOrdering::Release);
            }
            return;
        }
        let to = of(fs.granted_to.get());
        let now = to.saturating_sub(fs.cache_bytes.get());
        let was = fs.unfilled.replace(now);
        if now != was {
            // One add of the difference, which wraps where it is a loss.
            self.shared
                .own()
                .handles_unfilled
                .fetch_add(now.wrapping_sub(was), AtomicOrdering::AcqRel);
        }
    }

    /// The page cache's budget a block cache's grants are made from
    /// (`cache_page_budget`), less what the other caches were granted and
    /// have not filled: read first, so that what is filled between the two
    /// readings is in both and never in neither. Two caches that ask at one
    /// time miss each other's step and no more, since the next step of
    /// either reads it.
    #[cold]
    #[inline(never)]
    pub(super) fn grant_page_budget(&self) -> Option<u64> {
        Some(self.grant_page_budget_of(self.cache_page_budget()?))
    }

    fn grant_page_budget_of(&self, page: u64) -> u64 {
        let own = self.shared.own();
        let others = if self.counted {
            own.unfilled().saturating_sub(self.fs().unfilled.get())
        } else {
            own.handles_unfilled.load(AtomicOrdering::Acquire)
        };
        page.saturating_sub(others as u64)
    }

    /// The look at a budget grown past the store's own with no grant of the
    /// records' place, at most once a `SETTLE_ROOM_PERIOD`: what the tables,
    /// the forms pins keep and every other owner came to hold since it grew
    /// is out of the memory as it is read now, and the budget is held to
    /// that (`hold_grown`). A test's budget is no reading.
    #[cold]
    #[inline(never)]
    fn hold_grown_look(&self) {
        if self.opts.inject().and_then(|i| i.budget()).is_some() {
            return;
        }
        let now = std::time::Instant::now();
        let looked = self.fs().credit_looked.get();
        if looked.is_some_and(|t| now.duration_since(t) < SETTLE_ROOM_PERIOD) {
            return;
        }
        self.fs().credit_looked.set(self.looked_at(now));
        if let Some(b) = self.shared.budget(&self.opts) {
            self.hold_grown(&b);
        }
    }

    /// A grown budget held to the reading `b`: down by what the memory is
    /// short (`zselect::Budget::short`), at once and to the store's own at
    /// the least, and up again by steps into the room it grows into
    /// (`grow_auto_budget`), to where it was.
    pub(super) fn hold_grown(&self, b: &zselect::Budget) {
        let fs = self.fs();
        let own = self.shared.auto_cache_bytes.load(AtomicOrdering::Relaxed);
        let most = grown_under(own, fs.auto_own.get(), fs.auto_grown.get()).saturating_sub(own);
        let promised = self.shared.own().unfilled();
        let short = usize::try_from(b.short(promised as u64)).unwrap_or(usize::MAX);
        let cut = fs.auto_cut.get();
        let next = if short > 0 {
            cut.saturating_add(short).min(most)
        } else if cut > 0 {
            let page = self.grant_page_budget_of(self.page_budget_of(b));
            let room = u64::try_from(self.settle_room_bytes(page)).unwrap_or(0);
            let step = zselect::grow_step(page, own as u64).min(room);
            cut.saturating_sub(usize::try_from(step).unwrap_or(usize::MAX))
        } else {
            return;
        };
        fs.auto_cut.set(next);
        let [cuts, returned] = &self.shared.cache_cuts;
        if next > cut {
            cuts.fetch_add(1, AtomicOrdering::Relaxed);
        } else if next == 0 && cut > 0 {
            returned.fetch_add(1, AtomicOrdering::Relaxed);
        }
        self.unfilled_moved();
        if next > cut && !self.counted {
            self.drop_ahead_past();
        }
    }

    /// The forms the builder ahead has made and nobody has taken dropped,
    /// where a cut leaves the writer's budget under them and its cache: a
    /// settle would shed the forms the scans used for ones no scan has. The
    /// builder reads the budget at its next batch, and makes no more than it
    /// leaves.
    #[cold]
    #[inline(never)]
    fn drop_ahead_past(&self) {
        let held = self.fs().cache_bytes.get() + self.others_bytes();
        if held <= self.whole_budget() {
            return;
        }
        if let Some(a) = self.fs().ahead.borrow().as_ref() {
            while a.rx.try_recv().is_ok() {}
        }
    }

    /// The page cache's budget as the cache's room is reckoned from it: a
    /// test's where one has set it, and the memory's less what the store
    /// holds (`Shared::budget`), and of one the caller stated what the
    /// others are promised of it.
    pub(super) fn cache_page_budget(&self) -> Option<u64> {
        if let Some(seam) = self.opts.inject().and_then(|i| i.budget()) {
            return Some(seam);
        }
        Some(self.page_budget_of(&self.shared.budget(&self.opts)?))
    }

    /// `cache_page_budget`, of a reading.
    fn page_budget_of(&self, b: &zselect::Budget) -> u64 {
        let promised = match self.opts.memory_budget {
            Some(_) => self.shared.own().promised(self.threshold_for(false)),
            None => 0,
        };
        b.budget.saturating_sub(promised)
    }

    /// Whether the cache, past the store's own budget and unable to grow
    /// into more (`grow_auto_budget`), has just been bound to it
    /// (`bind_cache`): the question whoever is about to grow the cache by
    /// a build asks, the fill at each block and the settle before it
    /// converts a form. False under a budget given, which binds from the
    /// start, and under none.
    pub(super) fn cache_over_binds(&self) -> bool {
        if self.cache_within_own() {
            return false;
        }
        let budget = self.cache_budget();
        if budget > 0
            && !self.cache_binds()
            && self.fs().cache_bytes.get() > budget
            && !self.grow_auto_budget()
        {
            self.bind_cache();
            return true;
        }
        false
    }

    /// Whether the store's own budget follows the room the memory leaves
    /// (`Options::scan_cache_auto_room`): one the caller gave does not, nor
    /// an automatic one of so many bytes but under a test's budget.
    fn auto_budget_grows(&self) -> bool {
        let own = self.shared.auto_cache_bytes.load(AtomicOrdering::Relaxed);
        let seam = || self.opts.inject().and_then(|i| i.budget()).is_some();
        self.opts.scan_cache_auto_room()
            && self.opts.scan_cache_bytes == 0
            && own > 0
            && (self.opts.scan_cache_auto_bytes() == 0 || seam())
    }

    /// Where the cache has passed the store's own budget: the room the
    /// partitions leave of the page cache's budget given to it, so the
    /// budget holds the cache and what it may grow into, and true where it
    /// grew (`Options::scan_cache_auto_room`). The page cache's budget
    /// counts the process's anonymous memory, or of memory the caller
    /// stated what the store holds (`cache_page_budget`), this cache with
    /// it, so the room shrinks as the cache takes it, and it is taken by
    /// steps (`grow_step`), the room read again at each: a fill builds a
    /// cache's forms within one commit, faster than any other owner is
    /// read, and a whole room given at once was spent beside whatever came
    /// to stand in it meanwhile. Under an eighth of the budget
    /// it already allows, the budget binds as it did, since a smaller step
    /// would read the group's files at every few builds.
    pub(super) fn grow_auto_budget(&self) -> bool {
        let own = self.shared.auto_cache_bytes.load(AtomicOrdering::Relaxed);
        if self.cache_binds() || !self.auto_budget_grows() {
            return false;
        }
        let Some(page_cache) = self.grant_page_budget() else {
            return false;
        };
        let room = self.settle_room_bytes(page_cache);
        let now = self.cache_budget();
        if room <= 0 || (room as u64) < (now as u64) / 8 {
            return self.grant_copies(page_cache, now);
        }
        let step = zselect::grow_step(page_cache, own as u64).min(room as u64);
        let grown = self
            .fs()
            .cache_bytes
            .get()
            .saturating_add(usize::try_from(step).unwrap_or(usize::MAX));
        if grown <= now {
            return false;
        }
        self.fs().auto_cut.set(0);
        let mine = grown;
        // The store's budget, of which this handle has what the others
        // leave (`cache_budget`).
        let grown = grown.saturating_add(self.others_bytes());
        // A growth into the room beside the raw form is the budget a
        // grant returns to, where one stands.
        if self.fs().auto_credit.get() {
            self.fs().auto_base.set(grown);
        }
        self.fs().auto_grown.set(grown);
        self.fs()
            .auto_own
            .set(self.shared.auto_cache_bytes.load(AtomicOrdering::Relaxed));
        self.grant_to(mine);
        self.shared
            .cache_growths
            .fetch_add(1, AtomicOrdering::Relaxed);
        true
    }

    /// The cache granted the raw records' place, where there is no room
    /// for it beside them (`Options::scan_cache_copies_fit`): true where
    /// the budget grew. A block's copy stands in for its records for every
    /// scan, so a store no point read is near needs one of the two and the
    /// room that reserves both binds a cache the bound could hold whole.
    /// The place is what the bound leaves the cache once the unserved
    /// partitions' key sections are given up (`copies_place`), and it is
    /// granted where a copy of every block of those partitions fits in it,
    /// since a cache that fills it short of that leaves the blocks it does
    /// not hold no page for their records. `now` is the budget crossed,
    /// which a grant taken back returns to.
    pub(super) fn grant_copies(&self, page_cache: u64, now: usize) -> bool {
        // Memory files' pages are no place: the kernel takes none back.
        if !self.opts.scan_cache_copies_fit()
            || self.shared.mem_files().is_some()
            || !self.shared.points_far.load(AtomicOrdering::Acquire)
        {
            return false;
        }
        let (place, copies) = self.copies_place(page_cache);
        if copies == 0 || copies > place || place <= now as u64 {
            return false;
        }
        let Ok(place) = usize::try_from(place) else {
            return false;
        };
        // By steps, as the room is given (`grow_auto_budget`).
        let own = self.shared.auto_cache_bytes.load(AtomicOrdering::Relaxed);
        let step = zselect::grow_step(page_cache, own as u64);
        let step = usize::try_from(step).unwrap_or(usize::MAX);
        let cache = self.fs().cache_bytes.get().max(now);
        let place = place.min(cache.saturating_add(step));
        let before = self.whole_budget();
        self.fs().auto_cut.set(0);
        let mine = place;
        // The store's budget, of which this handle has what the others
        // leave (`share_of`).
        let place = place.saturating_add(self.others_bytes());
        let fs = self.fs();
        // The whole budget, as the grant is: a share is of it.
        let own = self.shared.auto_cache_bytes.load(AtomicOrdering::Relaxed);
        let base = if fs.auto_credit.get() {
            grown_under(own, fs.auto_own.get(), fs.auto_base.get())
        } else {
            before
        };
        if !fs.auto_credit.replace(true) {
            self.shared
                .copies_stand
                .fetch_add(1, AtomicOrdering::Release);
            self.shared
                .cache_copies_grants
                .fetch_add(1, AtomicOrdering::Relaxed);
        }
        fs.auto_base.set(base);
        fs.auto_grown.set(place);
        fs.auto_own.set(own);
        self.grant_to(mine);
        true
    }

    /// This handle's grant of the records' place given back, and whether it
    /// had one: the budget is what it was before it, and the store counts
    /// one fewer (`Shared::copies_stand`).
    pub(super) fn give_copies_back(&self) -> bool {
        let fs = self.fs();
        let had = fs.auto_credit.replace(false);
        if had {
            fs.auto_grown.set(fs.auto_base.get());
            let base = fs.auto_base.get().saturating_sub(self.others_bytes());
            self.grant_to(base.min(fs.granted_to.get()));
            self.shared
                .copies_stand
                .fetch_sub(1, AtomicOrdering::Release);
        }
        had
    }

    /// The look at a budget past the store's own, at the commit's
    /// maintenance, or at a scan of a caller's handle that finds the log
    /// or the state moved, and only while one stands: what it has grown to
    /// (`hold_grown_look`), or a grant of the records' place
    /// (`Options::scan_cache_copies_fit`). Of the second, a point read come near takes the
    /// grant back: the budget is what it was before it. Otherwise the grant
    /// is held to the place as it stands (`hold_copies_place`), the page
    /// cache's budget read at most once a `SETTLE_ROOM_PERIOD` -- the seam's
    /// where a test has set one, as the growth reads it. Either way a cache
    /// left over its budget is brought to it by the settle that follows the
    /// look, whose patches shed to the budget while it has not bound
    /// (`patch_block`), and bind it there. And a budget that has bound is
    /// looked at for whether what bound it still stands (`bound_look`).
    pub(super) fn hold_budget_look(&self) {
        let fs = self.fs();
        if fs.cache_bound.get() {
            self.bound_look();
        }
        if !fs.auto_credit.get() {
            if fs.auto_grown.get() > 0 {
                self.hold_grown_look();
            }
            return;
        }
        if !self.shared.points_far.load(AtomicOrdering::Acquire) {
            self.give_copies_back();
            self.shared
                .cache_copies_revokes
                .fetch_add(1, AtomicOrdering::Relaxed);
        } else {
            let now = std::time::Instant::now();
            if fs
                .credit_looked
                .get()
                .is_none_or(|t| now.duration_since(t) >= SETTLE_ROOM_PERIOD)
            {
                fs.credit_looked.set(self.looked_at(now));
                if let Some(b) = self.grant_page_budget() {
                    self.hold_copies_place(b);
                }
            }
        }
    }

    /// A grant of the records' place held to the place as it stands
    /// (`Options::scan_cache_copies_fit`), wherever the page cache's budget
    /// is read again (`hold_budget_look`): the budget is the place under that
    /// reading, never under what it was before the grant. The place is a
    /// function of the process's other anonymous memory, which a burst's
    /// frozen tables move by a hundred megabytes, and the raw form a grant
    /// gives up was the pages the kernel could take when they came: a
    /// cache past its place is shed to it by the look, where the budget
    /// binds.
    pub(super) fn hold_copies_place(&self, page_cache: u64) {
        let fs = self.fs();
        if !fs.auto_credit.get() {
            return;
        }
        let (place, _) = self.copies_place(page_cache);
        // And what the other handles hold, which this one's share leaves
        // out, as where it was granted. The place is read of the room as it
        // is, and kept as of the one the grant was made in, which it is
        // answered under (`grown_under`).
        let own = self.shared.auto_cache_bytes.load(AtomicOrdering::Relaxed);
        let was = fs.auto_own.get();
        let place = usize::try_from(place)
            .unwrap_or(usize::MAX)
            .saturating_add(self.others_bytes())
            .max(grown_under(own, was, fs.auto_base.get()));
        // Up to it by a step of what the cache holds, as it was granted, and
        // down to it at once.
        let step = zselect::grow_step(page_cache, own as u64);
        let step = usize::try_from(step).unwrap_or(usize::MAX);
        let mine = fs.cache_bytes.get().saturating_add(step);
        let next = mine.saturating_add(self.others_bytes());
        let place = place.min(next.max(grown_under(own, was, fs.auto_grown.get())));
        let lost = lost_since(own, was);
        fs.auto_grown.set(place.saturating_add(lost));
        let mine = place.saturating_sub(self.others_bytes());
        self.grant_to(mine.saturating_add(lost));
    }

    /// What the bound leaves the block cache once the raw records are
    /// given up, bytes, and what a copy of every block they hold comes to:
    /// the page cache's budget with the cache it already counts -- the
    /// limit less the margin and the process's other anonymous memory --
    /// less each served partition's form file, with its key section and
    /// ordered index where they are kept beside it, and each unserved
    /// partition's ordered index, which a scan's start seeks whatever
    /// holds its blocks. A copy holds its block's keys and values and an
    /// entry a record (`CachedBlock`), so an unserved partition's copies
    /// are its record region and `COPY_ENTRY_BYTES` a key.
    pub(super) fn copies_place(&self, page_cache: u64) -> (u64, u64) {
        let np = self.segs().partition_point(|s| s.level > 0);
        let (mut need, mut copies) = (0u64, 0u64);
        for s in &self.segs()[..np] {
            match s.z.get() {
                Some(z) => {
                    need += z.file_bytes();
                    if !self.opts.zpages_drop_raw {
                        need += s.blob.index_bytes() as u64 + s.ord.file_bytes();
                    }
                }
                None => {
                    need += s.ord.file_bytes();
                    copies += s.foot().1 + COPY_ENTRY_BYTES * s.blob.keys() as u64;
                }
            }
        }
        let place = page_cache
            .saturating_add(self.fs().cache_bytes.get() as u64)
            .saturating_sub(need);
        (place, copies)
    }

    /// Whether the budget is kept: a budget given from the start, the
    /// store's own while it is bound.
    pub(super) fn cache_binds(&self) -> bool {
        self.opts.scan_cache_bytes > 0 || self.fs().cache_bound.get()
    }

    /// Whether forms are built and grown to fit: `forms_to_fit`, or the
    /// store's own budget while it is bound.
    pub(super) fn fits(&self) -> bool {
        self.opts.forms_to_fit || self.fs().cache_bound.get() || self.fits_short()
    }

    /// Whether the forms are fitted with their three parts for want of
    /// memory (`Options::forms_fit_when_short`).
    pub(super) fn fits_short(&self) -> bool {
        self.opts.forms_fit_when_short && self.shared.forms_short.load(AtomicOrdering::Relaxed)
    }

    /// The store's own budget bound, where the cache has passed it: the
    /// tables' claim to completeness dropped, since a shed leaves a block
    /// with no form, and kept until the memory leaves room for what the
    /// cache holds now (`unbind_for_room`).
    ///
    /// The writer's bound within its whole budget, by the forms that stand
    /// beside it, is bound for as long as any do (`unbind_cache`).
    pub(super) fn bind_cache(&self) {
        let fs = self.fs();
        if fs.cache_bound.replace(true) {
            return;
        }
        let within = !self.counted && fs.cache_bytes.get() <= self.whole_budget();
        fs.bound_beside.set(within);
        // What it holds, or the budget it could not pass where that is more:
        // a handle is bound by its part with nothing in its cache.
        fs.bound_at
            .set(fs.cache_bytes.get().max(self.cache_budget()));
        self.fs().tables_complete.set(false);
        // The writer's tables hold no form for what they shed from here
        // (`Maint::forms_uncovered`); a handle's cache is
        // its own and says nothing of them.
        if self.slot.is_none() {
            self.shared
                .cache_bound_any
                .store(true, AtomicOrdering::Release);
        }
        self.shared
            .cache_bindings
            .fetch_add(1, AtomicOrdering::Relaxed);
    }

    /// Whether what bound the budget still stands: the forms beside the
    /// cache, or a memory with no room for what the cache held.
    #[cold]
    #[inline(never)]
    pub(super) fn bound_look(&self) {
        if self.fs().bound_beside.get() {
            self.unbind_cache();
        } else if self.auto_budget_grows() {
            self.unbind_for_room();
        }
    }

    /// A budget bound by what stood beside the cache (`bind_cache`) free
    /// again where nothing does: the next fill completes the tables.
    fn unbind_cache(&self) {
        if self.others_bytes() > 0 {
            return;
        }
        self.fs().bound_beside.set(false);
        self.free_bound();
    }

    /// A budget the memory bound, free again where the memory leaves room
    /// for what the cache held as it bound and a quarter: with less, the
    /// fill that follows would bind it at the same place. Read at most once
    /// a `SETTLE_ROOM_PERIOD` of its own, whatever the look at a budget
    /// grown has read (`hold_grown_look`); a test's budget at every look.
    fn unbind_for_room(&self) {
        let fs = self.fs();
        if self.opts.inject().and_then(|i| i.budget()).is_none() {
            let now = std::time::Instant::now();
            let looked = fs.bound_looked.get();
            if looked.is_some_and(|t| now.duration_since(t) < SETTLE_ROOM_PERIOD) {
                return;
            }
            fs.bound_looked.set(self.looked_at(now));
        }
        let Some(page_cache) = self.grant_page_budget() else {
            return;
        };
        // What it holds is out of the budget read.
        let budget = page_cache.saturating_add(fs.cache_bytes.get() as u64);
        let at = fs.bound_at.get();
        if self.settle_room_bytes(budget) >= (at + at / 4) as i64 {
            self.free_bound();
        }
    }

    fn free_bound(&self) {
        self.fs().cache_bound.set(false);
        if self.slot.is_none() {
            self.shared
                .cache_bound_any
                .store(false, AtomicOrdering::Release);
        }
    }

    /// What the budget counts a form as: what it holds, or with
    /// `Options::forms_to_fit` or the store's own budget what its buffers
    /// cost (`Options::counts_capacity`).
    pub(super) fn fbytes(&self, c: &Cached) -> usize {
        if self.opts.counts_capacity() {
            c.cap_bytes()
        } else {
            c.bytes()
        }
    }

    /// Block `b` of partition `p` built or patched since the last publish,
    /// which goes over the blocks marked and no others.
    pub(super) fn mark_dirty(&self, p: usize, b: usize, table: &mut BlockTable) {
        if !std::mem::replace(&mut table.dirty[b], true) {
            self.fs()
                .dirty_blocks
                .borrow_mut()
                .push((p as u32, b as u32));
        }
        self.fs().dirty_any.set(true);
    }

    pub(super) fn list_built(&self, p: usize, b: usize, table: &mut BlockTable) {
        let bytes = table.slots[b].as_ref().map_or(0, |c| self.fbytes(c));
        self.list_built_bytes(p, b, table, bytes);
    }

    /// `list_built` for a form whose size is known already. One that holds
    /// nothing yet, a wide one made with no key filed, is on the list once
    /// a scan sorts a key into it (`scan_blocks`): the list is what a form
    /// is let go from, and what a carry of the tables counts by
    /// (`carry_tables`).
    pub(super) fn list_built_bytes(
        &self,
        p: usize,
        b: usize,
        table: &mut BlockTable,
        bytes: usize,
    ) {
        if self.opts.commit_forms() && self.slot.is_none() {
            self.mark_dirty(p, b, table);
        }
        self.set_cache_bytes(self.fs().cache_bytes.get() + bytes);
        if bytes > 0 {
            let mut built = self.fs().built.borrow_mut();
            table.listed[b] = built.len() as u32;
            built.push((p as u32, b as u32));
        }
    }

    /// A block leaves the cache: its bytes leave the count and its place in
    /// the list goes to the last listed block, whose table is `table` when it
    /// is the one in hand and borrowed otherwise.
    pub(super) fn unlist(&self, p: usize, b: usize, table: &mut BlockTable) -> usize {
        self.unlist_as(p, b, table, true)
    }

    /// `unlist`, with the marker published for the block or, for a test
    /// that builds the state a drop into a replaced state leaves
    /// (`forget_form_unretracted`), not.
    #[inline(never)]
    pub(super) fn unlist_as(
        &self,
        p: usize,
        b: usize,
        table: &mut BlockTable,
        retract: bool,
    ) -> usize {
        self.unlist_kept(p, b, table, retract)
            .map_or(0, |(_, bytes)| bytes)
    }

    /// Whether a batch that wrote a key of block `b` was taken out of the
    /// live table since this handle read its log, or one is being taken out:
    /// where the block's form holds what its sources no longer do. The upkeep
    /// files a batch while its commit syncs, and a sync that fails puts the
    /// batch's heads back and logs its keys again (`MemTable::unlink_staged`),
    /// which the lone key's run in `patch_block` is excused for by its head.
    ///
    /// No read takes such a form. It is published at the batch's own
    /// position, past every commit before the batch and short of the keys
    /// logged again: a handle takes the forms at its own position alone
    /// (`scan_blocks`) and none published past it (`canonical`), a snapshot
    /// none published past its own (`adopt_published`), and the writer has
    /// the upkeep home and reads the log first. Nor does a commit follow a
    /// sync that failed (`Db::sync_failed`). A checked build's, asked where
    /// the two differ.
    #[cfg(debug_assertions)]
    fn batch_dropped_in(&self, seg: &Seg, b: usize) -> bool {
        let mem = self.mem();
        // The word first: raised before a head moves, and lowered once the
        // position past the keys is said.
        if mem.dropping.load(AtomicOrdering::SeqCst) {
            return true;
        }
        let Ok((lo, hi)) = self.block_bounds(seg, b) else {
            return false;
        };
        let to = mem.put_back_to.load(AtomicOrdering::Acquire);
        (self.fs().log_seen.get()..to).any(|i| {
            let k = mem.key_of(mem.entry(mem.log_at(i).0));
            lo.as_deref().is_none_or(|lo| k >= lo) && hi.as_deref().is_none_or(|hi| k < hi)
        })
    }

    /// The form of block `b` unlisted for the copy that takes its place, and
    /// handed over where that is made from it, the overlay being no wider
    /// than one. Taken and not cloned before: a clone is one more owner, and
    /// `let_go` counts a form that others own.
    #[inline(never)]
    fn unlist_to_copy(
        &self,
        p: usize,
        b: usize,
        table: &mut BlockTable,
    ) -> Option<std::sync::Arc<Cached>> {
        let narrow = BuildCtx::overlay_count(table, b) <= WIDE;
        let (form, _) = self.unlist_kept(p, b, table, true)?;
        narrow.then_some(form)
    }

    /// `unlist_as`, and the form with its bytes.
    #[inline(always)]
    fn unlist_kept(
        &self,
        p: usize,
        b: usize,
        table: &mut BlockTable,
        retract: bool,
    ) -> Option<(std::sync::Arc<Cached>, usize)> {
        let c = table.slots[b].take()?;
        let bytes = self.uncount(&c);
        if retract {
            self.let_go(p, b, &c, table);
        }
        self.note_freed(bytes);
        let at = std::mem::replace(&mut table.listed[b], u32::MAX);
        if at != u32::MAX {
            let mut built = self.fs().built.borrow_mut();
            let last = built.pop().expect("a listed block is in the list");
            if (at as usize) < built.len() {
                built[at as usize] = last;
                let (lp, lb) = (last.0 as usize, last.1 as usize);
                if lp == p {
                    table.listed[lb] = at;
                } else if let Some(t) = self.fs().tables.borrow()[lp].borrow_mut().as_mut() {
                    t.listed[lb] = at;
                }
            }
        }
        Some((c, bytes))
    }

    /// The writer's form of block `b` of partition `p` gone from `table`:
    /// what was published for the block is not the writer's to keep current
    /// any more, and a reader builds it for itself, in this state and in one
    /// a landing may have made of it already (`BlockTable::marked`); and a
    /// form a replaced state alone keeps is counted (`leave_form`): whoever
    /// calls holds no more of it than `form`, or it is counted as others'.
    fn let_go(&self, p: usize, b: usize, form: &std::sync::Arc<Cached>, table: &mut BlockTable) {
        if !self.opts.commit_forms() || self.slot.is_some() {
            return;
        }
        if std::sync::Arc::strong_count(form) > 1 && !matches!(**form, Cached::Clean) {
            self.leave_form(p, b, form);
        }
        table.marked[b] = true;
        self.publish_marker(p, b);
    }

    /// Bring the cache under its budget by shedding built blocks: of eight
    /// drawn at random from the list of built blocks, the one walked longest
    /// ago, again until under. `cur` is the partition whose table the caller
    /// holds, reached through `table` rather than borrowed again, and `keep`
    /// the block it is about to walk, never shed: a budget below one block
    /// holds that block.
    pub(super) fn shed(&self, cur: usize, keep: usize, table: &mut BlockTable) {
        if self.cache_within_own() {
            return;
        }
        let mut budget = self.cache_budget();
        if budget == 0 || self.fs().cache_bytes.get() <= budget {
            return;
        }
        if !self.cache_binds() {
            if self.grow_auto_budget() {
                budget = self.cache_budget();
                if self.fs().cache_bytes.get() <= budget {
                    return;
                }
            }
            self.bind_cache();
        }
        let tick = self.fs().scan_tick.get();
        while self.fs().cache_bytes.get() > budget {
            let mut best: Option<(usize, usize, u32)> = None;
            {
                let built = self.fs().built.borrow();
                if built.is_empty() {
                    break;
                }
                for _ in 0..8 {
                    let mut x = self.fs().shed_seed.get();
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    self.fs().shed_seed.set(x);
                    let (p, b) = built[(x as usize) % built.len()];
                    let (p, b) = (p as usize, b as usize);
                    if p == cur && b == keep {
                        continue;
                    }
                    let touched = if p == cur {
                        table.touched[b]
                    } else {
                        match self.fs().tables.borrow()[p].borrow().as_ref() {
                            Some(t) => t.touched[b],
                            None => continue,
                        }
                    };
                    let age = tick.wrapping_sub(touched);
                    if best.is_none_or(|(_, _, a)| age > a) {
                        best = Some((p, b, age));
                    }
                }
            }
            let Some((p, b, _)) = best else { break };
            self.fs().sheds.set(self.fs().sheds.get() + 1);
            if p == cur {
                // Each draw takes a form off the list, or the loop has no end
                // where what is left is `keep`.
                debug_assert!(table.slots[b].is_some(), "a form listed");
                if self.unlist_kept(p, b, table, true).is_none() {
                    break;
                }
            } else {
                // The other table's borrow must end before `unlist`
                // borrows a third table to fix the moved entry, so the
                // block is taken out through a short borrow of its own.
                let tables = self.fs().tables.borrow();
                let mut held = tables[p].borrow_mut();
                let Some(t) = held.as_mut() else { break };
                if t.slots[b].is_none() {
                    break;
                }
                let c = t.slots[b].take().expect("checked");
                // What was published for the block goes with it, as it
                // does from the table in hand (`unlist`), whatever else is
                // set: a form left in the state is one a reader's handle
                // takes as the block, current to nothing the writer files
                // from here, and the first write into the block trips the
                // check in `settle_each` that a block the writer holds no
                // form for has none published. This branch once took the
                // slot and the bytes and nothing else, so a budget alone
                // left the form standing.
                let bytes = self.uncount(&c);
                self.let_go(p, b, &c, t);
                self.note_freed(bytes);
                let at = std::mem::replace(&mut t.listed[b], u32::MAX);
                drop(held);
                if at != u32::MAX {
                    let mut built = self.fs().built.borrow_mut();
                    let last = built.pop().expect("a listed block is in the list");
                    if (at as usize) < built.len() {
                        built[at as usize] = last;
                        let (lp, lb) = (last.0 as usize, last.1 as usize);
                        if lp == cur {
                            table.listed[lb] = at;
                        } else if let Some(t) = self.fs().tables.borrow()[lp].borrow_mut().as_mut()
                        {
                            t.listed[lb] = at;
                        }
                    }
                }
            }
        }
    }

    /// The writes since the last scan on the block path, settled:
    /// each distinct key's block dropped from the cache, and a key created
    /// since the snapshot filed under its block when its partition has a
    /// table. The keys are sorted by arena offset so a key written many
    /// times costs one seek, the created one's record first so the flag
    /// survives the fold.
    pub(super) fn settle_pending(&self) -> Result<()> {
        self.fs().settle_blocks.borrow_mut().clear();
        // The writes read from tables frozen since, first: each through
        // the table it was read from, which a freeze or a landing has
        // taken out of the live slot but not out of the sources a patch
        // resolves its run from.
        // Every one of them before any of the live table's, on every pass:
        // a patch writes a masked key's run from the one chain its write is
        // in, so a key written in both tables reads as the table settled
        // last wrote it.
        let carried = std::mem::take(&mut *self.fs().pending_frozen.borrow_mut());
        for (table, writes) in carried {
            if let Err(e) = self.settle_each(&writes, &table) {
                self.drop_blocks_for(2);
                return Err(e);
            }
            if self.abandon_pending() {
                return Ok(());
            }
        }
        let mut pending = std::mem::take(&mut *self.fs().pending.borrow_mut());
        if pending.is_empty() {
            return Ok(());
        }
        // The writes off the log and in no form yet.
        #[cfg(test)]
        if self.understudy {
            self.shared.panics_here(PANIC_SETTLE);
        }
        // Grouped by key with the write that created it first: that one
        // files the key into its block's list and the rest are skipped as
        // duplicates, so the order is a correctness order. One integer key,
        // since a tuple compared through a closure was a quarter of a settle.
        // A write that could not be settled leaves the block it landed in
        // stale, so an error drops every table rather than leave one.
        let settled = self.settle_each(&pending, self.mem());
        if settled.is_err() {
            self.drop_blocks_for(2);
        }
        pending.clear();
        *self.fs().pending.borrow_mut() = pending;
        settled
    }

    /// A settle for a caller's handle whose resolves wait for the device is
    /// one out of core, whatever the gate says yet: it takes the bound
    /// (`HANDLE_EXACT_MOST`) once its thread has faulted
    /// `HANDLE_FAULTS_MOST` times since its first look.
    #[inline(never)]
    fn resolves_fault(&self, first: &mut Option<u64>) {
        if self.fs().exact_left.get() != u32::MAX {
            return;
        }
        let now = zfile::thread_major_faults();
        #[cfg(test)]
        let now = Some(now.unwrap_or(0) + super::handle_settles::faults_added());
        match (*first, now) {
            (Some(a), Some(b)) if b.saturating_sub(a) >= HANDLE_FAULTS_MOST => {
                self.fs().exact_left.set(HANDLE_EXACT_MOST);
            }
            (None, _) => *first = now,
            _ => {}
        }
    }

    /// `pending` settled, its keys in `src`'s arena: the live table's, or
    /// a table frozen since they were read from its log, whose writes
    /// name no live entry (`settle_pending`).
    pub(super) fn settle_each(
        &self,
        pending: &[(u32, u32, bool, u32)],
        src: &MemTable,
    ) -> Result<()> {
        if pending.is_empty() {
            return Ok(());
        }
        #[cfg(test)]
        if SETTLE_FAILS.take() {
            self.fs().abandoned.set(self.shared.scans_all());
            return Err(err("injected: a settle given up failed"));
        }
        let np = self.segs().partition_point(|s| s.level > 0);
        // Resolved first, applied in the partition's order. A write's
        // position is one seek, but applying it reads the partition's
        // record at that position and the block's own buffers, and in
        // the log's order those are one cold line each per write: about
        // half of a settle waited on `Blob::key_at`. Sorted by position
        // the reads run through the partition once, the way a B-tree
        // applies a batch.
        //
        // And resolved in key order: the keys' first sixteen bytes read in
        // the log's order, which is the arena's, so those reads stream,
        // and the batch sorted by them stably -- it arrives sorted by the
        // key's arena offset with the write that created a key first
        // (`settle_pending`), so equal keys stay adjacent in that order
        // and the duplicate skip below holds. Each resolve is then a seek
        // from the rank the key before it resolved to, over heads that
        // seek left warm, where a seek from the top read a cold stride of
        // heads a key: in arrival order the resolve was a quarter of the
        // upkeep thread's time over a dense burst, as much as the splices
        // (`OrdIndex::seek_exact_from`).
        let mut keyed: Vec<(u64, u64, u32)> = Vec::with_capacity(pending.len());
        for (i, &(off, len, _, _)) in pending.iter().enumerate() {
            let (a, b) = key_prefix(src.key_at(off, len));
            keyed.push((a, b, i as u32));
        }
        let mut scratch = Vec::new();
        radix_by_prefix(&mut keyed, &mut scratch);
        // The batch arrives in the log's order, and the sort above is stable, so
        // a key's writes are adjacent unless another key shares its prefix
        // words: a run of equal words holding more than one key is grouped
        // by key, each key's writes in the order they came. The suite's
        // keys are sixteen bytes, so no two of its keys tie.
        {
            let slot_of = |k: &(u64, u64, u32)| pending[k.2 as usize].3;
            let mut i = 0usize;
            while i + 1 < keyed.len() {
                let words = (keyed[i].0, keyed[i].1);
                if (keyed[i + 1].0, keyed[i + 1].1) != words {
                    i += 1;
                    continue;
                }
                let mut j = i + 2;
                while j < keyed.len() && (keyed[j].0, keyed[j].1) == words {
                    j += 1;
                }
                let first = slot_of(&keyed[i]);
                if keyed[i + 1..j].iter().any(|k| slot_of(k) != first) {
                    keyed[i..j].sort_by_key(slot_of);
                }
                i = j;
            }
        }
        // The writes in key order, gathered once: the loops below read a
        // key's write beside its prefix words where they took it from
        // `pending` by the index the sort carried, a load a key into a
        // list in arrival order.
        let sorted: Vec<(u32, u32, bool, u32)> =
            keyed.iter().map(|&(_, _, i)| pending[i as usize]).collect();
        self.shared
            .settle_gathered
            .fetch_add(sorted.len() as u64, AtomicOrdering::Relaxed);
        let write_at = |n: usize| -> (u32, u32, bool, u32) { sorted[n] };
        let mut last = u32::MAX;
        let mut at = 0usize;
        let mut floor = 0usize;
        // The fence entry the key before resolved to, for the lazy filing's
        // search from it (`ZFile::owner_span_from`); none across a change
        // of partition.
        let mut zhint = usize::MAX;
        let mut resolved: Vec<(u32, u32, u32, u32, u32, bool, u32)> =
            Vec::with_capacity(pending.len());
        let mut lazy_n = 0u64;
        // Out of core, the heads a resolve will seek asked for ahead of it
        // (`OrdIndex::willneed_heads`): a resolve is a seek over one stride
        // of a partition's heads, a page cold under a bound, and a burst's
        // batch resolved one fault at a time was the whole of the first
        // scan after it, ten to fourteen thousand faults in a row on one
        // thread. Two shapes, by the batch's density in the partition as
        // the pages its keys resolve to read it: dense, each key's page the
        // one before's or the next, and the asks are runs from the rank the
        // key resolved to, `SETTLE_RUN` heads at a time and `SETTLE_LEAD`
        // ahead, a compare a key and nothing more; sparse, and a cursor
        // `SETTLE_AHEAD` keys ahead asks each key's stride, found from the
        // top level in memory, which reads no page the batch will not. An
        // ask a key whatever the density cost a syscall a key, half a
        // second of the full rewrite's settles.
        let page = crate::bytes::os_page_size();
        let asking = out_of_core(&self.opts, self.shared.zgate.load()) && np > 0;
        // Per partition: the rank the asks have reached, the page of the
        // last resolve and whether the batch reads dense there; then the
        // sparse cursor's position in the batch and its partition.
        let mut frontier: Vec<usize> = if asking { vec![0; np] } else { Vec::new() };
        let mut last_page: Vec<usize> = if asking {
            vec![usize::MAX; np]
        } else {
            Vec::new()
        };
        let mut dense: Vec<bool> = if asking { vec![false; np] } else { Vec::new() };
        let (mut ahead, mut at_ahead) = (0usize, 0usize);
        // The raw resolves' strides, planned a few keys ahead
        // (`Options::settle_seek_ahead`): a cursor over the batch that
        // names each key's partition and its stride there from the top
        // level and asks the core for the stride's lines, the partition
        // and the plan kept for the key's own turn by its position in the
        // batch. The cursor skips what the loop skips, a key's writes
        // after its first, and steps from partition to partition as the
        // loop does, over the same keys in the same order, so the
        // partition it names is the one the loop would.
        let seek_ahead = self.opts.settle_seek_ahead.min(SETTLE_PLANS - 1);
        let mut plans: [(usize, usize, Option<crate::ordindex::SeekPlan>); SETTLE_PLANS] =
            [(usize::MAX, 0, None); SETTLE_PLANS];
        let (mut pre, mut at_pre, mut top_pre, mut slot_pre) = (0usize, 0usize, usize::MAX, last);
        let mut planned = 0u64;
        // The thread's major faults at the first look, a caller's handle's.
        let mut faults = None;
        for (n, &(ka, kb, _)) in keyed.iter().enumerate() {
            // A resolve out of core is a major fault a key: the ask to
            // give up is heard between them, not after the batch.
            #[cfg(test)]
            if n % 64 == 63 && self.understudy {
                Reader::upkeep_held(&self.shared, 16);
            }
            if n % 64 == 63 {
                if self.abandon_asked() {
                    return Ok(());
                }
                if self.slot.is_some() {
                    self.resolves_fault(&mut faults);
                }
            }
            if seek_ahead > 0 && np > 0 {
                while pre < keyed.len() && pre <= n + seek_ahead {
                    let (pa, pb, _) = keyed[pre];
                    let (off, len, _, slot) = write_at(pre);
                    plans[pre % SETTLE_PLANS] = (usize::MAX, 0, None);
                    if slot != slot_pre {
                        slot_pre = slot;
                        let mut short = [0u8; 16];
                        let k = settle_key(src, (pa, pb), (off, len), &mut short);
                        let was = at_pre;
                        at_pre = self.settle_partition(np, at_pre, k);
                        if at_pre != was {
                            top_pre = usize::MAX;
                        }
                        let plan = match self.segs()[..np].get(at_pre) {
                            Some(s) if self.zc(s).is_none() => s.ord.plan_seek(k, &mut top_pre),
                            _ => None,
                        };
                        plans[pre % SETTLE_PLANS] = (pre, at_pre, plan);
                    }
                    pre += 1;
                }
            }
            let (off, len, new, slot) = write_at(n);
            // A key's writes are adjacent here and skipped past the first,
            // by the slot: the offset is shared by the empty key and the
            // key created after it (`sync_log`).
            if slot == last {
                continue;
            }
            last = slot;
            let mut short = [0u8; 16];
            let key = settle_key(src, (ka, kb), (off, len), &mut short);
            // The partition holding the key: the one before's or a later
            // one in key order (`settle_partition`); the seek's floor and
            // the lazy filing's hint are the partition's.
            let was = at;
            let ahead_of = plans[n % SETTLE_PLANS];
            at = if ahead_of.0 == n {
                debug_assert_eq!(ahead_of.1, self.settle_partition(np, at, key));
                ahead_of.1
            } else {
                self.settle_partition(np, at, key)
            };
            if at != was {
                floor = 0;
                zhint = usize::MAX;
            }
            let Some(seg) = self.segs()[..np].get(at) else {
                continue;
            };
            // The sparse shape's cursor: ahead of this key and never at it
            // -- a page asked and seized the next microsecond is the fault
            // with a syscall before it -- and resting while the batch
            // reads dense here, where the run below covers what it would
            // reach. A stride asked moves the partition's frontier to the
            // end of its page, so the keys sharing the page ask nothing.
            if asking && !dense[at] {
                ahead = ahead.max(n + 1);
                while ahead < keyed.len() && ahead < n + 1 + SETTLE_AHEAD {
                    let (aa, ab, _) = keyed[ahead];
                    let (off, len, _, _) = write_at(ahead);
                    ahead += 1;
                    let mut short = [0u8; 16];
                    let k = settle_key(src, (aa, ab), (off, len), &mut short);
                    at_ahead = self.settle_partition(np, at_ahead, k);
                    let Some(s) = self.segs()[..np].get(at_ahead) else {
                        continue;
                    };
                    if dense[at_ahead] || self.zc(s).is_some() {
                        continue;
                    }
                    if let Some((lo, hi)) = s.ord.stride_window(k) {
                        if lo >= frontier[at_ahead] {
                            self.ask_heads(s, lo, hi);
                            frontier[at_ahead] = s.ord.page_end(hi.max(lo + 1) - 1, page);
                        }
                    }
                }
            }
            let (b, cut) = match self.lazy_block(at, seg, key, &mut zhint) {
                Some(b) => {
                    lazy_n += 1;
                    (b, LAZY_CUT)
                }
                None => {
                    // The stride planned for this key, where the cursor
                    // ahead planned one in this partition and no form file
                    // has come to serve it since; the gallop otherwise.
                    let plan = ahead_of
                        .2
                        .filter(|_| ahead_of.0 == n && self.zc(seg).is_none());
                    let (b, cut) = match plan {
                        Some(plan) => {
                            planned += 1;
                            self.cache_owner_planned(seg, key, plan)
                        }
                        None => self.cache_owner_of(seg, key, floor),
                    };
                    if cut == LAZY_CUT {
                        self.unplaced(at, seg, key);
                    }
                    floor = (cut >> 1) as usize;
                    (b, cut)
                }
            };
            // The dense shape, read off the rank: runs asked from the page
            // after this one -- this one is resident, the resolve just
            // seized it, and an ask that starts on a resident page asks
            // nothing -- until the frontier stands the lead past the rank.
            if asking && cut != LAZY_CUT && self.zc(seg).is_none() {
                let rank = (cut >> 1) as usize;
                let pg = seg.ord.head_page(rank, page);
                dense[at] = last_page[at] != usize::MAX && pg.saturating_sub(last_page[at]) <= 1;
                last_page[at] = pg;
                if dense[at] {
                    let n = seg.ord.len();
                    while frontier[at] < (rank + SETTLE_LEAD).min(n) {
                        let from = frontier[at].max(seg.ord.page_end(rank, page));
                        if from >= n {
                            break;
                        }
                        let to = (from + SETTLE_RUN).min(n);
                        self.ask_heads(seg, from, to);
                        frontier[at] = seg.ord.page_end(to - 1, page);
                    }
                }
            }
            resolved.push((at as u32, b as u32, cut, off, len, new, slot));
        }
        if lazy_n > 0 {
            let fs = self.fs();
            fs.lazy_cuts.add(0, lazy_n);
        }
        if planned > 0 {
            let fs = self.fs();
            fs.seeks_planned.set(fs.seeks_planned.get() + planned);
        }
        // By partition and then by position: a cut packs the rank it is
        // taken at, and a cut left unresolved sorts as its block's last
        // record does, before a key created past that one, so one block's
        // keys stay contiguous.
        resolved.sort_unstable_by_key(|r| {
            let c = if r.2 == LAZY_CUT {
                ((u64::from(r.1) * CACHE_BLOCK as u64 + CACHE_BLOCK as u64 - 1) << 1) | 1
            } else {
                u64::from(r.2)
            };
            (u64::from(r.0) << 34) | c
        });
        // A key is resolved once a settle: its writes stood together in the
        // sorted batch and all but the first were skipped. A key resolved
        // twice is filed twice, into its block's list where it was created
        // since the snapshot.
        debug_assert!(
            resolved
                .windows(2)
                .all(|w| w[0].6 != w[1].6 || w[0].6 == u32::MAX),
            "a settle resolved one key's writes as two keys"
        );
        // The backlog by block: a cut packs the rank it is taken at, so
        // the sort above leaves one block's keys contiguous and the count
        // is this loop's own. A block dropped and built once past a count
        // of its keys, rather than patched key by key, lost: six pairs at
        // ten thousand read the threaded scan mix at 0.77x for 2.7x the
        // blocks built, the rebuilt block being the one the reads want.
        let tombs = self.cuts();
        let mut density = self.fs().settle_density.get();
        density[0] += 1;
        let mut group_end = 0usize;
        let mut next_look = 0usize;
        let mut ahead: Option<(u32, u32, bool)> = None;
        let far = self.opts.settle_form_ahead;
        let at_cut = self.opts.settle_patch_at_cut;
        let tfar = self.opts.settle_table_ahead;
        let value_ahead = CHUNK_HDR + self.opts.settle_value_ahead;
        let mut placed = 0u64;
        let mut asked = 0u64;
        let mut ahead_asks = [0u64; 2];
        for (i, &(at, b, cut, off, len, new, slot)) in resolved.iter().enumerate() {
            if i == group_end {
                // An apply out of core reads the partition's records too --
                // a conversion's walk of its block, a patch's run -- each a
                // major fault, which at a bound waits on the group's
                // reclaim: the ask to give up is heard between the blocks,
                // as between the resolves, and what the batch has applied
                // so far goes with the forms. Heard only after the batch,
                // the upkeep's pass of a full rewrite at ten million keys
                // under 1.25 GiB held its pin for seconds past the writer's
                // ask, every table landed behind it with its copy, until
                // the group was killed. At a block's first key, the test
                // the loop makes for the block's group: asked at every
                // sixty-fourth key, it was a test of every key, which the
                // landing's count paid (`scripts/cost.sh`).
                // The look out of line (`Reader::apply_heard`), and at the
                // first block a sixty-fourth key or more past the last look:
                // its arm inside the loop moved the loop's own code by a
                // dozen instructions a landing, and a look at every block
                // was a call at nearly every key where the blocks' groups
                // are a key or two (`scripts/cost.sh`).
                if i >= next_look {
                    next_look = i + 64;
                    if (self.understudy || self.opts.settle_apply_looks) && self.apply_heard() {
                        // What was applied is counted as applied.
                        self.fs().settle_density.set(density);
                        return Ok(());
                    }
                }
                group_end = resolved[i..]
                    .iter()
                    .position(|r| (r.0, r.1) != (at, b))
                    .map_or(resolved.len(), |n| i + n);
                let keys = group_end - i;
                density[1] += keys as u64;
                density[2] += 1;
                // The block the next group patches, fetched while this
                // group is patched: a splice's lower bound is six
                // dependent misses into the form's entries and its keys,
                // about 0.9 µs a key at a hundred thousand and half of a
                // settle's time, and the keys are grouped by block here,
                // so the next block's buffers have this group's patches
                // to arrive in.
                // Whole, unless every key of that group is a patch by
                // its rank, whose lines are asked for key by key below.
                ahead = resolved.get(group_end).map(|r| {
                    let exact = at_cut
                        && resolved[group_end..]
                            .iter()
                            .take_while(|n| (n.0, n.1) == (r.0, r.1))
                            .all(|n| n.2 != LAZY_CUT && n.2 & 1 == 1);
                    (r.0, r.1, exact)
                });
            }
            // The keys two ahead, whose bytes this loop reads in key
            // order where the log wrote them in arrival order: a miss
            // each otherwise, and at three hundred thousand keys the
            // loop's cost beyond the splice was mostly those.
            if let Some(&(_, _, _, off2, len2, _, _)) = resolved.get(i + 2) {
                src.prefetch_key(off2, len2);
            }
            // And the chains the patch reads, two dependent misses a write
            // for the same reason: the entry eight ahead, then, four ahead,
            // the chunk its head names, which a put's tombstone sits just
            // before. The masked patch's chain walk was a fifth of the
            // upkeep thread's time over a burst of updates, stalled on
            // those two loads.
            if let Some(&(.., s8)) = resolved.get(i + 8) {
                if s8 != u32::MAX {
                    src.prefetch_entry(s8 as usize);
                }
            }
            if let Some(&(.., s4)) = resolved.get(i + 4) {
                if s4 != u32::MAX {
                    src.prefetch_chunk(MemTable::head(src.entry(s4 as usize)), value_ahead);
                }
            }
            let (at, b) = (at as usize, b as usize);
            let key = src.key_at(off, len);
            let tables = self.fs().tables.borrow();
            let mut held = tables[at].borrow_mut();
            let Some(table) = held.as_mut() else {
                self.shared.forms_events[4].fetch_add(1, AtomicOrdering::Relaxed);
                continue;
            };
            // The table's own lines for a key further ahead
            // (`Options::settle_table_ahead`): its block's slot with the
            // promoted copy's and the reads', and its list's header where
            // the table files the key as created; and one key ahead the
            // list's end, where the push writes.
            if tfar > 0 {
                if let Some(&(at4, b4, _, _, _, new4, _)) = resolved.get(i + tfar) {
                    let b4 = b4 as usize;
                    if at4 == at as u32 && b4 < table.slots.len() {
                        ahead_asks[1] += 1;
                        prefetch_lines(table.slots[b4..].as_ptr() as *const u8, 8);
                        prefetch_lines(table.dense[b4..].as_ptr() as *const u8, 8);
                        prefetch_lines(table.reads[b4..].as_ptr() as *const u8, 4);
                        if new4 {
                            if let Some(list) = table.added.get(b4) {
                                prefetch_lines(std::ptr::from_ref(list) as *const u8, 24);
                            }
                        }
                    }
                }
                if let Some(&(at1, b1, _, _, _, true, _)) = resolved.get(i + 1) {
                    if at1 == at as u32 {
                        if let Some(list) = table.added.get(b1 as usize) {
                            if list.capacity() > list.len() {
                                // SAFETY: a hint, and one past the list's
                                // last entry is inside its buffer.
                                prefetch_lines(
                                    unsafe { list.as_ptr().add(list.len()) } as *const u8,
                                    8,
                                );
                            }
                        }
                    }
                }
            }
            // The header of the form a key a few ahead lands in, by the
            // slot's pointer and with nothing of the form read: the ask for
            // a form's buffers below reads the header to find them
            // (`Options::settle_form_ahead`).
            if far > 0 {
                if let Some(&(at3, b3, ..)) = resolved.get(i + far) {
                    if at3 == at as u32 && b3 != b as u32 {
                        if let Some(form) = table.slots.get(b3 as usize).and_then(|s| s.as_ref()) {
                            ahead_asks[0] += 1;
                            prefetch_lines(
                                std::sync::Arc::as_ptr(form) as *const u8,
                                std::mem::size_of::<Cached>(),
                            );
                        }
                    }
                }
            }
            // The lines a patch by its rank touches, by the cut
            // (`Options::settle_patch_at_cut`): the entry's line three
            // keys ahead, the form's header asked for above having
            // arrived, and one key ahead the run that entry names.
            if at_cut {
                if let Some(&(at2, b2, cut2, ..)) = resolved.get(i + 3) {
                    if at2 == at as u32 {
                        if let Some((blk, j)) = copy_entry_at(table, b2, cut2) {
                            blk.prefetch_entry(j);
                        }
                    }
                }
                if let Some(&(at1, b1, cut1, ..)) = resolved.get(i + 1) {
                    if at1 == at as u32 {
                        if let Some((blk, j)) = copy_entry_at(table, b1, cut1) {
                            blk.prefetch_run(j);
                            asked += 1;
                        }
                    }
                }
            }
            if let Some((at2, b2, exact)) = ahead.take() {
                if at2 == at as u32 {
                    if let Some(form) = table.slots.get(b2 as usize).and_then(|s| s.as_deref()) {
                        let by_cut = exact && matches!(form, Cached::Block(blk) if blk.identity);
                        if !by_cut {
                            prefetch_form(form);
                        }
                    }
                }
            }
            if b < table.slots.len() {
                // The copy this block was also held as is the writes'
                // to drop: patching two forms for one write is what the
                // promotion is paid out of, and the halved count is
                // what brings the copy back for a block the reads still
                // own.
                if let Some(old) = table.dense[b].take() {
                    self.set_cache_bytes(
                        self.fs()
                            .cache_bytes
                            .get()
                            .saturating_sub(self.fbytes(&old)),
                    );
                    self.fs().choices.add(1, 1);
                    self.fs().choices.sub_sat(4, self.fbytes(&old) as u64);
                }
                table.reads[b] /= 2;
                // A write into a block the writer holds no form for
                // leaves the table incomplete rather than building one:
                // a reader then builds that block itself, as it does
                // without the forms at all. Building it here instead,
                // to keep every empty slot meaning clean, made the
                // writer build a form for every block any write landed
                // in, which over a uniform update mix is the whole
                // store, where a skewed scan reads a fraction of it: E
                // read 0.73x-0.75x of the arm without forms.
                if table.slots[b].is_none() && self.opts.commit_forms() && self.slot.is_none() {
                    debug_assert!(
                        self.canonical(at, b)
                            .is_none_or(|f| matches!(f, Cached::Wide(_))),
                        "a block the writer holds no form for has none published as the block"
                    );
                    self.fs().tables_complete.set(false);
                }
                // A sparse form the rest of this block's keys in the batch
                // take to the dense count is converted before they are
                // spliced: each is then a
                // patch of the copy, in place where it is an update, and
                // not an insert into the form's sorted deltas. The writer
                // waiting for its upkeep leaves the conversion, as it
                // stops the fill's, and so does a cache at its budget.
                if matches!(
                    table.slots[b].as_deref(),
                    Some(Cached::Sparse(sb)) if sb.ents.len() + (group_end - i) >= CACHE_DENSE
                ) && BuildCtx::overlay_count(table, b) <= WIDE
                    && !(self.understudy
                        && self.shared.upkeep.state.load(AtomicOrdering::Acquire) & LEND_WANT != 0)
                    // A copy is larger than the form it replaces, and a
                    // bound cache builds nothing larger: the fill and its
                    // conversions stop there, and so does this one, which
                    // asks the budget what the fill asks it.
                    && !self.cache_binds()
                    && !self.cache_over_binds()
                    // A damaged block's records are in no copy.
                    && !table.is_unbuildable(b)
                    // And a write with its cut left drops the form.
                    && resolved[i..group_end].iter().all(|r| r.2 != LAZY_CUT)
                {
                    self.convert_settled(at, b, table);
                    // The walk a patch left the fill where it left a form
                    // at the dense count (`patch_block`), which the form
                    // converted here no longer does: the fill meets the
                    // light forms on it (`Options::settle_convert_fills`).
                    if self.opts.settle_convert_fills
                        && self.opts.commit_forms()
                        && self.slot.is_none()
                    {
                        self.fs().tables_complete.set(false);
                    }
                }
                if self.patch_in_place(at, b, table, key, cut, (src, slot)) {
                    placed += 1;
                } else {
                    self.patch_block(at, b, table, key, cut, (src, slot, tombs))?;
                }
            }
            if new {
                if let Some(list) = table.added.get_mut(b) {
                    // Room for a few at the first push: grown one at a
                    // time from empty, the lists of a burst's blocks were
                    // 71 growths and 14 reallocations a burst of a hundred.
                    if list.capacity() == 0 {
                        list.reserve_exact(ROOM_AT_BIRTH);
                    }
                    list.push((slot, cut));
                    table.filed += 1;
                }
            }
            // A block the settle filed into and nothing formed, for the
            // fill to build (`Options::forms_settle_builds`).
            if self.opts.forms_settle_builds
                && i + 1 == group_end
                && table.slots.get(b).is_some_and(|s| s.is_none())
            {
                self.fs()
                    .settle_blocks
                    .borrow_mut()
                    .push((at as u32, b as u32));
            }
            // Only a build chooses the wide form, and a patched block is
            // never rebuilt: past the bound, the block is dropped so the
            // next scan builds it wide, as the drop-and-rebuild did.
            // Asked once per block, at its group's last key: the count
            // is a block's and the keys are grouped by block here.
            if i + 1 == group_end
                && b < table.slots.len()
                && BuildCtx::overlay_count(table, b) > WIDE
                && !matches!(
                    table.slots[b].as_deref(),
                    Some(Cached::Wide(_)) | Some(Cached::Block(CachedBlock { wide: true, .. }))
                )
            {
                self.unlist(at, b, table);
            }
        }
        self.fs().settle_density.set(density);
        if placed > 0 {
            self.shared
                .settle_placed
                .fetch_add(placed, AtomicOrdering::Relaxed);
        }
        if asked > 0 {
            let fs = self.fs();
            fs.patch_asks.set(fs.patch_asks.get() + asked);
        }
        if ahead_asks != [0; 2] {
            let fs = self.fs();
            fs.settle_ahead.add(0, ahead_asks[0]);
            fs.settle_ahead.add(1, ahead_asks[1]);
        }
        Ok(())
    }

    /// A put's patch written where it lies:
    /// whether it was. The copy is block `b`'s and its entries are the
    /// block's records (`CachedBlock::identity_for`), the cut names the
    /// key's own record, the form is this table's alone, and the key's
    /// chain in `from` is one value above a tombstone, no longer than the
    /// run the entry holds: the value goes over that run from the chain.
    /// A copy packed into one stream takes a value of its records' length
    /// the same way, over the value in the key's record.
    /// Anything else is `patch_block`'s, which answers the same bytes for
    /// this case through a scratch run, the form's bytes counted before
    /// and after, and `Arc::make_mut`: about nine hundred instructions a
    /// write where this is a seventh of that.
    pub(super) fn patch_in_place(
        &self,
        at: usize,
        b: usize,
        table: &mut BlockTable,
        key: &[u8],
        cut: u32,
        (from, slot): (&MemTable, u32),
    ) -> bool {
        if slot == u32::MAX || cut == LAZY_CUT || cut & 1 == 0 {
            return false;
        }
        let keyseq = table.keyseq;
        let Some(form) = table.slots[b].as_mut() else {
            return false;
        };
        // A form a reader shares is cloned before it is written, which is
        // `patch_block`'s to do and to count.
        let Some(Cached::Block(blk)) = std::sync::Arc::get_mut(form) else {
            return false;
        };
        let Some(i) = ((cut >> 1) as usize).checked_sub(b * CACHE_BLOCK) else {
            return false;
        };
        if !blk.identity_for(keyseq) || i >= blk.len() {
            return false;
        }
        let live_src = std::ptr::eq(from, &**self.mem());
        let wm = if live_src { self.wm() } else { u64::MAX };
        let Some(off) = from.put_value_off(from.entry(slot as usize), wm) else {
            return false;
        };
        let v = from.value_at(off as usize);
        // A copy held as one stream of fixed-size records
        // (`Options::copy_packed`) takes a value of its records' length
        // over its key's, behind the key in the record, and holds no run
        // to shorten and no dead byte; a value of any other length is
        // `patch_block`'s, which makes the three buffers again first.
        if let Some((kl, vl)) = blk.fixed {
            if v.len() != vl as usize {
                return false;
            }
            debug_assert!(
                cfg!(supdb_guided) || key_cmp(blk.key_i(i), key) == Ordering::Equal,
                "a packed copy's identity entry disagrees with the key patched in place"
            );
            let o = i * (kl + vl) as usize + kl as usize;
            blk.vals[o..o + v.len()].copy_from_slice(v);
            debug_assert!(
                !(self.opts.commit_forms() && self.slot.is_none())
                    || (table.dirty[b] && self.fs().dirty_any.get()),
                "a form the writer alone holds, patched in place, was not marked for the next publish"
            );
            return true;
        }
        let run = 4 + v.len();
        let [_, _, run_at, held] = blk.ents[i];
        if run > held as usize {
            return false;
        }
        debug_assert!(
            cfg!(supdb_guided) || key_cmp(blk.key(&blk.ents[i]), key) == Ordering::Equal,
            "a copy's identity entry disagrees with the key patched in place"
        );
        let _ = key;
        let o = run_at as usize;
        blk.vals[o..o + 4].copy_from_slice(&(v.len() as u32).to_le_bytes());
        blk.vals[o + 4..o + run].copy_from_slice(v);
        blk.dead += held as usize - run;
        blk.ents[i][3] = run as u32;
        // `splice_run`'s rule for a copy past twice its live bytes, which
        // only a run shorter than the one it replaced can newly make one.
        let bloated = run < held as usize && blk.vals.len() > 2 * 4096 && {
            let live = blk.vals.len() - blk.dead;
            blk.vals.len() > 2 * live.max(4096)
        };
        // Nothing to mark for the next publish: a form this table alone
        // holds is one no state publishes, so it is dirty already -- from
        // its build, from the staged patch that cloned it out of a form a
        // reader shared, or from the look that found the state publishing
        // another (`rebase_tables`) -- and the flag over the tables with it.
        debug_assert!(
            !(self.opts.commit_forms() && self.slot.is_none())
                || (table.dirty[b] && self.fs().dirty_any.get()),
            "a form the writer alone holds, patched in place, was not marked for the next publish"
        );
        if bloated {
            self.unlist(at, b, table);
        }
        true
    }

    /// Block `b`'s sparse form, which the settle's batch takes to the
    /// dense count, converted to a merged copy from the form itself, as the
    /// fill's conversion makes it and
    /// counts it. Nothing is withdrawn from the state: the copy holds what
    /// the form held, so the form a state publishes for the block is as
    /// current as it was, to the position it was published at, and the
    /// copy, listed for the next publish as any built form is, replaces
    /// it there. The fill's conversion publishes a mark for the block
    /// first, which a store nobody reads through a handle would publish
    /// from every scan of the writer's that settled a dense form. The copy
    /// is one the store can do without: where the block's records do not
    /// read, the form stands as it was, and the scan or the commit whose
    /// settle this is goes on.
    ///
    /// Out of line, for the registers of the settle's loop.
    #[inline(never)]
    pub(super) fn convert_settled(&self, at: usize, b: usize, table: &mut BlockTable) {
        let Some(form) = table.slots[b].as_ref() else {
            return;
        };
        let Cached::Sparse(sb) = &**form else {
            return;
        };
        // A copy is larger than the form, whoever holds it.
        if self.slot.is_none() && self.held_forms_past() {
            return;
        }
        let np = self.segs().partition_point(|s| s.level > 0);
        let src = Sources {
            seg: &self.segs()[at],
            l0: &self.segs()[np..],
        };
        let ctx = BuildCtx {
            copy_dense: true,
            ..self.build_ctx()
        };
        let lo = b * CACHE_BLOCK;
        let hi = ((b + 1) * CACHE_BLOCK).min(src.seg.blob.keys());
        let t = std::time::Instant::now();
        let copied = ctx.copy_from_deltas(src, lo..hi, sb);
        drop(ctx);
        let copied = match copied {
            Ok(Some(copied)) => copied,
            // More bytes than a form holds: the block's next build finds it
            // so and holds it wide.
            Ok(None) => {
                self.unlist(at, b, table);
                return;
            }
            Err(e) => {
                self.block_not_made(table, b, &e);
                return;
            }
        };
        // The state's or a reader's too, and counted once there is a copy to
        // take its place: let go for want of one, `unlist` counts it.
        if std::sync::Arc::strong_count(form) > 1 && self.copy_refused(at, b, form) {
            return;
        }
        self.shared
            .convert_build_ns
            .fetch_add(t.elapsed().as_nanos() as u64, AtomicOrdering::Relaxed);
        self.unlist_as(at, b, table, false);
        self.shared.forms_events[12].fetch_add(1, AtomicOrdering::Relaxed);
        let built = std::sync::Arc::new(Cached::Block(copied));
        self.count_built_kind(&built);
        let bytes = self.fbytes(&built);
        table.slots[b] = Some(built);
        self.list_built_bytes(at, b, table, bytes);
        self.shared
            .settle_converted
            .fetch_add(1, AtomicOrdering::Relaxed);
    }

    /// A write settled into the block it landed in, in place: the key's run
    /// as a build would resolve it -- the partition's values for an equal
    /// key, then the pieces' and the memtables', a tombstone masking
    /// everything older -- spliced into whatever form the block holds, a
    /// clean block becoming sparse. Before this the block was dropped and
    /// rebuilt at the next scan that crossed it, a copy at 68 µs at thirty
    /// million keys, so a mix that updates and scans the same keys rebuilt
    /// its hot blocks per write. A replaced run's bytes stay in the block
    /// until they outweigh the live ones, when the block is dropped instead.
    /// A wide block holds no values and is left alone; an unbuilt one has
    /// nothing to patch.
    pub(super) fn patch_block(
        &self,
        at: usize,
        b: usize,
        table: &mut BlockTable,
        key: &[u8],
        cut: u32,
        (from, slot, tombs): (&MemTable, u32, bool),
    ) -> Result<()> {
        if matches!(table.slots[b].as_deref(), None | Some(Cached::Wide(_))) {
            return Ok(());
        }
        // The record the key falls at does not read, and neither does what a
        // form of the block would hold: the walks build it, and answer that.
        // Or the settle had resolved as many cuts as it may
        // (`HANDLE_EXACT_MOST`), and the next walk of the block builds it.
        if cut == LAZY_CUT {
            self.unlist(at, b, table);
            let dropped = &self.fs().uncut_dropped;
            dropped.set(dropped.get() + 1);
            return Ok(());
        }
        if self.opts.commit_forms() && self.slot.is_none() {
            self.mark_dirty(at, b, table);
        }
        let np = self.segs().partition_point(|s| s.level > 0);
        let seg = &self.segs()[at];
        let l0 = &self.segs()[np..];
        let src = Sources { seg, l0 };
        let keys = seg.blob.keys();
        let lo = b * CACHE_BLOCK;
        let hi = ((b + 1) * CACHE_BLOCK).min(keys);
        // A tombstone in the key's own chain masks every source older
        // than the live memtable -- `oldest_live` starts the emission
        // past the pieces and the frozen table -- so the pieces hold
        // nothing this run emits and seeking them is work for nothing.
        // A `put` is a delete and an append, so that is every replacing
        // write: the lag point's settles seeked each of the three to
        // seven pieces standing, and every mix that updates pays the
        // same per key. `tombs`, whether the store holds any, is the
        // caller's: asked of the state once a settle, not once a write.
        // `slot` is the write's entry in `from`: the live table's, under
        // the watermark, or a table frozen since the write was read,
        // whose entries are all committed. A frozen write's tombstone
        // masks every source older than its table, and whatever a newer
        // table holds for the key is a write settled after this one,
        // which writes the key's run again: the writes frozen tables
        // carry settle oldest table first and the live table's last
        // (`settle_pending`). Without this a frozen write took the
        // general path, a seek of every piece standing, at about 2 µs a
        // write where the masked path takes a third of one.
        let live_src = std::ptr::eq(from, &**self.mem());
        let from_wm = if live_src { self.wm() } else { u64::MAX };
        // The chain walked once, for the tombstone and the live values
        // together: asked for the tombstone first and then for the
        // values, the same chain was walked twice a write, two dependent
        // misses each, a twelfth of the settle's instructions.
        let mut offs = self.fs().settle_offs.borrow_mut();
        let (c, at_eq) = BuildCtx::cut_known(cut, lo, hi);
        let same = c < hi && at_eq == Ordering::Equal;
        // A key no source older than its table can hold: the write is the
        // live table's, the partition has no record of the key at its cut,
        // no piece meets the partition and no table is frozen. Its run is
        // its chain's, as a masked key's is, whether or not a tombstone
        // ends the chain: a plain insert
        // leaves none, and took the general path below to learn that
        // nothing older held it. The live table's writes alone: a write
        // read from a table frozen since names that table's chain, and
        // whether the claim holds of it is nothing an answer shows -- with
        // no piece, no frozen table and no record, whatever that table
        // held has gone, the sources' walk writes the key no run, and a
        // write settled after this one writes the run again -- so it
        // keeps the walk, which is the one that is right at every step.
        let lone = live_src
            && slot != u32::MAX
            && !same
            && table.pieces.is_empty()
            && self.frozen().is_empty();
        // The chain's head ahead of its first walk, for the check below.
        #[cfg(debug_assertions)]
        let head = lone.then(|| MemTable::head(from.entry(slot as usize)));
        let masked = (tombs || lone)
            && slot != u32::MAX
            && from.live_offs_into(from.entry(slot as usize), &mut offs, from_wm);
        let mut run_scratch = self.fs().settle_run.borrow_mut();
        let run: &mut Vec<u8> = &mut run_scratch;
        run.clear();
        let mut fits = true;
        let mut refused = 0u64;
        if masked || lone {
            // Counted where the chain is the run for the lone key's sake.
            if !masked {
                self.fs().settle_short.add(0, 1);
            }
            // The masked key's run, written from its chain: every older
            // source is masked, so this is the whole run and none of the
            // machinery the general path needs -- an `Over` allocated
            // and freed per key, `emit_over`'s walk over the sources and
            // `oldest_live`'s second walk of this same chain -- answers
            // anything here. The general path cost about 2,200
            // instructions to file one hundred-byte run, a third of them
            // in that machinery, and an update mix takes this path for
            // every key: 88,742 of the lag point's 88,744.
            for &off in offs.iter() {
                let v = from.value_at(off);
                if run.len() + 4 + v.len() > FORM_RUN_MAX {
                    refused += 1;
                    break;
                }
                run.extend_from_slice(&(v.len() as u32).to_le_bytes());
                run.extend_from_slice(v);
            }
            #[cfg(test)]
            super::table_ends::lone_run_made(key);
            // A lone key's run held to what the sources' walk makes of it,
            // in a checked build: the claim is that no older source holds
            // the key, and the walk is what would find one. Not another
            // thread's handle's under `Isolation::Dirty`, whose two walks of
            // the chain have a write between them wherever the writer stages
            // one -- the writer's own handle and the upkeep's are under it
            // too, and are held -- and not of a chain whose head moved
            // meanwhile: the upkeep files a batch while its commit syncs,
            // and a sync that fails puts the batch's heads back
            // (`MemTable::unlink_staged`).
            #[cfg(debug_assertions)]
            if lone
                && !masked
                && refused == 0
                && (self.slot.is_none()
                    || (from_wm != SEE_ALL && self.isolation.get() != Isolation::Dirty))
            {
                let mut check: Vec<u8> = Vec::new();
                let ctx = self.build_ctx();
                let ov = Overlay {
                    over: vec![Over {
                        key,
                        sk: Some(UKey::live(slot, NO_RUN)),
                        cut,
                        pieces: 0..0,
                    }],
                    held: Vec::new(),
                    snap: &NO_SNAPSHOT,
                    stale: &ctx.stale,
                    cut: false,
                };
                let mut em = Emit {
                    tombs,
                    scratch: Vec::new(),
                };
                ctx.emit_over(
                    &mut |_, v: &[u8]| {
                        check.extend_from_slice(&(v.len() as u32).to_le_bytes());
                        check.extend_from_slice(v);
                    },
                    &mut em,
                    &ov,
                    0,
                    None::<(usize, &mut PartReader<'_>)>,
                    src,
                )?;
                debug_assert!(
                    *run == check || head != Some(MemTable::head(from.entry(slot as usize))),
                    "a lone key's run from its chain disagrees with the sources' walk: \
                     {run:?}, {check:?}"
                );
            }
        } else {
            let mut held: Vec<(&[u8], usize, usize, u32)> = Vec::new();
            for &(j, _) in &table.pieces {
                let p = &l0[j];
                let r = p.ord.seek(key, |i| p.raw().key_at(i));
                if r < p.blob.keys() {
                    match p.raw().key_at(r) {
                        Some(k) if k == key => held.push((key, j, r, u32::MAX)),
                        Some(_) => {}
                        // The lost record may be the key's.
                        None => {
                            self.unlist(at, b, table);
                            return Ok(());
                        }
                    }
                }
            }
            let slot_in =
                |t: &MemTable| t.slot_of(key, MemTable::ALL).map_or(u32::MAX, |i| i as u32);
            let mut sk = UKey::live(if live_src { slot } else { u32::MAX }, NO_RUN);
            for (f, fr) in sk.fz.iter_mut().zip(self.frozen()) {
                f.0 = slot_in(fr);
            }
            let ctx = self.build_ctx();
            let ov = Overlay {
                over: vec![Over {
                    key,
                    sk: Some(sk),
                    cut,
                    pieces: 0..held.len() as u32,
                }],
                held,
                snap: &NO_SNAPSHOT,
                stale: &ctx.stale,
                cut: false,
            };
            let mut pr = PartReader::new(self, src.seg);
            // The partition's share of the run by its extents first: a run
            // too long for a form is found so with none of it read. A run a
            // piece holds was a table's as the block's form took it.
            let mut left = FORM_RUN_MAX;
            fits = !same || !seg.blob.has_blocks() || pr.run_fits(c, &mut left);
            if fits {
                let mut em = Emit {
                    tombs,
                    scratch: std::mem::take(&mut *offs),
                };
                ctx.emit_over(
                    &mut |_, v: &[u8]| {
                        if run.len() + 4 + v.len() > FORM_RUN_MAX {
                            refused += 1;
                            return;
                        }
                        run.extend_from_slice(&(v.len() as u32).to_le_bytes());
                        run.extend_from_slice(v);
                    },
                    &mut em,
                    &ov,
                    0,
                    same.then_some((c, &mut pr)),
                    src,
                )?;
                *offs = em.scratch;
            }
        }
        // More of a key's values than a form copies: the block goes, and
        // its next build holds it wide, which a write leaves alone.
        if !fits || refused > 0 {
            self.build_ctx().refused(refused);
            self.unlist(at, b, table);
            return Ok(());
        }
        self.splice_run(at, b, table, key, (c, same), run)?;
        // A patch is what grows a form in a burst, and nothing shed for
        // it: the budget was kept only where a scan built a block, so a
        // burst built the cache to the size of the store and the first
        // scan after it shed the difference.
        // The cache's own budget, not yet bound, binds here as well as
        // where a scan builds: a burst's patches grow forms no scan built.
        if (self.fits() && self.opts.forms_fit_shed)
            || (!self.cache_binds() && self.cache_budget() > 0)
        {
            self.shed(at, b, table);
        }
        Ok(())
    }

    /// `run`, a key's values each behind a u32 length, written into block
    /// `b`'s form as the key's whole run: over the run it replaces where it
    /// fits, appended where it does not, inserted where the form lacks the
    /// key; a clean block becomes the one-delta sparse form. The form's
    /// bytes are re-counted, a form grown past twice its live bytes, or
    /// past the most one may grow to (`most_grown`), is unlisted for
    /// a rebuild, and a sparse form grown dense asks the fill
    /// to convert it.
    ///
    /// Out of line: `patch_block` returns before it for a block with no
    /// form, and inlined its vector code cost that return a clearing of
    /// the vector registers.
    #[inline(never)]
    pub(super) fn splice_run(
        &self,
        at: usize,
        b: usize,
        table: &mut BlockTable,
        key: &[u8],
        cut: (usize, bool),
        run: &[u8],
    ) -> Result<()> {
        let (c, same) = cut;
        #[cfg(feature = "testing")]
        self.shared
            .settle_run_bytes
            .fetch_add(run.len() as u64, AtomicOrdering::Relaxed);
        let (ents, held) = table.slots[b].as_deref().map_or((0, 0), Cached::copied);
        let grown = held + key.len() + run.len();
        // One compare for a form of a block's own few keys that is small.
        if (grown > 2 * FORM_BYTES_MIN || ents > WIDE) && grown > self.most_grown(table, b, ents) {
            self.unlist(at, b, table);
            return Ok(());
        }
        let before = table.slots[b].as_ref().map_or(0, |c| self.fbytes(c));
        let was_clean = matches!(table.slots[b].as_deref(), Some(Cached::Clean));
        if was_clean && self.slot.is_none() && self.held_forms_past() {
            self.unlist(at, b, table);
            return Ok(());
        }
        let mut bloated = false;
        let mut dense = false;
        // The shared clean form is not a clone of anything.
        let cloned = table.slots[b]
            .as_ref()
            .is_some_and(|a| std::sync::Arc::strong_count(a) > 1 && !matches!(**a, Cached::Clean));
        if cloned {
            let form = table.slots[b].clone().expect("a clone's original");
            if self.copy_refused(at, b, &form) {
                drop(form);
                self.unlist(at, b, table);
                return Ok(());
            }
            self.shared
                .forms_cloned
                .fetch_add(1, AtomicOrdering::Relaxed);
        }
        // A run written over the one it replaces in a copy this patch did
        // not clone leaves every buffer's length and capacity as they
        // were, so the form's bytes are `before` and are not counted again.
        let mut bytes_kept = false;
        match std::sync::Arc::make_mut(table.slots[b].as_mut().expect("checked above")) {
            Cached::Block(blk) => {
                // The cut is the key's rank in the partition, and while
                // the copy's entries are the block's records the entry is
                // the rank less the block's first: the search over the
                // copy's keys, six dependent misses into two cold buffers
                // a patch, was a tenth of the upkeep thread's time over a
                // burst of updates, repeating what the resolve had
                // answered.
                //
                // A copy carried across a rewrite of its partition over
                // the same blocks claims the partition before it
                // (`identity`), which says nothing of the records after
                // it: a key the rewrite folded in or dropped inside the
                // block moves every rank after it. The entry the rank
                // names is still this key's wherever its key is the key
                // in hand, since a copy holds each key once and in order,
                // so the one compare proves it for this patch and the
                // search is for where it does not.
                let lo = b * CACHE_BLOCK;
                let at_rank = blk.identity
                    && same
                    && c >= lo
                    && c - lo < blk.len()
                    && (blk.identity_of == table.keyseq || key_eq(blk.key_i(c - lo), key));
                self.fs().copy_patches.add(usize::from(!at_rank), 1);
                let (i, found) = if at_rank {
                    debug_assert!(
                        cfg!(supdb_guided) || key_cmp(blk.key_i(c - lo), key) == Ordering::Equal,
                        "a copy's identity entry disagrees with its search"
                    );
                    (c - lo, true)
                } else {
                    // A key above the copy's last entry goes after it:
                    // one compare, where the search made ten to say so.
                    let n = blk.len();
                    let past = n > 0 && key_cmp(blk.key_i(n - 1), key) == Ordering::Less;
                    if past {
                        debug_assert!(
                            cfg!(supdb_guided) || blk.lower_bound(key) == n,
                            "a key above a copy's last entry is searched to another place"
                        );
                        self.fs().settle_short.add(1, 1);
                        (n, false)
                    } else {
                        let i = blk.lower_bound(key);
                        (i, i < n && key_cmp(blk.key_i(i), key) == Ordering::Equal)
                    }
                };
                // A packed copy takes one value of its records' length over
                // its key's in place, and nothing else: any other write --
                // a key it does not hold, a run of no value or of two, a
                // value of another length -- finds the three buffers, made
                // again first (`Options::copy_packed`), which changes the
                // form's bytes whatever the write after it does.
                let mut unpacked = false;
                let in_place = match blk.fixed {
                    Some((kl, vl))
                        if found
                            && run.len() == 4 + vl as usize
                            && run[..4] == vl.to_le_bytes() =>
                    {
                        let at = i * (kl + vl) as usize + kl as usize;
                        blk.vals[at..at + vl as usize].copy_from_slice(&run[4..]);
                        true
                    }
                    Some(_) => {
                        blk.unpack();
                        unpacked = true;
                        self.fs().copy_packs.add(1, 1);
                        false
                    }
                    None => false,
                };
                // A run no longer than the one it replaces is written
                // over it: the values stay where a build laid them and
                // the array does not grow. Appended, a burst that
                // rewrote every key left half of every copy's bytes
                // pointed at by nothing, the copies at 18 MB where a
                // build makes 13, and the blocks past twice their live
                // bytes unlisted and built again in the pass that
                // followed, half of them in one round.
                if in_place {
                } else if found && run.len() <= blk.ents[i][3] as usize {
                    let at = blk.ents[i][2] as usize;
                    blk.vals[at..at + run.len()].copy_from_slice(run);
                    blk.dead += blk.ents[i][3] as usize - run.len();
                    blk.ents[i][3] = run.len() as u32;
                    bytes_kept = !cloned && !unpacked;
                } else if found {
                    if self.fits() {
                        fit_room(&mut blk.vals, run.len());
                    }
                    let at_run = blk.vals.len() as u32;
                    blk.vals.extend_from_slice(run);
                    blk.dead += blk.ents[i][3] as usize;
                    blk.ents[i][2] = at_run;
                    blk.ents[i][3] = run.len() as u32;
                } else {
                    if self.fits() {
                        fit_room(&mut blk.vals, run.len());
                        fit_room(&mut blk.keys, key.len());
                        fit_room(&mut blk.ents, 1);
                    }
                    let at_run = blk.vals.len() as u32;
                    blk.vals.extend_from_slice(run);
                    let key_at = blk.keys.len() as u32;
                    blk.keys.extend_from_slice(key);
                    blk.ents
                        .insert(i, [key_at, key.len() as u32, at_run, run.len() as u32]);
                    blk.identity = false;
                }
                // Bloated only past twice the floor: below that the sum
                // over the entries, a load an entry a write, cannot say so.
                // A packed copy holds no dead byte.
                if !in_place && blk.vals.len() > 2 * 4096 {
                    let live = blk.vals.len() - blk.dead;
                    #[cfg(debug_assertions)]
                    self.check_dead(blk);
                    bloated = blk.vals.len() > 2 * live.max(4096);
                }
            }
            Cached::Sparse(sb) => {
                // By the cut the resolve found: see `SparseBlock::find_at_cut`.
                let (i, found) = {
                    let at = sb.find_at_cut(c as u32, same, key);
                    debug_assert!(
                        cfg!(supdb_guided)
                            || misread()
                            || at == {
                                let i = sb
                                    .ents
                                    .partition_point(|e| key_cmp(sb.key(e), key) == Ordering::Less);
                                (
                                    i,
                                    i < sb.ents.len()
                                        && key_cmp(sb.key(&sb.ents[i]), key) == Ordering::Equal,
                                )
                            },
                        "a sparse form's entry by cut disagrees with its search by key"
                    );
                    at
                };
                // Room for the dense count at once where a buffer is full:
                // grown by doubling from the two or three deltas a build
                // sized it for, each of the three buffers reallocated
                // three times on the way to sixteen, and the allocator
                // was a fifth of the upkeep thread's time over the
                // tenth-rewritten burst.
                if self.fits() {
                    // Only the buffers this write grows, and by a quarter:
                    // the doubling left a form that a burst had patched
                    // to forty deltas in the capacity of sixty-four, and
                    // a budget cannot see a buffer's room.
                    if !found || run.len() > sb.ents[i].run.1 as usize {
                        fit_room(&mut sb.vals, run.len());
                    }
                    if !found {
                        fit_room(&mut sb.keys, key.len());
                        fit_room(&mut sb.ents, 1);
                    }
                } else {
                    sb.room(key.len(), run.len());
                }
                if found && run.len() <= sb.ents[i].run.1 as usize {
                    let at = sb.ents[i].run.0 as usize;
                    sb.vals[at..at + run.len()].copy_from_slice(run);
                    sb.ents[i].run.1 = run.len() as u32;
                } else if found {
                    let at_run = sb.vals.len() as u32;
                    sb.vals.extend_from_slice(run);
                    sb.ents[i].run = (at_run, run.len() as u32);
                } else {
                    let at_run = sb.vals.len() as u32;
                    sb.vals.extend_from_slice(run);
                    let key_at = sb.keys.len() as u32;
                    sb.keys.extend_from_slice(key);
                    sb.ents.insert(
                        i,
                        DeltaEnt {
                            key: (key_at, key.len() as u32),
                            cut: c as u32,
                            same,
                            run: (at_run, run.len() as u32),
                        },
                    );
                }
                if sb.vals.len() > 2 * 4096 {
                    let live: usize = sb.ents.iter().map(|e| e.run.1 as usize).sum();
                    bloated = sb.vals.len() > 2 * live.max(4096);
                }
                // Grown to what a build would have copied: the fill
                // rebuilds it as a copy, see `complete_forms`. A form the
                // patches alone had made -- clean at its build, a delta
                // a write -- stayed deltas for the store's life, and with
                // the tables carried across the seals every block of the
                // lag point's store was sixty-four deltas walked per scan,
                // 2-4 µs against 1 over the copies a rebuild makes.
                dense = sb.ents.len() >= CACHE_DENSE;
            }
            slot @ Cached::Clean => {
                // Sized for the dense count at birth, and the run copied
                // rather than its scratch taken: taken, the next splice
                // allocated the scratch again, one allocation a write.
                let mut sb = SparseBlock::with_room(key.len(), run.len(), self.fits());
                sb.keys.extend_from_slice(key);
                sb.ents.push(DeltaEnt {
                    key: (0, key.len() as u32),
                    cut: c as u32,
                    same,
                    run: (0, run.len() as u32),
                });
                sb.vals.extend_from_slice(run);
                *slot = Cached::Sparse(sb);
            }
            Cached::Wide(_) => unreachable!("a wide block is left alone above"),
        }
        if was_clean {
            self.list_built(at, b, table);
        } else if !bytes_kept {
            let after = table.slots[b].as_ref().map_or(0, |c| self.fbytes(c));
            self.set_cache_bytes(self.fs().cache_bytes.get() + after - before);
        } else {
            debug_assert_eq!(
                table.slots[b].as_ref().map_or(0, |c| self.fbytes(c)),
                before,
                "a run written in place moved its form's bytes"
            );
        }
        if dense && self.opts.commit_forms() && self.slot.is_none() {
            self.fs().tables_complete.set(false);
        }
        if bloated {
            self.unlist(at, b, table);
        }
        Ok(())
    }

    /// The layout of the state's partition `seg` is, or its own blob id
    /// for a segment the state does not hold as a partition.
    pub(super) fn layout_of_seg(&self, seg: &Seg) -> u64 {
        self.state()
            .place_of(seg)
            .and_then(|p| self.state().layout.get(p).copied())
            .unwrap_or_else(|| seg.blob.id())
    }

    /// `make_table` for the forms' upkeep, whoever makes it: an upkeep pass's
    /// looks up from it, and the writer's own, at a commit, does not.
    pub(super) fn make_table_kept_up(
        &self,
        seg: &Seg,
        l0: &[std::sync::Arc<Seg>],
        unsealed: &Snapshot,
    ) -> Result<BlockTable> {
        match self.understudy {
            true => self.make_table::<true>(seg, l0, unsealed),
            false => self.make_table::<false>(seg, l0, unsealed),
        }
    }

    /// A partition's table, made on its first touch: every level-0 piece
    /// meeting its range walked once against its block boundaries, the
    /// snapshot walked once, and the keys created since the snapshot filed by
    /// block. Before this every block's build seeked each of those sources
    /// from scratch: on one store of three million keys, three microseconds
    /// of a seven microsecond build.
    ///
    /// Under `LOOKS` it is an upkeep pass's, which looks for the ask to give
    /// its forms up at every sixty-fourth of the keys created since the
    /// snapshot, each it files a search of the partition, as it does inside
    /// the walks of the bounds (`build::BoundsLook`): its pin holds every
    /// table that lands behind it. Given up, no table is made, and the error
    /// is no failure's (`form_not_made`). Of its own, so that a scan files
    /// with no look.
    pub(super) fn make_table<const LOOKS: bool>(
        &self,
        seg: &Seg,
        l0: &[std::sync::Arc<Seg>],
        unsealed: &Snapshot,
    ) -> Result<BlockTable> {
        // From here the writes are filed into the tables, whoever made
        // this one. The scan path and the install set this beside their
        // call and the commit's fill did not, and `sync_log` resets it
        // when the generation moves -- after `maintain_forms` had set it
        // -- so a writer whose first table over a state was the commit's
        // fill, because a handle's scan and not its own asked for the
        // maintenance, filed nothing into its forms for the rest of the
        // state: its scans answered a key's values short of every write
        // since, and so did the forms it published.
        self.fs().cache_used.set(true);
        let nblocks = seg.blocks();
        #[cfg(test)]
        BLOCKS_TABLED.with(|n| n.set(n.get() + nblocks as u64));
        let ctx = self.build_ctx();
        let met: Vec<usize> = match self.state().place_of(seg) {
            Some(at) => self.state().pieces_met_at(at).collect(),
            None => (0..l0.len())
                .filter(|&j| fences_overlap(&l0[j].lo, &l0[j].hi, &seg.lo, &seg.hi))
                .collect(),
        };
        let (pieces, piece_ranks) = ctx.table_bounds(seg, l0, met)?;
        let mut added: Vec<Vec<(u32, u32)>> = (0..nblocks).map(|_| Vec::new()).collect();
        let mut unplaced: Vec<(u32, u32)> = Vec::new();
        for (i, &slot) in self.fs().snap_added.borrow().iter().enumerate() {
            if LOOKS && i & 63 == 63 && self.abandon_asked() {
                return Err(std::io::ErrorKind::Interrupted.into());
            }
            let key = self.mem().key_of(self.mem().entry(slot as usize));
            if seg.below_lo(key) || seg.hi.as_ref().is_some_and(|h| key >= h.as_slice()) {
                continue;
            }
            #[cfg(test)]
            key_tabled();
            let (b, cut) = self.filed_owner(seg, key, &mut unplaced);
            added[b].push((slot, cut));
        }
        let filed = added.iter().map(Vec::len).sum();
        Ok(BlockTable {
            slots: vec![None; nblocks],
            dense: vec![None; nblocks],
            reads: vec![0; nblocks],
            touched: vec![0; nblocks],
            listed: vec![u32::MAX; nblocks],
            last_key: {
                let mut k = Vec::new();
                match seg.blob.keys().checked_sub(1) {
                    Some(r) if self.cache_key_at(seg, r, &mut k) => k,
                    _ => Vec::new(),
                }
            },
            pieces,
            piece_ranks,
            snap_at: std::cell::OnceCell::new(),
            snap_span: BuildCtx::snap_span(seg, unsealed),
            fsnap_span: BlockTable::base_spans(seg, unsealed),
            snap_gen: self.fs().snap_gen.get(),
            added,
            filed,
            dirty: vec![false; nblocks],
            marked: vec![false; nblocks],
            unbuildable: Vec::new(),
            unplaced,
            layout: self.layout_of_seg(seg),
            blob: seg.blob.id(),
            keyseq: seg.keyseq,
            _charge: TableCharge::new(&self.shared.own().block_tables, nblocks),
        })
    }

    /// The snapshot's bounds walked for `table` where it has none and the
    /// store is under a cipher, ahead of the build that would walk them: the
    /// walk rests (`bounds_rest`), so the scan's cursor over the partition,
    /// `pr`, is put down across it and placed afresh by its next run.
    #[inline]
    pub(super) fn snap_ahead(
        &self,
        pr: &mut PartReader<'_>,
        table: &BlockTable,
        seg: &Seg,
        unsealed: &Snapshot,
    ) -> Result<()> {
        if self.shared.pager.is_some() && table.snap_at.get().is_none() {
            pr.close();
            table.snap_at(self, seg, unsealed)?;
        }
        Ok(())
    }

    /// A block with no form in this handle's table built and filed into it,
    /// as the block walk does on reaching one: the block's records asked of
    /// the kernel where the store is out of core (`Reader::blocks_willneed`),
    /// the
    /// form materialized from the sources and the snapshot, counted by its
    /// kind, and its bytes listed and shed against the budget. In a scan
    /// under a pin with an end, at the published forms' position, the
    /// published one in its place (`Reader::adopt_form`).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn build_slot(
        &self,
        ctx: &BuildCtx,
        src: Sources,
        pr: Option<&mut PartReader<'_>>,
        table: &mut BlockTable,
        pi: usize,
        b: usize,
        unsealed: &Snapshot,
    ) -> Result<()> {
        let seg = src.seg;
        if let Some(form) = self.adopt_form(pi, b) {
            self.count_takes(1);
            let bytes = self.fbytes(&form);
            table.slots[b] = Some(form);
            self.list_built_bytes(pi, b, table, bytes);
            self.shed(pi, b, table);
            return Ok(());
        }
        let lo = b * CACHE_BLOCK;
        let hi = ((b + 1) * CACHE_BLOCK).min(seg.blob.keys());
        if self.blocks_willneed(seg) {
            let n = seg.raw().willneed_ranks(lo, hi - lo, WILLNEED_CAP);
            self.zbump(|s| &s.zblkwillneeds);
            if n > 0 {
                self.zbump(|s| &s.zwillneedasks);
            }
        }
        let built = self.share_form(ctx.materialize(src, pr, table, b, unsealed)?);
        self.count_built_kind(&built);
        let bytes = self.fbytes(&built);
        table.slots[b] = Some(built);
        self.list_built_bytes(pi, b, table, bytes);
        self.shed(pi, b, table);
        Ok(())
    }

    /// Whether a hot wide block's walks have paid for its copy, at the walk
    /// `w.walks` counts (`Options::forms_copy_hot_wide`): the keys its
    /// earlier walks merged against the `entries` the copy will merge,
    /// every source's run over the block and the block's records. The block
    /// is copied at the walk where the rent the walks before it paid reaches
    /// the price -- a buyer who knew how many walks were to come would have
    /// paid at least half of that -- on the one assumption that a walk
    /// merges a key for about what a copy merges an entry for: over the
    /// scrambled E's tail at a hundred and three hundred thousand keys a
    /// walk took about 140 ns a key and the copy 110-230 ns an entry. A
    /// fixed ratio of a walk to a hundred copied keys, the suite's walk of
    /// fifty, bought at a third of the copy's price; paired against it the
    /// scrambled E read 0.95-1.07x over four sittings with the unscrambled E,
    /// which walks nothing wide, leaning as far. A copy refused its room
    /// (`copy_room`) keeps the rent, and is asked for at the next walk.
    pub(super) fn wide_copy_pays(&self, w: &WideBlock, entries: usize) -> bool {
        w.walks >= 2 && w.rent_keys >= entries as u64
    }

    /// The most bytes the copy of one block past the wide bound stays at in
    /// the block cache: a part of the budget (`COPY_PART`), a caller's
    /// handle's of its share, and no bound where there is no budget.
    #[cold]
    #[inline(never)]
    pub(super) fn copy_part(&self) -> usize {
        match self.cache_budget() {
            0 => usize::MAX,
            budget => budget / COPY_PART,
        }
    }

    /// The most bytes the build of such a copy may take, which are given
    /// back in the call that takes them: what this handle's blocks leave of
    /// the budget, half of it at the most, and a copy's own part where they
    /// leave less, as in a cache that has filled.
    #[cold]
    #[inline(never)]
    fn build_part(&self) -> usize {
        match self.cache_budget() {
            0 => usize::MAX,
            budget => budget
                .saturating_sub(self.fs().cache_bytes.get())
                .min(budget / 2)
                .max(budget / COPY_PART),
        }
    }

    /// The room for the build of a copy that merges `entries` entries, taken
    /// until what is answered is dropped: none where what it takes at its
    /// peak (`COPY_ENTRY_PEAK`) is past the handle's own room for a build
    /// (`build_part`), or, with the builds every handle of the store has in
    /// progress, past half of the whole budget. A handle's share is of what
    /// the others hold built, which a build in progress is no part of.
    #[cold]
    #[inline(never)]
    pub(super) fn copy_room(&self, entries: usize) -> Option<CopyRoom> {
        let bytes = entries.saturating_mul(COPY_ENTRY_PEAK);
        let most = match self.whole_budget() {
            0 => usize::MAX,
            budget => budget / 2,
        };
        if bytes > self.build_part() {
            return None;
        }
        CopyRoom::take(&self.shared.copies_building, bytes, most)
    }

    /// Block `b`'s copy built in place of the form its walks have paid for:
    /// a covered block's, or that of a wide one of `wide` entries, which is
    /// made where there is room for its build (`copy_room`) and walked on
    /// where there is none.
    #[cold]
    #[inline(never)]
    pub(super) fn recopy_slot(
        &self,
        src: Sources,
        table: &mut BlockTable,
        (pi, b): (usize, usize),
        unsealed: &Snapshot,
        wide: Option<usize>,
    ) -> Result<()> {
        // Held until the copy is the cache's own.
        let _room = match wide.map(|entries| self.copy_room(entries)) {
            Some(None) => return Ok(()),
            room => room,
        };
        self.unlist(pi, b, table);
        let built = std::sync::Arc::new(
            BuildCtx {
                dense_from: 1,
                copy_dense: true,
                wide_copy: wide.is_some(),
                ..self.build_ctx()
            }
            .materialize(src, None, table, b, unsealed)?,
        );
        self.fs().recopies.set(self.fs().recopies.get() + 1);
        self.count_built_kind(&built);
        let bytes = self.fbytes(&built);
        table.slots[b] = Some(built);
        self.list_built_bytes(pi, b, table, bytes);
        self.shed(pi, b, table);
        Ok(())
    }

    /// The most bytes of keys and values patches grow block `b`'s form of
    /// `entries` keys to: twice what it is built to hold (`form_room`), and
    /// no more than a block's part of the budget (`copy_part`), which one
    /// that is no wide block's copy passes to twice the least room a form is
    /// given.
    #[cold]
    #[inline(never)]
    fn most_grown(&self, table: &BlockTable, b: usize, entries: usize) -> usize {
        let most = (2 * form_room(entries)).min(self.copy_part());
        match table.slots[b].as_deref() {
            Some(Cached::Block(blk)) if blk.wide => most,
            _ => most.max(2 * FORM_BYTES_MIN),
        }
    }
}
