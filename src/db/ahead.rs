//! Forms built ahead of the reads that will want them.

use super::*;

/// Values keyed by a partition's blob id that only ever gain entries:
/// functions of two immutable things, taken once and read by every table
/// made over the pair. A read walks the entries with no lock and a miss
/// is filled with one compare-and-swap at the head; two threads that
/// miss together both compute and both insert, and either answer is the
/// same answer. Nothing is removed before the cache is dropped, so no
/// reader can be holding an entry when it goes.
pub(super) struct IdCache<T> {
    pub(super) head: AtomicPtr<IdNode<T>>,
}

pub(super) struct IdNode<T> {
    pub(super) id: u64,
    pub(super) val: std::sync::Arc<T>,
    pub(super) next: *mut IdNode<T>,
}

impl<T> Default for IdCache<T> {
    fn default() -> IdCache<T> {
        IdCache {
            head: AtomicPtr::new(std::ptr::null_mut()),
        }
    }
}

impl<T> IdCache<T> {
    /// A second cache of the values this one holds, each counted once more:
    /// for a segment that replaces another over the same bytes.
    pub(super) fn again(&self) -> IdCache<T> {
        let to = IdCache::default();
        let mut p = self.head.load(AtomicOrdering::Acquire);
        while !p.is_null() {
            // SAFETY: published whole by `put` and freed only with the
            // cache.
            let n = unsafe { &*p };
            to.put(n.id, n.val.clone());
            p = n.next;
        }
        to
    }

    /// `f` on every value, for `Reader::memory_census`.
    pub(super) fn each(&self, mut f: impl FnMut(&T)) {
        let mut p = self.head.load(AtomicOrdering::Acquire);
        while !p.is_null() {
            // SAFETY: published whole by `put` and freed only with the
            // cache.
            let n = unsafe { &*p };
            f(&n.val);
            p = n.next;
        }
    }

    /// A test's: nothing cached from here on. What was is leaked, for a
    /// reader that has it.
    #[cfg(all(test, target_os = "linux", feature = "cipher", feature = "testing"))]
    pub(super) fn forget(&self) {
        self.head
            .store(std::ptr::null_mut(), AtomicOrdering::Release);
    }

    pub(super) fn get(&self, id: u64) -> Option<std::sync::Arc<T>> {
        let mut p = self.head.load(AtomicOrdering::Acquire);
        while !p.is_null() {
            // SAFETY: published whole by `put` and freed only with the
            // cache.
            let n = unsafe { &*p };
            if n.id == id {
                return Some(n.val.clone());
            }
            p = n.next;
        }
        None
    }

    pub(super) fn put(&self, id: u64, val: std::sync::Arc<T>) {
        let node = Box::into_raw(Box::new(IdNode {
            id,
            val,
            next: std::ptr::null_mut(),
        }));
        let mut head = self.head.load(AtomicOrdering::Relaxed);
        loop {
            // SAFETY: this call's until the swap publishes it.
            unsafe { (*node).next = head };
            // A test's: another put lands between the read of the head
            // and the swap (`race_held`).
            #[cfg(test)]
            race_held::id_cache_before_swap();
            match self.head.compare_exchange_weak(
                head,
                node,
                AtomicOrdering::Release,
                AtomicOrdering::Relaxed,
            ) {
                Ok(_) => return,
                Err(now) => head = now,
            }
        }
    }
}

impl<T> Drop for IdCache<T> {
    fn drop(&mut self) {
        let mut p = *self.head.get_mut();
        while !p.is_null() {
            // SAFETY: the cache's own, and nothing reaches it any more.
            let n = unsafe { Box::from_raw(p) };
            p = n.next;
        }
    }
}

// SAFETY: the entries are immutable once published and shared as `Arc`s,
// which is what `Send + Sync` of `T` covers.
unsafe impl<T: Send + Sync> Send for IdCache<T> {}
// SAFETY: as `Send`'s.
unsafe impl<T: Send + Sync> Sync for IdCache<T> {}

/// PROTOTYPE: a snapshot's main run against one partition: where the
/// run's positions fall against the partition's block boundaries, and
/// where each key of the run cuts the partition's walk, encoded as
/// `Reader::cache_owner_of` encodes a cut. Both are functions of the run and the
/// partition, kept with the snapshot under the partition's blob id. The
/// cuts were searched for at every build instead, a binary search over
/// the block's heads per snapshot key, six mispredicted branches a key
/// by the simulator's count and a quarter of a build's. They were then
/// walked for the whole run at once, with the boundaries: half a
/// millisecond of every upkeep pass that replaced the snapshot, over
/// seven thousand keys, for the eight or twenty blocks the burst built.
/// A block's keys cut inside its own ranks, so each block's cuts are
/// walked on its first build or walk and no other block's (`cuts_of`).
pub(super) struct SnapBounds {
    pub(super) at: Vec<u32>,
    /// The cut of each entry over the partition, `at[0]` on (`Cuts`),
    /// `u32::MAX` until its block's are written. Of the partition's own
    /// span of the run and no more, since a run is over every partition of
    /// the store: a word for each of its keys in each partition's bounds
    /// was memory by the keys times the partitions.
    pub(super) cuts: Box<[AtomicU32]>,
    /// Per block, whether its cuts are written -- set after them, so a
    /// reader that finds it set finds them all. The bounds are shared
    /// through the snapshot across threads, and two that walk one block
    /// together write the same values.
    pub(super) ready: Box<[std::sync::atomic::AtomicBool]>,
}

/// The cuts of a run's entries over one partition, by the entry's position
/// in the run.
#[derive(Clone, Copy)]
pub(super) struct Cuts<'c> {
    /// The position of the first.
    from: usize,
    cuts: &'c [AtomicU32],
}

impl Cuts<'_> {
    /// The cut of the run's entry `i`, `u32::MAX` where it is not known.
    #[inline]
    pub(super) fn of(self, i: usize) -> u32 {
        self.cuts
            .get(i.wrapping_sub(self.from))
            .map_or(u32::MAX, |c| c.load(AtomicOrdering::Relaxed))
    }
}

impl SnapBounds {
    /// The bounds `at` of a run, no block's cuts written.
    pub(super) fn new(at: Vec<u32>) -> SnapBounds {
        let span = match (at.first(), at.last()) {
            (Some(&lo), Some(&hi)) => (hi - lo) as usize,
            _ => 0,
        };
        SnapBounds {
            cuts: (0..span).map(|_| AtomicU32::new(u32::MAX)).collect(),
            ready: (1..at.len())
                .map(|_| std::sync::atomic::AtomicBool::new(false))
                .collect(),
            at,
        }
    }

    /// The cuts as they stand.
    pub(super) fn cuts(&self) -> Cuts<'_> {
        Cuts {
            from: self.at.first().map_or(0, |&lo| lo as usize),
            cuts: &self.cuts,
        }
    }

    /// The run's keys over block `b`.
    #[inline]
    pub(super) fn over(&self, b: usize) -> usize {
        (self.at[b + 1] - self.at[b]) as usize
    }

    /// The cuts, with block `b`'s written: the cut of each of `snap`'s
    /// entries over the block, `at[b]..at[b + 1]`, where each cuts the
    /// partition's walk, from one forward walk along the index heads
    /// from the block's first rank, since every key over the block is at
    /// or past it.
    pub(super) fn cuts_of(
        &self,
        rd: &Reader,
        b: usize,
        seg: &Seg,
        snap: &Snapshot,
    ) -> Result<Cuts<'_>> {
        if self.ready[b].load(AtomicOrdering::Acquire) {
            return Ok(self.cuts());
        }
        // A covered partition's cuts are the build's, found where its one cursor stops at each key
        // (`PartReader::scan_until`, `PartReader::cut`): left unresolved
        // here, which `Over::cut` reads as "the build searches", and the
        // block not marked ready, so a build that reads the raw form later
        // takes them this way as before.
        if rd.zc(seg).is_some() {
            return Ok(self.cuts());
        }
        let lo = self.at[b] as usize;
        let hi = self.at[b + 1] as usize;
        let from = self.at[0] as usize;
        let keys = seg.blob.keys();
        let mut r = (b * CACHE_BLOCK).min(keys);
        let mut kbuf = Vec::new();
        let lost = std::cell::Cell::new(None);
        // Through the form file where the handle reads it: each key's cut
        // by the fence and one group, the group the memo holds after the
        // first; over the heads and the raw records otherwise, each from
        // the rank the key before it reached.
        let via_z = rd.zc(seg).is_some();
        for i in lo..hi {
            let (k, _) = snap
                .get(i)
                .ok_or_else(|| err("block cache: a snapshot bound did not resolve"))?;
            let same = if via_z {
                let (c, at) = cut_reads(seg, rd.cache_cut(seg, r, keys, k))?;
                r = c;
                r < keys && at == Ordering::Equal
            } else {
                r = seg.ord.advance_below(r, k, |j| key_or_lost(seg, j, &lost));
                r < keys
                    && match seg.ord.whole_key_at(r, &mut kbuf) {
                        Some(w) => w == k,
                        None => match seg.raw().key_at(r) {
                            Some(at) => at == k,
                            // Where the walk did not ask, its head is
                            // already past the key's.
                            None => {
                                bounds_read(seg, &lost)?;
                                false
                            }
                        },
                    }
            };
            self.cuts[i - from].store(((r as u32) << 1) | same as u32, AtomicOrdering::Relaxed);
        }
        self.ready[b].store(true, AtomicOrdering::Release);
        Ok(self.cuts())
    }
}
pub(super) type SnapById = IdCache<SnapBounds>;

/// PROTOTYPE: per entry of a `PieceBounds`, the piece's ranks against the
/// partition, as `BlockTable::piece_ranks` holds them.
pub(super) type PieceRanks = Vec<Option<std::sync::Arc<Vec<u32>>>>;

/// PROTOTYPE: a builder ahead of the reader in flight: its thread while
/// it runs, the forms it sends, the flag that stops it, the write log's
/// length its forms cover, and the keys written from there on, for the
/// install to splice into them.
pub(super) struct Ahead {
    pub(super) handle: Option<std::thread::JoinHandle<()>>,
    pub(super) rx: std::sync::mpsc::Receiver<Built>,
    /// The builder's word: zero to go on, `AHEAD_STOP`, or `AHEAD_REST`.
    pub(super) stop: std::sync::Arc<std::sync::atomic::AtomicU8>,
    /// What it builds over (`State::forms_gen`): its forms are of the states
    /// under that mark alone.
    pub(super) gen: u64,
    /// The write log's length at the commit the builder took its
    /// watermark from: every write logged from here on is one its forms
    /// lack, filed into `since` as the log is read, until every form is
    /// installed or dropped and `done` says so.
    pub(super) from: usize,
    pub(super) since: std::cell::RefCell<Since>,
    pub(super) done: std::cell::Cell<bool>,
    /// Raised by the builder after each form it sends and once more when
    /// it ends, taken down by the install that drains the channel: a scan
    /// with nothing posted asks the channel nothing. Polling the channel
    /// at every scan cost the scans a tenth at three hundred thousand
    /// keys, most of it after the builder was done.
    pub(super) posted: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

/// PROTOTYPE: the keys written since a builder ahead took its watermark,
/// each as (key offset, key length) in the live memtable's arena, a run
/// of writes to one key filed once, in key order once settled so an
/// install finds a block's run of them by two searches. Its memory is
/// the writes between two builders, and it leaves with the builder.
pub(super) struct Since {
    /// The keys' bytes, copied as they are filed: a search over the
    /// memtable's arena for each compare read twenty-two cold lines an
    /// install, a microsecond, where the copies are a few thousand bytes
    /// that stay in cache.
    pub(super) keys: Vec<u8>,
    /// (offset, length) into `keys`, in key order once settled.
    pub(super) sorted: Vec<(u32, u32)>,
    pub(super) fresh: Vec<(u32, u32)>,
    /// The entry last filed, so a run of writes to one key files it once.
    pub(super) last_id: u32,
}

impl Default for Since {
    fn default() -> Since {
        Since {
            keys: Vec::new(),
            sorted: Vec::new(),
            fresh: Vec::new(),
            last_id: u32::MAX,
        }
    }
}

impl Since {
    /// The key of entry `id` filed. Consecutive writes of one entry fold,
    /// by its slot and not by its key's arena offset: the empty key takes
    /// no bytes, so the key created after it has its offset.
    pub(super) fn file(&mut self, mem: &MemTable, id: u32) {
        if id == self.last_id {
            return;
        }
        self.last_id = id;
        let e = mem.entry(id as usize);
        let (at, len) = (self.keys.len() as u32, e.key_len());
        self.keys.extend_from_slice(mem.key_at(e.key_off, len));
        self.fresh.push((at, len));
    }
    pub(super) fn key(&self, e: (u32, u32)) -> &[u8] {
        &self.keys[e.0 as usize..(e.0 + e.1) as usize]
    }
    /// The keys filed since the last settle, sorted and folded into the
    /// sorted run, one entry per key.
    pub(super) fn settle(&mut self) {
        if self.fresh.is_empty() {
            return;
        }
        let mut fresh = std::mem::take(&mut self.fresh);
        fresh.sort_unstable_by(|&a, &b| self.key(a).cmp(self.key(b)));
        fresh.dedup_by(|&mut a, &mut b| self.key(a) == self.key(b));
        let sorted = std::mem::take(&mut self.sorted);
        let mut out = Vec::with_capacity(sorted.len() + fresh.len());
        let (mut i, mut j) = (0, 0);
        while i < sorted.len() && j < fresh.len() {
            match self.key(sorted[i]).cmp(self.key(fresh[j])) {
                Ordering::Less => {
                    out.push(sorted[i]);
                    i += 1;
                }
                Ordering::Greater => {
                    out.push(fresh[j]);
                    j += 1;
                }
                Ordering::Equal => {
                    out.push(fresh[j]);
                    i += 1;
                    j += 1;
                }
            }
        }
        out.extend_from_slice(&sorted[i..]);
        out.extend_from_slice(&fresh[j..]);
        self.sorted = out;
    }
    pub(super) fn is_empty(&self) -> bool {
        self.sorted.is_empty()
    }
    pub(super) fn first(&self) -> Option<&[u8]> {
        self.sorted.first().map(|&e| self.key(e))
    }
    /// Whether any settled key could fall in `[lo, hi)`: one compare at
    /// each end before a search, since nearly every block's range holds
    /// none of the keys written since.
    pub(super) fn meets(&self, lo: Option<&[u8]>, hi: Option<&[u8]>) -> bool {
        match (self.sorted.first(), self.sorted.last()) {
            (Some(&f), Some(&l)) => {
                hi.is_none_or(|hi| self.key(f) < hi) && lo.is_none_or(|lo| self.key(l) >= lo)
            }
            _ => false,
        }
    }
    /// The settled keys in `[lo, hi)`, unbounded on a side given as
    /// `None`, as a range of indexes into the sorted run.
    pub(super) fn range(&self, lo: Option<&[u8]>, hi: Option<&[u8]>) -> std::ops::Range<usize> {
        let a = lo.map_or(0, |lo| self.sorted.partition_point(|&e| self.key(e) < lo));
        let b = hi.map_or(self.sorted.len(), |hi| {
            self.sorted.partition_point(|&e| self.key(e) < hi)
        });
        a..b.max(a)
    }
    pub(super) fn at(&self, i: usize) -> &[u8] {
        self.key(self.sorted[i])
    }
}

/// PROTOTYPE: one form built ahead: the mark of the state it was built
/// over (`State::forms_gen`), the partition by name, the block, and the form.
pub(super) struct Built {
    pub(super) gen: u64,
    pub(super) name: String,
    /// Up to `AHEAD_BATCH` of one partition's forms: a message per form
    /// cost the install 150 ns to receive each and a name each.
    pub(super) forms: Vec<AheadForm>,
    /// What they hold, until the writer's cache counts them.
    pub(super) made: FormsMade,
}

/// A form the builder ahead built, as it sends it.
pub(super) struct AheadForm {
    pub(super) block: u32,
    /// The form's size, read here so the install does not touch the
    /// form's buffers, which another core wrote.
    pub(super) bytes: usize,
    pub(super) form: Cached,
    /// The keys that bound the block (`Reader::block_bounds`), which the
    /// install splices the writes since by.
    pub(super) bounds: BlockBounds,
}

/// A block's range for a splice: its first record's key, or the
/// partition's lower fence for the first block (none where it is open),
/// and the next block's first record's key, or the upper fence past the
/// last block (none where it is open).
pub(super) type BlockBounds = (Option<Vec<u8>>, Option<Vec<u8>>);

/// PROTOTYPE: forms the builder sends in one message.
pub(super) const AHEAD_BATCH: usize = 64;

/// PROTOTYPE: a commit as the builder ahead holds it: the state's mark
/// (`State::forms_gen`), the watermark, the write log's length and the entry
/// count, all of one commit.
pub(super) struct AtCommit {
    pub(super) gen: u64,
    pub(super) wm: u64,
    pub(super) log: usize,
    pub(super) len: usize,
}

impl Reader {
    /// Whether the builder ahead builds a partition's blocks: the share of
    /// the pages a build reads -- the form file's where one serves, else
    /// the record region's -- that the page cache holds is at least
    /// `AHEAD_RESIDENT_PCT`, by the kernel's answer or the test's seam
    /// (`ZInject::set_records_resident`).
    pub(super) fn ahead_partition_resident(&self, seg: &Seg) -> bool {
        let pct = AHEAD_RESIDENT_PCT;
        let share = match self.opts.inject().and_then(|i| i.records_resident()) {
            Some(s) => s,
            None => match self.zc(seg) {
                Some(z) => z.pages_resident(),
                None => seg.records_resident(),
            },
        };
        share * 100.0 >= f64::from(pct)
    }

    /// PROTOTYPE: the builder ahead of the reader, on a handle of its
    /// own: a state under the mark `gen` (`State::forms_gen`) held under the last commit's
    /// watermark `wm`, a snapshot of the `live_len` entries that commit
    /// covers, and every block a piece or an unsealed key overlays built
    /// from the partitions, the pieces and the memtables, each form sent
    /// back as it is built. Stops when told, when the state has moved on
    /// before it held it, or when the store has dropped the channel's
    /// other end. A block with no overlay is clean and needs no form;
    /// one past the wide bound is the store's to walk.
    /// One that cannot be built, and a partition whose bounds do not read,
    /// is counted (`form_not_made`) and left to the scans that meet it.
    pub(super) fn build_ahead_job(
        &self,
        at: AtCommit,
        stop: &std::sync::atomic::AtomicU8,
        tx: &std::sync::mpsc::Sender<Built>,
        posted: &std::sync::atomic::AtomicBool,
        held: &[Vec<bool>],
    ) -> Result<()> {
        if !self.pin_at(&at) {
            return Ok(());
        }
        let len = at.len;
        // The builder needs the keys up to `len` exactly, so it takes a
        // published snapshot only to carry it forward: one that stops
        // short is merged with the batch since, and one past `len` holds
        // keys this commit does not cover and is no use. It publishes
        // what it ends with, which is the point of it -- this work is on
        // a core the reads are not using, and a handle that reads the
        // state after takes these keys instead of sorting them again.
        let unsealed =
            self.snapshot_to(len, self.adopt_snapshot().filter(|s| s.live_len <= len))?;
        let ctx = BuildCtx {
            copy_dense: true,
            ..self.build_ctx()
        };
        // Under a budget, the forms queued for the install are held to it
        // with the writer's cache and the forms pins keep: none is made
        // that the writer would have to shed for. The writer's budget as it
        // has grown and was cut since is read at each batch.
        let own = &self.shared.table_pool.3;
        let past = || {
            let grown = own.writer_grown.load(AtomicOrdering::Acquire);
            let budget = self.whole_budget().max(grown);
            let beside = own.forms_beside(self.cache_own());
            let held = own.writers.load(AtomicOrdering::Relaxed) + beside;
            budget > 0 && held > budget
        };
        let none_made = || FormsMade {
            own: own.clone(),
            bytes: 0,
        };
        let np = self.segs().partition_point(|s| s.level > 0);
        let l0 = &self.segs()[np..];
        let met = pieces_met(&self.segs()[..np], l0);
        for ((pi, seg), met) in self.segs()[..np].iter().enumerate().zip(met.iter()) {
            // A partition whose pages the page cache does not hold is the
            // scans' to build from, block by block, not the builder's to
            // read whole from the device.
            if !self.ahead_partition_resident(seg) {
                self.shared.ahead_cold.fetch_add(1, AtomicOrdering::Relaxed);
                continue;
            }
            let nblocks = seg.blocks();
            let (pieces, piece_ranks) = match ctx.table_bounds(seg, l0, met) {
                Ok(at) => at,
                Err(e) => {
                    self.form_not_made(&e);
                    continue;
                }
            };
            let table = BlockTable {
                slots: (0..nblocks).map(|_| None).collect(),
                dense: (0..nblocks).map(|_| None).collect(),
                reads: vec![0; nblocks],
                touched: vec![0; nblocks],
                listed: vec![u32::MAX; nblocks],
                last_key: Vec::new(),
                pieces,
                piece_ranks,
                snap_at: std::cell::OnceCell::new(),
                snap_span: BuildCtx::snap_span(seg, &unsealed),
                fsnap_span: BlockTable::base_spans(seg, &unsealed),
                snap_gen: 0,
                added: (0..nblocks).map(|_| Vec::new()).collect(),
                filed: 0,
                dirty: vec![false; nblocks],
                marked: vec![false; nblocks],
                unbuildable: Vec::new(),
                unplaced: Vec::new(),
                layout: 0,
                blob: seg.blob.id(),
                keyseq: seg.keyseq,
                _charge: TableCharge::new(&self.shared.own().block_tables, nblocks),
            };
            if table.clean_throughout() {
                continue;
            }
            if let Err(e) = table.snap_at(self, seg, &unsealed) {
                self.form_not_made(&e);
                continue;
            }
            let src = Sources { seg, l0 };
            let mut forms: Vec<AheadForm> = Vec::with_capacity(AHEAD_BATCH);
            let mut made = none_made();
            for b in 0..=nblocks {
                let full = forms.len() == AHEAD_BATCH || (b == nblocks && !forms.is_empty());
                if full {
                    #[cfg(feature = "testing")]
                    self.ahead_held(stop);
                    let built = Built {
                        gen: at.gen,
                        name: seg.name.clone(),
                        forms: std::mem::replace(&mut forms, Vec::with_capacity(AHEAD_BATCH)),
                        made: std::mem::replace(&mut made, none_made()),
                    };
                    if tx.send(built).is_err() || past() {
                        return Ok(());
                    }
                    posted.store(true, std::sync::atomic::Ordering::Release);
                }
                if b == nblocks {
                    break;
                }
                // The one word a block: to stop, or, under a cipher, to
                // rest, which is asked out of line where the word is not
                // to go on (`ahead_look`).
                let word = stop.load(std::sync::atomic::Ordering::Relaxed);
                if word != 0 && self.ahead_look(word, stop) {
                    return Ok(());
                }
                // A block the writer holds a form for, or one published
                // already, has nothing to build for.
                let published = self
                    .state()
                    .forms
                    .get(pi)
                    .and_then(|f| f.get(b))
                    .is_some_and(|s| !s.load(AtomicOrdering::Acquire).is_null());
                let writers = held
                    .get(pi)
                    .and_then(|h| h.get(b))
                    .copied()
                    .unwrap_or(false);
                if writers || published {
                    self.shared.forms_events[7].fetch_add(1, AtomicOrdering::Relaxed);
                    continue;
                }
                let n = BuildCtx::overlay_count(&table, b);
                if n == 0 || n > WIDE {
                    self.shared.forms_events[8].fetch_add(1, AtomicOrdering::Relaxed);
                    continue;
                }
                let form = match ctx.materialize(src, None, &table, b, &unsealed) {
                    Ok(form) => form,
                    Err(e) => {
                        self.form_not_made(&e);
                        continue;
                    }
                };
                if matches!(form, Cached::Clean | Cached::Wide(_)) {
                    self.shared.forms_events[8].fetch_add(1, AtomicOrdering::Relaxed);
                    continue;
                }
                // A block with no end that reads is left to the walks, which
                // answer the damage where they meet it.
                let bounds = match self.block_bounds(seg, b) {
                    Ok(at) => at,
                    Err(e) => {
                        self.form_not_made(&e);
                        continue;
                    }
                };
                self.shared.forms_events[9].fetch_add(1, AtomicOrdering::Relaxed);
                let bytes = self.fbytes(&form);
                made.add(bytes);
                forms.push(AheadForm {
                    block: b as u32,
                    bytes,
                    form,
                    bounds,
                });
            }
        }
        Ok(())
    }
}

/// Whether the kernel reports the calling thread in the idle scheduling
/// class. Linux only; false elsewhere.
pub(super) fn cpu_class_idle() -> bool {
    #[cfg(target_os = "linux")]
    // SAFETY: a read of the calling thread's own scheduling policy.
    unsafe {
        libc::sched_getscheduler(0) == libc::SCHED_IDLE
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

/// The calling thread's time on a core so far, in nanoseconds, for the
/// gap between a pass's wall time and its time running: zero where the
/// clock is not had.
pub(super) fn thread_cpu_ns() -> u64 {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let mut ts = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: a valid out-pointer for the clock's one write.
        if unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) } == 0 {
            return ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64;
        }
    }
    0
}

impl Reader {
    /// PROTOTYPE: the keeper's snapshot, over the memtables `k` names,
    /// carried into the state `st`: unchanged where the memtables are
    /// the same, which is a merge; at a freeze, brought current to the
    /// old live table's end -- a frozen table is complete -- and made the
    /// table's own, the run's order and so its bounds the same, under a
    /// live run of nothing; when the seal lands, its base dropped and the
    /// live runs kept, the base's arena and the values it copied going
    /// with the frozen table. Nothing else carries.
    pub(super) fn carry_snapshot(
        &self,
        s: std::sync::Arc<Snapshot>,
        live: &std::sync::Arc<MemTable>,
        frozen: &[std::sync::Arc<MemTable>],
        st: &State,
        landing: bool,
    ) -> Option<std::sync::Arc<Snapshot>> {
        let same_mem = std::sync::Arc::ptr_eq(&st.mem, live);
        let same_frozen = st.frozen.len() == frozen.len()
            && st
                .frozen
                .iter()
                .zip(frozen)
                .all(|(a, b)| std::sync::Arc::ptr_eq(a, b));
        if same_mem && same_frozen {
            return Some(s);
        }
        debug_assert_eq!(s.bases.len(), frozen.len(), "a base a frozen table");
        // The live runs hold the live table's entries alone, so a landing
        // that keeps the live table keeps them and their bounds, and drops
        // the bases that named the tables it sealed: the oldest, since
        // seals land in the order they were handed.
        let retired = frozen.len().wrapping_sub(st.frozen.len());
        if landing
            && same_mem
            && st.frozen.len() < frozen.len()
            && st
                .frozen
                .iter()
                .zip(&frozen[retired..])
                .all(|(a, b)| std::sync::Arc::ptr_eq(a, b))
        {
            return Some(std::sync::Arc::new(
                s.with_bases(s.bases[retired..].to_vec()),
            ));
        }
        let froze = st.frozen.len() == frozen.len() + 1
            && std::sync::Arc::ptr_eq(&st.frozen[frozen.len()], live)
            && st
                .frozen
                .iter()
                .zip(frozen)
                .all(|(a, b)| std::sync::Arc::ptr_eq(a, b));
        if froze {
            let runs = s.runs;
            let mut bases = s.bases.clone();
            // The table's own snapshot, where its seal or a scan set one
            // first: the same keys in the same order, made already.
            let own = match live.snaps.best() {
                Some(have) => have,
                None => {
                    // None where the arena is refused a block: the freeze
                    // carries no snapshot, and the readers build their own.
                    let own = self.own_snapshot(s, live)?;
                    // Offered to the table, which is final now, for the
                    // seal and every reader after: with every chain, as
                    // the seal's own copy is, or as an order alone.
                    let cell = if own.runs && own.ents.iter().all(|e| e.frun != NO_RUN) {
                        &live.snaps.copied
                    } else {
                        &live.snaps.sorted
                    };
                    if cell.set(own.clone()) {
                        own
                    } else {
                        live.snaps.best().expect("set by whoever won")
                    }
                }
            };
            bases.push(own);
            return Some(std::sync::Arc::new(Snapshot::over_bases(bases, runs)));
        }
        None
    }

    /// The live snapshot `s` of a table the freeze just made frozen,
    /// brought current to its end and its entries made frozen ones: the
    /// table's own snapshot, with `s`'s bounds where nothing moved; none
    /// where the arena is refused a block.
    pub(super) fn own_snapshot(
        &self,
        s: std::sync::Arc<Snapshot>,
        live: &MemTable,
    ) -> Option<std::sync::Arc<Snapshot>> {
        let s = if s.live_len < live.len() || s.log_at < live.log_len() {
            self.shared
                .snap_extends
                .fetch_add(1, AtomicOrdering::Relaxed);
            std::sync::Arc::new(s.extend(live, live.len(), s.runs).ok()?)
        } else {
            s
        };
        let mut out = Snapshot {
            arena: s.arena.clone(),
            runs: s.runs,
            bases: Vec::new(),
            ents: Vec::with_capacity(s.ents.len()),
            log_at: 0,
            live_len: 0,
            side: Vec::new(),
            fresh: Vec::new(),
            filed: 0,
            bounds: s.bounds.clone(),
        };
        for e in &s.ents {
            debug_assert_eq!(e.frozen, u32::MAX, "a live snapshot holds no frozen entry");
            out.ents.push(SnapKey {
                off: e.off,
                len: e.len,
                mem: u32::MAX,
                frozen: e.mem,
                lrun: NO_RUN,
                frun: e.lrun,
            });
        }
        Some(std::sync::Arc::new(out))
    }
}
