//! The ordered indexes a store has landed and not written yet
//! (`Options::ords_behind`): kept in memory, by the store, from the landing
//! to the file.

use super::*;

/// The most bytes of them a store keeps, the ones it found no room to write
/// among them: past it an index is written at its landing.
const ORDS_OWED_MOST: usize = 16 << 20;

/// How long a store rests, nothing committed, nothing landing and nothing
/// merging, before the indexes it owes are written with no flush to say so.
/// Not in a load's gaps: their syncs' flushes are the commits' to wait for.
const ORDS_REST: std::time::Duration = std::time::Duration::from_millis(100);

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
    /// How many there are, for the segment work's turns.
    owed: AtomicUsize,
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
            owed: AtomicUsize::new(0),
        }
    }

    fn list(&self) -> std::sync::MutexGuard<'_, Vec<OrdOwed>> {
        self.list.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn any(&self) -> bool {
        self.len() != 0
    }

    pub(super) fn len(&self) -> usize {
        self.owed.load(AtomicOrdering::Acquire)
    }

    /// The index named `ord`, where it is owed.
    pub(super) fn of(&self, ord: &str) -> Option<MmapBytes> {
        if !self.any() {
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
        self.owed.store(list.len(), AtomicOrdering::Release);
        let own = &self.pool.3;
        let held = own.ords.load(AtomicOrdering::Relaxed);
        if !self.room(bytes.len(), held.saturating_sub(before)) {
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
        });
        self.owed.store(list.len(), AtomicOrdering::Release);
        Some(lent)
    }

    /// The index named `ord` owed no longer. Whether it was.
    pub(super) fn forget(&self, ord: &str) -> bool {
        if !self.any() {
            return false;
        }
        let mut list = self.list();
        let had = list.len();
        list.retain(|o| o.ord != ord);
        self.owed.store(list.len(), AtomicOrdering::Release);
        list.len() < had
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
    /// The indexes owed written, where it is time: behind a drain's answer
    /// once nothing lands and nothing merges, since a merge that takes a
    /// segment takes its index's write with it; and with no drain once the
    /// store has rested so for `ORDS_REST`.
    #[inline]
    pub(super) fn ords_look(&mut self) {
        if self.shared.ords.any() {
            self.ords_look_owed();
        }
    }

    #[cold]
    #[inline(never)]
    fn ords_look_owed(&mut self) {
        if !self.sealing.is_empty() || !self.compacting.is_empty() || self.seals_stopped {
            self.ords_rest = None;
            return;
        }
        let at = {
            let _op = self.op();
            let mem = self.mem();
            (std::ptr::from_ref(mem) as usize, mem.log_mark())
        };
        let rested = match self.ords_rest {
            Some((since, was)) if was == at => since.elapsed() >= ORDS_REST,
            _ => {
                self.ords_rest = Some((std::time::Instant::now(), at));
                false
            }
        };
        if self.ords_due || rested {
            // Kept where it fails (`pay_ords`), and told by what comes next.
            let _ = self.pay_ords();
        }
    }

    /// Every index owed written, synced and given its name, and the file put
    /// in the memory's place under its readers. One whose segment is not
    /// live is of a seal or a merge whose landing never came, and is let go.
    /// A failure is kept as a failed step of a seal's landing is, and what is
    /// owed stays in memory, which its readers go on reading. No room for one
    /// an open composed is no failure, as at the open (`Seg::ord_written`),
    /// nor for a merge's, which a full device only ever put off: the memory
    /// stands, and the next open composes it again.
    #[cold]
    #[inline(never)]
    pub(super) fn pay_ords(&mut self) -> Result<()> {
        (self.ords_due, self.ords_rest) = (false, None);
        if !self.shared.ords.any() {
            return Ok(());
        }
        seal_hold_wait(&self.shared, SEAL_HOLD_ORDS);
        let live: std::collections::HashSet<String> = {
            let _op = self.op();
            let of = |s: &std::sync::Arc<Seg>| Db::ord_name_for(&s.name);
            self.segs().iter().filter_map(of).collect()
        };
        let list = self.shared.ords.list().clone();
        let random = self.opts.read_advice != ReadAdvice::Normal;
        for o in list {
            if self.shared.life.dead() {
                return Ok(());
            }
            if self.shared.seal_wedged.load(AtomicOrdering::Acquire) {
                self.seals_stopped = true;
                return Err(self.shared.kept_err());
            }
            if live.contains(&o.ord) {
                let written = {
                    let _io = self.r.unlend();
                    match o.spare {
                        true => Seg::ord_written(&self.dir, &o.seg, o.map.whole()),
                        false => write_ord(&self.dir, &o.seg, o.map.whole()).map(|()| true),
                    }
                };
                match written {
                    Ok(true) => {
                        // Where the file does not take the memory's place,
                        // the memory stands for as long as its readers do.
                        let _ = o.map.file_over(&self.dir.join(&o.ord), random);
                        SealCounts::add(&self.shared.seal_counts.ords_behind, 1);
                    }
                    Ok(false) => {}
                    Err(e) => {
                        let e = vault::context(e, "an ordered index written behind its landing");
                        self.stop_seals(&e);
                        return Err(e);
                    }
                }
            } else if self.sealing.is_empty() && self.compacting.is_empty() {
                SealCounts::add(&self.shared.seal_counts.ords_unwritten, 1);
            } else {
                continue;
            }
            self.shared.ords.forget(&o.ord);
        }
        Ok(())
    }
}
