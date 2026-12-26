//! The ordered indexes a store has landed and not written yet
//! (`Options::ords_behind`): kept in memory, by the store, from the landing
//! to the file.

use super::*;

/// The most bytes of them a store keeps, the ones it found no room to write
/// among them: past it an index is written at its landing.
const ORDS_OWED_MOST: usize = 16 << 20;

/// How long behind a flush's answer the indexes owed at it are first written:
/// not in the turn that answers, which on one processor is ahead of the
/// caller's return.
const ORDS_BEHIND: std::time::Duration = std::time::Duration::from_millis(10);

/// The longest an index of a landed segment is owed, whatever the writer does
/// and with no flush at all.
const ORDS_LATE: std::time::Duration = std::time::Duration::from_secs(1);

/// How long the look leaves indexes alone whose time has come and whose
/// segments no landing has published.
const ORDS_AGAIN: std::time::Duration = std::time::Duration::from_millis(100);

/// One index owed: the segment it is of, and its bytes, which the segment's
/// readers read.
#[derive(Clone)]
struct OrdOwed {
    ord: String,
    seg: String,
    map: std::sync::Arc<MmapBytes>,
    /// Whether the store goes on where there is no room for it: one an open
    /// composed, and a merge's, whose landing no commit waits on.
    spare: bool,
    /// When it was owed, and whether it still is: one there was no room to
    /// write stands here for whoever opens its segment again.
    at: std::time::Instant,
    due: bool,
}

/// The indexes a store owes its directory, one store's own. Its lock is held
/// for a look or a change of the list and over nothing else.
pub(crate) struct OrdsOwed {
    /// Whether the store writes them behind (`Options::ords_behind`).
    on: bool,
    /// The store's memory, whose room an index is held to and which counts
    /// it (`OrdHeld`), and the memory the caller stated.
    pool: TablePool,
    stated: Option<u64>,
    list: std::sync::Mutex<Vec<OrdOwed>>,
    /// How many stand in the list, for whoever looks for one, and how many
    /// of them are to be written yet, for the segment work's turns.
    kept: AtomicUsize,
    owed: AtomicUsize,
    /// The ones written at their landing for want of room here.
    pub(super) refused: AtomicU64,
}

impl OrdsOwed {
    /// The list of the store in `dir`, asked once, as it opens.
    pub(super) fn new(opts: &Options, dir: &Path, pool: &TablePool) -> OrdsOwed {
        let on = cfg!(target_os = "linux")
            && opts.ords_behind
            && opts.publish_in_background
            && opts.key_check != KeyCheck::Never
            && vault::lends_copied(&dir.join(MANIFEST_SLOTS[0]));
        OrdsOwed {
            on,
            pool: pool.clone(),
            stated: opts.memory_budget,
            list: Default::default(),
            kept: AtomicUsize::new(0),
            owed: AtomicUsize::new(0),
            refused: AtomicU64::new(0),
        }
    }

    fn list(&self) -> std::sync::MutexGuard<'_, Vec<OrdOwed>> {
        self.list.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The counts as `list` has them now.
    fn counted(&self, list: &[OrdOwed]) {
        self.kept.store(list.len(), AtomicOrdering::Release);
        let due = list.iter().filter(|o| o.due).count();
        self.owed.store(due, AtomicOrdering::Release);
    }

    /// Whether any is to be written yet.
    pub(super) fn any(&self) -> bool {
        self.len() != 0
    }

    pub(super) fn len(&self) -> usize {
        self.owed.load(AtomicOrdering::Acquire)
    }

    /// The index named `ord`, where it is in memory still.
    pub(super) fn of(&self, ord: &str) -> Option<MmapBytes> {
        if self.kept.load(AtomicOrdering::Acquire) == 0 {
            return None;
        }
        self.list().iter().find(|o| o.ord == ord)?.map.plain()
    }

    /// Whether there is room to keep an index of `bytes` in memory, `held`
    /// of them kept: under the most a store keeps; with the tables out of
    /// reach of the top their room last gave one (`Options::room_near`),
    /// which is all that is read where no memory is stated; and in half of
    /// what nobody has yet of one that is, the tables growing into the rest.
    fn room(&self, bytes: usize, held: usize) -> bool {
        let fits = |m: u64| {
            let free = zselect::Budget::stated(m, self.pool.3.total()).budget;
            bytes as u64 <= free / 2
        };
        held.saturating_add(bytes) <= ORDS_OWED_MOST
            && !Options::room_near(&self.pool)
            && self.stated.is_none_or(fits)
    }

    /// `bytes`, the index of segment `seg`, owed from here, in the place of
    /// one owed before, and lent. `None` where it is to be written now, and
    /// then none of the segment's is owed.
    fn owe(&self, seg: &str, bytes: &[u8], spare: bool) -> Option<MmapBytes> {
        if !self.on {
            return None;
        }
        let ord = Db::ord_name_for(seg)?;
        let mut list = self.list();
        let of = |o: &OrdOwed| o.ord == ord;
        let before = list.iter().find(|o| of(o)).map_or(0, |o| o.map.len_whole());
        list.retain(|o| !of(o));
        self.counted(&list);
        let own = &self.pool.3;
        let held = own.ords.load(AtomicOrdering::Relaxed);
        if !self.room(bytes.len(), held.saturating_sub(before)) {
            self.refused.fetch_add(1, AtomicOrdering::Relaxed);
            return None;
        }
        let charge = Box::new(OrdHeld::new(own, bytes.len()));
        let map = blocks::map_held(bytes, Some(charge)).ok()?;
        let lent = map.plain()?;
        list.push(OrdOwed {
            ord,
            seg: seg.to_string(),
            map: std::sync::Arc::new(map),
            spare,
            at: std::time::Instant::now(),
            due: true,
        });
        self.counted(&list);
        Some(lent)
    }

    /// Those that `which` picks out of the list, their file there or their
    /// segment gone. How many of them were to be written yet.
    fn drop_where(&self, which: impl Fn(&OrdOwed) -> bool) -> u64 {
        if self.kept.load(AtomicOrdering::Acquire) == 0 {
            return 0;
        }
        let mut list = self.list();
        let gone = list.iter().filter(|o| o.due && which(o)).count();
        list.retain(|o| !which(o));
        self.counted(&list);
        gone as u64
    }

    /// The index named `ord` kept no longer (`drop_where`).
    pub(super) fn forget(&self, ord: &str) -> u64 {
        self.drop_where(|o| o.ord == ord)
    }

    /// Those of the segments named by `ids`, a merge's that failed.
    pub(super) fn forget_ids(&self, ids: &[u64]) -> u64 {
        let of = |o: &OrdOwed| name_kind(&o.seg).and_then(|(_, id)| id);
        self.drop_where(|o| of(o).is_some_and(|id| ids.contains(&id)))
    }

    /// The index named `ord` owed no longer and kept, a step of its write
    /// having been refused.
    pub(super) fn let_go(&self, ord: &str) {
        let mut list = self.list();
        for o in list.iter_mut().filter(|o| o.ord == ord) {
            o.due = false;
            self.refused.fetch_add(1, AtomicOrdering::Relaxed);
        }
        self.counted(&list);
    }
}

/// Where a store's segments are opened: its directory, and the indexes it
/// owes it.
#[derive(Clone, Copy)]
pub(super) struct Home<'a> {
    pub(super) dir: &'a Path,
    pub(super) ords: Option<&'a OrdsOwed>,
}

impl Home<'_> {
    /// A directory whose store owes it nothing.
    #[cfg(test)]
    pub(super) fn at(dir: &Path) -> Home<'_> {
        Home { dir, ords: None }
    }

    /// The index named `ord`, where it is in memory still.
    pub(super) fn owed(&self, ord: &str) -> Option<MmapBytes> {
        self.ords?.of(ord)
    }

    /// Whether segment `seg`'s index is.
    pub(super) fn owes(&self, seg: &str) -> bool {
        Db::ord_name_for(seg).is_some_and(|o| self.owed(&o).is_some())
    }

    /// `bytes`, the index of segment `seg` an open composed again, to be
    /// written behind the open: lent where it is, and `None` where the open
    /// writes it.
    pub(super) fn owe(&self, seg: &str, bytes: &[u8]) -> Option<MmapBytes> {
        self.ords?.owe(seg, bytes, true)
    }

    /// A landing's index: owed, or on its way to the device
    /// (`write_ord_ahead`).
    pub(super) fn land_ord(&self, seg: &str, bytes: &[u8]) -> Result<Option<OrdAhead>> {
        self.land(seg, bytes, false)
    }

    fn land(&self, seg: &str, bytes: &[u8], spare: bool) -> Result<Option<OrdAhead>> {
        match self.ords.and_then(|o| o.owe(seg, bytes, spare)) {
            Some(_) => Ok(None),
            None => write_ord_ahead(self.dir, seg, bytes),
        }
    }

    /// `land_ord` for a merge's output, behind a merge that is `waited` for.
    pub(super) fn merge_ord(
        &self,
        waited: bool,
        seg: &str,
        bytes: &[u8],
    ) -> Result<Option<OrdAhead>> {
        match waited {
            true => self.land(seg, bytes, true),
            false => write_ord_ahead(self.dir, seg, bytes),
        }
    }

    /// The index named `ord`, of the segment of `keys` keys whose row is
    /// `row` (`OrdIndex::open_bound`), from memory where it is owed.
    pub(super) fn open_ord(
        &self,
        ord: &str,
        keys: usize,
        row: u32,
    ) -> crate::Result<crate::ordindex::OrdIndex> {
        match self.owed(ord) {
            Some(m) => crate::ordindex::OrdIndex::open_owed(m, keys, row),
            None => crate::ordindex::OrdIndex::open_bound(&self.dir.join(ord), keys, row),
        }
    }

    /// The facts the index named `ord` carries (`ordindex::read_facts`).
    pub(super) fn facts_of(&self, ord: &str) -> Option<(Vec<u8>, usize)> {
        match self.owed(ord) {
            Some(m) => crate::ordindex::facts_in(&m),
            None => crate::ordindex::read_facts(&self.dir.join(ord)),
        }
    }
}

impl Shared {
    /// The store's segments, in its directory `dir`.
    pub(super) fn home<'a>(&'a self, dir: &'a Path) -> Home<'a> {
        Home {
            dir,
            ords: Some(&self.ords),
        }
    }
}

impl Maint {
    /// One index owed written, where it is time, and the loop's next turn at
    /// once: between two of them it reads what the writer handed it, so that
    /// a caller waits for one at the most.
    #[inline]
    pub(super) fn ords_look(&mut self) -> Result<bool> {
        if !self.shared.ords.any() {
            return Ok(false);
        }
        self.ords_look_owed()
    }

    /// It is time `ORDS_BEHIND` a flush's answer for what was owed at it,
    /// once nothing lands and nothing merges, since a merge that takes a
    /// segment takes its index's write with it; and for any `ORDS_LATE` after
    /// it was owed.
    #[cold]
    #[inline(never)]
    fn ords_look_owed(&mut self) -> Result<bool> {
        if self.stopped() {
            return Ok(false);
        }
        let now = std::time::Instant::now();
        if self.ords_again.is_some_and(|t| now < t) {
            return Ok(false);
        }
        self.ords_again = None;
        let busy = self.shared.in_seal.load(AtomicOrdering::Acquire) > 0
            || !self.sealing.is_empty()
            || !self.compacting.is_empty();
        let answered = self
            .flush_answered
            .filter(|&t| !busy && now.saturating_duration_since(t) >= ORDS_BEHIND);
        let due = |o: &OrdOwed| {
            answered.is_some_and(|t| o.at <= t) || now.saturating_duration_since(o.at) >= ORDS_LATE
        };
        if !self.shared.ords.list().iter().any(|o| o.due && due(o)) {
            return Ok(false);
        }
        match self.ords_live().into_iter().find(due) {
            Some(o) => self.pay_ord(&o).map(|()| true),
            None => {
                self.ords_again = Some(now + ORDS_AGAIN);
                Ok(false)
            }
        }
    }

    /// The indexes owed of segments that are live and lent from their files:
    /// one of a landing or a merge still under way is not yet, and one whose
    /// segment is lent from a copy waits for the file as the copy does
    /// (`Seg::copied`).
    fn ords_live(&self) -> Vec<OrdOwed> {
        let owed = self.shared.ords.list().clone();
        let _op = self.op();
        let of = |s: &std::sync::Arc<Seg>| {
            (!s.blob.source().copied())
                .then(|| Db::ord_name_for(&s.name))
                .flatten()
        };
        let live: std::collections::HashSet<String> = self.segs().iter().filter_map(of).collect();
        let to_write = |o: &OrdOwed| o.due && live.contains(&o.ord);
        owed.into_iter().filter(to_write).collect()
    }

    /// Every index owed of a live segment written, for a settle, a checkpoint
    /// and the close.
    pub(super) fn pay_ords(&mut self) -> Result<()> {
        if !self.shared.ords.any() {
            return Ok(());
        }
        for o in self.ords_live() {
            self.pay_ord(&o)?;
        }
        Ok(())
    }

    /// `o` written, synced and given its name, and the file put in the
    /// memory's place under its readers. The name rests on the directory's
    /// next sync, whoever makes it: no call promises an index, and a store
    /// that opens without one composes it again.
    ///
    /// A failure is kept as a failed step of a seal's landing is, nothing is
    /// written after it, and what is owed stays in memory, which its readers
    /// go on reading. So for every step of a seal's index and a run's. Of one
    /// an open composed or a merge made (`OrdOwed::spare`), whose segment is
    /// landed and whole, a failed sync alone is kept: refused any other step,
    /// it is let go (`Seg::ord_written`), the memory stands for the segment's
    /// life, and the next open composes the index again.
    #[cold]
    #[inline(never)]
    fn pay_ord(&mut self, o: &OrdOwed) -> Result<()> {
        // A test's hold.
        if self.shared.seal_hold.load(AtomicOrdering::Relaxed) & SEAL_HOLD_ORDS != 0 {
            SealCounts::add(&self.shared.seal_counts.ords_held, 1);
            seal_hold_wait(&self.shared, SEAL_HOLD_ORDS);
        }
        if self.shared.life.dead() {
            return Ok(());
        }
        if self.shared.seal_wedged.load(AtomicOrdering::Acquire) {
            self.seals_stopped = true;
            return Err(self.shared.kept_err());
        }
        let written = {
            let _io = self.r.unlend();
            match o.spare {
                true => {
                    let let_go = |e: &std::io::Error| !vault::is_sync_failure(e);
                    Seg::ord_written(&self.dir, &o.seg, o.map.whole(), let_go)
                }
                false => write_ord(&self.dir, &o.seg, o.map.whole()).map(|()| true),
            }
        };
        match written {
            Ok(true) => {
                // Where the file does not take the memory's place, the
                // memory stands for as long as its readers do.
                let random = self.opts.read_advice != ReadAdvice::Normal;
                let _ = o.map.file_over(&self.dir.join(&o.ord), random);
                self.shared.ords.forget(&o.ord);
                SealCounts::add(&self.shared.seal_counts.ords_behind, 1);
                Ok(())
            }
            Ok(false) => {
                self.shared.ords.let_go(&o.ord);
                Ok(())
            }
            Err(e) => {
                let e = vault::context(e, "an ordered index written behind its landing");
                self.stop_seals(&e);
                Err(e)
            }
        }
    }
}
