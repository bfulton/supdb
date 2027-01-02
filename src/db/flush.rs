//! Sealing the memtable, syncing, flushing, checkpoints, and the states the
//! writer publishes.

use super::*;

/// The room a seal asks for a piece of `share` of its table's bytes in
/// `keys` keys, in a store kept in one file: a quarter over for what a
/// segment adds and sixteen bytes a key of its index, and for its head and
/// its tail as much as the piece again, two pages at the least and sixteen
/// at the most: sixteen whatever the piece, a table sealed into thousands of
/// pieces of a page or two asked sixteen for each it held open.
fn piece_room(share: u64, keys: u64) -> u64 {
    share + share / 4 + keys * 16 + share.clamp(8 << 10, 64 << 10)
}

/// How many of the tables a store would seal the index of the shared table
/// made for the writer's own puts is sized for, at the most (`Db::share`).
/// At one and at two, half a million operations of a mix whose keys lie
/// scattered filled it over three million keys, and its seal cost more than
/// the index had.
pub(super) const OWN_PUTS_SEALS: usize = 4;

/// Why the table a `sync` handed to a seal has no fresh one in its place
/// (`Db::take_fresh_mem`).
pub(super) enum NotFresh {
    /// A failure the wait for it met: one the store keeps, or the segment
    /// work's, which is answered once.
    Met(std::io::Error),
    /// The fresh table's memory, refused.
    Refused(std::io::Error),
}

impl From<NotFresh> for std::io::Error {
    fn from(e: NotFresh) -> std::io::Error {
        match e {
            NotFresh::Met(e) | NotFresh::Refused(e) => e,
        }
    }
}

/// `cut_ranges` over a seal's table: `mem` in `order`, or `stream`, the
/// copy of it the seal writes from. A function of its own, handed what the
/// seal's walk of the keys reads: a closure over it in the seal's body kept
/// it in memory for the walk of every table, cut or not (`cost`, `merge`).
#[cold]
#[inline(never)]
fn cut_table(
    ranges: Vec<Fence>,
    mem: &MemTable,
    stream: Option<&Snapshot>,
    order: &[u32],
    inline_max: usize,
    cap: usize,
    numbered: usize,
) -> Result<Vec<Fence>> {
    let key_at = |at: usize| match stream {
        Some(s) => s.key_of(&s.ents[at]),
        None => mem.key_of(mem.entry(order[at] as usize)),
    };
    // A key's record at the most: its writes', or a run's that goes to a
    // block.
    let most = record_past_key(inline_max);
    let mut offs = Vec::new();
    let mut record = |at: usize| {
        let (writes, bytes) = match stream {
            Some(s) => {
                let (n, v) = s.arena.run(s.ents[at].frun);
                (n as usize, v.len())
            }
            None => {
                mem.live_offs_into(mem.entry(order[at] as usize), &mut offs, SEE_ALL);
                let bytes = offs.iter().map(|&o| mem.value_at(o).len()).sum();
                (offs.len(), bytes)
            }
        };
        key_at(at).len() + (RECORD_OVERHEAD * writes.max(1) + bytes).min(most)
    };
    cut_ranges(ranges, order.len(), cap, numbered, &key_at, &mut record)
}

/// `ranges` with each cut ahead of a key whose record could take its
/// piece's key section past `cap`, as a merge cuts its output
/// (`Emitter::cut`): a batch committed whole is one table, whatever its
/// size. `key_at` and `record` are the table's `n` keys in order and the
/// most each one's record takes; `numbered` is how many pieces have a
/// number.
#[cold]
#[inline(never)]
fn cut_ranges<'a>(
    ranges: Vec<Fence>,
    n: usize,
    cap: usize,
    numbered: usize,
    key_at: &dyn Fn(usize) -> &'a [u8],
    record: &mut dyn FnMut(usize) -> usize,
) -> Result<Vec<Fence>> {
    let mut out = Vec::new();
    let mut at = 0;
    for (mut lo, hi) in ranges {
        let mut section = 0;
        while at < n {
            let k = key_at(at);
            if hi.as_ref().is_some_and(|h| k >= h.as_slice()) {
                break;
            }
            let len = record(at);
            if section > 0 && section + len > cap {
                let join = cut_join(Some(key_at(at - 1)), k)?;
                out.push((std::mem::replace(&mut lo, join.clone()), Some(join)));
                section = 0;
            }
            section += len;
            at += 1;
        }
        out.push((lo, hi));
    }
    debug_assert!(out.len() <= numbered, "{} pieces of {numbered}", out.len());
    Ok(out)
}

impl Db {
    /// Commit what is staged as `commit` does, then freeze the memtable and
    /// hand the frozen table to a thread that writes it in today's store format
    /// as one immutable segment, or as one for each partition its keys touch:
    /// renamed into place (the name carrying the covered end-sequence) and
    /// synced, its ordered index beside it or a moment later, and the segment
    /// work told, which lands it in two phases. Readable: it publishes the
    /// segment to readers and retires the frozen table. Durable: it writes the
    /// manifest, syncs the directory, and retires the log files it covers.
    /// Readers have the frozen table until the segment's sync has returned
    /// `Ok`, and for good where it fails: a reader is given bytes from memory,
    /// or from a file whose sync has returned `Ok`, since the kernel drops the
    /// pages of a write it could not make. Until the manifest names the segment
    /// the writes are as durable as their commits made them (`SyncPolicy`): a
    /// crash before that leaves a segment the manifest does not name, swept at
    /// open, and the open replays what the log holds of them. Commits continue
    /// into the log while it runs. A trigger with `FROZEN_CAP` tables frozen
    /// waits for room, which the oldest seal's readable landing makes
    /// (`land_seal`, the writer's backpressure); a table a `sync` handed
    /// without a freeze (`hand_tail`) is a seal in flight beside them, holding
    /// no place in the list, and the seals land in the order they were handed.
    pub fn seal(&mut self) -> crate::Result<()> {
        self.seal_live(false).map_err(crate::Error::from)
    }

    /// `seal`, and with `force` of a live table that reads empty too: a
    /// shared table the writer is leaving (`unshare`) is frozen whatever
    /// it holds, since only a freeze waits its writers out, and one found
    /// empty once they are out is taken off the frozen list again
    /// (`unfreeze`), no seal handed for it.
    pub(super) fn seal_live(&mut self, force: bool) -> Result<()> {
        let _op = self.op();
        if self.pending_err.is_some() || self.shared.maint_err_waits() {
            self.seal_answers()?;
        }
        // And the stop's flag, which is raised before its answer is left
        // (`Shared::wedge`), as a `sync` and a `flush` read it
        // (`commit_staged`): a seal that fell between the two logged its
        // batch and heard the stop at its landing.
        if self.shared.seal_wedged.load(AtomicOrdering::Acquire) {
            let e = self.keep_wedged();
            return Err(self.refuse_commit(e));
        }
        // Sharing on demand: a seal makes the next table, so it is where
        // leaving the shared form costs nothing, and with no handle that
        // writes the next table is the one writer's.
        if self.share_next {
            if !self.handle_wrote() {
                self.share_next = false;
                self.shared.share_counts[2].fetch_add(1, AtomicOrdering::Relaxed);
                // The handles' writes taken as seen here: a seal of a table a
                // scan closed found none since the close, and the writes
                // before it, in the closed table, are no handle's ask of the
                // one writer's table at the next look (`share_look`).
                self.share_seen = self.shared.handle_writes().0;
                self.share_wrote = false;
                self.share_puts = [false; 2];
            } else if self.scan_closed().is_some() && !self.handle_alone_wrote() {
                // A table a scan closed was not filled, so with no handle that
                // writes the next is for the writer's own puts as the first was
                // (`share`). At the whole size, a store scanned between its
                // puts zeroed the index of a table that holds the store for
                // every few of them.
                self.share_puts_for.set(self.own_puts_bytes());
            }
        }
        // A table a sync handed to a seal is already going: what is live
        // after this is a fresh table, and empty. A run's that takes no more
        // writes until it is closed goes here.
        if self.mem_handed.is_some() {
            if self.run_waits() {
                return self.close_cut_run(None);
            }
            self.take_fresh_mem()?;
        }
        if self.mem().ordered {
            // The ordered memtable is the direct segment: committing what
            // is staged and closing it is the seal.
            self.commit_direct()?;
            let closed = if self.run_was_refused() {
                self.close_cut_run(None)
            } else {
                self.close_direct()
            };
            if closed.is_err() {
                self.hold_run_writes();
            }
            return closed;
        }
        // What is staged commits as a commit commits it: a failure drops
        // the batch and marks nothing, and the mark follows the sync
        // (`commit`).
        // A seal that rotates the file (`Options::seal_rotates_wal`, a
        // test's seam) syncs it first, whatever the policy
        // (`seal_log_synced`).
        #[cfg(feature = "testing")]
        let synced = self.opts.seal_rotates_wal() && {
            self.seal_log_synced()?;
            true
        };
        #[cfg(not(feature = "testing"))]
        let synced = false;
        if !synced {
            // Synced when the policy is due and not otherwise: the seal no
            // longer rotates the file, so nothing about the seal needs the
            // log synced. Due by a commit, the seal's own of what is
            // staged, under either policy: the count `EveryN` keeps may
            // stand at n with nothing staged, after an open that replayed
            // as many, and it is the next commit's to pay, not a seal's
            // that commits nothing.
            let staged = self.wal.staged();
            if let Err(e) = self.log_commit() {
                return Err(self.fail_staged(e));
            }
            if staged {
                self.unsynced = self.unsynced.saturating_add(1);
            }
            let due = match self.opts.sync {
                SyncPolicy::Always => staged,
                SyncPolicy::EveryN(n) => staged && self.unsynced >= n,
                SyncPolicy::Explicit | SyncPolicy::Unlogged => false,
            };
            if due {
                if let Err(e) = self.sync_wal() {
                    return Err(self.sync_failed(e));
                }
            }
            self.r.mem().commit(self.wkey.writing());
        }
        // A closed live table is replaced whatever it holds: nothing writes
        // into it again, and a write it refused waits on this seal for the
        // next table (`Db::write_shared_own`). Asked only of an empty one,
        // the one case it changes, so a seal of a store in the clear pays
        // nothing for it (`cost`).
        // A shared table a refused block marked full is replaced too,
        // empty as the refusal left it: its writes answer the refusal for
        // as long as it stands (`SharedTable::refused`).
        if self.mem().is_empty()
            && !force
            && !self.mem().closed.load(AtomicOrdering::Acquire)
            && !self.mem().full()
        {
            return Ok(());
        }
        // One that holds nothing but dropped batches has nothing to seal,
        // and is replaced all the same: what a drain leaves live is empty,
        // as a checkpoint asks (`Db::checkpoint`), and a read passes it by.
        if self.mem().bare() {
            let fresh = std::sync::Arc::new(self.fresh_table()?);
            self.set_mem(fresh);
            self.mem_bytes = 0;
            return Ok(());
        }
        self.land_seal()?;
        if let Some(memory) = self.opts.memory_budget {
            self.landed_let_go(memory);
        }
        let frozen = self.freeze()?;
        self.mem_bytes = 0;
        if frozen.is_empty() {
            self.unfreeze(&frozen);
            return Ok(());
        }
        if frozen.shared.is_some() {
            self.max_key_stale = true;
            self.max_key_short = true;
            // A shared table's writes are in no log and took no number of
            // the store's sequence as they were made, so the table takes
            // one at its freeze: its seal then ends past every seal before
            // it, which is the order the pieces are read in (`age_order`),
            // and a run of ordered ingest begun after it starts past what
            // no manifest covers yet and says so (`owes_sync`). Without it
            // two tables sealed with no logged write between them carried
            // one sequence, their pieces ordered by name, and a reopened
            // store read the older piece's values over the newer one's put.
            self.wal.seq += 1;
            self.unframed_to = self.wal.seq;
        }
        self.seal_table(frozen, self.wal.seq)
    }

    /// Whether the writer's seals, and its waits for a landing, go past a
    /// failure that waits for a commit (`pending_err`, `Shared::maint_err`):
    /// in a store that takes each write by itself (`Atomicity::Write`), where
    /// nothing is staged that the failure would drop. The write a seal is for
    /// stands or fails by itself there, and the failure stays where it waits.
    /// One the store keeps is every call's answer, the writer's (`Db::lost`)
    /// and the segment work's (`Shared::wedge`).
    #[cold]
    #[inline(never)]
    pub(super) fn goes_past(&self) -> bool {
        self.opts.atomicity == Atomicity::Write
            && self.lost.is_none()
            && !self.shared.seal_wedged.load(AtomicOrdering::Acquire)
    }

    /// What a seal answers before it takes anything: a failure that waits,
    /// as a commit answers it. The segment work's is looked for as a commit
    /// looks for it (`Db::commit`): a seal commits what is staged, and behind
    /// a failure nobody has heard it logged the batch and marked it before its
    /// wait for the landing answered the failure.
    #[cold]
    #[inline(never)]
    fn seal_answers(&mut self) -> Result<()> {
        if self.goes_past() {
            return Ok(());
        }
        if let Some(e) = self.pending_err.take() {
            return Err(self.refuse_commit(e));
        }
        match self.shared.take_maint_err() {
            Some(e) => Err(self.refuse_for_maint(e)),
            None => Ok(()),
        }
    }

    /// The segment work's failure a wait for a landing met, where the wait
    /// answers it (`goes_past`).
    #[cold]
    #[inline(never)]
    pub(super) fn wait_answers(&mut self) -> Option<std::io::Error> {
        if self.goes_past() {
            return None;
        }
        let e = self.shared.take_maint_err()?;
        Some(self.heard(e))
    }

    /// Whether a handle alive has written since the store last found the
    /// handles quiet (`handle_alone_wrote`), or the writer has put, whose
    /// puts ask as a handle's writes do, for a seal choosing its next table
    /// (`seal_live`).
    pub(super) fn handle_wrote(&self) -> bool {
        self.share_puts != [false; 2] || self.handle_alone_wrote()
    }

    /// Whether a handle alive has written since the store last found the
    /// handles quiet: over a live table a scan closed, since that scan's count
    /// (`SharedTable::idle_seen`), since the close says they were quiet
    /// across the scans before it; otherwise since the writer's last look
    /// (`share_look`), or at that look.
    fn handle_alone_wrote(&self) -> bool {
        let (total, alive) = self.shared.handle_writes();
        if !alive {
            return false;
        }
        match self.scan_closed() {
            Some(st) => total != st.idle_seen.load(AtomicOrdering::Relaxed),
            None => self.share_wrote || total != self.share_seen,
        }
    }

    /// The live table where it is a shared one a scan closed
    /// (`Reader::leave_idle`).
    fn scan_closed(&self) -> Option<&SharedTable> {
        let mem = self.mem();
        mem.shared.as_deref().filter(|st| {
            mem.closed.load(AtomicOrdering::Acquire)
                && st.idle_tag.load(AtomicOrdering::Acquire) != 0
        })
    }

    /// Sharing on demand (`Atomicity::Write`), looked at where a
    /// commit begins, the one place the writer changes the kind of its
    /// live table for want of one.
    ///
    /// The writer's own puts ask as a handle's writes do, for a shared table
    /// writes a put over the value it replaces, which the one writer's does
    /// not.
    ///
    /// A handle writes when it is alive and has asked a write of a shared
    /// table since the look before (`Shared::handle_writes`): one alive
    /// and idle, which wrote once and now only reads, does not. Over the
    /// one writer's table such a handle is one whose write the table
    /// refused, and a shared table is installed for it. Over a shared
    /// table: with a handle that has written since the look before, alive
    /// or gone, nothing, and the rent starts over. With none, the writer's
    /// own writes into the table and the entries its own scans asked for
    /// since its last look are added to the rent, from the first look that
    /// found none, and once the rent has come to the table's entries the
    /// writer leaves it (`unshare`): leaving costs a seal of those entries
    /// and a merge of its piece, so the store has done about that much
    /// work in the form that suits its work less before it pays to leave,
    /// and a store whose handles come and go pays for a leave only after
    /// as much work without them. An empty table is left at the second
    /// look to find no handle, since leaving it costs no seal.
    #[inline(always)]
    pub(super) fn share_look(&mut self) -> Result<()> {
        if !self.shared.shares {
            return Ok(());
        }
        self.share_looked()
    }

    /// `share_look` in a store that shares: out of line, since what it keeps
    /// across its calls was every commit's of a store that does not.
    #[inline(never)]
    fn share_looked(&mut self) -> Result<()> {
        // A scan of everything asks for more entries than a count holds.
        let own_writes = std::mem::take(&mut self.share_own);
        let work = own_writes
            .saturating_add(self.r.share_scanned.take())
            .saturating_add(self.r.share_passed.take());
        // A handle that writes: one alive that has written since the last
        // look, a write it was refused or its claim among them -- not one
        // that is alive and idle. Kept for the seal this commit may make,
        // which chooses the next table by it (`seal_live`). A handle that
        // wrote since and is gone asks for no table, but the work since
        // was done beside it.
        let (total, alive) = self.shared.handle_writes();
        // And the writer's own puts, where they go to the shared table.
        let own = std::mem::take(&mut self.share_puts[0]);
        self.share_puts[1] = own;
        let seen = std::mem::replace(&mut self.share_seen, total);
        let handles = total != seen;
        // A shared table keeps no log to count its writes by, so those since
        // the last look are counted here (`Db::points_far_now`).
        self.points_near
            .wrote(own_writes.saturating_add(total.wrapping_sub(seen)));
        let moved = handles || own;
        let wrote = (handles && alive) || own;
        self.share_wrote = wrote;
        if self.mem().shared.is_none() {
            self.share_quiet = false;
            if wrote {
                self.share(handles && alive)?;
            }
            return Ok(());
        }
        if moved {
            self.share_quiet = false;
            // A table a scan closed while no handle wrote
            // (`Reader::leave_idle`) refuses the handle that has come since,
            // as the one writer's table does: it is replaced by a fresh
            // shared one, as that is. A write since the look before that
            // the close found already made is in the closed table, and asks
            // for nothing (`handle_wrote`).
            if wrote && self.mem().closed.load(AtomicOrdering::Acquire) && self.handle_wrote() {
                self.share(handles && alive)?;
            }
            return Ok(());
        }
        // The first look to find none: the work since the look before may
        // have been done beside a handle that wrote, so the rent starts
        // here, at nothing.
        if !std::mem::replace(&mut self.share_quiet, true) {
            self.share_rent = 0;
            return Ok(());
        }
        self.share_rent = self.share_rent.saturating_add(work);
        let n = self.mem().len() as u64;
        if self.share_rent >= n && !(n == 0 && self.shared.handle_waits()) {
            self.unshare()?;
        }
        Ok(())
    }

    /// The live table made a shared one for the handles that asked
    /// (`share_look`): a run of ordered ingest closed and a table with
    /// writes frozen under it, as a seal does both, and an empty one
    /// replaced. `whole` where a handle asked, for whose first writes the
    /// table is made whole; for the writer's own puts alone its pages come as
    /// they are written (`MemTable::paged`), since the commit that installs it
    /// is one of a mix's.
    ///
    /// The index is zeroed whole in that commit all the same, and for those
    /// puts it is sized for `OWN_PUTS_SEALS` of the tables the store would
    /// seal, whatever the options size a table for: over three million keys
    /// the index of a table that holds the store was 128 MiB, 16 ms of the
    /// first put, for some two hundred thousand keys put. A table those puts
    /// fill has earned its next the whole size (`share_puts_for`).
    pub(super) fn share(&mut self, whole: bool) -> Result<()> {
        self.share_next = true;
        // The mark the table this installs is made whole by, taken by
        // whichever of the seal and the line after it makes the table
        // (`fresh_table`). A seal that makes none leaves it for the next
        // of these, which sets it again.
        self.share_flip.set(whole);
        self.share_puts_for
            .set(if whole { 0 } else { self.own_puts_bytes() });
        self.seal()?;
        if self.share_next && self.mem().shared.is_none() {
            self.set_mem(std::sync::Arc::new(self.fresh_table()?));
        }
        if self.mem().shared.is_some() {
            self.shared.share_counts[0].fetch_add(1, AtomicOrdering::Relaxed);
        }
        Ok(())
    }

    /// The bytes of values the index of a table for the writer's own puts is
    /// sized for (`TableFor::OwnPuts`).
    fn own_puts_bytes(&self) -> usize {
        let seals_at = self.threshold_for(self.opts.seal_idle && self.read_mode.2);
        OWN_PUTS_SEALS.saturating_mul(seals_at)
    }

    /// The shared live table left for the one writer's (`share_look`):
    /// frozen under one whatever it holds, its writers waited out by the
    /// freeze, and sealed, or taken off the frozen list where they left it
    /// empty. The freeze settles the table, and the store reads with its
    /// block cache from there, the table on its way to a segment
    /// (`State::sharing`).
    pub(super) fn unshare(&mut self) -> Result<()> {
        // A test's hold (`Db::hold_unshare`): the look has found no handle
        // that writes, and the table is not closed yet.
        let hold = &self.shared.shared_grace_hold;
        if hold.load(AtomicOrdering::Acquire) & 16 != 0 {
            hold.fetch_or(32, AtomicOrdering::AcqRel);
            while hold.load(AtomicOrdering::Acquire) & 16 != 0 {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            hold.fetch_and(!32, AtomicOrdering::AcqRel);
        }
        self.share_next = false;
        self.shared.share_counts[1].fetch_add(1, AtomicOrdering::Relaxed);
        self.seal_live(true)
    }

    /// `table`, the empty table this call's freeze put at the back of the
    /// frozen list, taken off it: no seal was handed for it, so no landing
    /// will, and its writers are out (`close_shared`), so nothing
    /// is lost with it. The landings retire the list's front and only the
    /// writer freezes, so nothing has joined the list behind it.
    pub(super) fn unfreeze(&mut self, table: &std::sync::Arc<MemTable>) {
        debug_assert!(
            table.is_empty(),
            "only a table with nothing in it is unfrozen"
        );
        let old = self.publish_writer(|cur| State {
            forms: Reader::forms_for(&cur.segs),
            snap: AtomicPtr::new(std::ptr::null_mut()),
            reader_scans: AtomicU64::new(cur.reader_scans.load(AtomicOrdering::Relaxed)),
            forms_at: AtomicUsize::new(FORMS_AT_NONE),
            forms_complete: std::sync::atomic::AtomicBool::new(false),
            scans: AtomicU64::new(0),
            forms_bytes: AtomicUsize::new(0),
            forms_carried: AtomicUsize::new(0),
            segs: cur.segs.clone(),
            mem: cur.mem.clone(),
            frozen: cur
                .frozen
                .iter()
                .filter(|t| !std::sync::Arc::ptr_eq(t, table))
                .cloned()
                .collect(),
            gen: cur.gen + 1,
            forms_gen: cur.gen + 1,
            born: 0,
            lives: cur.lives,
            replaced: std::sync::Mutex::new(Vec::new()),
            mean_key_bytes: cur.mean_key_bytes,
            data_bytes: cur.data_bytes,
            part_totals: cur.part_totals,
            l0_aligned: cur.l0_aligned,
            parts: cur.parts,
            piece_runs: cur.piece_runs.clone(),
            placed: cur.placed.clone(),
            fence_words: cur.fence_words.clone(),
            segs_tombs: cur.segs_tombs,
            segs_bare: cur.segs_bare,
            parts_scan: cur.parts_scan,
            layout: cur.layout.clone(),
        });
        self.published(old);
    }

    /// A fresh live table of the kind the writer last chose: a shared one
    /// where the option says every table is (`Options::shared_writers`) or
    /// a handle asked and one still writes (`share_next`), and the one
    /// writer's otherwise.
    ///
    /// A block the kernel or the allocator will not give is the error,
    /// with nothing published; the flip to a populated table is put back
    /// for the next.
    pub(super) fn fresh_table(&self) -> Result<MemTable> {
        let shared = self.opts.shared_writers || self.share_next;
        if shared && self.shared.shares && !self.r.sharing() {
            self.share_begins();
        }
        let of = match (shared, self.share_puts_for.take()) {
            (false, _) => TableFor::Writer,
            (true, 0) => TableFor::Handles,
            (true, bytes) => TableFor::OwnPuts(bytes),
        };
        let mut t = self.opts.table_of(
            of,
            &self.shared.table_pool,
            self.shared.shared_cap.load(AtomicOrdering::Relaxed),
            self.shared.standing(self.state()),
            &self.shared.seal_counts.publishes,
            Platform::Unread(&self.shared.table_pool.3),
        )?;
        // Where the thread that writes the full table out has a processor of
        // its own. On one, it takes the processor inside whichever commit is
        // long enough, and this makes the longest of a load's one longer: over
        // 300,000 keys, two tables, the hundredth that is longest was half
        // again as long.
        if !shared && self.filled_slots > 0 && crate::bytes::processors() > 1 {
            t.index_ahead(self.filled_slots / 2);
        }
        t.born = self.shared.readers.birth();
        t.recs_bound
            .store(recs_bound(&self.opts), AtomicOrdering::Relaxed);
        // One made as the store closes takes no write: none of the store's
        // seals would come for it.
        if shared && self.shared.ended.load(AtomicOrdering::Relaxed) {
            t.closed.store(true, AtomicOrdering::Relaxed);
            t.mark_settled();
        }
        // The table the writer installs for its handles, made whole here,
        // before anyone else has it.
        if shared && self.share_flip.take() {
            match t.populate_shared() {
                Ok(n) => {
                    self.shared
                        .share_populated
                        .fetch_add(n as u64, AtomicOrdering::Relaxed);
                }
                Err(e) => {
                    self.share_flip.set(true);
                    return Err(e);
                }
            }
        }
        Ok(t)
    }

    /// Sharing on demand: the store about to have a shared table no scan has
    /// closed, where none stood, whoever makes it -- the look that a handle's
    /// write or the writer's own asked it of (`share`), or a seal over a table
    /// a scan had closed, whose writer or handles have written since
    /// (`handle_wrote`).
    ///
    /// The writer's tables go, the upkeep taken home for it, with what
    /// the state publishes of them: from here until the shared tables have
    /// settled no form is kept (`Reader::cache_on`), so they would stand
    /// for the whole stretch as memory nothing reads. The states of the
    /// stretch carry no form and keep no table for a look
    /// (`replaced_from_in`), so nothing is carried out of it either: the
    /// first form after it is made over tables nothing writes again, as
    /// in a store just opened. A live table a scan settled
    /// (`Reader::leave_idle`) is the one frozen when a handle comes
    /// back to it, and the forms made over it go here with the rest.
    #[cold]
    #[inline(never)]
    fn share_begins(&self) {
        self.take_back_upkeep();
        self.drop_blocks_for(6);
    }

    /// Where the state a publish of `fresh` as the live table makes keeps
    /// tables from, for the upkeep's look (`replaced_from_in`): nowhere
    /// where `fresh` is a shared table or one stands in the state the
    /// writer holds.
    #[inline]
    pub(super) fn kept_from(&self, fresh: &MemTable) -> Option<Keep> {
        let sharing = self.shared.shares && (fresh.shared.is_some() || self.state().sharing());
        debug_assert!(
            !sharing || self.fs_home(),
            "the upkeep is lent as a shared table begins to stand (`share_begins`)"
        );
        let from = Db::replaced_from_in(&self.opts, &self.shared, sharing);
        if self.shared.kept_hold.load(AtomicOrdering::Relaxed) & KEPT_HOLD_FREEZE != 0 {
            Db::freeze_held(&self.shared, from, self.state().lives);
        }
        from
    }

    /// A test's hold (`Db::look_inside_a_freeze`): the writer, between
    /// its read of where the upkeep's look stands and the publish that
    /// keeps tables from there, waits once, where the look it read stands
    /// behind the state it freezes (`lives`), until the look has stored
    /// its position and trimmed. Where it has, the chain is marked whole
    /// (`KEPT_CHAINED`).
    #[cold]
    #[inline(never)]
    pub(super) fn freeze_held(shared: &Shared, from: Option<Keep>, lives: u64) {
        if shared.kept_hold.load(AtomicOrdering::Acquire) & KEPT_HOLD_FREEZE == 0
            || !from.is_some_and(|k| k.from != u64::MAX && k.from < lives)
        {
            return;
        }
        Db::set_hold_bit(&shared.kept_hold, KEPT_HOLD_FREEZE, false);
        if Db::freeze_chain_wait(shared, KEPT_HOLD_FREEZE, |_, holding| {
            holding & KEPT_HOLD_LOOK_TRIMMED != 0
        }) {
            shared
                .kept_holding
                .fetch_or(KEPT_CHAINED, AtomicOrdering::AcqRel);
        }
    }

    /// A test's hold (`Db::look_inside_a_freeze` between the reads): the
    /// writer, between the two reads of its ask (`State::keeps_short`),
    /// waits once, where the publish found the look behind the state it
    /// made (`lives`), until the look has stored its position and trimmed
    /// that state's list. Where it has, the chain is marked whole.
    #[cold]
    #[inline(never)]
    pub(super) fn ask_held(shared: &Shared, keep: Option<Keep>, lives: u64) {
        if shared.kept_hold.load(AtomicOrdering::Acquire) & KEPT_HOLD_ASK == 0
            || !keep.is_some_and(|k| k.from != u64::MAX && k.from < lives)
        {
            return;
        }
        Db::set_hold_bit(&shared.kept_hold, KEPT_HOLD_ASK, false);
        if Db::freeze_chain_wait(shared, KEPT_HOLD_ASK, |_, holding| {
            holding & KEPT_HOLD_LOOK_TRIMMED != 0
        }) {
            shared
                .kept_holding
                .fetch_or(KEPT_CHAINED, AtomicOrdering::AcqRel);
        }
    }

    /// A wait of `look_inside_a_freeze`'s holds: `mine` marked waiting in
    /// `Shared::kept_holding` until `go`, asked of the holds and of the
    /// waits, says to go on, a minute at most; whether it said so. It
    /// spins: the writer and the upkeep thread each wait here once, for
    /// the other's step, and the chain makes no thread and parks none.
    #[cold]
    #[inline(never)]
    pub(super) fn freeze_chain_wait(shared: &Shared, mine: u8, go: fn(u8, u8) -> bool) -> bool {
        shared.kept_holding.fetch_or(mine, AtomicOrdering::AcqRel);
        let t = std::time::Instant::now();
        let went = loop {
            let hold = shared.kept_hold.load(AtomicOrdering::Acquire);
            let holding = shared.kept_holding.load(AtomicOrdering::Acquire);
            if go(hold, holding) {
                break true;
            }
            if t.elapsed() >= std::time::Duration::from_secs(60) {
                break false;
            }
            std::hint::spin_loop();
        };
        shared.kept_holding.fetch_and(!mine, AtomicOrdering::AcqRel);
        went
    }

    /// A seal's piece laid from the table's copy a batch of records at a
    /// time (`Options::seal_lays_runs`), where every key of it has one
    /// value, no tombstone, and a record `put_one` lays in one piece: the
    /// records laid one after another in a buffer by the writer's own
    /// layout, written in one write a batch and accounted at once, the keys
    /// left in the copy for the finish and each record's start in the
    /// section kept in `offs`. Whether it laid the piece: false, with
    /// nothing written, where a key is not of that shape, for the caller's
    /// record at a time.
    pub(super) fn seal_lay_runs(
        w: &mut PieceWriter,
        s: &Snapshot,
        ents: &[SnapKey],
        offs: &mut Vec<u32>,
    ) -> Result<bool> {
        // The one value of a run of one chunk that is not a tombstone,
        // as `run_visible` reads it under `SEE_ALL`.
        let view = SnapView::new(&s.arena);
        let one = |e: &SnapKey| -> Option<&[u8]> {
            let (n, v) = view.run(e.frun);
            if n != 1 || v.len() < 12 {
                return None;
            }
            let len = u32::from_le_bytes(v[8..12].try_into().expect("four bytes"));
            if len == TOMB_LEN || 12 + len as usize != v.len() {
                return None;
            }
            Some(&v[12..])
        };
        if ents.is_empty()
            || !ents
                .iter()
                .all(|e| one(e).is_some_and(|v| w.one_len(e.len as usize, v.len()).is_some()))
        {
            return Ok(false);
        }
        w.set_deferred_keys()?;
        offs.clear();
        offs.reserve(ents.len());
        let mut buf = vec![0u8; SEAL_LAY_BATCH];
        let mut used = 0usize;
        let mut from = 0usize;
        let mut payload = 0u64;
        let mut section = 0usize;
        let put =
            |w: &mut PieceWriter, buf: &[u8], from: usize, to: usize, payload: u64| -> Result<()> {
                w.put_laid_run(
                    buf,
                    view.key_of(&ents[from]),
                    view.key_of(&ents[to - 1]),
                    to - from,
                    payload,
                )
            };
        for (i, e) in ents.iter().enumerate() {
            let key = view.key_of(e);
            let v = one(e).expect("checked above");
            let len = w.one_len(key.len(), v.len()).expect("checked above");
            debug_assert!(
                i == 0 || view.key_of(&ents[i - 1]) < key,
                "a copy's keys in strictly increasing order"
            );
            if used + len > buf.len() {
                if used > 0 {
                    put(w, &buf[..used], from, i, payload)?;
                    used = 0;
                    payload = 0;
                    from = i;
                }
                if len > buf.len() {
                    buf.resize(len, 0);
                }
            }
            w.lay_one(&mut buf[used..used + len], key, v);
            offs.push(u32::try_from(section).map_err(|_| {
                internal("segment writer: key section exceeds the flat index's limits")
            })?);
            section += len;
            used += len;
            payload += (key.len() + v.len()) as u64;
        }
        put(w, &buf[..used], from, ents.len(), payload)?;
        Ok(true)
    }

    /// The copy the seal of `table` will make (`Snapshot::from_frozen`),
    /// charged to the table and to the store's copies standing, and the
    /// room read again with it out, the live table's top set to the
    /// reading (`room_reread`): the writer's thread reads here as it does
    /// where it makes a table, so the tops are written by the writer and by
    /// a landing as before, in the room's order. None where the seal makes
    /// no copy: the table has one already, or holds more than a copy
    /// addresses.
    #[cold]
    #[inline(never)]
    pub(super) fn charge_copy(&self, table: &std::sync::Arc<MemTable>) -> Option<CopyCharge> {
        let room = self.shared.table_pool.2.as_ref()?;
        if table.snaps.copied.get().is_some() {
            return None;
        }
        // The copy's bytes and its entries, one a key, which the seal's
        // thread takes from the allocator beside them.
        let n = table.len();
        let bytes = Snapshot::copy_bytes(table, n)? + n * std::mem::size_of::<SnapKey>();
        let charge = CopyCharge::new(&table.charge, room, bytes);
        room_reread(
            &self.opts,
            &self.shared,
            self.mem(),
            self.shared.standing(self.state()),
        );
        Some(charge)
    }

    /// A seal's commit of what is staged where the seal rotates the log
    /// (`Options::seal_rotates_wal`, a test's seam): logged and synced
    /// whatever the policy, as a commit is, a failure dropping the batch.
    /// In the tests' build alone.
    #[cfg(feature = "testing")]
    pub(super) fn seal_log_synced(&mut self) -> Result<()> {
        if let Err(e) = self.log_commit() {
            return Err(self.fail_staged(e));
        }
        if let Err(e) = self.sync_wal() {
            return Err(self.sync_failed(e));
        }
        self.r.mem().commit(self.wkey.writing());
        Ok(())
    }

    /// The pieces a seal holds written and not yet synced, each with its files
    /// open: two descriptors a piece, and more under a cipher or in one file. A
    /// seal of more syncs and closes these before it opens the next, so that a table over any number of partitions is sealed under a
    /// process's usual limit of 1,024.
    const SEAL_FILES_HELD: usize = 64;

    /// An open's: `table`, the live one, which holds what the replay met
    /// below sequence `end` and no more, frozen under `next`, the table the
    /// replay went on in, and handed to its seal, once the frozen list has
    /// room for it as a commit's freeze waits for it (`land_seal`). A failure
    /// is the open's, with every log file where it was.
    #[cold]
    #[inline(never)]
    pub(super) fn seal_replayed(
        &mut self,
        table: std::sync::Arc<MemTable>,
        end: u64,
        next: std::sync::Arc<MemTable>,
    ) -> Result<()> {
        let _op = self.op();
        self.land_seal()?;
        let frozen = self.freeze_table_under(&table, next);
        debug_assert!(frozen, "the open's one thread writes, and has the room");
        self.seal_table(table, end)
    }

    /// Whether the drain under way is answered once its own seal, a hashed
    /// table's, is in place, that seal's sync still owed: what its writes
    /// owe a sync is nothing, or is paid beside the seal
    /// (`Options::drain_syncs_beside`). Asked by the drain for that sync,
    /// and before it by the seal, which then has no helper to wait for
    /// (`PieceWriter::helperless`).
    pub(super) fn answers_unsynced(&self) -> bool {
        self.drain_first && self.drain_early && (self.pays_beside() || !self.owes_sync())
    }

    /// Whether a drain may pay the sync its writes owe beside its seal
    /// (`Options::drain_syncs_beside`), and be answered on that sync: not
    /// over a log held in the process.
    pub(super) fn pays_beside(&self) -> bool {
        self.opts.drain_syncs_beside && !self.opts.sync.by_hand()
    }

    /// `table`, a hashed memtable whose every write is committed and
    /// which the writer writes into no more -- frozen, or handed by a
    /// `sync` -- written out on a thread of its own and handed to the
    /// segment work, with the log files rotated away from since the last
    /// seal, which its landing retires. The table is cut at the partitions'
    /// fences into one piece per range, and the segments made hold what was
    /// written below sequence `end_seq`; the second half of `seal`.
    #[inline(never)]
    pub(super) fn seal_table(
        &mut self,
        table: std::sync::Arc<MemTable>,
        end_seq: u64,
    ) -> Result<()> {
        // The file this seal retires, when it rotates one; otherwise the
        // seal ends at the live file's sequence and the files a size
        // rotation closed since the last seal retire with it. The new
        // file's directory entry is made durable now, not at the end of
        // the seal: commits into it are acknowledged from here on, and an
        // fdatasync of the file does not promise the entry that names it.
        // One directory barrier per seal, off the per-commit path, and a
        // failed one kept for every commit after to answer, as a size
        // rotation's is (`rotate_wal`); the seal itself goes on, since it
        // needs nothing of the new file. A table an open's replay filled
        // before its last (`seal_replayed`) ends below where the log does,
        // and the file closed here would hold what the tables after it do:
        // it rotates none.
        #[cfg(feature = "testing")]
        if self.opts.seal_rotates_wal() && end_seq == self.wal.seq {
            if let Err(e) = self.rotate_wal() {
                self.pending_err.get_or_insert(e);
            }
        }
        let retiring = std::mem::take(&mut self.closed_wals);
        // First, since it moves the held state to the latest, and the
        // fences below are taken from the same state.
        let first_partition = self.seals_first_partition();
        self.drain_first = self.draining && first_partition;
        let answered_unsynced = self.answers_unsynced();
        // The live partition fences, if any. A seal splits the memtable at
        // them and writes one piece per range, so every piece overlaps only
        // its own range and a later merge touches one partition instead of
        // the whole store. Before the first partitioning there are none and
        // the seal writes a single full-range segment.
        let fences: Vec<Fence> = self
            .segs()
            .iter()
            .filter(|s| s.level > 0)
            .map(|s| (s.lo.clone(), s.hi.clone()))
            .collect();
        let dir = self.dir.clone();
        let mut opts = Db::segment_opts(&self.opts);
        self.shared.job_buffers(&mut opts);
        let copied_unsummed = cfg!(target_os = "linux")
            && self.opts.drain_lands_copied
            && !self.opts.segment.checksums;
        // The pieces a batch past the key section's limit takes over its
        // ranges' one each (`cut_ranges`), numbered here with the rest: any
        // two that a cut parts hold over the limit between them.
        let recs_cap = opts.max_recs().min(flatindex::MAX_RECS);
        let recs = table.records_most(self.opts.inline_bytes);
        let cut = recs > recs_cap;
        let mut numbered = fences.len().max(1);
        if cut {
            numbered += recs.div_ceil(recs_cap) * 2;
        }
        let first_id = self
            .shared
            .next_seg
            .fetch_add(numbered as u64, AtomicOrdering::Relaxed);
        let background_io = self.opts.background_io;
        let sync_every = self.opts.seal_sync_every;
        let inline_max = self.opts.inline_bytes;
        self.wal.note_place();
        let limit = self.partition_limit();
        let mem = table.clone();
        let shared = self.shared.clone();
        // The handle the seal thread publishes the table's snapshot
        // through, pinned for that touch of the state and nothing else:
        // the build reads only the table it writes, which the job holds.
        let snap_reader = self.seal_reader();
        // Every engine slot has a claimant by name, and one more would
        // take a seal's silently: the fast path would go, and no count
        // would say so.
        debug_assert!(
            snap_reader.is_some(),
            "the seal found no engine slot for its snapshot"
        );
        // Reads around the table being sealed, by the writes of the
        // tables sealed since the store's scan count last moved: a seal
        // far from every scan builds no copy for scans that are not
        // coming (`Options::seal_snapshot_far`), and its records are the
        // walk that was the copy's.
        let life = self.shared.scans_life.load(AtomicOrdering::Relaxed)
            + self.shared.scans_merged.load(AtomicOrdering::Relaxed);
        if life != self.seal_life {
            self.seal_life = life;
            self.seal_since_scan = 0;
        }
        let keys: usize = self.state().part_totals.keys;
        let scans = reads_around(life, self.seal_since_scan, keys);
        if !scans {
            self.shared
                .scans_far_at
                .store(life, AtomicOrdering::Release);
        }
        let near = scans && !self.shared.outran();
        self.seal_since_scan += table.committed_at().0 as u64;
        self.shared
            .reads_near
            .store(near || self.draining, AtomicOrdering::Release);
        let build_copy = self.draining || near || self.opts.seal_snapshot_far();
        // The copy charged here, on the writer's thread, before the seal's
        // thread makes it, and the live table's top read again with it out
        // of the room: asked only where the tables stand in reach of the
        // top last read, so a store far from its limit charges nothing.
        let copy_charge = std::sync::Mutex::new(
            if build_copy && snap_reader.is_some() && Options::room_near(&self.shared.table_pool) {
                self.charge_copy(&table)
            } else {
                None
            },
        );
        let lays_runs = self.opts.seal_lays_runs;
        // As the seal's writer has them (`Shared::job_buffers`, above).
        let jobs_mapped = opts.maps();
        let job = move |readable: &SealReadable| -> Result<Vec<String>> {
            if background_io == BackgroundIo::Low {
                low_io_priority();
            }
            let counts = &shared.seal_counts;
            let t_job = std::time::Instant::now();
            shared.drain_steps.stamp(2);
            // In KEY order, not hash order. A segment written in the
            // memtable's iteration order scatters each key's values across
            // blocks by hash, so an ordered scan walks the file randomly;
            // written sorted, a scan walks it forwards. This is what the
            // retired line-order arm of the day-size measurement found, in
            // the new engine -- how the roll writes decides what the read
            // costs -- and the sort is affordable because a seal is off the
            // commit path. The same sort is what makes splitting at the
            // fences a matter of slicing. A table someone sorted already --
            // the writer's carry at the freeze, a scan, the keeper -- has
            // its order on it (`FrozenSnaps`), and the seal takes that once
            // it holds every entry: an entry it lacked would be a key the
            // segment never wrote, so a short one is sorted past.
            // The one test of every list taken for the table's own: the
            // records are written by a position in it up to the length of
            // the order.
            let is_the_tables = |h: &Snapshot| {
                h.side.is_empty()
                    && h.fresh.is_empty()
                    && mem.all_held(h.ents.iter().map(|e| e.frozen))
            };
            let have = mem.snaps.best().filter(|h| {
                let whole = is_the_tables(h);
                debug_assert!(
                    whole || mem.entries_held() < mem.len(),
                    "a frozen table's snapshot holds every entry of it once"
                );
                whole
            });
            let order: blocks::BigVec<u32> = match &have {
                Some(h) => {
                    let mut order = blocks::BigVec::with_capacity(
                        h.ents.len(),
                        blocks::Site::SortOrder,
                        jobs_mapped,
                    );
                    for e in h.ents.iter() {
                        order.push(e.frozen);
                    }
                    order
                }
                None => {
                    SealCounts::add(&counts.seal_sorts, 1);
                    mem.slots_in_key_order(jobs_mapped)
                }
            };
            SealCounts::add(&counts.seal_sort_ns, t_job.elapsed().as_nanos() as u64);
            shared.drain_steps.stamp(15);

            // The table's snapshot, with every chain copied in key order,
            // published into the state the freeze made -- or the state
            // that replaced it, when it still holds this table -- so the
            // scans over the store while the seal runs walk the copy
            // instead of sorting the table again and chasing its chains.
            // A state that has dropped the table is past this seal, and
            // gets nothing. Nor does a state that holds the table as its
            // live one -- a table a `sync` handed without a freeze
            // (`hand_tail`), before the writer's next write froze it: the
            // snapshot's entries name the frozen table's slots and its
            // live length is zero, so over that state a handle's extension
            // would file every key of the table again as a live one. Such
            // a table is read as the live table is, and its seal still
            // writes its records from the copy. Pinned for the publish
            // alone.
            let t_snap = std::time::Instant::now();
            let snap = snap_reader.as_ref().and_then(|r| {
                // The copy set on the table first, for every reader of it
                // and for the records below: the table's copy taken as it
                // is, since every entry of it carries its chain, and an
                // order without them made into one, given its bounds,
                // which hold for the same keys in the same order.
                let copied = have.as_ref().filter(|h| {
                    mem.snaps
                        .copied
                        .get()
                        .is_some_and(|c| std::sync::Arc::ptr_eq(&c, h))
                });
                let snap = match copied {
                    Some(h) => h.clone(),
                    // A seal far from reads builds none
                    // (`Options::seal_snapshot_far`).
                    None if !build_copy => return None,
                    None => {
                        let charge = copy_charge.lock().unwrap_or_else(|e| e.into_inner()).take();
                        let mut built = Snapshot::from_frozen(&mem, &order, charge)?;
                        if let Some(h) = &have {
                            built.bounds = h.bounds.clone();
                        }
                        let built = std::sync::Arc::new(built);
                        if mem.snaps.copied.set(built.clone()) {
                            shared.snap_on_table.fetch_add(1, AtomicOrdering::Release);
                            built
                        } else {
                            // The writer's carry may have won with a list
                            // that names a key a dropped batch brought,
                            // longer than the order.
                            let won = mem.snaps.copied.get().expect("set by whoever won");
                            if is_the_tables(&won) {
                                won
                            } else {
                                built
                            }
                        }
                    }
                };
                // Published as what a state with this frozen table reads:
                // no live entry over the copies as its bases, this one and
                // every other frozen table's, so only once each has one.
                let entered = r.entered();
                let st = r.state();
                let bases: Option<Vec<_>> =
                    if st.frozen.iter().any(|f| std::sync::Arc::ptr_eq(f, &mem)) {
                        st.frozen
                            .iter()
                            .map(|f| {
                                if std::sync::Arc::ptr_eq(f, &mem) {
                                    Some(snap.clone())
                                } else {
                                    f.snaps.copied.get()
                                }
                            })
                            .collect()
                    } else {
                        None
                    };
                if let Some(bases) = bases {
                    if r.publish_snapshot(&std::sync::Arc::new(Snapshot::over_bases(bases, true))) {
                        shared.snap_sealed.fetch_add(1, AtomicOrdering::Relaxed);
                    }
                }
                drop(entered);
                Some(snap)
            });
            // The slot goes back before the records are written.
            drop(snap_reader);
            if snap.is_some() {
                SealCounts::add(&counts.seal_snap_ns, t_snap.elapsed().as_nanos() as u64);
            }
            shared.drain_steps.stamp(16);
            // A test's hold takes effect here, with the snapshot published
            // and nothing written: held before the sort, the seal
            // published no snapshot, and a test that waited for one
            // waited forever.
            seal_hold_wait(&shared, SEAL_HOLD_LANDING);
            // The records stream from the snapshot's arena where there is
            // one: the keys and the chains in key order, one sequential
            // read, where the walk through the memtable was the entry,
            // the chain and the value, three dependent misses a key.
            let stream = snap.as_ref();
            // The table itself, one pointer for the walk to keep, where
            // the walk through the capture reloaded the capture and then
            // the table from it at each of a key's eight uses.
            let table = mem;
            let mem: &MemTable = &table;
            let key_at = |at: usize| -> &[u8] {
                match stream {
                    Some(s) => s.key_of(&s.ents[at]),
                    None => mem.key_of(mem.entry(order[at] as usize)),
                }
            };

            let ranges: Vec<Fence> = if fences.is_empty() {
                vec![(Vec::new(), None)]
            } else {
                fences
            };
            let ranges = if !cut {
                ranges
            } else {
                cut_table(
                    ranges,
                    mem,
                    snap.as_deref(),
                    &order,
                    inline_max,
                    recs_cap,
                    numbered,
                )?
            };
            let mut names = Vec::new();
            let mut facts = Vec::new();
            // The files of the pieces not yet synced, `SEAL_FILES_HELD`
            // pieces' at most.
            let mut files: Vec<(vault::File, Option<OrdAhead>)> = Vec::new();
            // Those pieces made durable, each through its writer's own
            // handles, and the handles closed.
            let settle =
                |names: &[String], files: Vec<(vault::File, Option<OrdAhead>)>| -> Result<()> {
                    if shared.fail_seal_sync.load(AtomicOrdering::Relaxed)
                        && shared.fail_seal_sync.swap(false, AtomicOrdering::AcqRel)
                    {
                        return Err(err("a test failed this seal's fsync"));
                    }
                    // Under a cipher the pieces are memory files and their
                    // fsyncs below are of nothing: what makes each durable is
                    // its envelope, written here, where a plain seal pays its
                    // fsync.
                    let from = names.len() - files.len();
                    vault::persist(&dir, || Db::with_ords(&names[from..]))?;
                    sync_landing(files, || shared.drain_steps.stamp(7))
                };
            // In a store kept in one file each piece is given the room it
            // will fill, its share of the table's bytes by its keys with a
            // quarter over for what a segment adds (`piece_room`), so that a
            // piece is not moved for outgrowing the room its first write
            // took; what it does not fill goes back where its writer lets
            // go. Nothing asked of a store of files, nor of one under a
            // cipher.
            let said = match vault::one_under(&dir) {
                Some(_) => mem.arena_used() as u64,
                None => 0,
            };
            // Each laid piece's record starts, kept for its finish.
            let mut laid_offs: Vec<u32> = Vec::new();
            let mut at = 0usize;
            for (ri, (lo, hi)) in ranges.iter().enumerate() {
                let start = at;
                while at < order.len() {
                    let k = key_at(at);
                    if hi.as_ref().is_some_and(|h| k >= h.as_slice()) {
                        break;
                    }
                    at += 1;
                }
                if at == start {
                    continue;
                }
                // Before another piece is opened, so that a seal over any
                // number of partitions holds a bounded number of files.
                if files.len() == Db::SEAL_FILES_HELD {
                    settle(&names, std::mem::take(&mut files))?;
                }
                let id = first_id + ri as u64;
                let tmp = dir.join(format!("seal-{id:08}.tmp"));
                let _ = vault::remove_file(tmp.as_path());
                let whole = ranges.len() == 1 && lo.is_empty() && hi.is_none();
                let mut ord;
                let seg;
                let tombs;
                let fact;
                let ahead;
                {
                    let mut w = PieceWriter::create(&tmp, &opts, sync_every, inline_max)
                        .map_err(|e| vault::context(e, "seal create"))?;
                    if whole && answered_unsynced {
                        w.helperless();
                        // What the segment is held to when it is published
                        // from a copy in memory (`Seg::map_copied`).
                        if copied_unsummed {
                            w.sum_blocks(&readable.blocks_sum);
                        }
                    }
                    if said != 0 {
                        let keys = (at - start) as u64;
                        let share = said / order.len().max(1) as u64 * keys;
                        vault::expect(tmp.as_path(), piece_room(share, keys));
                    }
                    let t_recs = std::time::Instant::now();
                    // Every key of the piece one value inline and no
                    // tombstone -- every key of a load -- the records are
                    // laid a batch at a time and the keys left in the copy
                    // for the finish (`Options::seal_lays_runs`).
                    let laid = match stream {
                        Some(s) if lays_runs => {
                            Db::seal_lay_runs(&mut w, s, &s.ents[start..at], &mut laid_offs)?
                        }
                        _ => false,
                    };
                    if laid {
                        SealCounts::add(&counts.seal_laid, 1);
                    } else {
                        w.reserve_keys(at - start, (at - start) * 16);
                    }
                    match stream {
                        _ if laid => {}
                        Some(s) => {
                            for e in &s.ents[start..at] {
                                // The run as `run_values` reads it: the
                                // values after the newest tombstone, and
                                // the flag if there was one, so the segment
                                // carries the delete forward for the
                                // sources older than it.
                                let (n, v) = s.arena.run(e.frun);
                                let (range, tomb) = Snapshot::run_visible(n, v, SEE_ALL);
                                // One value and no tombstone: the record
                                // laid out once (`SegmentWriter::put_one`).
                                if !tomb && range.len() >= 12 {
                                    let len = u32::from_le_bytes(
                                        v[range.start + 8..range.start + 12]
                                            .try_into()
                                            .expect("four bytes"),
                                    ) as usize;
                                    if range.start + 12 + len == range.end {
                                        let p = range.start + 12;
                                        w.put_one(s.key_of(e), &v[p..p + len])?;
                                        continue;
                                    }
                                }
                                w.begin(s.key_of(e))?;
                                let mut p = range.start;
                                while p < range.end {
                                    let len = u32::from_le_bytes(
                                        v[p + 8..p + 12].try_into().expect("four bytes"),
                                    ) as usize;
                                    p += 12;
                                    w.value(&v[p..p + len]);
                                    p += len;
                                }
                                w.end_with(tomb)?;
                            }
                        }
                        None => {
                            let mut offs = Vec::new();
                            for (pos, &i) in order[start..at].iter().enumerate() {
                                // The copy's lookahead (`Snapshot::from_frozen`):
                                // the order is known, so an entry's line is
                                // asked for well ahead, and its key's and its
                                // newest chunk's once that line is in.
                                let pos = start + pos;
                                if let Some(&j) = order.get(pos + SEAL_AHEAD_ENTRY) {
                                    mem.prefetch_entry(j as usize);
                                }
                                if let Some(&j) = order.get(pos + SEAL_AHEAD_CHAIN) {
                                    let f = mem.entry(j as usize);
                                    mem.prefetch_key(f.key_off, f.key_len());
                                    mem.prefetch_chunk(MemTable::head(f), SEAL_AHEAD_CHUNK_BYTES);
                                }
                                let e = mem.entry(i as usize);
                                let key = mem.key_of(e);
                                // Only what is live after the newest
                                // tombstone, and the flag if there was one.
                                let tomb = mem.live_offs_into(e, &mut offs, SEE_ALL);
                                if !tomb && offs.len() == 1 {
                                    w.put_one(key, mem.value_at(offs[0]))?;
                                    continue;
                                }
                                w.begin(key)?;
                                for &off in &offs {
                                    w.value(mem.value_at(off));
                                }
                                w.end_with(tomb)?;
                            }
                        }
                    }
                    SealCounts::add(&counts.seal_records_ns, t_recs.elapsed().as_nanos() as u64);
                    tombs = w.tombs();
                    w.count_held_in(&shared);
                    // Named the store's first partition before the finish,
                    // by an upper bound on the finished file's length, a
                    // seal composes no Bloom, which a partition's open
                    // takes none of.
                    let wanted = whole && first_partition && !tombs;
                    let keys = match stream {
                        Some(s) if laid => Some(SealKeys {
                            view: SnapView::new(&s.arena),
                            ents: &s.ents[start..at],
                            offs: &laid_offs,
                        }),
                        _ => None,
                    };
                    let bound = (wanted || cfg!(debug_assertions))
                        .then(|| w.finished_len_bound(keys.as_ref()))
                        .flatten();
                    ahead = wanted && bound.is_some_and(|b| b <= limit);
                    if ahead {
                        SealCounts::add(&counts.blooms_left, 1);
                    }
                    match &keys {
                        // The Bloom the landing takes composed in the
                        // finish's pass over the keys, where the writer
                        // kept no hashes to build it from.
                        Some(k) => {
                            let made;
                            (seg, ord, made) = w
                                .finish_unsynced_from(k, !ahead)
                                .map_err(|e| vault::context(e, "seal finish"))?;
                            fact = made;
                        }
                        None => {
                            fact = if ahead { None } else { w.landing_facts() };
                            (seg, ord) = w
                                .finish_unsynced()
                                .map_err(|e| vault::context(e, "seal finish"))?;
                        }
                    }
                    if shared.index_facts {
                        ord = ord_with_facts(ord, fact.as_ref(), &seg)?;
                    }
                    debug_assert!(
                        bound.is_none_or(|b| seg.len().is_ok_and(|n| n <= b)),
                        "a finished file within its bound"
                    );
                }
                shared.drain_steps.stamp(3);
                let name = if ahead
                    || (whole && first_partition && !tombs && vault::len(tmp.as_path())? <= limit)
                {
                    debug_assert!(
                        !ahead || vault::len(tmp.as_path()).is_ok_and(|n| n <= limit),
                        "a seal named ahead is within the partition's limit"
                    );
                    Db::first_partition_name(id, end_seq)
                } else if whole {
                    Db::seg_name(id, end_seq)
                } else {
                    format!(
                        "pcs-{id:08}-{end_seq:016}-{}-{}.sup",
                        fence_hex(lo),
                        hi.as_deref().map(fence_hex).unwrap_or_default()
                    )
                };
                // Before the segment's own rename, so that whoever finds
                // the segment finds its index too, under one name or the
                // other (`Seg::open_landed`).
                let ordf = shared.home(&dir).land_ord(&name, &ord)?;
                shared.drain_steps.stamp(4);
                vault::rename(tmp.as_path(), dir.join(&name))?;
                shared.drain_steps.stamp(5);
                names.push(name);
                facts.push(fact);
                files.push((seg, ordf));
            }
            // The pieces hold every record, and nothing below reads the
            // table, its order or its copy: let go here, or a table landed
            // stands beside the ones after it for as long as its pieces
            // take to be durable, an envelope's writing under a cipher.
            drop((order, have, snap, copy_charge, table));
            shared.drain_steps.stamp(6);
            seal_placed(&shared, readable, &names, facts);
            settle(&names, files)?;
            // Until here, and for good where a sync fails, the table
            // answers, or the copies in memory an early flush's segments
            // were published from (`Options::drain_lands_copied`).
            seal_readable(&shared, readable);
            SealCounts::add(&counts.seal_thread_ns, t_job.elapsed().as_nanos() as u64);
            // The directory's entries are made durable by the segment work,
            // beside the syncs above, before the WAL retires.
            Ok(names)
        };
        self.hand_seal(job, table, retiring, None, false)?;
        Ok(())
    }

    /// Wait for whatever seal and merge are in flight, make again every merge
    /// that failed for what may pass (`Stats::merges_put_off`), and merge
    /// every range due by the deletes sealed over it, so that a store that
    /// stands still after it holds none of their dead values. Nothing else is
    /// started (a
    /// joined seal may still trigger a merge when compaction is on and the
    /// level-0 count says so), and what is in memory is not sealed. For a
    /// caller that wants the store's work done before it goes on, ahead of a
    /// run of reads say.
    ///
    /// An `Ok` leaves no range due by its deletes and no merge put off but
    /// a join of small partitions or a fold of empty ones, which are
    /// optional and answered to none (`Stats::merges_put_off`). As long as
    /// another is and cannot be merged, every settle answers why. What a full
    /// disk refused it tries again, and reads, commits and flushes elsewhere go
    /// on. A merge over a damaged segment it does not try again, and `KeyCheck`
    /// says what goes on.
    ///
    /// An `Ok` is past the letting go of what was replaced before the call
    /// and nothing can reach: its files closed and unmapped, their blocks
    /// the filesystem's again. What a reader, a snapshot or a cursor holds
    /// is not waited for.
    ///
    /// A failure the store keeps (`SyncPolicy`,
    /// [`ErrorKind::Kept`](crate::ErrorKind::Kept)) is the answer of the settle
    /// that meets it and of every settle after it until the store is reopened,
    /// which waits for nothing.
    pub fn settle(&mut self) -> crate::Result<()> {
        self.settle_work()?;
        self.shared.let_go(self.r.pin_slot);
        Ok(())
    }

    /// `settle`'s waits for the work in flight, and not for what that work
    /// replaced to be let go: all the engine's own callers ask, the close
    /// among them, which frees what was handed over itself
    /// (`Db::stop_trimmer`).
    pub(super) fn settle_work(&mut self) -> crate::Result<()> {
        let op = self.op();
        // The writer's kept failure first (`Db::lost`); the segment
        // work's, which the writer may not yet have looked at, is the
        // first answer of its join below (`Maint::join_seal`), kept as it
        // comes back (`Db::heard`).
        if let Some(l) = &self.lost {
            return Err(crate::Error::from(kept_copy(l)));
        }
        // No join answers in a child the store's process forked.
        if self.shared.forked.here() {
            return Err(crate::Error::from(self.keep_wedged()));
        }
        // A failed fdatasync of the open run's file by the writer's helper,
        // which the writer hears at its next sync of the run and a settle
        // syncs nothing of: kept here as that sync keeps it (`run_failed`).
        if let Some(e) = self.direct.as_mut().and_then(|d| d.w.0.helper_failed()) {
            return Err(crate::Error::from(self.run_failed(e)));
        }
        // The upkeep first: every join after it touches the writer's
        // upkeep, and a touch takes it back from the thread untouched.
        self.join_upkeep();
        // Asked in no operation: the work's merges land by rounds, and a pin
        // over them all would keep what each replaced, the blocks of its
        // files among it, until the last had landed (`Maint::join_compact`).
        drop(op);
        self.maint_request(MaintAsk::Settle)?;
        let _op = self.op();
        self.r.unlent(|| self.join_ahead());
        // A store under a cipher whose read met a changed byte answers
        // every operation after it, a settle's among them, whatever this
        // one read (`Pager::check`).
        if let Some(p) = &self.shared.pager {
            p.check()?;
        }
        // Checked at first read, a settle's `Ok` is every piece verified
        // (`bench/DESIGN.md`): a store that kept a failed piece answers it.
        if let Some(why) = self.shared.store_checks.damage() {
            return Err(crate::Error::from(err(why)));
        }
        Ok(())
    }

    /// Make everything written durable and seal nothing: what is staged
    /// committed as `commit` commits it -- dropped, none of it committed,
    /// where that fails -- the WAL's pending
    /// frames written and fsynced, whatever the policy left unsynced of
    /// the log synced, and an open ordered run's commits written and its
    /// file synced, whichever table is live; the memtable left where it
    /// is. What a caller wants when it has stopped writing for now and will
    /// read the tail out of memory; `flush`, which writes it into segments, is
    /// the other answer. Under `SyncPolicy::Unlogged`, where no log holds a
    /// commit, this is a `flush`.
    ///
    /// An `Ok` is durability for every commit before it, and for whatever
    /// the open replayed from the log: the commits of an ordered run in the
    /// clear that closed into a seal still in flight included, since the
    /// run's file is synced under its temp name, which the open recovers
    /// from until a manifest names the segment (`SyncPolicy`).
    ///
    /// A failure the store keeps (`SyncPolicy`,
    /// [`ErrorKind::Kept`](crate::ErrorKind::Kept)) -- a failed sync of the log
    /// or of an ordered run's file, a seal that fails at any step, a manifest
    /// slot's failed write or fdatasync, any other failed sync or barrier of
    /// the store's files -- is this `sync`'s answer, and every `sync`'s after
    /// it until the store is reopened, whatever the log holds, once a write
    /// refused before it has been told of: it promises nothing then. A failed
    /// fsync of the store's directory that the writer's own handle on it hears
    /// at the `sync`'s barrier, before any other party keeps it, has the names
    /// the barrier is for guarded as after a failed barrier of the writer's
    /// own: `Ok` once the guards are durable, the kept failure where they
    /// cannot be made.
    ///
    /// An `Err` does not say whether the staged batch was committed before it
    /// or dropped. A caller that must know calls `commit` before this: an
    /// `Err` of that is the batch's, and after its `Ok` an `Err` of this
    /// leaves the batch committed.
    pub fn sync(&mut self) -> crate::Result<()> {
        // With no frames, nothing but a segment holds a commit: the sync's
        // promise is the drain's (`SyncPolicy::Unlogged`).
        if self.wal.frameless {
            return self.flush();
        }
        let _op = self.op();
        self.commit_staged()?;
        // The promise is this call's, whatever the policy left unsynced:
        // in the live file, in the files loose rotations closed, in the
        // runs of ordered ingest that closed loose, and in the run in
        // progress. Under an ordered table this synced nothing once -- the
        // log holds none of the run's records -- and a `sync` over a run
        // the policy had not synced returned with the run's commits, and
        // any frames a table sealed before it had left loose, in the page
        // cache alone.
        if self.owes_sync() {
            self.sync_wal()?;
        }
        self.sync_run()?;
        self.unsynced = 0;
        // Every commit so far, those the open replayed among them, is on
        // the device: what a mark may say (`cipher_mark`).
        self.flushed = self.flushed.max(self.wal.seq);
        // The tail goes to a seal too, without waiting for it and without
        // a freeze (`hand_tail`): the segment work partitions what lands
        // as soon as anything reads it, and promotes by link what it can
        // (`Options::adaptive_shape`). The tail used to stay where a seal
        // was in flight or a partition existed -- the store had one frozen
        // slot, and waiting for the seal lost the load most of what not
        // flushing had won -- and what stayed was the shape the read
        // passes after an ordered load paid for: a live ordered table of
        // the last ten thousand keys beside a partition of the rest, every
        // point read searching it for a key it did not hold, and every
        // scan building a block because a store with unsealed keys never
        // has its forms complete.
        if self.opts.adaptive_shape
            && matches!(self.maint, MaintHome::Away(_))
            && self.mem_handed.is_none()
            && !self.mem().is_empty()
            && !self.mem().bare()
            // One the device refused closes where the device is asked for what
            // the close writes (`Db::close_cut_run`), which a caller that
            // wants its writes durable and no more need not wait for.
            && !self.run_was_refused()
        {
            self.hand_tail()?;
        }
        self.name_covered()
    }

    /// The live log told of what a slot on the device covers past what the
    /// log's last page names (`Wal::name_covered`), as every call returns
    /// whose `Ok` is durability (`sync`, `flush`, `close`, and a checkpoint
    /// by its flush): where the log holds none of the commits -- one that
    /// drops what a slot covers, a run's records in the clear -- that slot
    /// says those commits were durable, and an open that finds it damaged
    /// is to refuse the slot before it and not answer the store without
    /// them. The slot an open took is one, which that open synced itself
    /// (`Shared::log_covered`): what the page an earlier process left names
    /// is not known, so the first `sync` after an open writes the word.
    pub(super) fn name_covered(&mut self) -> crate::Result<()> {
        let covered = self.shared.log_covered.load(AtomicOrdering::Acquire);
        if covered > self.wal.named.1 || self.wal.named.0 == u64::MAX {
            self.wal.name_covered(covered)?;
        }
        Ok(())
    }

    /// The live table handed to a seal without a freeze: the writer marks
    /// it handed (`mem_handed`), stops writing into it, and hands the seal
    /// the table itself -- readers go on reading it as the live table,
    /// since no state is published here. A hashed table goes as a seal's
    /// frozen table does, with the log files closed since the last seal; an
    /// ordered one closes its direct run as `close_direct` does. The table
    /// is replaced by whichever side publishes first: the landing installs
    /// an empty table in its place, or the writer's next write freezes it
    /// under a fresh one (`take_fresh_mem`), both by compare-and-swap on
    /// the one state pointer. A freeze here would need room in the frozen
    /// list, which seals already in flight may fill for as long as the
    /// oldest runs.
    pub(super) fn hand_tail(&mut self) -> Result<()> {
        debug_assert!(self.mem_handed.is_none(), "one table handed at a time");
        let table = self.mem().clone();
        if table.ordered {
            let Some(d) = self.direct.take() else {
                debug_assert!(
                    false,
                    "an ordered table with committed entries has a run open"
                );
                return Ok(());
            };
            // Handed whatever the close answers: the run is closed, and a
            // write after it into its table would be in no file.
            self.mem_handed = Some(table.clone());
            self.close_run(d, table)?;
            self.mem_bytes = 0;
            return Ok(());
        } else {
            // Marked handed only once the seal is in flight: marked before,
            // a seal that failed to start -- the WAL rotation's create or
            // its directory sync -- left the table marked with no seal
            // behind it, and the writer's next write froze it into a slot
            // no landing would retire, so every `land_seal` after waited
            // on a seal that did not exist.
            self.seal_table(table.clone(), self.wal.seq)?;
        }
        self.mem_handed = Some(table);
        self.mem_bytes = 0;
        Ok(())
    }

    /// The live table a `sync` handed to a seal (`mem_handed`) replaced,
    /// before the writer writes again: by the landing, which the writer
    /// finds done, or here, the table frozen under a fresh one as `freeze`
    /// does it -- once the frozen list has room, since the seals frozen
    /// before the hand-off may fill it, waited for as `land_seal` waits.
    /// Nothing writes into the handed table between the hand-off and this,
    /// so the writer's own caches, keyed to the live table's slots, stay
    /// right until the publish here resets them as a freeze's does.
    pub(super) fn take_fresh_mem(&mut self) -> std::result::Result<(), NotFresh> {
        let Some(handed) = self.mem_handed.clone() else {
            return Ok(());
        };
        if matches!(self.maint, MaintHome::Here(_)) {
            // Inline, nothing lands without the writer.
            self.with_maint(|m| m.join_seal(false))
                .map_err(NotFresh::Met)?;
        }
        let t = std::time::Instant::now();
        let mut waited = false;
        let mut by_bytes = false;
        // Woken as `land_seal`'s wait is, and entered before its first
        // look for the same reason.
        let shared = self.shared.clone();
        let waiting = shared.room_wakers.enter();
        let mut owed = None;
        loop {
            waiting.arm();
            // A handed table not yet replaced has its seal in flight, whose
            // landing installs a fresh table, or the seal stopped the queue
            // before it was counted out (`Maint::stop_seals`).
            self.rehold();
            let replaced = !std::sync::Arc::ptr_eq(&self.state().mem, &handed);
            if replaced {
                break;
            }
            let short = self.frozen_room(&mut owed).1;
            let room = short.is_none();
            by_bytes |= short == Some(Short::Bytes);
            // Before the freeze, not only before the wait: frozen under a
            // fresh table with its seal failed and the queue going on, the
            // handed table would sit in the list for no landing to retire,
            // and every later seal would wait on it. Live, its keys stay
            // readable and the next write tries again. Behind a stopped
            // queue nothing lands at all, and the table is frozen where
            // there is room as any table is, so the writes after it go to
            // the log as every commit's after the failure does.
            if let Some(e) = self.shared.take_maint_err() {
                return Err(NotFresh::Met(self.heard(e)));
            }
            let wedged = self.shared.seal_wedged.load(AtomicOrdering::Acquire);
            if wedged && !room {
                return Err(NotFresh::Met(self.keep_wedged()));
            }
            if room {
                if self.freeze_table(&handed).map_err(NotFresh::Refused)? {
                    SealCounts::add(&self.shared.seal_counts.tail_by_writer, 1);
                    break;
                }
                // Lost the swap to a publish since: look again.
                continue;
            }
            waited = true;
            waiting.count_park();
            let floor = PiecesOwed::park(owed.as_ref(), waiting.floor());
            // Pinned through the park, where `land_seal` gives its pin up
            // (`Reader::unpinned`): this wait ends at the landing of one
            // seal, the handed table's, which replaces the table whatever
            // the pieces stand at, so what it keeps is the states retired
            // while that one seal is written.
            self.r
                .unlent(|| parked("waits for room for a table", floor));
        }
        drop(waiting);
        self.mem_handed = None;
        if waited {
            let c = &self.shared.seal_counts;
            let ns = t.elapsed().as_nanos() as u64;
            SealCounts::add(&c.join_wait_ns, ns);
            SealCounts::add(&c.blocked_joins, 1);
            if by_bytes {
                SealCounts::add(&c.frozen_byte_waits, 1);
                SealCounts::add(&c.frozen_byte_wait_ns, ns);
            }
        }
        Ok(())
    }

    /// Commit what is staged, and return once everything committed is in
    /// partitions. It waits for a merge that is already running, then
    /// rewrites each partition the new writes fall in; keys above every
    /// partition become partitions of their own with nothing rewritten. Its
    /// time therefore depends on how many partitions that is, not on how much
    /// was written: a few writes scattered over the whole key range rewrite
    /// the whole store.
    ///
    /// It is not needed for durability, which `commit` gives under
    /// `SyncPolicy::Always` and `sync` under the others. It is for a caller
    /// about to read a lot, whose reads then look in one segment each. With
    /// `Options::partition_on_flush` off it writes the new data alone and
    /// leaves the rewriting to a merge in the background.
    ///
    /// What the open replayed from the log is in the drain's segment like
    /// any other commit, and while the log holds frames no sync covered
    /// the flush answers only once the slot that names the segment is
    /// synced.
    ///
    /// Where every write is durable without the segment -- under
    /// `SyncPolicy::Always`, or with the log, or an ordered run's file,
    /// synced by the flush itself --
    /// a flush that writes the store's first segment, with no delete in it
    /// and no more than one partition's worth, is answered once that is
    /// written: the segment takes over from the table once its sync has
    /// returned. Any other flush leaves work behind the segment, an earlier
    /// seal or a merge, and is answered once the sync and that are done.
    /// After the early answer, for as long as the device takes over that
    /// sync and, under a cipher, the store over encrypting the segment,
    /// the table answers every read, a scan slower than the segment will. On
    /// Linux, in the clear, the reads of one handle that goes on reading have
    /// it answered from memory meanwhile, where there is room for the segment
    /// and it holds no more than `Options::seal_bytes`. A call that reports the
    /// store's segments (`Db::stats`, `Reader::levels`) waits for that
    /// moment, except inside a read of its own handle's, whose state the
    /// landing does not change. A caller that flushes to read fast makes
    /// one before it reads, or `settle`, which waits for the merges too. A
    /// sync that fails after the answer lost nothing the flush promised,
    /// which the log or the run's file holds; it is kept, as below, and the table answers
    /// the reads until the store is reopened.
    ///
    /// Where the store does not partition on a flush
    /// (`Options::partition_on_flush` off), a merge in flight is not the
    /// flush's to wait for: a flush that finds one answers once its seal
    /// has landed, and what it would schedule (`Options::flush_schedules`:
    /// the promotion, and a merge of the pieces left) is owed to that
    /// merge's landing, which the segment work makes and which schedules it
    /// then. The merge's work is paid after the flush, by `settle` where a
    /// caller waits for it, and by `close`, which settles: the merge lands
    /// and what was owed is scheduled and lands before it returns. A store
    /// dropped before that landing, without its `close`, joins the merge,
    /// lands nothing of it and drops what was owed; the next open removes
    /// the merge's outputs, which no manifest names. A merge that fails for
    /// want of room is made again, and told to no call but a `settle` or a
    /// `close` that waits for it (`Stats::merges_put_off` counts it).
    ///
    /// A failure the store keeps (`SyncPolicy`,
    /// [`ErrorKind::Kept`](crate::ErrorKind::Kept)) -- a failed sync of the log
    /// or of an ordered run's file, a seal that fails to make its segments
    /// durable, the presync of a run's records among its steps, a manifest
    /// slot's failed write or fdatasync, any other failed sync or barrier of
    /// the store's files -- is the answer of the flush that meets it and of
    /// every flush after it until the store is reopened, which seals nothing,
    /// once a write refused before it has been told of.
    ///
    /// A copy of the store's directory as it stood at one instant after the
    /// flush -- a snapshot of the volume -- opens with every commit, from
    /// the segment or from the log beside it. A copy made file by file
    /// while the store is open is of no one instant, since files are named
    /// and retired under it: `checkpoint` makes one that can be opened.
    ///
    /// An `Err` does not say whether the staged batch was committed before it
    /// or dropped. A caller that must know calls `commit` before this: an
    /// `Err` of that is the batch's, and after its `Ok` an `Err` of this
    /// leaves the batch committed.
    pub fn flush(&mut self) -> crate::Result<()> {
        self.flush_as(true)
    }

    /// `flush`, answered with its segments in place and their sync owed
    /// only where `early` says so (`Options::drain_answers_readable`): a
    /// caller that goes on to the store's files asks for the drain whole.
    fn flush_as(&mut self, early: bool) -> crate::Result<()> {
        self.flush_drain(early)?;
        // Every commit so far is durable, in such a segment or in the log:
        // what a mark may say (`cipher_mark`).
        self.flushed = self.flushed.max(self.wal.seq);
        self.name_covered()
    }

    /// `flush`'s drain, whose `Ok` makes every commit before it durable.
    fn flush_drain(&mut self, early: bool) -> Result<()> {
        let op = self.op();
        self.lock.ask_dir();
        self.shared.drain_steps.stamp(0);
        self.commit_staged()?;
        self.draining = true;
        self.drain_early =
            early && self.opts.drain_answers_readable && matches!(self.maint, MaintHome::Away(_));
        self.drain_first = false;
        // Reads come after a drain: its landings, and whatever lands
        // before the next seal says otherwise, take their pieces' ranks,
        // whichever path the drain's own
        // seal takes.
        self.shared.reads_near.store(true, AtomicOrdering::Release);
        // A run's close that awaits the writer's word for its durable
        // landing (`SealJob::awaits_writer`) is the last step of the
        // seal's ordered branch that can fail (`close_direct` waits for
        // room before it takes the run, and a run noted loose after its
        // hand-over is never a drain's), so the ask below follows every
        // such hand-over: a seal that fails has handed none, and one whose
        // job fails is answered by the ask, which lands it or stops the
        // queue.
        let sealed = self.seal().and_then(|_| {
            self.shared.drain_steps.stamp(1);
            // The tests' hold between the hand-over and the ask, which the
            // library as it ships does not have.
            #[cfg(feature = "testing")]
            if self.shared.cond_hold.load(AtomicOrdering::Relaxed) & HOLD_DRAIN_ASK != 0 {
                self.hold_drain_ask();
            }
            // Asked once the seal is handed: a drain owed nothing here --
            // no frame, file or run behind no sync (`owes_sync`), and the
            // drain's own run, which its close keeps aside rather than
            // loose (`drain_run`), with every commit synced and its name
            // behind a barrier, before the drain or beside its seal
            // (`drain_run_covered`) -- covers writes that are all durable
            // by now.
            // What the drain owes a sync, paid here beside the seal where
            // that is all that keeps it from the early answer
            // (`Options::drain_syncs_beside`): the log and what was left
            // loose before it, where the drain's seal is the store's first
            // partition and nothing will stand beside it to merge. That
            // seal is a hashed table's, so the drain closed no run of its
            // own, which the answer below asks after as well.
            if self.answers_unsynced() && self.owes_sync() {
                self.sync_wal()?;
                SealCounts::add(&self.shared.seal_counts.drains_beside, 1);
                self.shared.drain_steps.stamp(18);
            }
            let early = self.drain_early && !self.owes_sync() && self.drain_run.is_none();
            // Asked in no operation, as a settle asks (`settle_work`): a pin
            // over the drain would keep the table just sealed, and what each
            // merge behind it replaces, until the last had landed.
            drop(op);
            self.maint_request(MaintAsk::Drain { early })
                .map_err(crate::Error::from)
        });
        let _op = self.op();
        self.draining = false;
        self.shared.drain_steps.stamp(13);
        self.shared.drain_steps.report();
        let owed = self.drain_run.take();
        let presync = self.presync_failed.take();
        if presync.is_some() || sealed.is_err() {
            // A drain that failed promised nothing, and the run it closed
            // is as any run that closed unsynced: the next sync by policy
            // owes it, the log says what follows stands past it, and a
            // run begun before then does not say everything before it was
            // synced. Left untracked, it was a run whose unsynced end a
            // crash could take from under a run that said so.
            // The drain's own error is the answer, whatever this says.
            if let Some(mut run) = owed {
                // Its presync's failure, which its own open was told.
                run.failed = presync.as_ref().map(|e| vault::reworded(e, e.to_string()));
                let _ = self.note_loose_run(run);
            }
        }
        // The presync's failure stopped the queue (`Shared::wedge`), and is
        // kept: this flush's answer, and every call's after it.
        if presync.is_some() {
            return Err(self.keep_wedged());
        }
        let sealed = sealed.map_err(|e| self.heard(std::io::Error::from(e)));
        if sealed.is_ok() {
            // Every seal handed before the drain has landed with its
            // fsyncs done, or the drain was answered with its seal's
            // segments in place and nothing owed a sync, no run loose among it
            // (`Options::drain_answers_readable`): no run is loose, and a
            // handle kept on one would keep its file's blocks past the
            // merge that retires it. Nor is a log file, whose handle
            // would keep its blocks past the landing that retired it.
            self.loose_runs.clear();
            self.loose_wals.clear();
            // And every commit is durable. A drain that failed leaves the
            // count of those no sync covered as it stood, for the commit
            // `SyncPolicy::EveryN` syncs at.
            self.unsynced = 0;
        }
        sealed
    }

    /// A checkpoint: the store as of this call -- every commit made before
    /// it, what is staged committed first as a flush commits it, and
    /// nothing after -- made a store of its own at `dest`, which this one
    /// does not hold: it is opened with `Db::open` under its own lock
    /// while this store runs on, and neither sees what the other writes.
    ///
    /// A write another thread makes through a handle (`Reader::put`) before
    /// the call is in it, and one made while the call runs may be or may
    /// not.
    ///
    /// The store is flushed, so that everything committed is in segments the
    /// manifest names and the log holds nothing they do not. The segment
    /// work, the one side that retires a segment, then links every live
    /// segment into a directory beside `dest`, with the ordered index and the
    /// form file each has, writes a manifest there that names them, and
    /// renames the directory to `dest`. A segment is immutable once it has
    /// its name, so a link is a copy that shares its blocks: the checkpoint
    /// costs the flush and a link a file whatever the store's size, and takes
    /// no space of its own until this store's merges retire what the two
    /// share. A store kept in one file is copied. Where `dest` is on another
    /// filesystem, or one that has no links, the files are copied and synced
    /// instead.
    ///
    /// `dest` must not exist, and its parent must. It is absent or a whole
    /// store at every instant: a crash before the rename leaves a
    /// directory named `<dest>.checkpoint-tmp`, which the next checkpoint
    /// to `dest` removes. A checkpoint that fails leaves neither, or says in
    /// its error that `dest` stands and could not be taken back. One to a
    /// `dest` another checkpoint is being made at is refused with
    /// `ErrorKind::Locked`.
    ///
    /// To restore from it, open it where it is, or copy it into a new or
    /// emptied directory: copied over a store that still has its files, it
    /// is not the backup, and the open may say nothing. Never write to its
    /// files or copy them over the store they came from: a linked file is one
    /// file under two names, so a tool that writes in place destroys both.
    ///
    /// A checkpoint is of a store in the clear: under either encryption it
    /// is refused with `ErrorKind::Unsupported` before the store is flushed
    /// or `dest` is looked at.
    pub fn checkpoint(&mut self, dest: impl AsRef<Path>) -> crate::Result<()> {
        self.checkpoint_to(dest.as_ref())
    }

    // The door (tests/data/door.txt): the caller's destination; refused under a cipher above it.
    #[allow(clippy::disallowed_methods)]
    fn checkpoint_to(&mut self, dest: &Path) -> crate::Result<()> {
        // A checkpoint links or copies the store's files into a directory
        // of the caller's, which is neither under the store's cipher -- its
        // files are envelopes the store's slots name, and memory files --
        // nor under the kernel's key, where a link out of the encrypted
        // directory fails and the copy behind it writes the plaintext out.
        // Refused, until a checkpoint is made for either.
        if self.vault.is_some() || dirkey::state(&self.dir)? != dirkey::DirState::Plain {
            return Err(crate::Error::from(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "a checkpoint is of a store in the clear: this one is encrypted, and a \
                 checkpoint would write it out as it is read",
            )));
        }
        // Made on the segment work's thread: a relative one resolved here.
        let dest = &std::path::absolute(dest)?;
        if dest.symlink_metadata().is_ok() {
            return Err(crate::Error::from(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!(
                    "a checkpoint is made at a path that does not exist, and {} does",
                    dest.display()
                ),
            )));
        }
        // Refused before the store is drained for it: a name to be made
        // under, in a directory that is there.
        let tmp = checkpoint_tmp(dest)?;
        vault::takes_name(&tmp)?;
        if let Some(parent) = tmp.parent().filter(|p| !p.as_os_str().is_empty()) {
            vault::dir_exists(parent).map_err(|e| {
                let what = format!("a checkpoint to {} needs its directory", dest.display());
                vault::context(e, &what)
            })?;
        }
        self.flush_as(false)?;
        let _op = self.op();
        // The live table's keys where it is the one writer's, which the
        // flush froze: a shared one takes the handles' writes from the
        // freeze on, none of them made before this call.
        let live = match &self.mem().shared {
            Some(_) => 0,
            None => self.mem().len(),
        };
        let unsealed = live + self.frozen().iter().map(|f| f.len()).sum::<usize>();
        if unsealed != 0 {
            return Err(crate::Error::from(std::io::Error::other(format!(
                "a checkpoint is of a drained store, and the flush left {unsealed} keys unsealed"
            ))));
        }
        // By the ask's own answer, past which `dest` stands or does not: a
        // failure that came to wait meanwhile is the next commit's.
        self.maint_asked(MaintAsk::Checkpoint(dest.clone()))
            .map_err(|e| self.heard(e).into())
    }

    /// The state the writer's operation holds moved to whatever is
    /// current: another thread may have published since the operation
    /// began, and what the writer publishes next is made over the store as
    /// it is. Pinned since the operation began, the writer is safe to hold
    /// anything published after.
    pub(super) fn rehold(&self) {
        if !self.r.held.load(AtomicOrdering::Relaxed).is_null() {
            let p = self.shared.state.load(AtomicOrdering::Acquire);
            self.r.held.store(p, AtomicOrdering::Relaxed);
        }
    }

    /// `make(cur)` published by the writer over whatever state is current,
    /// made again over one another thread published first: what the
    /// writer changes is the memtables, and the segments are taken from
    /// the state that won. The upkeep and the builder are brought home
    /// first, the writer's own publish being the one that retires what
    /// they read without a pin of their own. Returns the state replaced,
    /// retired and still readable for the rest of the operation.
    pub(super) fn publish_writer(&mut self, make: impl Fn(&State) -> State) -> *const State {
        self.try_publish_writer(|cur| Some(make(cur)))
            .expect("a publish that declines no state")
    }

    /// `publish_writer` for a publish that may decline: `make` answers
    /// `None` for a state it must not be made over -- one another thread
    /// published first that changed what the publish assumed -- and
    /// nothing is published.
    pub(super) fn try_publish_writer(
        &mut self,
        make: impl Fn(&State) -> Option<State>,
    ) -> Option<*const State> {
        self.take_back_upkeep();
        self.stop_ahead();
        self.try_publish_writer_away(make)
    }

    /// `try_publish_writer` with the upkeep and the builder left where
    /// they are: both pin what they read, so a state the publish retires
    /// stays readable under them, and what they make of it is checked
    /// against the generation when it comes home. For a publish that
    /// needs neither, which a freeze that carries nothing is.
    pub(super) fn try_publish_writer_away(
        &mut self,
        make: impl Fn(&State) -> Option<State>,
    ) -> Option<*const State> {
        self.r.reads_pinned();
        loop {
            let cur_p = self.shared.state.load(AtomicOrdering::Acquire);
            // SAFETY: the writer is pinned for its operation, and a state
            // is freed only past every pinned slot.
            let next = make(unsafe { &*cur_p })?;
            let p = Box::into_raw(Box::new(next));
            if !Db::swap_state(&self.opts, &self.shared, cur_p, p) {
                // SAFETY: never published, still this call's.
                drop(unsafe { Box::from_raw(p) });
                continue;
            }
            // The writer holds the state for its operation, and what it
            // has just published is what it reads from here on.
            if !self.r.held.load(AtomicOrdering::Relaxed).is_null() {
                self.r.held.store(p, AtomicOrdering::Relaxed);
            }
            return Some(cur_p);
        }
    }

    /// The end of the writer's publish: `old` retired, the forms it
    /// replaced swept.
    pub(super) fn published(&mut self, old: *const State) {
        retire_state(&self.shared, old as *mut State);
        self.sweep_retired_forms();
    }

    /// `published` for a publish made with the upkeep away: nothing swept
    /// while it is lent, since only its holder sweeps.
    pub(super) fn published_away(&mut self, old: *const State) {
        retire_state(&self.shared, old as *mut State);
        if self.fs_home() {
            self.sweep_retired_forms();
        }
    }

    /// The live memtable frozen and a fresh one live, in one publish;
    /// the frozen one returned for the seal.
    ///
    /// The forms are carried by whoever next looks at the log, as across a
    /// landing: the freeze waits for no pass and files nothing. With
    /// `Options::freeze_settles` on, a test's seam, the freeze carries
    /// them itself (`freeze_settling`): the writer's backlog is filed and published into the state the freeze
    /// replaces, so every form there is current to the frozen table's
    /// whole log, and the new state takes copies of them current to its
    /// own log's start. Only over that state: a publish another thread
    /// made in between copied its forms before the writer's last ones
    /// reached it, so the freeze then carries nothing, and the writer's
    /// tables start afresh.
    ///
    /// The fresh table is made first: a block the kernel or the allocator
    /// will not give is the error, with nothing frozen.
    #[inline(never)]
    pub(super) fn freeze(&mut self) -> Result<std::sync::Arc<MemTable>> {
        let fresh = std::sync::Arc::new(self.fresh_table()?);
        Ok(self.freeze_under(fresh))
    }

    /// `freeze` under `fresh`, a table the writer made for it.
    pub(super) fn freeze_under(
        &mut self,
        fresh: std::sync::Arc<MemTable>,
    ) -> std::sync::Arc<MemTable> {
        self.rehold();
        let table = self.mem().clone();
        let frozen = self.freeze_table_under(&table, fresh);
        debug_assert!(
            frozen,
            "the live table is the writer's own to freeze, and `land_seal` left room"
        );
        table
    }

    /// `table`, the live one, frozen under a fresh one in one publish,
    /// when `table` is still the live table and the frozen list has room
    /// at the publish, the table going to its back; false, and nothing
    /// published, otherwise. Both hold
    /// for the writer's own freeze; a table handed to a seal
    /// (`take_fresh_mem`) may have been replaced by the landing since.
    /// The forms go with it as `freeze` says. A fresh table refused a
    /// block is the error, with nothing published.
    pub(super) fn freeze_table(&mut self, table: &std::sync::Arc<MemTable>) -> Result<bool> {
        let fresh = std::sync::Arc::new(self.fresh_table()?);
        Ok(self.freeze_table_under(table, fresh))
    }

    /// `freeze_table` under `fresh`, a table the writer made for it.
    pub(super) fn freeze_table_under(
        &mut self,
        table: &std::sync::Arc<MemTable>,
        fresh: std::sync::Arc<MemTable>,
    ) -> bool {
        // A frozen table is read to its end, by every handle: nothing in
        // one the writer alone wrote is past its last commit's mark, but
        // where each write is seen as it is made (`Atomicity::Write`).
        debug_assert!(
            table.shared.is_some()
                || table.committed_at().1 == table.len()
                || self.opts.atomicity == Atomicity::Write,
            "a table is frozen at its mark: {} entries, {} committed",
            table.len(),
            table.committed_at().1
        );
        #[cfg(feature = "testing")]
        if self.opts.freeze_settles() {
            return self.freeze_settling(table, fresh);
        }
        self.freeze_swap(table, fresh)
    }

    /// `freeze_table_under` as the settling freeze makes it
    /// (`Options::freeze_settles`, a test's seam): the backlog filed and
    /// published into the state the freeze replaces, and the writer's
    /// tables and snapshot carried across (`freeze_prepare`,
    /// `freeze_carry`). In the tests' build alone.
    #[cfg(feature = "testing")]
    pub(super) fn freeze_settling(
        &mut self,
        table: &std::sync::Arc<MemTable>,
        fresh: std::sync::Arc<MemTable>,
    ) -> bool {
        self.take_back_upkeep();
        let settled = self.freeze_prepare();
        let settled_at = self.state() as *const State;
        let from = self.kept_from(&fresh);
        // The tables' forms, whole and none left unpublished for want of a
        // reader (`publish_dirty`): the state vouches for what it holds.
        let complete = self.fs().tables_complete.get() && !self.fs().dirty_any.get();
        let carried = std::cell::Cell::new(false);
        let by_capacity = self.opts.counts_capacity();
        self.close_shared(table);
        let Some(old) = self.try_publish_writer(|cur| {
            if !std::sync::Arc::ptr_eq(&cur.mem, table) || cur.frozen.len() >= FROZEN_CAP {
                return None;
            }
            let carry = settled.is_some() && std::ptr::eq(cur, settled_at);
            carried.set(carry);
            let mut next = Db::frozen_over(cur, &fresh, from);
            if carry {
                cur.carry_published(&mut next, by_capacity, Some(0));
                // Where the last of the filed blocks were left dirty, with
                // nobody to publish for, the copies are short of them and
                // vouch for nothing until a publish covers them.
                if settled == Some(true) {
                    next.forms_at = AtomicUsize::new(0);
                }
                next.forms_complete = std::sync::atomic::AtomicBool::new(complete);
            }
            Some(next)
        }) else {
            return false;
        };
        Db::ask_abandon(&self.opts, &self.shared, self.state(), from);
        // SAFETY: retired by `published` below, and the writer is pinned.
        let cur = unsafe { &*old };
        if carried.get() {
            self.freeze_carry(cur);
        } else {
            // The scan snapshot names the live memtable's slots, and the
            // live memtable is new: a write's bookkeeping renumbers the
            // snapshot at every rehash, and the fresh table's first
            // rehash has a thousand slots where the snapshot names
            // hundreds of thousands. It stood stale until the next scan
            // rebuilt it, and six hundred inserts between a seal and
            // that scan were enough to index past the map.
            *self.fs().scan_keys.borrow_mut() = None;
            self.fs().snap_added.borrow_mut().clear();
            self.fs().snap_stale.borrow_mut().clear();
            self.drop_blocks_for(5);
        }
        self.published(old);
        true
    }

    /// `table`, the live one, frozen under a fresh one and nothing else:
    /// the upkeep and the builder left where they are and the writer's
    /// tables untouched, for the next look at the log to carry across
    /// (`Options::freeze_settles` off). The state goes uncarried -- its forms
    /// vouch for nothing until a publish into it says otherwise -- so a
    /// handle at it builds its own blocks until the upkeep has looked.
    pub(super) fn freeze_swap(
        &mut self,
        table: &std::sync::Arc<MemTable>,
        fresh: std::sync::Arc<MemTable>,
    ) -> bool {
        let from = self.kept_from(&fresh);
        self.close_shared(table);
        let Some(old) = self.try_publish_writer_away(|cur| {
            if !std::sync::Arc::ptr_eq(&cur.mem, table) || cur.frozen.len() >= FROZEN_CAP {
                return None;
            }
            Some(Db::frozen_over(cur, &fresh, from))
        }) else {
            return false;
        };
        self.published_away(old);
        Db::ask_abandon(&self.opts, &self.shared, self.state(), from);
        true
    }

    /// Shared: the live `table` closed to its handles' writes before its
    /// freeze publishes it frozen, and the writes in flight waited out, so
    /// that a frozen table is one nothing writes, as the one writer's is.
    ///
    /// A handle's write says that it is in flight, pins, and reads the
    /// table's `closed` before it writes anything (`Reader::write_entered`),
    /// sequentially consistent beside the store of it here and the wait
    /// after it: a write that read it open is one the wait is for
    /// (`write_begins`), and it lands in the table before the publish;
    /// one that begins after reads it closed, is answered `false` as a full
    /// table's is, and is made again once the writer's commit has installed
    /// the next table. Then the table's length is carried over every entry
    /// claimed (`advance_shared`), which a checked build holds it to, and
    /// the table is marked settled: no value of it is overwritten from here
    /// (`MemTable::rewrites`), and its readers read it as a table that
    /// never rewrites.
    ///
    /// A frozen table took writes once, from the handles that had pinned
    /// before the publish, and the freeze waited them out after it. A scan
    /// made in that wait sorted the table as it stood and left the order on
    /// it for whoever read it next (`FrozenSnaps`), short of an entry a
    /// handle then claimed: the seal met a snapshot short of its table, and
    /// a scan after the write had returned did not read it until the table
    /// landed. Nothing that reads a frozen table asks whether it is whole,
    /// since for the one writer's it always was.
    ///
    /// A freeze whose publish then declines leaves the table live and
    /// closed: it takes no handle's write until the writer freezes it.
    pub(super) fn close_shared(&self, table: &MemTable) {
        let Some(st) = table.shared.as_deref() else {
            return;
        };
        if table.settled.load(AtomicOrdering::Acquire) {
            return;
        }
        table.closed.store(true, AtomicOrdering::SeqCst);
        self.wait_shared_writers_out();
        // The writers are out, and their stores before the wait let them
        // go are seen here.
        table.advance_shared(st);
        debug_assert!(
            table.shared_whole(),
            "a closed shared table's length short of its claimed entries"
        );
        table.mark_settled();
        let hold = &self.shared.shared_grace_hold;
        if hold.load(AtomicOrdering::Acquire) & 4 != 0 {
            hold.fetch_or(8, AtomicOrdering::AcqRel);
            while hold.load(AtomicOrdering::Acquire) & 4 != 0 {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            hold.fetch_and(!8, AtomicOrdering::AcqRel);
        }
    }

    /// The handles' writes ended with the store: each from here on is
    /// refused (`Reader::no_table`), whether the live table is a shared
    /// one, closed here, or the one writer's. The flag is stored before
    /// the table is closed, for a write that reads it closed to read. A
    /// write that read it open is not waited for: a close waits for it in
    /// its flush's freeze (`close_shared`), and a drop or a crash, which
    /// keeps nothing of it, does not.
    pub(super) fn end_writes(&self) {
        self.shared.ended.store(true, AtomicOrdering::SeqCst);
        let mem = self.mem();
        if mem.shared.is_some() {
            mem.closed.store(true, AtomicOrdering::SeqCst);
        }
    }

    /// Shared: the handles that have written a shared table waited out of
    /// the table a freeze has closed (`close_shared`): each one's word read
    /// until no write of its is in flight (`write_begins`), after the
    /// table is closed. Its pin is not waited for, which a read of the
    /// handle's holds as well: a cursor that stands, a scan whose callback
    /// is what asked this freeze.
    pub(super) fn wait_shared_writers_out(&self) {
        let slots = self
            .shared
            .writer_slots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if slots.is_empty() {
            return;
        }
        let hold = &self.shared.shared_grace_hold;
        if hold.load(AtomicOrdering::Acquire) & 1 != 0 {
            hold.fetch_or(2, AtomicOrdering::AcqRel);
            while hold.load(AtomicOrdering::Acquire) & 1 != 0 {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            hold.fetch_and(!(2 | 64), AtomicOrdering::AcqRel);
        }
        let rd = &self.shared.readers;
        rd.bump();
        rd.sync_pins();
        for slot in slots {
            // Said to a test that holds a write once the wait is one.
            self.shared.write_out(slot, || {
                hold.fetch_or(64, AtomicOrdering::AcqRel);
            });
        }
    }

    /// The state `cur` makes with its live table frozen, at the frozen
    /// list's back, under `fresh`; no form carried. Out of line: with the
    /// settling freeze behind the `testing` feature its one other caller
    /// is gone from the library as it ships, and the state's making was
    /// inlined into `freeze_table_under`, where the count by function
    /// holds it apart (`cost`, the `land` and `merge` probes).
    #[inline(never)]
    pub(super) fn frozen_over(
        cur: &State,
        fresh: &std::sync::Arc<MemTable>,
        from: Option<Keep>,
    ) -> State {
        State {
            forms: Reader::forms_for(&cur.segs),
            snap: AtomicPtr::new(std::ptr::null_mut()),
            reader_scans: AtomicU64::new(cur.reader_scans.load(AtomicOrdering::Relaxed)),
            forms_at: AtomicUsize::new(FORMS_AT_NONE),
            forms_complete: std::sync::atomic::AtomicBool::new(false),
            scans: AtomicU64::new(0),
            forms_bytes: AtomicUsize::new(0),
            forms_carried: AtomicUsize::new(0),
            segs: cur.segs.clone(),
            mem: fresh.clone(),
            // Made again from `cur` on every retry, so a table a
            // landing retired since is never brought back.
            frozen: cur
                .frozen
                .iter()
                .cloned()
                .chain(std::iter::once(cur.mem.clone()))
                .collect(),
            gen: cur.gen + 1,
            forms_gen: cur.gen + 1,
            born: 0,
            lives: cur.lives + 1,
            replaced: std::sync::Mutex::new(cur.replaced_after(Some(&cur.mem), from)),
            mean_key_bytes: cur.mean_key_bytes,
            data_bytes: cur.data_bytes,
            part_totals: cur.part_totals,
            l0_aligned: cur.l0_aligned,
            parts: cur.parts,
            piece_runs: cur.piece_runs.clone(),
            placed: cur.placed.clone(),
            fence_words: cur.fence_words.clone(),
            segs_tombs: cur.segs_tombs,
            segs_bare: cur.segs_bare,
            parts_scan: cur.parts_scan,
            layout: cur.layout.clone(),
        }
    }

    /// Where `State::replaced` keeps tables from: the writer's upkeep's
    /// last look, or nowhere when nothing looks across a change of the
    /// live table (`Reader::rebase_tables`).
    pub(super) fn replaced_from(opts: &Options, shared: &Shared) -> Option<Keep> {
        Db::replaced_from_in(opts, shared, false)
    }

    /// `replaced_from` for a publish out of or into a state a shared table
    /// stands in (`sharing`; `State::sharing`, or the table the publish
    /// installs): nowhere, since no table is carried over one
    /// (`Reader::cache_on`) and a list kept for a look that is not coming
    /// held every table frozen meanwhile.
    pub(super) fn replaced_from_in(opts: &Options, shared: &Shared, sharing: bool) -> Option<Keep> {
        (!sharing && opts.commit_forms() && opts.scan_block_cache && !opts.freeze_settles()).then(
            || Keep {
                from: look_lives(&shared.upkeep_lives),
                bytes: shared.keep_bytes.load(AtomicOrdering::Relaxed),
            },
        )
    }

    /// `p` swapped in as the store's state where `cur_p` still stands,
    /// the one swap every publisher makes, the writer and the segment
    /// work alike; false, and nothing changed, where another publish came
    /// first. Then the kept tables of the state swapped in are trimmed by
    /// where the upkeep's look stands now. The publish read that position
    /// before it made the state and copied the list then; a look that
    /// came between the reading and the swap stored its new position and
    /// dropped its tables from the state it held, which the swap has
    /// replaced, and the copy brought them back for as long as the store
    /// published nothing more and nobody looked. The swap and the load
    /// after it are sequentially consistent, as the look's store and its
    /// load of the state after are (`Reader::note_over`): one of the two
    /// sees the other. The caller is pinned, and frees `p` on a false.
    pub(super) fn swap_state(
        opts: &Options,
        shared: &Shared,
        cur_p: *mut State,
        p: *mut State,
    ) -> bool {
        // Taken before the publish, so that whoever loads the state reads
        // this epoch or a later one after (`Readers::close_at`).
        let born = shared.readers.birth();
        // SAFETY: the caller's alone until the swap below publishes it.
        unsafe { (*p).born = born };
        if !publish_over(&shared.state, cur_p, p) {
            // SAFETY: the caller is pinned. What it had carried goes with `p`.
            let carried = unsafe { &(*cur_p).forms_carried };
            carried.store(0, AtomicOrdering::Relaxed);
            return false;
        }
        #[cfg(test)]
        super::reader_enter::after_publish();
        if let Some(keep) = Db::replaced_from(opts, shared) {
            // SAFETY: just published by this call, whose caller is pinned.
            unsafe { &*p }.drop_replaced_before(keep.from);
        }
        true
    }

    /// A test's hold (`Db::hold_landing_swap`, `Db::look_after_a_landing`):
    /// the caller waits here while `bit` is set.
    pub(super) fn kept_held(shared: &Shared, bit: u8) {
        if shared.kept_hold.load(AtomicOrdering::Acquire) & bit == 0 {
            return;
        }
        shared.kept_holding.fetch_or(bit, AtomicOrdering::AcqRel);
        while shared.kept_hold.load(AtomicOrdering::Acquire) & bit != 0 {
            // In a store the tests' crash has ended, whoever waits here is
            // the segment work's thread or the upkeep's, the writer being
            // the thread that crashed it: a counted one (`Life::held`).
            shared.life.held();
            std::thread::sleep(std::time::Duration::from_micros(200));
        }
        shared.kept_holding.fetch_and(!bit, AtomicOrdering::AcqRel);
    }

    /// `Options::scan_cache_auto` resolved: zero where the store has a
    /// budget of its own or none at all, else as given or an eighth of the
    /// memory available, and zero, which is no budget, where that cannot be
    /// read and nowhere else.
    pub(super) fn resolve_auto_cache(opts: &Options, platform: Platform<'_>) -> usize {
        if !opts.scan_cache_auto() || opts.scan_cache_bytes > 0 || !opts.scan_block_cache {
            return 0;
        }
        if opts.scan_cache_auto_bytes() > 0 {
            return opts.scan_cache_auto_bytes();
        }
        platform
            .budget(opts)
            .map_or(0, |b| ((b.limit / 8) as usize).max(1))
    }

    /// `Options::upkeep_keep_bytes` resolved: as given, or an eighth of
    /// the memory available, or no bound where that cannot be read.
    pub(super) fn resolve_keep_bytes(opts: &Options, platform: Platform<'_>) -> u64 {
        if opts.upkeep_keep_bytes() > 0 {
            return opts.upkeep_keep_bytes() as u64;
        }
        platform.budget(opts).map_or(u64::MAX, |b| b.limit / 8)
    }

    /// `Options::frozen_bytes` resolved against the memory available.
    pub(super) fn resolve_frozen_bytes(opts: &Options, platform: Platform<'_>) -> u64 {
        Db::frozen_bytes_of(opts.frozen_bytes, platform.budget(opts).map(|b| b.limit))
    }

    /// What a stated memory leaves a store's plaintext beside what it holds
    /// (`StoreBytes::plaintext_room`), after what its cache keeps whatever
    /// they hold (`zselect::stated_kept`); none where none is stated.
    #[cfg(feature = "cipher")]
    pub(super) fn stated_room(
        opts: &Options,
        own: &std::sync::Arc<StoreBytes>,
    ) -> Option<(u64, impl Fn(u64) -> u64 + Send + Sync + 'static)> {
        let (memory, own) = (opts.memory_budget?, own.clone());
        Some((zselect::stated_kept(memory), move |held| {
            own.plaintext_room(memory, held)
        }))
    }

    /// The memory a store whose owners hold `own` may have by a reading of
    /// the platform, the seam's where a test has set one: the limit less
    /// what others hold of it that the kernel cannot take back, the rest of
    /// the process, the group's other processes and the kernel's own. A neighbour with two
    /// gigabytes of four leaves the store eighths of two, and not of four.
    /// Shared memory is not told apart from a cipher's plaintext, so a store
    /// under one leaves it out. A memory stated is the store's whole.
    pub(super) fn room_of(
        opts: &Options,
        own: u64,
        platform: Option<&zselect::Budget>,
    ) -> Option<u64> {
        if let Some((limit, others, kernel)) = opts.inject().and_then(|i| i.room()).flatten() {
            return Some(limit.saturating_sub(others).saturating_sub(kernel));
        }
        let b = platform?;
        if opts.memory_budget.is_some() {
            return Some(b.limit);
        }
        let shmem = match opts.encryption {
            #[cfg(feature = "cipher")]
            Encryption::Cipher(_) => 0,
            _ => b.shmem.unwrap_or(0),
        };
        let others = b
            .anon
            .saturating_add(shmem)
            .saturating_add(b.kernel.unwrap_or(0))
            .saturating_sub(own);
        Some(b.limit.saturating_sub(others))
    }

    /// What an open sizes the store's bounds by, as a reading of a limit
    /// nobody else holds anything of (`Db::room_of`).
    pub(super) fn sized_by(
        opts: &Options,
        platform: Option<&zselect::Budget>,
    ) -> Option<zselect::Budget> {
        Db::room_of(opts, 0, platform).map(|room| zselect::Budget::of(room, 0, None))
    }

    /// The segment work's look has read `limit` as what the store may have
    /// (`Db::room_of`) where it was sized by another: what an option leaves
    /// to the memory available is resolved again, and the room is read
    /// at the next freeze or landing, whose top the old one gave, or on the
    /// live table's way to it (`Db::room_floor`). A group's limit moves while its
    /// processes run, and so does what the others hold of it, and a store
    /// that kept the open's eighths under less was killed at its next burst.
    #[cold]
    #[inline(never)]
    pub(super) fn limit_moved(opts: &Options, shared: &Shared, limit: u64) {
        let reading = Some(zselect::Budget::of(limit, 0, None));
        let platform = Platform::Read(&reading);
        shared.keep_bytes.store(
            Db::resolve_keep_bytes(opts, platform),
            AtomicOrdering::Relaxed,
        );
        shared.frozen_bytes.store(
            Db::resolve_frozen_bytes(opts, platform),
            AtomicOrdering::Relaxed,
        );
        let own = Db::resolve_auto_cache(opts, platform);
        shared.auto_cache_bytes.store(own, AtomicOrdering::Relaxed);
        let floor = own.max(opts.scan_cache_bytes);
        let caches = &shared.own().cache_floor;
        caches.store(floor, AtomicOrdering::Relaxed);
        let most = Db::trim_most_of(Some(limit));
        shared.trim_most.store(most, AtomicOrdering::Relaxed);
        {
            // What trims let stand by now is held to the new most here: a
            // look judges it only once more than that is beyond use
            // (`Trim::look`).
            let mut trim = shared.trim.lock().unwrap_or_else(|e| e.into_inner());
            trim.least = most / 4;
            trim.rest = trim.rest.min(most.max(opts.forms_trim_bytes));
        }
        for pool in [&shared.block_pool, &shared.piece_pool]
            .into_iter()
            .flatten()
        {
            pool.set_cap(Options::pool_cap(limit));
        }
        if let Some(room) = &shared.table_pool.2 {
            room.reach.store(0, AtomicOrdering::Relaxed);
            // More given back than the others took at once: their step is
            // of memory they no longer hold, and is read afresh.
            let was = shared.mem_limit.load(AtomicOrdering::Relaxed);
            if limit.saturating_sub(was) > room.step.load(AtomicOrdering::Relaxed) {
                room.step.store(0, AtomicOrdering::Relaxed);
            }
        }
        shared.mem_limit.store(limit, AtomicOrdering::Relaxed);
    }

    /// `Shared::trim_most` under `limit` of memory: none where nothing bounds
    /// it.
    pub(super) fn trim_most_of(limit: Option<u64>) -> usize {
        limit
            .filter(|l| *l < u64::MAX)
            .map_or(0, |l| (l / 16) as usize)
    }

    /// `Shared::seal_div` for these options.
    pub(super) fn seal_div_of(opts: &Options) -> u64 {
        (opts.l0_trigger.max(1).saturating_mul(4) as u64).saturating_mul(DATA_PER_FILE.0)
    }

    /// `Options::frozen_bytes` as `given`, with `limit` the memory
    /// available to the process where it can be read: the bytes given, or
    /// for zero an eighth of the limit, and no bound where zero finds no
    /// limit. `usize::MAX` given is more than any tables hold, which is
    /// the count alone.
    pub(super) fn frozen_bytes_of(given: usize, limit: Option<u64>) -> u64 {
        match given {
            0 => limit.map_or(u64::MAX, |l| l / 8),
            n => n as u64,
        }
    }

    /// After a publish that kept tables for the upkeep's look: where it
    /// kept fewer than the upkeep is behind, the upkeep thread asked to
    /// give its forms up, at the store's
    /// scan count, so that a scan before the thread gets to it makes the
    /// ask stale.
    pub(super) fn ask_abandon(opts: &Options, shared: &Shared, st: &State, keep: Option<Keep>) {
        if matches!(opts.upkeep, Upkeep::Background(_)) && st.keeps_short(keep, shared) {
            // Not over the ask of a writer waiting to drop them all, which
            // no scan makes stale (`DROP_ASKED`).
            let _ = shared.abandon_at.try_update(
                AtomicOrdering::AcqRel,
                AtomicOrdering::Relaxed,
                |at| (at != DROP_ASKED).then(|| shared.scans_all()),
            );
        }
    }

    /// Whether the freeze carries the forms (`Options::freeze_settles`), with
    /// what it needs done first: the log read, which carries the writer's
    /// tables to the state it holds, then the backlog settled and every
    /// dirty form published into it: whether they were (`publish_dirty`), none
    /// where nothing is carried. In the tests' build alone.
    #[cfg(feature = "testing")]
    pub(super) fn freeze_prepare(&self) -> Option<bool> {
        if !(self.opts.commit_forms() && self.opts.scan_block_cache) {
            return None;
        }
        let cur = self.state();
        let np = cur.segs.partition_point(|s| s.level > 0);
        if np == 0 || cur.forms.len() < np {
            return None;
        }
        self.sync_log();
        // The forms were published from this handle's tables: none, or
        // tables of another generation, and nothing current is here to
        // carry.
        if !self.fs().cache_used.get() || self.fs().log_gen.get() != cur.gen {
            return None;
        }
        if self.settle_pending().is_err() || self.abandon_forms() {
            return None;
        }
        // Published regardless, every form the writer held became a
        // shared one, and every patch after the carry cloned its block
        // before writing it: the lag sweep's burst at a hundred thousand
        // keys wrote in 400 ms against 130 with the forms carried, most
        // of it those clones.
        // Filed to the log's end by the read and the settle above.
        Some(self.publish_dirty(false, self.mem().log_len()))
    }

    /// The writer's own tables and snapshot carried across its freeze from
    /// `cur`, the state it replaced, to the state it holds: the tables keep
    /// their forms and drop what named the old live table's slots -- the
    /// wide forms, the copies, the lists of keys filed since the snapshot
    /// -- and walk the pieces' bounds again; the snapshot's live entries
    /// become frozen ones (`carry_snapshot`); the log is the new table's,
    /// read from its start. In the tests' build alone
    /// (`Options::freeze_settles`).
    #[cfg(feature = "testing")]
    pub(super) fn freeze_carry(&self, cur: &State) {
        let next = self.state();
        let np = next.segs.partition_point(|s| s.level > 0);
        let l0 = &next.segs[np..];
        let ctx = self.build_ctx();
        let bounds: Option<Vec<_>> = {
            next.segs[..np]
                .iter()
                .zip(pieces_met(&next.segs[..np], l0).iter())
                .map(|(seg, met)| ctx.table_bounds(seg, l0, met).ok())
                .collect()
        };
        drop(ctx);
        // Given up in the walk of the bounds, there is nothing to carry.
        let given_up = self.abandon_forms();
        let Some(bounds) = bounds.filter(|_| !given_up) else {
            *self.fs().scan_keys.borrow_mut() = None;
            self.fs().snap_added.borrow_mut().clear();
            self.fs().snap_stale.borrow_mut().clear();
            self.drop_blocks_for(6);
            return;
        };
        // The snapshot carried rather than dropped: its live entries made
        // frozen ones. Dropped, as this did, the next commit due sorted
        // every unsealed key again, and a pass that began before that
        // commit paid one itself.
        let held = self.fs().scan_keys.borrow_mut().take();
        let carried = held
            .filter(|_| self.opts.snapshot_carry)
            .and_then(|(_, s)| self.carry_snapshot(s, &cur.mem, &cur.frozen, next));
        // Before the carry forgets which blocks a scan has walked.
        self.keep_unwalked();
        self.fs()
            .tables
            .borrow_mut()
            .resize_with(next.segs.len(), || std::cell::RefCell::new(None));
        for (p, (pieces, piece_ranks)) in bounds.into_iter().enumerate() {
            let tables = self.fs().tables.borrow();
            let mut held = tables[p].borrow_mut();
            let Some(t) = held.as_mut() else { continue };
            for b in 0..t.slots.len() {
                if matches!(t.slots[b].as_deref(), Some(Cached::Wide(_))) {
                    self.unlist(p, b, t);
                }
                if let Some(old) = t.dense[b].take() {
                    self.set_cache_bytes(
                        self.fs()
                            .cache_bytes
                            .get()
                            .saturating_sub(self.fbytes(&old)),
                    );
                    self.fs().choices.sub_sat(4, self.fbytes(&old) as u64);
                }
            }
            t.pieces = pieces;
            t.piece_ranks = piece_ranks;
            t.snap_at = std::cell::OnceCell::new();
            t.snap_span = (0, 0);
            t.fsnap_span = Default::default();
            t.snap_gen = u64::MAX;
            t.reads.fill(0);
            t.touched.fill(0);
            // Across a freeze the snapshot takes every key of the table it
            // froze, and the lists, which name that table's slots, go.
            t.unfile();
        }
        self.fs().log_gen.set(next.gen);
        self.note_over(next);
        self.fs().log_seen.set(0);
        self.fs().snap_stale.borrow_mut().clear();
        self.fs().scans_seen.set(0);
        match carried {
            Some(s) => {
                self.fs().snap_entries.set(s.live_len);
                *self.fs().scan_keys.borrow_mut() = Some((next.gen, s));
            }
            None => {
                self.fs().snap_entries.set(0);
                *self.fs().scan_keys.borrow_mut() = None;
            }
        }
        self.fs().snap_added.borrow_mut().clear();
        self.fs().pending.borrow_mut().clear();
        #[cfg(debug_assertions)]
        {
            self.check_carried(next);
            // As in `carry_switch`.
            self.abandon_forms();
        }
    }

    /// The state with `mem` as the live memtable.
    pub(super) fn set_mem(&mut self, mem: std::sync::Arc<MemTable>) {
        self.set_mem_with(mem, false);
    }

    /// The live table replaced, and with `carry` the published forms
    /// carried into the new state as a freeze carries them, current to
    /// what they were: for the table an empty one is replaced by at a
    /// direct run's start, whose log starts where the empty one's ended.
    pub(super) fn set_mem_with(&mut self, mem: std::sync::Arc<MemTable>, carry: bool) {
        let from = self.kept_from(&mem);
        let by_capacity = self.opts.counts_capacity();
        let old = self.publish_writer(|cur| {
            let mut next = State {
                forms: Reader::forms_for(&cur.segs),
                snap: AtomicPtr::new(std::ptr::null_mut()),
                reader_scans: AtomicU64::new(cur.reader_scans.load(AtomicOrdering::Relaxed)),
                forms_at: AtomicUsize::new(FORMS_AT_NONE),
                forms_complete: std::sync::atomic::AtomicBool::new(false),
                scans: AtomicU64::new(0),
                forms_bytes: AtomicUsize::new(0),
                forms_carried: AtomicUsize::new(0),
                segs: cur.segs.clone(),
                mem: mem.clone(),
                frozen: cur.frozen.clone(),
                gen: cur.gen + 1,
                forms_gen: cur.gen + 1,
                born: 0,
                lives: cur.lives + 1,
                replaced: std::sync::Mutex::new(cur.replaced_after(Some(&cur.mem), from)),
                mean_key_bytes: cur.mean_key_bytes,
                data_bytes: cur.data_bytes,
                part_totals: cur.part_totals,
                l0_aligned: cur.l0_aligned,
                parts: cur.parts,
                piece_runs: cur.piece_runs.clone(),
                placed: cur.placed.clone(),
                fence_words: cur.fence_words.clone(),
                segs_tombs: cur.segs_tombs,
                segs_bare: cur.segs_bare,
                parts_scan: cur.parts_scan,
                layout: cur.layout.clone(),
            };
            if carry {
                cur.carry_published(&mut next, by_capacity, None);
                next.forms_at = AtomicUsize::new(cur.forms_at.load(AtomicOrdering::Acquire));
                next.forms_complete = std::sync::atomic::AtomicBool::new(
                    cur.forms_complete.load(AtomicOrdering::Acquire),
                );
            }
            next
        });
        self.published(old);
        Db::ask_abandon(&self.opts, &self.shared, self.state(), from);
    }

    /// Frozen tables a reader sorted over this store's life, because the
    /// seal, the freeze or another reader had not sorted them first.
    #[doc(hidden)]
    pub fn frozen_sorts(&self) -> u64 {
        self.shared.frozen_sorts.load(AtomicOrdering::Relaxed)
    }

    /// A test's: every run this writer begins takes `seed` in place of
    /// one drawn (`draw_run_seed`), so two stores given the same writes
    /// write the same bytes.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn fix_run_seed(&mut self, seed: u64) {
        self.run_seed = Some(seed);
    }

    /// The puts this store's writer has made over the value a put left where
    /// it lay, in a shared table, since the open
    /// (`MemTable::rewrite_in_place`).
    #[doc(hidden)]
    pub fn puts_in_place(&self) -> u64 {
        self.shared_local.rewrites
    }

    /// A handle that writes: `reader`'s, counted among the handles that
    /// write from here and not from its first write (`Reader::put`,
    /// `append`, `delete`, `rmw`). For a store opened with
    /// [`Atomicity::Write`], and refused (`ErrorKind::Refused`) in any other,
    /// where no handle may write.
    ///
    /// The claim commits, as `commit` does, what the writer has staged.
    /// In a store that shares on demand that commit finds the handle and
    /// installs the shared table for it (`share_look`), made whole: so the
    /// handle's first write
    /// lands, where a handle from `reader` has its first write answered
    /// `false` until the writer's next commit, and what installing a
    /// table costs, its memory with it (`Options::shared_table_bytes`), is
    /// paid here, where a thread is given its handle, and
    /// not inside its first operation.
    pub fn writer(&mut self) -> crate::Result<Reader> {
        let r = self.reader()?;
        r.may_write_shared()?;
        r.asks_table();
        self.commit()?;
        Ok(r)
    }

    /// Scan snapshots built over this store's life. Sharing
    /// one is meant to hold this at one per state however many handles
    /// read it, which is what a test asks.
    #[doc(hidden)]
    pub fn snapshot_builds(&self) -> u64 {
        self.shared.snap_builds.load(AtomicOrdering::Relaxed)
    }

    /// Scan snapshots kept across a publish that left their memtables, by
    /// a look with no tables to carry (`Reader::snapshot_stands`).
    #[doc(hidden)]
    pub fn snapshots_stood(&self) -> u64 {
        self.shared.snap_stood.load(AtomicOrdering::Relaxed)
    }

    /// The landings' questions whether a rewritten partition cuts the same
    /// blocks, by how each was answered: from the ordered indexes and from
    /// the records, for keys a head cannot hold whole (`Db::same_blocks`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn same_blocks_asked(&self) -> [u64; 2] {
        let a = &self.shared.same_blocks_asked;
        [
            a[0].load(AtomicOrdering::Relaxed),
            a[1].load(AtomicOrdering::Relaxed),
        ]
    }

    /// Snapshots carried forward by a merge rather than a
    /// sort of everything; see `Snapshot::extend`.
    #[doc(hidden)]
    pub fn snapshot_extends(&self) -> u64 {
        self.shared.snap_extends.load(AtomicOrdering::Relaxed)
    }

    /// Snapshot builds that took the lean path, every build that copies
    /// no runs, of `snapshot_builds`.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn snapshot_lean_builds(&self) -> u64 {
        self.shared.snap_lean_builds.load(AtomicOrdering::Relaxed)
    }

    /// Snapshots republished with their stale runs copied
    /// again; see `Snapshot::refreshed`.
    #[doc(hidden)]
    pub fn snapshot_refreshes(&self) -> u64 {
        self.shared.snap_refreshes.load(AtomicOrdering::Relaxed)
    }

    /// Reads that took a canonical form over this store's
    /// life, as against `canonical_forms`'s third field, which is the
    /// current state's alone and zero again after every publish.
    #[doc(hidden)]
    pub fn form_takes(&self) -> u64 {
        self.shared.form_takes.load(AtomicOrdering::Relaxed)
            + self.shared.readers.stat(|s| &s.takes)
    }

    /// Scans through a caller's handle that reached the test
    /// for walking the forms, and the ones where the forms were current
    /// to the log position the handle holds.
    #[doc(hidden)]
    pub fn canonical_tries(&self) -> (u64, u64) {
        (
            self.shared.canon_tried.load(AtomicOrdering::Relaxed)
                + self.shared.readers.stat(|s| &s.tried),
            self.shared.canon_hit.load(AtomicOrdering::Relaxed)
                + self.shared.readers.stat(|s| &s.hit),
        )
    }

    /// Blocks materialised by a caller's handle and by the
    /// engine's own; see `Shared::blk_reader`.
    #[doc(hidden)]
    pub fn blocks_built(&self) -> (u64, u64) {
        (
            self.shared.blk_reader.load(AtomicOrdering::Relaxed)
                + self.shared.readers.stat(|s| &s.built),
            self.shared.blk_engine.load(AtomicOrdering::Relaxed),
        )
    }

    /// What the forms' upkeep did over the store's life, for a
    /// measurement: blocks built on the upkeep thread (within
    /// `blocks_built().1`), then the events of `Shared::forms_events`:
    /// tables dropped, builders started, builders stopped unfinished,
    /// forms installed from a builder, writes settled against no table,
    /// the fill's dense conversions and fresh builds, the builder's skips
    /// and builds, the installs dropped and skipped, and the dense
    /// conversions made from the form itself.
    #[doc(hidden)]
    pub fn forms_events(&self) -> [u64; 14] {
        let mut out = [0u64; 14];
        out[0] = self.shared.blk_upkeep.load(AtomicOrdering::Relaxed);
        for (o, e) in out[1..].iter_mut().zip(self.shared.forms_events.iter()) {
            *o = e.load(AtomicOrdering::Relaxed);
        }
        out
    }

    /// The forms the writer's own block walks met, over the store's life:
    /// copies, sparse forms, and anything else.
    #[doc(hidden)]
    pub fn forms_walks(&self) -> [u64; 3] {
        let _home = self.r.entered_home();
        self.r.fs().walk_kinds.get()
    }

    /// The writer's block builds by the form's kind -- copy, sparse, wide,
    /// clean -- then the covered blocks copied on their second touch, and
    /// the blocks the budget shed.
    #[doc(hidden)]
    pub fn build_kinds(&self) -> ([u64; 4], u64, u64) {
        let _home = self.r.entered_home();
        let fs = self.r.fs();
        (fs.built_kinds.get(), fs.recopies.get(), fs.sheds.get())
    }

    /// The writer's wide walks (`Options::forms_copy_hot_wide`).
    #[doc(hidden)]
    pub fn wide_walks(&self) -> u64 {
        let _home = self.r.entered_home();
        self.r.fs().wide_walks.get()
    }

    /// The writer's own copy walks by how they started: at the seek's
    /// rank, and by searching the copy.
    #[doc(hidden)]
    pub fn copy_starts(&self) -> [u64; 2] {
        let _home = self.r.entered_home();
        self.r.fs().copy_starts.get()
    }

    /// The writer's own settles' patches of a copy by how each found its
    /// entry: at the key's rank, where the copy's entries are its
    /// partition's records, and by a search of the copy
    /// (`Options::identity_by_keys`).
    #[doc(hidden)]
    pub fn copy_patches(&self) -> [u64; 2] {
        let _home = self.r.entered_home();
        self.r.fs().copy_patches.get()
    }

    /// The writer's own copies packed into one stream of fixed-size
    /// records at their build, and the packed copies a patch made the
    /// three buffers again (`Options::copy_packed`).
    #[doc(hidden)]
    pub fn copy_packs(&self) -> [u64; 2] {
        let _home = self.r.entered_home();
        self.r.fs().copy_packs.get()
    }

    /// The sweeps at an operation's end answered from the remembered pin
    /// without a walk of the reader table (`Readers::pins_for`).
    #[doc(hidden)]
    pub fn sweep_shortcuts(&self) -> u64 {
        self.r
            .shared
            .readers
            .block_hits
            .load(AtomicOrdering::Relaxed)
    }

    /// The sweeps' walks of the reader table.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn sweep_walks(&self) -> u64 {
        self.r
            .shared
            .readers
            .block_walks
            .load(AtomicOrdering::Relaxed)
    }

    /// The writer's settles over the store's life: settles run, keys
    /// settled, and blocks those keys grouped into. It takes the writer's
    /// upkeep home first, since the counts are the upkeep's.
    #[doc(hidden)]
    pub fn settle_density(&self) -> [u64; 3] {
        let _home = self.r.entered_home();
        self.r.fs().settle_density.get()
    }

    /// The commits whose maintenance filed nothing over the store's life,
    /// by the clause that refused: the writer's forms given up
    /// (`Options::scan_forms_off_unreused`), the store far from its scans,
    /// every commit's filing wanted with no room to build what it files
    /// into (`Options::forms_settle_builds`), and nothing due.
    #[doc(hidden)]
    pub fn settle_refusals(&self) -> [u64; 4] {
        let _home = self.r.entered_home();
        self.r.fs().settle_refused.get()
    }

    /// Forms the commits' fills built for blocks their settles filed into
    /// that held none (`Options::forms_settle_builds`), over the store's
    /// life.
    #[doc(hidden)]
    pub fn settle_built(&self) -> u64 {
        let _home = self.r.entered_home();
        self.r.fs().settle_built.get()
    }

    /// How many of those forms are listed for a shed
    /// (`Reader::prune_settle_built`), a test's.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn settle_built_listed(&self) -> usize {
        let _home = self.r.entered_home();
        self.r.fs().settle_built_at.borrow().len()
    }

    /// Those forms shed unwalked when the fills' room went
    /// (`Options::forms_settle_builds`).
    #[doc(hidden)]
    pub fn settle_shed(&self) -> u64 {
        let _home = self.r.entered_home();
        self.r.fs().settle_shed.get()
    }

    /// The writer's own writes a settle filed with their cut unresolved,
    /// and the filed cuts its builds resolved by a seek; a build over a covered partition resolves them where its walk stops
    /// and counts none here.
    #[doc(hidden)]
    pub fn lazy_cuts(&self) -> [u64; 2] {
        let _home = self.r.entered_home();
        self.r.fs().lazy_cuts.get()
    }

    /// The writer's own settles' patches that took a key's run from its
    /// chain alone and that appended a key past a copy's last entry
    /// without a search.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn settle_short(&self) -> [u64; 2] {
        let _home = self.r.entered_home();
        self.r.fs().settle_short.get()
    }

    /// The writer's own settles' resolves whose stride of heads was
    /// planned ahead of the seek (`Options::settle_seek_ahead`).
    #[doc(hidden)]
    pub fn seeks_planned(&self) -> u64 {
        let _home = self.r.entered_home();
        self.r.fs().seeks_planned.get()
    }

    /// The writer's own settles' patches into a copy by its rank whose
    /// run was asked for by the key's cut ahead of the patch
    /// (`Options::settle_patch_at_cut`).
    #[doc(hidden)]
    pub fn patch_asks(&self) -> u64 {
        let _home = self.r.entered_home();
        self.r.fs().patch_asks.get()
    }

    /// The writer's own settles' keys whose block form's header was asked
    /// for ahead of its patch (`Options::settle_form_ahead`), and those
    /// whose lines of the block table were (`Options::settle_table_ahead`).
    #[doc(hidden)]
    pub fn settle_ahead_asks(&self) -> [u64; 2] {
        let _home = self.r.entered_home();
        self.r.fs().settle_ahead.get()
    }

    /// The writer's own seeks that hinted their stride window's
    /// directory, over the store's life (`Reader::scan_seek`);
    /// a handle's are `Reader::dir_prefetches`.
    #[doc(hidden)]
    pub fn dir_prefetches(&self) -> u64 {
        let _home = self.r.entered_home();
        self.r.fs().dir_prefetches.get()
    }

    /// Nanoseconds the writer's scans spent in each phase before their
    /// walk; see `Reader::scan_ns`.
    #[doc(hidden)]
    pub fn scan_phases(&self) -> [u64; 6] {
        self.r.scan_ns.get()
    }

    /// The scans handles have made, and those of them the block path
    /// answered.
    #[doc(hidden)]
    pub fn reader_scans(&self) -> (u64, u64) {
        (
            self.shared.rd_scans.load(AtomicOrdering::Relaxed)
                + self.shared.readers.stat(|s| &s.scans),
            self.shared.rd_blocks.load(AtomicOrdering::Relaxed)
                + self.shared.readers.stat(|s| &s.blockpath),
        )
    }

    /// The log position the canonical forms are settled to,
    /// or `usize::MAX` before the first maintenance: a commit that
    /// maintained them moves it to the commit's own position, one that
    /// did not leaves it where it was.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn forms_position(&self) -> usize {
        let _op = self.look();
        match self.state().forms_at.load(AtomicOrdering::Acquire) {
            FORMS_AT_NONE => usize::MAX,
            at => at,
        }
    }

    /// A test's: the slots the reader table has made, its first array's
    /// and its chunks', which grows only where a handle finds every slot
    /// taken (`Grown`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn reader_slots_made(&self) -> usize {
        self.shared.readers.slots.iter().count()
    }

    /// How many states a publish replaced are still held for a
    /// reader, for a test to hold the reader table to its word.
    #[doc(hidden)]
    pub fn retired_states(&self) -> usize {
        self.shared.retired.len()
    }

    /// A test's: the sweeps of the retired states' list that found it in
    /// another sweep's hands and left their part to that sweep
    /// (`RetireList::sweep`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn retired_found_taken(&self) -> u64 {
        self.shared
            .retired
            .found_taken
            .load(AtomicOrdering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::piece_room;

    /// A piece's room is a quarter over it and its keys' index, and past
    /// that as much as the piece again, two pages at the least and sixteen
    /// at the most.
    #[test]
    fn a_piece_asks_for_room_of_its_own_size() {
        const KIB: u64 = 1 << 10;
        assert_eq!(piece_room(0, 0), 8 * KIB);
        assert_eq!(piece_room(4 * KIB, 10), (4 + 1 + 8) * KIB + 160);
        assert_eq!(piece_room(16 * KIB, 100), (16 + 4 + 16) * KIB + 1600);
        assert_eq!(piece_room(1024 * KIB, 0), (1024 + 256 + 64) * KIB);
    }
}
