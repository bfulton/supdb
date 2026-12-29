//! A table's keys in order, kept on the table for the scans that merge
//! their sources.

use super::*;

/// The keys of one table in order, for every scan that merges its sources:
/// of a store without the block cache, of one with no partition yet, of a
/// table handles write (`Reader::scan_body`).
///
/// Every handle kept an order of its own: it copied the table's keys, sorted
/// them, filed each commit's new ones into it and folded those in as they
/// grew. The work and the memory were a handle's each, for keys all of them
/// had in common, and with many handles over one store those copies were
/// most of what the store held. Here the first scan past a commit files the
/// commit's keys, and every other takes what it made.
///
/// It holds no entry a commit has not covered: what the writer has staged,
/// or a handle under `Isolation::Dirty` reads of it, that handle files into
/// a version of its own (`Reader::refresh_order`), since an ordered run's
/// table is cut back to its last commit. And it names no frozen table. A
/// state's are the business of whoever scans it, and an order that held
/// them would keep a table's copy long after its landing, until some scan.
///
/// Under a lock, which scans alone hold for longer than the copy of a
/// pointer, and for no longer than the filing that each of them would
/// otherwise do. A scan that lacks few keys and finds it taken files them
/// for itself (`reach`). Folding the runs together, which is more than a
/// filing, is one handle's to do and is done outside the lock.
pub(super) struct TableOrder {
    held: std::sync::Mutex<Held>,
}

#[derive(Default)]
struct Held {
    snap: Option<std::sync::Arc<Snapshot>>,
    /// A handle is folding the runs together, outside the lock.
    folding: bool,
}

/// What a handle holds of the orders it scans by: the snapshot of a state,
/// over its live table and its frozen ones, and the state's generation.
pub(super) type HeldOrder = std::cell::RefCell<Option<(u64, std::sync::Arc<Snapshot>)>>;

/// The most keys a scan files for itself where another handle holds the
/// table's order, rather than wait for it.
const ORDER_APART: usize = 4096;

/// The most entries past the ones a scan reads that the order it walks may
/// hold (`MemTable::order_past`): each in the scan's range is a key it
/// passes over, with a read of the key's chain that finds nothing of the
/// scan's commit in it.
pub(super) const ORDER_PAST: usize = 4096;

#[cfg(test)]
thread_local! {
    /// A test's: run once by this thread's next fold of a table's order,
    /// outside the lock and before the fold takes its place there, as
    /// another handle's scan may run.
    pub(super) static BESIDE_FOLD: std::cell::Cell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::Cell::new(None) };
}

impl TableOrder {
    pub(super) fn new() -> TableOrder {
        TableOrder {
            held: std::sync::Mutex::new(Held::default()),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The order of the first `n` entries of `mem`, the table this is of,
    /// which `file` files into it where it is short of them, and of any more
    /// another scan has filed. A commit covers all `n`. None where another
    /// handle holds the order and the caller's own, `mine`, is `near` enough
    /// to file into instead.
    ///
    /// `mine` becomes the table's where it is the longer: a handle that
    /// reads what is staged has filed the commit's keys already.
    ///
    /// A block the arena cannot be given is the error, and leaves the order
    /// as it was.
    pub(super) fn reach(
        &self,
        mem: &MemTable,
        n: usize,
        mine: Option<&std::sync::Arc<Snapshot>>,
        near: bool,
        file: impl FnOnce(&mut std::sync::Arc<Snapshot>) -> Result<()>,
    ) -> Result<Option<std::sync::Arc<Snapshot>>> {
        let mut held = match self.held.try_lock() {
            Ok(held) => held,
            Err(std::sync::TryLockError::WouldBlock) if near => return Ok(None),
            Err(std::sync::TryLockError::WouldBlock) => self.lock(),
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        };
        let folding = held.folding;
        let snap = held
            .snap
            .get_or_insert_with(|| std::sync::Arc::new(Snapshot::empty_of(mem)));
        if let Some(mine) = mine {
            // Not under a fold, which finds what was filed since it began
            // where a filing puts it (`Snapshot::carried_to`); nor one in an
            // arena that is used up, where nothing more can be filed.
            if !folding
                && mine.covers() > snap.covers()
                && mine.covers() <= n
                && !mine.arena.spent()
            {
                *snap = mine.clone();
                if !mine.bases.is_empty() {
                    std::sync::Arc::make_mut(snap).bases = Vec::new();
                }
            }
        }
        file(snap)?;
        debug_assert!(snap.covers() >= n, "filed to the entries asked for");
        let snap = snap.clone();
        if folding || !snap.wants_fold() {
            return Ok(Some(snap));
        }
        held.folding = true;
        drop(held);
        let folded = std::sync::Arc::new(snap.fold(false));
        #[cfg(test)]
        if let Some(f) = BESIDE_FOLD.take() {
            f();
        }
        let mut held = self.lock();
        held.folding = false;
        let now = held.snap.as_ref().and_then(|now| folded.carried_to(now));
        // The version it replaces is freed outside the lock.
        let old = now.and_then(|now| held.snap.replace(now));
        drop(held);
        drop(old);
        Ok(Some(folded))
    }

    /// Every entry of `mem`, the frozen table this is of, in one run as the
    /// table's own snapshot (`FrozenSnaps`): the one set on it where one is,
    /// and otherwise what the scans have filed brought to the table's end
    /// and set, by the first to need it, with whoever comes meanwhile
    /// waiting. Each sorted the table for itself, every handle of a store
    /// at once behind a freeze. `sorts` counts a table sorted from nothing.
    pub(super) fn whole(
        &self,
        mem: &MemTable,
        sorts: &AtomicU64,
    ) -> Result<std::sync::Arc<Snapshot>> {
        let mut held = self.lock();
        if let Some(own) = mem.snaps.best() {
            return Ok(own);
        }
        let snap = match held.snap.as_ref() {
            Some(snap) => snap.clone(),
            None => std::sync::Arc::new(Snapshot::empty_of(mem)),
        };
        if snap.covers() == 0 {
            sorts.fetch_add(1, AtomicOrdering::Relaxed);
        }
        let snap = snap.brought_to_the_end(mem)?;
        // For the scans still in a state whose live table this was.
        held.snap = Some(snap.clone());
        Ok(mem.snaps.set_sorted(snap.of_frozen()))
    }

    /// `whole` for the segment work's thread, which holds the lock for a
    /// look: what the scans have filed of `mem`, brought to its end by this
    /// thread alone. None where that is less than half the table, whose
    /// order a sort of all of it gives as soon, or where a block is refused.
    pub(super) fn whole_apart(&self, mem: &MemTable) -> Option<std::sync::Arc<Snapshot>> {
        let snap = self.lock().snap.clone()?;
        if snap.covers() < mem.len().div_ceil(2) {
            return None;
        }
        let snap = snap.brought_to_the_end(mem).ok()?;
        Some(mem.snaps.set_sorted(snap.of_frozen()))
    }

    /// The order as it stands, for the census and for a snapshot to begin
    /// from (`Reader::snapshot_to`).
    pub(super) fn stands(&self) -> Option<std::sync::Arc<Snapshot>> {
        self.lock().snap.clone()
    }
}

impl MemTable {
    /// The most entries past the ones a scan reads that an order it walks
    /// may hold: a key of the one writer's hashed table or of a shared one
    /// shows a scan nothing its commit does not hold, whoever filed it,
    /// where a run's table hides a write by its count of entries alone.
    #[inline(always)]
    pub(super) fn order_past(&self) -> usize {
        if self.slim_entries {
            0
        } else {
            ORDER_PAST
        }
    }

    /// How many of the first `n` entries, those a handle reads, a commit
    /// covers: all of a shared table's, whose writes are commits of their own.
    fn covered(&self, n: usize) -> usize {
        n.min(self.committed_len())
    }
}

impl Reader {
    /// Whether what a handle holds is an order of the unsealed keys this
    /// operation reads: of this state, and of every entry of its live table
    /// the operation's commit holds.
    #[inline(always)]
    pub(super) fn order_stands(&self, held: &HeldOrder) -> bool {
        let gen = self.state().gen;
        let held = held.borrow();
        let Some((g, snap)) = held.as_ref() else {
            return false;
        };
        // Short of the entries read, the difference is past every bound.
        *g == gen
            && snap.covers().wrapping_sub(self.mem_len()) <= self.mem().order_past()
            && !self.seal_snapshot_ahead(gen, held.as_ref())
    }

    /// The order a scan walks to merge its sources, made current. No scan
    /// of this state walks the blocks a handle has cached of an older one,
    /// or none until a stretch of shared writes ends (`State::sharing`):
    /// the log's read, which finds the state new, drops them.
    #[inline(never)]
    pub(super) fn refresh_merge(&self) -> Result<()> {
        let fs = self.fs();
        if self.slot.is_some() && fs.cache_used.get() && fs.log_gen.get() != self.state().gen {
            self.sync_log();
        }
        self.refresh_order(&fs.order)
    }

    /// The orders this handle's merges walked let go where they are of a
    /// state before `st`: they hold the copies of tables that may have landed
    /// since, and the live table keeps its own for whoever scans next.
    pub(super) fn drop_orders(&self, st: &State) {
        for held in [&self.fs().order, &self.fs().nested_keys] {
            let mut held = held.borrow_mut();
            if held.as_ref().is_some_and(|(g, _)| *g != st.gen) {
                *held = None;
            }
        }
    }

    /// `s` filed to the live table's first `n` entries, where it is short of
    /// them, and counted as the block path's snapshots are (`snapshot_to`):
    /// sorted from nothing, or a batch merged into what stands, the frozen
    /// tables' orders where there are any.
    fn file_to(&self, s: &mut std::sync::Arc<Snapshot>, n: usize) -> Result<()> {
        let from = s.covers();
        if from >= n {
            return Ok(());
        }
        std::sync::Arc::make_mut(s).file(self.mem(), from..n)?;
        let shared = &self.shared;
        let count = |c: &AtomicU64| c.fetch_add(1, AtomicOrdering::Relaxed);
        if from == 0 && self.frozen().is_empty() {
            count(&shared.snap_builds);
            count(&shared.snap_lean_builds);
        } else {
            count(&shared.snap_extends);
        }
        Ok(())
    }

    /// `held` made an order of the unsealed keys this operation reads
    /// (`order_stands`): the live table's own, which this handle files the
    /// newest keys into where it is the first to need them, over the frozen
    /// tables'.
    ///
    /// A block refused is the error, and leaves nothing held.
    #[inline(never)]
    pub(super) fn refresh_order(&self, held: &HeldOrder) -> Result<()> {
        let (gen, mem, want) = (self.state().gen, self.mem(), self.mem_len());
        let had = held.borrow_mut().take();
        // The copy a seal made of a frozen table's chains, in place of the
        // order alone that this handle holds for the table.
        let copied = self.seal_snapshot_ahead(gen, had.as_ref());
        let (mine, left) = match had {
            Some((g, s)) if g == gen => (Some(s), None),
            had => (None, had),
        };
        let bases = match &mine {
            Some(s) if !copied => s.bases.clone(),
            _ => self.frozen_snapshots()?,
        };
        // As far as the table's order goes: to the last commit, and nowhere
        // in a store whose handles each keep their own, what that arm
        // prices.
        let shared = self.opts.share_snapshot;
        let upto = if shared { mem.covered(want) } else { 0 };
        let short = |s: &Snapshot| want.wrapping_sub(s.covers());
        let apart = || std::sync::Arc::new(Snapshot::empty_of(mem));
        let mut order = match &mine {
            // Filed past the last commit already by this handle, which reads
            // what is staged.
            Some(s) if upto < want && s.covers() >= upto && short(s) <= want => s.clone(),
            _ if shared => {
                let near = mine.as_ref().is_some_and(|s| short(s) <= ORDER_APART);
                let file = |s: &mut std::sync::Arc<Snapshot>| self.file_to(s, upto);
                match mem.order.reach(mem, upto, mine.as_ref(), near, file)? {
                    Some(s) => s,
                    None => mine.clone().unwrap_or_else(apart),
                }
            }
            _ => apart(),
        };
        // The last hold of it but for `order`, which may then be filed into
        // where it is.
        drop(mine);
        if left.is_some_and(|(_, s)| std::sync::Arc::ptr_eq(&s.arena, &order.arena)) {
            // Of an older state over the same live table.
            self.shared.snap_stood.fetch_add(1, AtomicOrdering::Relaxed);
        }
        self.file_to(&mut order, want)?;
        let covers = order.covers();
        if upto < want && order.wants_fold() {
            order = std::sync::Arc::new(order.fold(false));
        } else if covers - want > mem.order_past() {
            order = std::sync::Arc::new(order.cut_to(want));
        }
        // An order of this handle's own has as many as this state: one of
        // another is not filed on from here.
        if !bases.is_empty() {
            std::sync::Arc::make_mut(&mut order).bases = bases;
        }
        *held.borrow_mut() = Some((gen, order));
        self.keeps_list();
        Ok(())
    }
}
