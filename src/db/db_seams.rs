//! Handing seals and merges to the segment work, and the seams the tests hold
//! it by.

use super::*;

/// A caller's handle's slot, given back where a panic ends the claim before
/// there is a `Reader` to.
struct ClaimedSlot<'a>(&'a Shared, usize);

impl Drop for ClaimedSlot<'_> {
    fn drop(&mut self) {
        self.0.readers.release(self.1);
    }
}

impl Reader {
    /// This handle's seeks that hinted their stride window's directory
    /// (`Reader::scan_seek`); the writer's own count is
    /// `Db::dir_prefetches`.
    #[doc(hidden)]
    pub fn dir_prefetches(&self) -> u64 {
        self.fs().dir_prefetches.get()
    }

    /// The options the store was opened with.
    pub fn options(&self) -> &Options {
        &self.opts
    }

    /// A handle that reads this store from any thread, under `Latest`
    /// isolation to begin with, with caches of its own and a slot in the
    /// reader table for its life. It is `Send` and not `Sync`: one
    /// thread reads through it at a time, and a thread that wants its
    /// own asks for its own. The table grows past its first 256 slots as
    /// handles come (`Grown`), and the first 256 pin as cheaply as ever.
    ///
    /// A handle may outlive the store, and reads on what it held. The last
    /// one of a store under a cipher ends the thread that gives the store's
    /// cache back, which until then keeps those reads within
    /// `StoreCipher::cache_bytes`.
    pub fn reader(&self) -> crate::Result<Reader> {
        // The writer's forms are published for the handle from the state, which
        // is read inside an operation alone (`publish_for_handle`).
        let _e = self.entered();
        self.new_reader(true).map_err(crate::Error::from)
    }

    /// A handle for the store's segment work (`Maint`): the writer's view,
    /// read under an engine slot of its own, with tables it never fills.
    pub(super) fn maint_reader(&self) -> Result<Reader> {
        let pin_slot = Some(
            self.shared
                .readers
                .claim_engine()
                .ok_or_else(|| internal("reader table: the engine's slots are taken"))?,
        );
        Ok(Reader {
            shared: self.shared.clone(),
            counted: false,
            understudy: false,
            looks: LOOKS_NONE,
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
            fs: FormsCell::new(),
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
        }
        .paged_bits()
        .tallied())
    }

    /// A handle for the seal thread, which publishes the frozen table's
    /// snapshot into the state: a caller's
    /// handle in shape -- it pins through its slot under `Dirty` -- on an
    /// engine slot, counted as nobody's. None when the engine's slots
    /// are taken, and the seal publishes nothing.
    pub(super) fn seal_reader(&self) -> Option<Reader> {
        let slot = self.shared.readers.claim_engine()?;
        // The bits `paged_bits` gives a handle, made in place.
        let bits = self.shared.attn_bits.load(AtomicOrdering::Relaxed);
        Some(
            Reader {
                shared: self.shared.clone(),
                counted: false,
                understudy: false,
                looks: LOOKS_NONE,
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
                attn_open: std::cell::Cell::new(bits),
                lists_at: std::cell::Cell::new(LISTS_LOOK),
                attn: std::cell::Cell::new(bits),
                slot: Some(slot),
                pin_slot: None,
                line: SlotLine::of(&self.shared.readers, Some(slot), None),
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
                fs: FormsCell::new(),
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
            }
            .tallied(),
        )
    }

    /// Whether a caller's handle claimed now keeps no block tables, and
    /// so no forms, for its life, its scans taking the merge path
    /// (`forms_off_scan`): where the tables it would make over the
    /// partitions, beside every table standing (`StoreBytes::block_tables`),
    /// pass the block cache's budget. Each handle makes its own, a
    /// partition at a time as its scans reach it, and their vectors stand
    /// beside every block whatever the forms hold: at thirty million keys
    /// under 332 MiB they were 24 MB a handle, 74 MB across the threaded
    /// scans beside the writes, outside every budget, and the cache those
    /// tables hang forms on is a cache far below the store's working set.
    /// Under no budget nothing is refused.
    #[inline(never)]
    pub(super) fn tables_refused(&self) -> bool {
        if !self.cache_on() {
            return false;
        }
        let budget = if self.opts.scan_cache_bytes > 0 {
            self.opts.scan_cache_bytes as u64
        } else {
            self.shared.auto_cache_bytes.load(AtomicOrdering::Relaxed) as u64
        };
        if budget == 0 {
            return false;
        }
        let np = self.segs().partition_point(|s| s.level > 0);
        let blocks: u64 = self.segs()[..np].iter().map(|s| s.blocks() as u64).sum();
        let standing = self.shared.own().block_tables.load(AtomicOrdering::Relaxed);
        let refused = standing.saturating_add(blocks * TABLE_BYTES_A_BLOCK) > budget;
        if refused {
            self.shared
                .tables_refusals
                .fetch_add(1, AtomicOrdering::Relaxed);
        }
        refused
    }

    /// A handle for the engine's own use -- the builder ahead's -- which
    /// claims a slot like any other but is not one of the caller's, so it
    /// cannot be what turns the maintenance regime on for itself.
    pub(super) fn new_reader(&self, counted: bool) -> Result<Reader> {
        let slot = self.shared.readers.claim().ok_or_else(|| {
            misuse("every slot of the reader table is taken: drop a Reader and ask again")
        })?;
        // The slot's count of shared writes, in a chunk of its own past the
        // first array where the slot is.
        self.shared.write_counts.reach(slot);
        if counted {
            // Until the handle is made, whose own drop gives it back.
            let claimed = ClaimedSlot(&self.shared, slot);
            self.publish_for_handle();
            std::mem::forget(claimed);
        }
        // A handle made here looks as the writer's does in a store under a
        // cipher, for the rest a look is ahead of a read's walk
        // (`Reader::abandon_slow`), and its forms' word for "not asked" is
        // the cipher's from their first look: a caller's, whose reads
        // settle and install, and the builder ahead's and the keeper's
        // with it, which reach no look. Both are written here, with the
        // handle's other fields, and by no step every handle's
        // constructor shares: set on the handle after it was made, in
        // `paged_bits`, they cost a store in the clear a copy of the
        // handle at every seal, whose thread makes one (`sh scripts/cost.sh
        // fc66ceb land` at `1c7262c`, `Db::seal`), and before that two and
        // a half instructions a key of the writer's round, in a function
        // no line of it runs (the same count's `work` at `e002b04`).
        let rests = self.shared.pager.is_some();
        if let (true, Some(p)) = (counted, self.shared.pager.as_ref()) {
            p.enter();
        }
        let tables_off = counted && self.tables_refused();
        if counted && !tables_off {
            self.shared
                .table_handles
                .fetch_add(1, AtomicOrdering::Relaxed);
        }
        let r = Reader {
            shared: self.shared.clone(),
            counted,
            understudy: false,
            looks: if rests {
                LOOKS_READER_RESTS
            } else {
                LOOKS_NONE
            },
            scan_ns: std::cell::Cell::new([0; 6]),
            forms_off_now: std::cell::Cell::new(tables_off),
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
            attn: std::cell::Cell::new(u8::from(
                counted && self.opts.zpages == ZPages::Auto && !z_auto_inert(&self.opts),
            )),
            slot: Some(slot),
            pin_slot: None,
            line: SlotLine::of(&self.shared.readers, Some(slot), None),
            depth: std::cell::Cell::new(0),
            isolation: std::cell::Cell::new(self.held_as(Isolation::Latest)),
            asked: std::cell::Cell::new(Isolation::Latest),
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
            fs: FormsCell::new(),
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
        }
        .paged_bits()
        .tallied();
        if rests {
            r.fs().abandoned.set(r.not_asked());
        }
        Ok(r)
    }
}

impl Db {
    /// The layout of `segs` (`State::layout`) as a publish over `cur`
    /// makes it: a partition keeps its predecessor's -- the one at the
    /// same fences -- when it is that partition, or that one returned to the
    /// plain mapping, which keeps its reader's identity, or one a merge rewrote
    /// over the same blocks; any other takes its own.
    pub(super) fn layout_of(
        cur: &State,
        segs: &[std::sync::Arc<Seg>],
        asked: &[AtomicU64; 2],
        rd: Option<&Reader>,
    ) -> Vec<u64> {
        let np_cur = cur.segs.partition_point(|s| s.level > 0);
        let parts = &cur.segs[..np_cur];
        segs.iter()
            .take_while(|s| s.level > 0)
            .map(|seg| match part_at(parts, &seg.lo, &seg.hi) {
                Some(q) if parts[q].blob.id() == seg.blob.id() => cur.layout[q],
                Some(q) if Db::same_blocks(&parts[q], seg, asked, rd) => cur.layout[q],
                _ => seg.blob.id(),
            })
            .collect()
    }

    /// Each piece of `segs` whose first key lies below the low fence its
    /// name gives (`Seg::below_fence`) taken as a piece over the
    /// partitions from the one that holds that key up to its own: its low
    /// fence that partition's. Such a piece is a run of ordered ingest a
    /// writer before `Db::run_opens_at` opened at a key above the store's
    /// greatest and below the last partition's fence, and laid over that
    /// partition; by its name's fence a read never asked it for the keys
    /// below, and a merge over it found them outside every fence it was
    /// given ("merge slices leave a key unassigned"). Widened, it is
    /// aligned to no partition, as a piece cut at fences a merge replaced
    /// is: a read walks every piece, oldest first (`sort_segs`), and the
    /// merge over its range takes the partitions it spans
    /// (`resolve_fences`), lays its keys over them and retires it. Taken
    /// again from the piece's own first key at every open until then: the
    /// open writes, renames and removes nothing for it. The count widened.
    #[cold]
    #[inline(never)]
    pub(super) fn widen_below_fence(segs: &mut [Seg]) -> Result<usize> {
        let parts: Vec<Fence> = segs
            .iter()
            .filter(|s| s.level > 0)
            .map(|s| (s.lo.clone(), s.hi.clone()))
            .collect();
        let mut widened = 0;
        for s in segs.iter_mut().filter(|s| s.below_fence) {
            let Some(first) = s.first_key()? else {
                continue;
            };
            let widened_to = widened_fences(&parts, (&s.lo, &s.hi), first);
            (s.lo, s.hi) = widened_to;
            widened += 1;
        }
        Ok(widened)
    }

    /// Whether every level-0 piece's fence is some partition's, over a
    /// segment list `sort_segs` has ordered. Nothing to align to is not
    /// aligned: before the first partitioning every piece spans the whole
    /// key space.
    pub(super) fn l0_aligned_of(segs: &[std::sync::Arc<Seg>]) -> bool {
        let np = segs.partition_point(|s| s.level > 0);
        let (parts, l0) = segs.split_at(np);
        !parts.is_empty() && l0.iter().all(|s| part_at(parts, &s.lo, &s.hi).is_some())
    }

    /// Whether `b`, a partition published over `a`'s fences, cuts the same
    /// blocks: the same key count and the same key at every block's first
    /// rank and at the last. Read from the two ordered indexes where both
    /// hold whole keys in their heads (`OrdIndex::whole_key_at`), the
    /// block's first ranks being the top level's, in memory, and from the
    /// records otherwise. A merge that folds updates into a partition
    /// leaves the blocks so, and a block's copy may then outlive the
    /// partition it was built over.
    ///
    /// A key a block of both partitions is, read from the records, for
    /// records of a hundred bytes a read of most of the pages of both, and
    /// under a cipher (`rd` a handle of such a store, in an operation) each
    /// is a chunk decrypted into the store's cache. So the walk rests every
    /// few blocks, holding nothing across a block, and answers no -- always
    /// a right answer, the copies are built again -- once the cache is well
    /// past its budget: at the landing of a merge over a whole store this
    /// walk read the store into a cache an eighth of its size, on the
    /// segment work's one pin, in fifty milliseconds.
    pub(super) fn same_blocks(
        a: &Seg,
        b: &Seg,
        asked: &[AtomicU64; 2],
        rd: Option<&Reader>,
    ) -> bool {
        let n = a.blob.keys();
        if n != b.blob.keys() || a.level != b.level || a.lo != b.lo || a.hi != b.hi {
            return false;
        }
        let ranks = || (0..n).step_by(CACHE_BLOCK).chain(n.checked_sub(1));
        if a.ord.uniform() && b.ord.uniform() {
            let (mut x, mut y) = (Vec::new(), Vec::new());
            let mut whole = true;
            let same = ranks().all(|r| {
                match (a.ord.whole_key_at(r, &mut x), b.ord.whole_key_at(r, &mut y)) {
                    (Some(p), Some(q)) => p == q,
                    _ => {
                        whole = false;
                        false
                    }
                }
            });
            if whole {
                asked[0].fetch_add(1, AtomicOrdering::Relaxed);
                return same;
            }
        }
        asked[1].fetch_add(1, AtomicOrdering::Relaxed);
        ranks().all(|r| {
            if (r / CACHE_BLOCK).is_multiple_of(16) && rd.is_some_and(Reader::rest) {
                return false;
            }
            matches!((a.raw().key_at(r), b.raw().key_at(r)), (Some(x), Some(y)) if x == y)
        })
    }

    /// Whether `b` holds the segments of `a`, each by its reader's identity
    /// (`Blob::id`) and in its place: what is made of the one's records is
    /// what is made of the other's.
    pub(super) fn same_blobs(a: &[std::sync::Arc<Seg>], b: &[std::sync::Arc<Seg>]) -> bool {
        a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.blob.id() == b.blob.id())
    }

    /// The partitions' file bytes, asked of the filesystem, and their key and
    /// value bytes, which `seal_threshold` takes the store by.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn sized_bytes(&self) -> (u64, u64) {
        let _e = self.entered();
        let st = self.state();
        let file = (st.segs.iter().filter(|s| s.level > 0))
            .filter_map(|s| vault::len(self.dir.join(&s.name)).ok())
            .sum();
        (file, st.data_bytes)
    }

    /// The partitions' key and value bytes, rather than their files' bytes.
    /// A free function over the segments, like `mean_key_bytes_of`, because
    /// `open` needs it before there is a `Db` to ask.
    pub(super) fn data_bytes_of(segs: &[std::sync::Arc<Seg>]) -> u64 {
        segs.iter().filter(|s| s.level > 0).map(|s| s.data).sum()
    }

    /// What a key costs a scan on disk, averaged over the live segments.
    ///
    /// Every mutation of `segs` ends in `sort_segs`, so refreshing here is
    /// what keeps this from going stale. It is the greater of two bytes a
    /// key, segment by segment: the whole index section -- records with the
    /// values in them, directory and hash -- which reads high by about a
    /// quarter where every value is in its record, and the keys and values
    /// written (`Seg::data`), which counts the values a segment keeps in
    /// blocks beside its index. That is inside the tolerance: what it feeds
    /// is a comparison against a crossing that is flat for a factor of three
    /// either side.
    ///
    /// Free function over the segments, because `open` needs the number
    /// before there is a `Db` to ask. It sorts its segments itself rather
    /// than through `sort_segs`, so an opened store had a zero here and took
    /// the short-scan path for every scan however long -- which the create
    /// path's test could not see.
    pub(super) fn mean_key_bytes_of(segs: &[std::sync::Arc<Seg>]) -> usize {
        let (bytes, keys) = segs.iter().fold((0usize, 0usize), |(b, k), s| {
            let index = s.blob.index_bytes();
            (b + index.max(s.data as usize), k + s.blob.keys())
        });
        bytes.checked_div(keys).unwrap_or(0)
    }

    /// One empty table cell per segment.
    pub(super) fn tables_for(n: usize) -> Vec<std::cell::RefCell<Option<BlockTable>>> {
        (0..n).map(|_| std::cell::RefCell::new(None)).collect()
    }
}

impl Reader {
    /// Whether the state has been scanned enough for a scan to start the
    /// builder ahead in core: its scans times the option at least the
    /// partitions' blocks (`Options::ahead_in_core_scans_div`). Out of
    /// core the builder's own count decides (`start_ahead`).
    pub(super) fn ahead_scanned(&self) -> bool {
        let div = self.opts.ahead_in_core_scans_div();
        if div == 0 || !self.shared.zgate.is_raw() {
            return true;
        }
        let blocks = self.state().part_totals.blocks as u64;
        self.state()
            .scans
            .load(AtomicOrdering::Relaxed)
            .saturating_mul(div)
            >= blocks
    }

    /// The builder started over the state as of the last commit, by the
    /// writer's own handle at its first scan on the block path over a state:
    /// a reader handle of its own, pinned to this generation under the
    /// commit's watermark, the write log's length at the commit as the first
    /// write its forms lack. Once, per state: an installed form is kept
    /// current by the settle of every write after, so a second builder over
    /// the same state has nothing to add, and one that ran anyway cost the
    /// scans beside it a quarter at three million keys.
    pub(super) fn start_ahead(&self) {
        if self.slot.is_some() {
            return;
        }
        self.stop_ahead();
        if self.segs().first().is_none_or(|s| s.level == 0) {
            return;
        }
        // Out of core the builder builds every block a burst dirtied from
        // pages the bound pushed out, for scans that read a few of them,
        // only for the partitions whose pages are in memory
        // (`ahead_partition_resident`).
        if !self.shared.zgate.is_raw() {
            // Out of core the builder's forms repay their build through the
            // scans after it, so it waits for a state that is being scanned
            // (`Options::ahead_out_of_core_scans`); a pass of a few thousand
            // scans never starts one, and is left as it was.
            if self.state().scans.load(AtomicOrdering::Relaxed)
                < self.opts.ahead_out_of_core_scans()
            {
                return;
            }
        }
        // A store too small for a builder: its run beside the scans costs
        // them more than the builds it saves; the option's doc has the
        // measurement.
        let blocks: usize = self.state().part_totals.blocks;
        if blocks < self.opts.scan_cache_ahead_min_blocks() {
            return;
        }
        let gen = self.state().forms_gen;
        // Nothing to build: with no piece and no unsealed key every block
        // is clean, and the job would spawn a thread to find so -- 60 us
        // of the first scan over a store just flushed, a third of that
        // scan at three hundred thousand keys, and the same walk over
        // every partition's blocks on the thread. The state's one run is
        // spent all the same, as a builder that found nothing would
        // leave it: the writes after this scan are the commit's to
        // settle, not a builder's, and a builder started at the first
        // scan with something unsealed instead ran beside the scans of
        // the lag sweep's first point, which had never had one.
        if self.segs().iter().all(|s| s.level > 0)
            && self.mem().is_empty()
            && self.frozen().is_empty()
        {
            self.spend_ahead();
            return;
        }
        let Ok(r) = self.new_reader(false) else {
            return;
        };
        let mem = self.mem();
        // The length, the count and the watermark of one commit: a
        // length from a later commit than the watermark would leave the
        // keys logged between the two outside the builder's forms and
        // outside the splice.
        let (from, live_len, wm) = self.commit_at();
        // A shared table's commit counts no entries (`MemTable::committed_at`),
        // and the builder takes the count as the keys it sorts: over a live
        // table a scan's close has settled (`Reader::leave_idle`), the one
        // shared table a builder meets, every entry claimed is written and
        // none is claimed again, so the length is the count. Taken here and
        // not in the mark, which every operation's entry reads: the arm
        // there moved the registers of a scan's entry, two instructions a
        // scan, and made the mark a call the writer's entry framed for
        // (`cost`). For the one writer's table the count is within the
        // length already.
        let live_len = live_len.min(self.mem().len());
        // Writes logged past the commit that this handle has read already
        // -- a batch staged and not committed, which the writer's own
        // scans see -- are filed now; the log is read on from where it
        // was, so nothing is filed twice.
        let mut since = Since::default();
        // Read as of no state, a cut pass's mark (`Reader::upkeep_pass`),
        // what this handle has read would be left out: the scan that asks
        // for the builder has read the log since.
        debug_assert_ne!(self.fs().log_gen.get(), u64::MAX, "a mark nobody read");
        if self.fs().log_gen.get() == self.state().gen {
            for i in from..self.fs().log_seen.get() {
                let (id, _) = mem.log_at(i);
                since.file(mem, id as u32);
            }
        }
        // Per block: whether the writer holds a form, which the builder
        // leaves alone, whether or not it is published.
        let held: Vec<Vec<bool>> = self
            .fs()
            .tables
            .borrow()
            .iter()
            .map(|cell| {
                cell.borrow()
                    .as_ref()
                    .map(|t| t.slots.iter().map(|s| s.is_some()).collect())
                    .unwrap_or_default()
            })
            .collect();
        // The builder's word (`AHEAD_STOP`): to go on, or, under a cipher,
        // to rest at each block.
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicU8::new(
            if attn_paged(self.attn.get()) {
                AHEAD_REST
            } else {
                0
            },
        ));
        let posted = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel();
        let flag = stop.clone();
        let post = posted.clone();
        // Named, so that the door knows the thread for the store's
        // (`vault::counted`).
        let builder = self.shared.store_thread("supdb-ahead", REFUSE_AHEAD);
        let spawned = self.shared.life.thread(builder, move || {
            #[cfg(test)]
            r.shared.panics_here(PANIC_AHEAD);
            #[cfg(test)]
            drop(r.shared.ahead_gate.lock());
            let at = AtCommit {
                gen,
                wm,
                log: from,
                len: live_len,
            };
            if let Err(e) = r.build_ahead_job(at, &flag, &tx, &post, &held) {
                r.form_not_made(&e);
            }
            drop(tx);
            post.store(true, std::sync::atomic::Ordering::Release);
        });
        // A thread the system refuses is this state's builder spent: the
        // scans build what they meet, as over a store too small for one,
        // and do not ask for a thread again at each.
        let Ok(handle) = spawned else {
            self.spend_ahead();
            return;
        };
        self.shared.forms_events[1].fetch_add(1, AtomicOrdering::Relaxed);
        *self.fs().ahead.borrow_mut() = Some(Ahead {
            gen,
            handle: Some(handle),
            rx,
            stop,
            from,
            since: std::cell::RefCell::new(since),
            done: std::cell::Cell::new(false),
            posted,
        });
    }

    /// The state's one builder marked as had, with none run.
    #[cold]
    #[inline(never)]
    pub(super) fn spend_ahead(&self) {
        let (_tx, rx) = std::sync::mpsc::channel();
        *self.fs().ahead.borrow_mut() = Some(Ahead {
            gen: self.state().forms_gen,
            handle: None,
            rx,
            stop: std::sync::Arc::new(std::sync::atomic::AtomicU8::new(AHEAD_STOP)),
            from: self.commit_at().0,
            since: std::cell::RefCell::new(Since::default()),
            done: std::cell::Cell::new(true),
            posted: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        });
    }

    /// The builder ahead's look between two blocks where its word is not
    /// to go on: told to stop, or, under a cipher (`AHEAD_REST`), a rest,
    /// holding nothing of a file -- the forms it has built are copies and
    /// the table's bounds positions -- and a stop where the cache of
    /// plaintext is crowded past the rest (`build_rest`). Whether to stop.
    #[cold]
    #[inline(never)]
    pub(super) fn ahead_look(&self, word: u8, stop: &std::sync::atomic::AtomicU8) -> bool {
        word == AHEAD_STOP
            || self
                .build_rest_unless(|| stop.load(std::sync::atomic::Ordering::Relaxed) == AHEAD_STOP)
    }

    /// The builder's wait under a test's hold (`Db::hold_ahead`).
    #[cfg(feature = "testing")]
    pub(super) fn ahead_held(&self, stop: &std::sync::atomic::AtomicU8) {
        hold_wait(|| {
            let held = self.shared.ahead_hold.load(AtomicOrdering::Acquire);
            #[cfg(test)]
            self.shared
                .ahead_stands
                .store(held, AtomicOrdering::Release);
            held && stop.load(AtomicOrdering::Relaxed) != AHEAD_STOP && !self.shared.life.dead()
        });
    }

    /// The builder told to stop and joined, its forms dropped.
    pub(super) fn stop_ahead(&self) {
        let ahead = self.fs().ahead.borrow_mut().take();
        if let Some(a) = ahead {
            if let Some(p) = self.end_builder(a) {
                raise_builders(p);
            }
        }
    }

    /// The builder `a` told to stop and joined, its forms dropped, and its
    /// panic answered.
    pub(super) fn end_builder(&self, mut a: Ahead) -> Option<ThreadPanic> {
        let h = a.handle.take();
        // Before the word, which the thread may hear and end by at once.
        let ran = h.as_ref().is_some_and(|h| !h.is_finished());
        a.stop
            .store(AHEAD_STOP, std::sync::atomic::Ordering::Relaxed);
        let h = h?;
        #[cfg(feature = "testing")]
        hold_wait(|| self.shared.ahead_hold.load(AtomicOrdering::Acquire) && !h.is_finished());
        if ran {
            self.shared.forms_events[2].fetch_add(1, AtomicOrdering::Relaxed);
        }
        self.builder_joined(h).err()
    }

    /// The builder waited for, its forms kept for the next scan to install.
    /// What `settle` does, for a test or an experiment that wants the cache
    /// as the builder leaves it.
    pub(super) fn join_ahead(&self) {
        if let Some(a) = self.fs().ahead.borrow_mut().as_mut() {
            if let Some(h) = a.handle.take() {
                self.join_builder(h);
            }
        }
    }

    /// The builder ahead's thread joined, and a panic of its raised on the
    /// thread that joins it, as the upkeep thread's is (`Lend::take_back`):
    /// joined and dropped, a builder that panicked -- a debug assertion in the
    /// checked profile, an overflow -- left a test green beside it with no
    /// forms installed. Not while that thread is already unwinding, where a
    /// second panic aborts.
    pub(super) fn join_builder(&self, h: crate::bytes::ThreadHandle<()>) {
        if let Err(p) = self.builder_joined(h) {
            raise_builders(p);
        }
    }

    /// The builder's thread waited for, holding nothing of the store's files
    /// (`unlent`), which it may be resting for: a join is made with nothing
    /// borrowed, by the upkeep thread's pass, the writer's operation or a
    /// handle's outermost read (`bounds_rest`). Inside a read's callback what
    /// that read is lent is held, and the builder's rest is a breath's.
    fn builder_joined(&self, h: crate::bytes::ThreadHandle<()>) -> std::thread::Result<()> {
        if self.understudy || self.depth_plain() >= WRITER_OP || self.outermost() {
            return self.unlent(|| thread_joined("joins a builder", h));
        }
        h.join()
    }
}

/// A builder's panic raised on the thread that joined it (`join_builder`).
#[cold]
#[inline(never)]
fn raise_builders(p: ThreadPanic) {
    if !std::thread::panicking() {
        std::panic::resume_unwind(p);
    }
}

impl Db {
    /// The guard of one of the writer's operations: see `Op`, and
    /// `WriterOp` for what this one says besides. Out of line, as it was
    /// while a pin indexed the table: inlined once the pin reached its
    /// slot by address, it moved its instructions into every caller's
    /// count (`scripts/cost.sh`, the land probe). The start is what is out
    /// of line (`op_begin`) and the guard is made here, of the handle the
    /// caller has, as `Reader::entered` makes a read's and for its reason.
    #[inline(always)]
    pub(super) fn op(&self) -> WriterOp {
        std::mem::forget(self.op_begin());
        WriterOp(&self.r)
    }

    /// `op`'s start, whose last step may be a jump (`Reader::enter_marked`).
    #[inline(never)]
    fn op_begin(&self) -> Entered<'_> {
        self.r.enter_writer()
    }

    /// The guard of a look at the store through `&self`, begun and ended as
    /// a read of the writer's handle is: a cursor of the store may stand
    /// beside it, whose slot says again at the look's end that it holds
    /// nothing, which the end of an operation that holds the store by
    /// `&mut` (`op`) has no cursor to say for.
    pub(super) fn look(&self) -> Entered<'_> {
        self.r.entered()
    }

    /// The segment work moved to a thread of its own where the options
    /// ask (`Options::publish_in_background`).
    pub(super) fn go_away(&mut self) -> Result<()> {
        if !self.opts.publish_in_background || !matches!(self.maint, MaintHome::Here(_)) {
            return Ok(());
        }
        let home = std::mem::replace(
            &mut self.maint,
            MaintHome::Away(MaintAway {
                tx: None,
                thread: None,
                handle: None,
            }),
        );
        let MaintHome::Here(mut m) = home else {
            unreachable!("checked above")
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let shared = self.shared.clone();
        let builder = shared.store_thread("supdb-maint", REFUSE_MAINT);
        let handle = self.shared.life.thread(builder, move || {
            // A panic here leaves nothing to land a seal or write a
            // manifest for the rest of the open, which is the seal
            // queue stopped: the writer's waits for room and for a
            // landing answer that (`Shared::kept_err`), where they
            // would otherwise wait for a landing nobody makes.
            let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| m.run(&rx)));
            if let Err(p) = &ran {
                let why = p
                    .downcast_ref::<&str>()
                    .map(|s| s.to_string())
                    .or_else(|| p.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "a panic".to_string());
                shared.wedge(
                    KEPT_GONE,
                    &std::io::Error::other(format!("the segment work's thread panicked: {why}")),
                );
            }
            // And the threads it had in flight are joined here, with
            // the work kept past its unwind for them: dropped with it,
            // a seal's and a merge's went on writing the directory
            // past the store's close and its lock.
            let crashed = match &ran {
                Ok(crashed) => *crashed,
                Err(_) => m.end_unwound(&rx),
            };
            if crashed {
                // SAFETY: the work is forgotten and never dropped, and
                // nothing of it runs.
                unsafe { m.give_up_dead() };
                std::mem::forget(m);
            }
            if let Err(p) = ran {
                std::panic::resume_unwind(p);
            }
        })?;
        self.maint = MaintHome::Away(MaintAway {
            tx: Some(tx),
            thread: Some(handle.thread().clone()),
            handle: Some(handle),
        });
        Ok(())
    }

    /// Which of an inline seal's phases wait to be landed -- its segments
    /// readable and not yet published, and its thread finished -- as
    /// `Maint::collect` asks on the thread of its own, which lands its
    /// seals itself.
    pub(super) fn seal_due(&mut self) -> (bool, bool) {
        match &mut self.maint {
            MaintHome::Here(m) => m.seal_phases_due(),
            MaintHome::Away(_) => (false, false),
        }
    }

    /// Whether the merge an inline flush scheduled has finished and waits
    /// to be landed; see `Maint::drain`. Not while a seal is between its
    /// phases, since the landing writes the manifest.
    pub(super) fn flush_merge_finished(&self) -> bool {
        match &self.maint {
            MaintHome::Here(m) => m.flush_merge && !m.seal_between_phases() && m.merge_finished(),
            MaintHome::Away(_) => false,
        }
    }

    /// Room in the frozen list before the next freeze, which needs it: the
    /// seals joined inline, or, where the segment work is away and the
    /// list is full, the landing of its oldest table waited for -- the
    /// writer's backpressure, as the join was. The list, and not the seal
    /// count: a table a `sync` handed without a freeze (`hand_tail`) is a
    /// seal in flight that holds no place in it, and a freeze need not
    /// wait for it.
    pub(super) fn land_seal(&mut self) -> Result<()> {
        let draining = self.draining;
        if matches!(self.maint, MaintHome::Here(_)) {
            let joined = self.with_maint(|m| m.join_seal(draining));
            return joined.or_else(|e| self.joined_past(e));
        }
        let t = std::time::Instant::now();
        let mut waited = false;
        let mut by_bytes = false;
        let mut by_pieces = false;
        // Under a cipher, from the first park to the return: the merges
        // waited for go ahead of the reads (`pager::Pager::hurry`).
        let mut hurry = None;
        // Woken at each publish of the segment work's and at a stop of
        // its queue (`Shared::room_wakers`). Entered before the first
        // look and not after it, as the other waits are: the look at the
        // frozen tables' bytes walks their census, some 85,000
        // instructions where a table is frozen, and a look made again
        // once armed was a third of the merge probe's waits.
        let shared = self.shared.clone();
        let waiting = shared.room_wakers.enter();
        // The live table, kept across the parks below whatever a landing
        // retires of the state that named it.
        let live = self.r.mem().clone();
        let mut owed = None;
        loop {
            waiting.arm();
            // A frozen table is a seal in flight, whose landing retires it,
            // or a stopped queue's: a seal that fails stops the queue
            // before it is counted out (`Maint::stop_seals`). So a full list
            // with the queue going on is waited for, and nothing else.
            self.rehold();
            let (ahead, short) = self.frozen_room(&mut owed);
            let Some(short) = short else {
                SealCounts::add(&self.shared.seal_counts.frozen_ahead[ahead], 1);
                break;
            };
            by_pieces |= short == Short::Pieces;
            by_bytes |= short == Short::Bytes;
            if self.shared.maint_err_waits() {
                if let Some(e) = self.wait_answers() {
                    return Err(e);
                }
            }
            if self.shared.seal_wedged.load(AtomicOrdering::Acquire) {
                return Err(self.keep_wedged());
            }
            hurry.get_or_insert_with(|| self.shared.pager.as_ref().map(|p| p.hurry()));
            waited = true;
            waiting.count_park();
            let floor = PiecesOwed::park(owed.as_ref(), waiting.floor());
            // Parked holding no state (`Reader::unpinned`): the landings
            // waited for retire states, and a pin held here kept each.
            // The live table is kept by `live`, the writer's own.
            self.r.unpinned(|| parked("waits for a landing", floor));
        }
        drop(waiting);
        drop(live);
        self.seal_handed = Some(std::time::Instant::now());
        if self.shared.maint_err_waits() {
            if let Some(e) = self.wait_answers() {
                return Err(e);
            }
        }
        if waited {
            let c = &self.shared.seal_counts;
            let ns = t.elapsed().as_nanos() as u64;
            if draining {
                SealCounts::add(&c.drain_wait_ns, ns);
            } else {
                SealCounts::add(&c.join_wait_ns, ns);
                SealCounts::add(&c.blocked_joins, 1);
            }
            if by_bytes {
                SealCounts::add(&c.frozen_byte_waits, 1);
                SealCounts::add(&c.frozen_byte_wait_ns, ns);
            }
            if let (true, Some(room)) = (by_pieces, &self.shared.table_pool.2) {
                room.piece_waits.fetch_add(1, AtomicOrdering::Relaxed);
                room.piece_wait_ns.fetch_add(ns, AtomicOrdering::Relaxed);
                room.piece_wait_ns_max
                    .fetch_max(ns, AtomicOrdering::Relaxed);
            }
        }
        self.rehold();
        Ok(())
    }

    /// `land_seal` inline where the join met a failure, `e`. What a landing
    /// decides stops no seal (`Maint::join_seal`), so there is room, and in a
    /// store that goes past such a failure (`goes_past`) it waits for the
    /// next commit.
    #[cold]
    #[inline(never)]
    fn joined_past(&mut self, e: std::io::Error) -> Result<()> {
        if !self.goes_past() {
            return Err(e);
        }
        self.shared.put_maint_err(e);
        Ok(())
    }

    /// Before a freeze under a `memory` stated that does not hold a seal's
    /// copy and a fresh table, each taken at what the live one shows: a table
    /// a landing has replaced, waited for until it is gone. It is in no
    /// reading of the room (`Shared::standing`), and a freeze before then
    /// stands a third table beside it, past the statement. It goes once the
    /// store's own threads are past it, which nothing here holds up; for
    /// `LET_GO_MOST` and no longer, so that no commit hangs on one of them.
    /// Not one a caller may hold: it is in the reading, and stands as long as
    /// the caller likes. Nor a seal's copy that outlived its table, which is
    /// in the reading too, and which a scan's snapshot may hold, the writer's
    /// own among them, for as long as it is not read again.
    #[cold]
    #[inline(never)]
    pub(super) fn landed_let_go(&mut self, memory: u64) {
        let t = std::time::Instant::now();
        let c = self.shared.clone();
        let c = &c.seal_counts;
        let mut waited = false;
        loop {
            self.rehold();
            let (own, st) = (self.shared.own(), self.state());
            let next = (st.mem.charge.bytes() + 2 * self.mem_bytes) as u64;
            if own.total().saturating_add(next) <= memory
                || !self.shared.landed_table_stands(st)
                || self.shared.readers.a_caller_holds()
                || t.elapsed() >= LET_GO_MOST
            {
                break;
            }
            if !waited {
                waited = true;
                SealCounts::add(&c.blocked_joins, 1);
                SealCounts::add(&c.frozen_byte_waits, 1);
            }
            // No publish says that a table has gone: looked for again.
            self.r
                .unpinned(|| parked("waits for a landed table to go", LET_GO_LOOK));
        }
        if waited {
            let ns = t.elapsed().as_nanos() as u64;
            SealCounts::add(&c.join_wait_ns, ns);
            SealCounts::add(&c.frozen_byte_wait_ns, ns);
        }
    }

    /// The tables frozen in the state the writer holds, and what the list is
    /// short of for the live one, none where it has room: fewer than
    /// `FROZEN_CAP` frozen, no more pieces than may stand (`pieces_over`),
    /// and either none, or their bytes with the live table's within
    /// `Options::frozen_bytes` and within the live table's top
    /// (`Options::room_top`), each table at what keeping it costs
    /// (`MemTable::kept_bytes`). The one definition of room for the
    /// writer's waits and its deferral; the publish that freezes holds
    /// the count alone, since the list only shrinks between this and it.
    /// `owed`: what the wait this look is of is held to for the pieces.
    pub(super) fn frozen_room(&self, owed: &mut Option<PiecesOwed>) -> (usize, Option<Short>) {
        let st = self.state();
        let ahead = st.frozen.len();
        if ahead >= FROZEN_CAP {
            return (ahead, Some(Short::Count));
        }
        if self.pieces_over(st, owed) {
            return (ahead, Some(Short::Pieces));
        }
        if ahead == 0 {
            return (ahead, None);
        }
        // The limit's figure, or the live table's top where the room gave
        // it one and that is less: the figure was taken when the others
        // were small, and beside a room in reach a second frozen table,
        // with its copy, is a fourth the room never counted. The writer
        // then waits for the front's landing, as it does by the bytes
        // (`land_seal`), and a landing that fails wakes it as any does
        // (`Shared::room_wakers`).
        let allowed = self
            .shared
            .frozen_bytes
            .load(AtomicOrdering::Relaxed)
            .min(st.mem.charge.top() as u64);
        (
            ahead,
            (Db::frozen_held(st) > allowed).then_some(Short::Bytes),
        )
    }

    /// Whether the level-0 pieces standing unmerged are more than the room
    /// allows them (`Room::pieces`) while a merge is in flight: the second
    /// condition of the writer's wait for room, in reach only. A seal adds a
    /// piece to every partition and a merge retires one partition's, and a
    /// piece standing is a file the kernel holds and a segment the heap
    /// holds, which no top makes room for: a writer that outran its merges
    /// twenty to one took the room's whole step in pieces and the tops to the
    /// floor. So past the allowance the writer waits before each seal for as
    /// long as the merges take over the pieces a seal adds, and goes at their
    /// pace: a merge gives back the pieces of many seals at its landing
    /// alone, and waited for there it was all of it the one commit's. That is
    /// by the clock, and what bounds the pieces is not: past what two merges
    /// more give back, the writer waits until the merges have taken as many
    /// as its seal adds, and the pieces standing rise no further however many
    /// the partitions (`PiecesOwed`). Not where no merge is in flight or due
    /// (`pieces_past`): pieces under every partition's trigger are retired by
    /// nobody, and the writer goes on, as it does where the device has no room
    /// for a merge. One load and a compare where the
    /// store's segments, pieces and partitions together, are within the
    /// allowance, which is every store out of reach of its room.
    #[inline]
    pub(super) fn pieces_over(&self, st: &State, owed: &mut Option<PiecesOwed>) -> bool {
        match &self.shared.table_pool.2 {
            Some(room) => {
                let allow = match owed {
                    Some(o) => o.allow,
                    None => room.piece_allow.load(AtomicOrdering::Relaxed),
                };
                st.segs.len() > allow && self.pieces_past(st, room, allow, owed)
            }
            None => false,
        }
    }

    #[cold]
    #[inline(never)]
    pub(super) fn pieces_past(
        &self,
        st: &State,
        room: &Room,
        allow: usize,
        owed: &mut Option<PiecesOwed>,
    ) -> bool {
        let pieces = pieces_standing(&st.segs);
        if pieces <= allow {
            return false;
        }
        let put_off = self.shared.merges_put_off.load(AtomicOrdering::Relaxed);
        let owed = owed.get_or_insert_with(|| {
            let piece_ns = room.piece_ns();
            #[cfg(feature = "testing")]
            let piece_ns = self
                .opts
                .inject()
                .and_then(|i| i.piece_ns())
                .unwrap_or(piece_ns);
            PiecesOwed {
                put_off,
                ..room.owed(allow, pieces, st.frozen.len(), piece_ns, self.seal_handed)
            }
        });
        // Nor for a merge behind one the device had no room for in the wait:
        // that one gave no piece back, and the next range due has its merge in
        // flight at once, refused as it was, for as long as the device is full
        // and a range is due.
        if owed.paid(pieces, st.frozen.len()) || owed.put_off != put_off {
            return false;
        }
        if self.shared.in_merge.load(AtomicOrdering::Acquire) > 0 {
            return true;
        }
        // No merge in flight, and one is due: more pieces than every
        // partition can hold under the trigger, so some partition is at
        // it, which the segment work answers in the plan it makes once it
        // has landed the seals it holds. Waited for while it holds one or
        // owes that plan: the plan walks the pieces, seconds of it with
        // thousands standing, and a writer that took the landing for its
        // answer handed a seal into every such gap. With no seal in its
        // hands and the plan made, none may have been: a settle's landing,
        // and one in a stretch that is only written, leave the rest to the
        // next seal's, which is the one this wait holds. So the writer asks,
        // and a merge that is due and not started then is one the segment
        // work has refused or cannot make, and the writer goes on.
        let parts = (st.segs.len() - pieces).max(1);
        let due = pieces > self.opts.l0_trigger.saturating_sub(1).saturating_mul(parts);
        due && self.opts.compact()
            && (self.shared.in_seal.load(AtomicOrdering::Acquire) > 0
                || room.plan_owed.load(AtomicOrdering::Acquire)
                || self.plan_asked(room, owed))
    }

    /// Whether a plan this wait asks for is still to be made: asked for here
    /// with none in flight, once for each merge landed since it began.
    fn plan_asked(&self, room: &Room, owed: &mut PiecesOwed) -> bool {
        if room.plan_asked.load(AtomicOrdering::Acquire) {
            return true;
        }
        let landed = self.shared.seal_counts.merges.load(AtomicOrdering::Acquire);
        // A merge the answer started is looked for once more: it may have
        // begun, and landed, since this look read the merges in flight.
        if owed.asked == Some(landed) {
            return self.shared.in_merge.load(AtomicOrdering::Acquire) > 0;
        }
        let MaintHome::Away(away) = &self.maint else {
            return false;
        };
        owed.asked = Some(landed);
        room.plan_asked.store(true, AtomicOrdering::Release);
        room.plan_asks.fetch_add(1, AtomicOrdering::Relaxed);
        let handed = away.hand(MaintJob::Plan);
        if !handed {
            room.plan_asked.store(false, AtomicOrdering::Release);
        }
        handed
    }

    /// What `Options::frozen_bytes` is held against: the frozen tables'
    /// bytes with the live table's, each at what keeping it costs.
    pub(super) fn frozen_held(st: &State) -> u64 {
        st.frozen
            .iter()
            .fold(st.mem.kept_bytes(), |b, t| b.saturating_add(t.kept_bytes()))
    }

    /// A seal's thread, named, so that the door knows the thread for the
    /// store's (`vault::counted`). A thread the system refuses is the
    /// error, the job dropped with it.
    ///
    /// Never inlined: the name is made and handed to the thread once a
    /// spawn, and inlined through `hand_seal` into `seal_table` the named
    /// spawn took registers from the seal's own code, which spilled around
    /// the job's captures (`seal_table` +98 instructions over the `land`
    /// probe's eight seals, read by instruction). The job comes boxed,
    /// where it is built: taken by value, a spawn out of line copied its
    /// captures at every seal.
    #[inline(never)]
    pub(super) fn spawn_seal(shared: &Shared, job: SealThread) -> Result<SealHandle> {
        let builder = shared.store_thread("supdb-seal", REFUSE_SEAL);
        shared
            .life
            .thread(builder, job)
            .map_err(|e| vault::context(e, "a seal's thread"))
    }

    /// A merge's thread, named as a seal's is (`Db::spawn_seal`), and out
    /// of line for the same reason: inlined into `Maint::start_compact`,
    /// the named spawn took that function's registers around the job's
    /// captures. The job comes boxed, where it is built.
    #[inline(never)]
    pub(super) fn spawn_merge(shared: &Shared, job: MergeThread) -> Result<MergeHandle> {
        let builder = shared.store_thread("supdb-merge", REFUSE_MERGE);
        shared
            .life
            .thread(builder, job)
            .map_err(|e| vault::context(e, "a merge's thread"))
    }

    /// A seal's work started on a thread of its own and handed to the
    /// segment work to land, with the table it writes out -- frozen, or
    /// handed live -- for the landing to retire, and the WAL and the temp
    /// name its landing retires. The job names its segments through
    /// `SealReadable` once they are in place, and the segment work lands
    /// them then; the job's return is its fsyncs done, and the manifest
    /// waits for that. The seal joins the queue behind whatever is in
    /// flight, and is landed in its turn.
    ///
    /// A seal whose thread the system refuses is a step of the seal that
    /// failed: nothing is handed or counted, the seal queue stops, and the
    /// failure is kept (`seal_unstarted`). The table stays where the
    /// caller left it, frozen or live, for the reads, and the log or the
    /// run's file holds its writes for the reopen: a seal after it would
    /// land out of its order and a manifest cover writes no segment holds.
    pub(super) fn hand_seal(
        &mut self,
        job: impl FnOnce(&SealReadable) -> Result<Vec<String>> + Send + 'static,
        table: std::sync::Arc<MemTable>,
        wal: Vec<PathBuf>,
        tmp: Option<PathBuf>,
        awaits_writer: bool,
    ) -> Result<std::sync::Arc<SealReadable>> {
        let draining = self.draining;
        // The writer's ask that lands such a job durable is a drain's
        // (`MaintAsk::Drain`), which only a draining writer sends after it.
        debug_assert!(
            !awaits_writer || draining,
            "a seal that awaits the writer's word handed outside a drain"
        );
        let wake = match &self.maint {
            MaintHome::Away(a) => a.thread.clone(),
            MaintHome::Here(_) => None,
        };
        let readable = std::sync::Arc::new(SealReadable {
            names: std::sync::OnceLock::new(),
            facts: std::sync::OnceLock::new(),
            blocks_sum: Default::default(),
            synced: std::sync::atomic::AtomicBool::new(false),
            wake,
            ended: std::sync::atomic::AtomicBool::new(false),
        });
        let signal = readable.clone();
        let theirs = readable.clone();
        let end = SealEnd {
            readable: readable.clone(),
            shared: self.shared.clone(),
        };
        let thread: SealThread = Box::new(move || {
            // Dropped after the job's return or through its unwind.
            let _end = end;
            job(&signal)
        });
        let handle = match Db::spawn_seal(&self.shared, thread) {
            Ok(h) => h,
            Err(e) => return Err(self.seal_unstarted(&e)),
        };
        let job = SealJob {
            handle,
            readable,
            opened: None,
            copied: Vec::new(),
            landed: false,
            table: Some(table),
            wal,
            tmp,
            draining,
            awaits_writer,
            early: false,
            early_hint: std::mem::take(&mut self.hand_early),
            early_due: draining && self.answers_unsynced(),
            wal_unsynced: self.log_unsynced() || !self.loose_wals.is_empty(),
        };
        // Counted before it is sent, so the count never reads zero with a
        // seal in flight.
        self.shared.in_seal.fetch_add(1, AtomicOrdering::AcqRel);
        match &mut self.maint {
            MaintHome::Here(m) => m.sealing.push_back(job),
            MaintHome::Away(a) => {
                a.hand(MaintJob::Seal(job));
            }
        }
        Ok(theirs)
    }

    /// The seal queue stopped at a seal that could not be started
    /// (`hand_seal`), and the kept failure answered.
    #[cold]
    #[inline(never)]
    pub(super) fn seal_unstarted(&mut self, e: &std::io::Error) -> std::io::Error {
        self.shared.wedge(KEPT_SEAL, e);
        self.keep_wedged()
    }

    /// `ask` answered by the segment work, inline or on its thread, and
    /// the writer's held state moved to what it published: the ask's own answer,
    /// and nothing of a failure that waits for a commit.
    pub(super) fn maint_asked(&mut self, ask: MaintAsk) -> Result<()> {
        let rx = match &mut self.maint {
            MaintHome::Here(_) => return self.with_maint(|m| m.answer(ask)),
            MaintHome::Away(a) => {
                let (tx, rx) = std::sync::mpsc::channel();
                a.hand(MaintJob::Ask(ask, tx));
                rx
            }
        };
        let answered = self
            .r
            .unlent(|| {
                pager::holds_nothing("waits for the segment work's answer");
                rx.recv()
            })
            .unwrap_or_else(|_| Err(internal("the store's segment work has stopped")));
        self.rehold();
        answered
    }

    /// `maint_asked` for a call that answers as a commit does: with a failure
    /// that waited for one as well, where the segment work has a thread of its
    /// own, whose wait for the answer may have been for that.
    pub(super) fn maint_request(&mut self, ask: MaintAsk) -> Result<()> {
        let answered = self.maint_asked(ask);
        let waited = match self.maint {
            MaintHome::Here(_) => None,
            MaintHome::Away(_) => self.shared.take_maint_err(),
        };
        let met = match (answered, waited) {
            (Ok(()), None) => return Ok(()),
            (Ok(()), Some(e)) | (Err(e), None) => e,
            (Err(e), Some(waited)) => told_beside(e, &waited),
        };
        Err(self.heard(met))
    }

    /// `f` run on the store's segment work, inline: the state the writer's
    /// operation holds moved to whatever `f` published, as the writer's
    /// own publishes move it.
    ///
    /// A failed sync or barrier `f` met is kept there, before the writer
    /// drives the work again (`Maint::post`, on its own thread).
    ///
    /// The writer's own operation holds nothing of the cache meanwhile, as
    /// it holds nothing while it waits for the work on its thread: what `f`
    /// reads it reads under the work's slot, and each of its waits says
    /// that that one holds nothing, not this one.
    pub(super) fn with_maint<T>(&mut self, f: impl FnOnce(&mut Maint) -> Result<T>) -> Result<T> {
        let MaintHome::Here(m) = &mut self.maint else {
            unreachable!("the segment work is inline where the writer drives it")
        };
        let waits = self.r.unlend();
        let op = m.op();
        let out = f(m);
        if let Err(e) = &out {
            m.keep_sync_failure(e);
        }
        drop((op, waits));
        if !self.r.held.load(AtomicOrdering::Relaxed).is_null() {
            let p = self.shared.state.load(AtomicOrdering::Acquire);
            self.r.held.store(p, AtomicOrdering::Relaxed);
        }
        out
    }

    /// Nanoseconds spent in what a commit does past its log, in landing
    /// seals, and in landing merges.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn phase_ns(&self) -> (u64, u64, u64) {
        let c = &self.shared.seal_counts;
        (
            self.phase_ns[0],
            c.seal_ns.load(AtomicOrdering::Relaxed),
            c.merge_ns.load(AtomicOrdering::Relaxed),
        )
    }

    /// The seal phase decomposed; see `SealWaits`.
    #[doc(hidden)]
    pub fn seal_waits(&self) -> SealWaits {
        SealWaits {
            ords_owed: self.shared.ords.len() as u64,
            ords_refused: self.shared.ords.refused.load(AtomicOrdering::Relaxed),
            ..self.shared.seal_counts.waits()
        }
    }

    /// Tables a `sync` handed to a seal without a freeze, replaced by the
    /// writer's next write and by the landing respectively; for a test
    /// that asserts which order it reached.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn tail_swaps(&self) -> (u64, u64) {
        let c = &self.shared.seal_counts;
        (
            c.tail_by_writer.load(AtomicOrdering::Relaxed),
            c.tail_by_landing.load(AtomicOrdering::Relaxed),
        )
    }

    /// A test's: whether the live table takes no more writes: one a `sync`
    /// handed to a seal without a freeze and not yet replaced, or a run's that
    /// is to be closed first (`Db::mem_handed`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn table_handed(&self) -> bool {
        self.mem_handed.is_some()
    }

    /// The frozen tables the store holds, each a seal in flight; for a
    /// test that asserts how many the writer froze into room.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn frozen_tables(&self) -> usize {
        let _op = self.look();
        self.state().frozen.len()
    }

    /// The bytes every handle's block tables stand in now, and the
    /// caller's handles claimed with none (`Reader::tables_refused`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn tables_held(&self) -> (u64, u64) {
        (
            self.shared.own().block_tables.load(AtomicOrdering::Relaxed),
            self.shared.tables_refusals.load(AtomicOrdering::Relaxed),
        )
    }

    /// A test's: the bytes `Options::frozen_bytes` is held against as the
    /// store stands, the frozen tables' with the live table's, and the
    /// bound as resolved against the memory limit last read.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn frozen_bytes_held(&self) -> (u64, u64) {
        let _op = self.look();
        (
            Db::frozen_held(self.state()),
            self.shared.frozen_bytes.load(AtomicOrdering::Relaxed),
        )
    }

    /// A test's: `hold_seal_landing(false)` from a thread of its own once
    /// the writer has taken the segment work's error
    /// (`put_segment_work_err`) and a moment more, for a test whose writer
    /// meets that error while it waits on the seals the hold keeps.
    /// Whether the writer took it: the thread has an end where it did
    /// not, letting the seals go after half a minute and answering
    /// `false`, since the writer it would release waits on those seals
    /// for as long as they are held, and a store that never takes the
    /// error parked the writer and the test for ever.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn release_seal_landing_once_taken(&self) -> std::thread::JoinHandle<bool> {
        let shared = self.shared.clone();
        std::thread::spawn(move || {
            // Polled every millisecond, half a minute's polls at most, each
            // sleeping before it looks: every line of the poll is taken at
            // its first look, whether the writer took the error before it or
            // after, so no line of the seam is a schedule's (`cover`).
            let taken = (0..30_000).any(|_| {
                std::thread::sleep(std::time::Duration::from_millis(1));
                shared.maint_err.load(AtomicOrdering::Acquire).is_null()
            });
            std::thread::sleep(std::time::Duration::from_millis(200));
            shared
                .seal_hold
                .fetch_and(!SEAL_HOLD_LANDING, AtomicOrdering::AcqRel);
            taken
        })
    }

    /// A test's: `hold_seal_durable(false)` and `hold_seal_sync(false)`
    /// after `after`, from a thread of its own, for a test whose thread is
    /// the writer waiting on the seal a hold keeps, or would be were a call
    /// to be answered under the hold not answered: let go, the test fails at
    /// its assertion.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn release_seal_after(&self, after: std::time::Duration) -> std::thread::JoinHandle<()> {
        let shared = self.shared.clone();
        std::thread::spawn(move || {
            std::thread::sleep(after);
            shared.seal_hold.fetch_and(
                !(SEAL_HOLD_DURABLE | SEAL_HOLD_SYNC),
                AtomicOrdering::AcqRel,
            );
        })
    }

    /// Pieces a range's landing promoted by link into a partitioned store,
    /// and of them the ones cut open-ended against fences a landing since
    /// closed, promoted on their keys (`Maint::promote_ranges`); for a test
    /// that asserts the arm was reached.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn promotions(&self) -> (u64, u64) {
        let c = &self.shared.seal_counts;
        (
            c.promoted.load(AtomicOrdering::Relaxed),
            c.promoted_open.load(AtomicOrdering::Relaxed),
        )
    }

    /// Partitions that held no key and gave their range to a neighbour, or
    /// to one another (`Maint::fold_ranges`), since the open; for a test
    /// that asserts the arm was reached or was not.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn ranges_given(&self) -> u64 {
        let c = &self.shared.seal_counts;
        c.ranges_given.load(AtomicOrdering::Relaxed)
    }

    /// A test's: how many of the words kept for the stride files a build
    /// of this process left on disk (`Shared::z_left_seals`) name a live
    /// partition's form file -- each such partition's until the attach that
    /// installs its file takes it, and none after.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn zpage_left_seals(&self) -> usize {
        self.await_landing();
        let names: std::collections::HashSet<String> = {
            let _op = self.look();
            self.segs()
                .iter()
                .filter(|s| s.level > 0)
                .filter_map(|s| zfile::zpg_name_for(&s.name))
                .collect()
        };
        self.shared
            .z_left_seals
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .keys()
            .filter(|n| names.contains(*n))
            .count()
    }

    /// A test's: the words kept for stride files a build of this process
    /// left on disk (`Shared::z_left_seals`), a live partition's or not --
    /// what the record holds, of which `zpage_left_seals` counts the live.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn zpage_left_seals_held(&self) -> usize {
        self.shared
            .z_left_seals
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }

    /// A test's: words kept under `names` as a build of this process keeps
    /// them for the stride files it leaves on disk (`Shared::z_left_seals`):
    /// a name no live partition has stands for a file whose partition a
    /// merge retired before the attach that would have taken its word.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn zpage_leave_seals(&self, names: &[String]) {
        let mut seals = self
            .shared
            .z_left_seals
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for n in names {
            seals.insert(n.clone(), 0);
        }
    }

    /// A test's: the reason each live partition's segment keeps for not
    /// having been built in the stride form (`Seg::z_stride_no`), in key
    /// order: none where a build made its stride file or none has asked, a
    /// `zfile::StrideNo` code otherwise, one more than the reason's slot in
    /// `ZCounts::stride_declines`. A build at a merge's output finish says
    /// so at the attach that installs its file, the output's segment not
    /// live while it built (`Maint::z_finish_stride`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn zpage_stride_nos(&self) -> Vec<u8> {
        self.await_landing();
        let _op = self.look();
        self.segs()
            .iter()
            .filter(|s| s.level > 0)
            .map(|s| s.z_stride_no.load(AtomicOrdering::Relaxed))
            .collect()
    }

    /// A test's: the raw footprint of the live partitions a stride file
    /// serves, their hash and record regions summed (`Seg::foot`) -- what
    /// E2's footprint counts whole for them (`ZCounts::footprint_held`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn zpage_stride_foot(&self) -> u64 {
        self.await_landing();
        let _op = self.look();
        self.segs()
            .iter()
            .filter(|s| s.level > 0 && s.z.get().is_some_and(|z| z.is_stride()))
            .map(|s| {
                let (h, r) = s.foot();
                h.saturating_add(r)
            })
            .sum()
    }

    /// The segments listed for the next point read to put back
    /// (`Shared::near`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn near_listed(&self) -> usize {
        self.shared.near().len()
    }

    /// How many of those are alive: what the state has and what replaced
    /// ones hold until they are freed.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn near_alive(&self) -> usize {
        let near = self.shared.near();
        near.iter().filter(|s| s.strong_count() > 0).count()
    }

    /// The store's partitions in key order, each as its fences, its
    /// file's bytes and its keys: what a test holds the cuts to, wherever
    /// the store keeps its files and whatever the directory names them.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn partition_ranges(&self) -> Vec<PartitionRange> {
        self.await_landing();
        let _op = self.look();
        self.segs()
            .iter()
            .filter(|s| s.level > 0)
            .map(|s| PartitionRange {
                lo: s.lo.clone(),
                hi: s.hi.clone(),
                bytes: vault::len(self.dir.join(&s.name)).unwrap_or(0),
                keys: s.blob.keys(),
            })
            .collect()
    }

    /// The segments, and the tables on their way to being one, once the
    /// segment of a flush already answered is among them (`Db::flush`).
    pub fn segments(&self) -> usize {
        self.await_landing();
        let _op = self.look();
        // The segments and the seals in flight from one state: the frozen
        // table stands for the segment its seal has not yet published, and
        // so does a table a `sync` handed without a freeze (`hand_tail`)
        // for as long as it is the live one; the publish that lands a
        // seal's segments retires its table in the same state. Counting
        // the seals by `in_seal` instead counted a landed seal twice for
        // as long as its fsyncs ran.
        let st = self.state();
        let handed = self
            .mem_handed
            .as_ref()
            .is_some_and(|h| std::sync::Arc::ptr_eq(&st.mem, h));
        st.segs.len() + st.frozen.len() + usize::from(handed)
    }

    /// A test's: while `on`, every seal thread waits before its
    /// job ends -- its segments synced and published to readers, no
    /// manifest naming them yet -- so a test can hold the store in that
    /// window and ask what lands in it. A `settle`, a `flush` or the next
    /// seal waits for the release, so the caller lifts it before any of
    /// those.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn hold_seal_durable(&self, on: bool) {
        self.set_seal_hold(SEAL_HOLD_DURABLE, on);
    }

    /// A test's: while `on`, every seal thread waits with its segments in
    /// place under their names, before any of them is synced or readable:
    /// the table still answers, and a failure armed for the sync
    /// (`fail_next_seal_sync`) is met once the hold is lifted. Lifted
    /// before a `settle`, a `flush` or the next seal, as
    /// `hold_seal_durable` is.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn hold_seal_sync(&self, on: bool) {
        self.set_seal_hold(SEAL_HOLD_SYNC, on);
    }

    /// A test's: while `on`, the segment work's own turn (`Maint::collect`)
    /// waits once a seal's landing there has failed, the seal counted out
    /// of those in flight and the turn's rest to come, so a test can call
    /// the store in that window. The failure is kept and posted for the
    /// writer's next commit before the wait.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn hold_failed_seal_collect(&self, on: bool) {
        self.set_seal_hold(SEAL_HOLD_FAILED, on);
    }

    /// A presync a test armed (`Shared::presync_seam`): held while the
    /// hold is on, saying it waits (`PRESYNC_WAITING`), then the injected
    /// failure if one is armed,
    /// taken once, or the fdatasync: a store whose queue the failure
    /// stopped still closes runs while its frozen list has room, and their
    /// presyncs sync.
    #[cold]
    #[inline(never)]
    pub(super) fn seamed_presync(
        shared: &Shared,
        f: &mut vault::Watch,
        upto: u64,
    ) -> std::io::Result<()> {
        if shared.presync_seam.load(AtomicOrdering::Acquire) & PRESYNC_HOLD != 0 {
            shared
                .presync_seam
                .fetch_or(PRESYNC_WAITING, AtomicOrdering::AcqRel);
            while shared.presync_seam.load(AtomicOrdering::Acquire) & PRESYNC_HOLD != 0 {
                std::thread::park_timeout(MAINT_LAND_POLL);
            }
            shared
                .presync_seam
                .fetch_and(!PRESYNC_WAITING, AtomicOrdering::AcqRel);
        }
        if shared
            .presync_seam
            .fetch_and(!PRESYNC_FAIL, AtomicOrdering::AcqRel)
            & PRESYNC_FAIL
            != 0
        {
            Db::injected_presync(shared, f, upto)
        } else {
            f.sync_data()
        }
    }

    /// A test's injected presync failure: the run's file and its length
    /// recorded (`failed_presync_extent`), and the error a failed
    /// fdatasync would answer.
    #[cold]
    pub(super) fn injected_presync(
        shared: &Shared,
        f: &mut vault::Watch,
        upto: u64,
    ) -> std::io::Result<()> {
        let ino = f.ino().unwrap_or(0);
        *shared
            .failed_presync
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some((ino, upto));
        // Left on the run's file as a real failure leaves it, for every
        // other description opened before (`vault::Watch::mark_failed_here`).
        f.mark_failed_here();
        Err(std::io::Error::other("the records' sync failed (injected)"))
    }

    /// A test's: of this store's blocks at `site`, the next `after` made
    /// and the `times` after them refused, as the kernel refuses a mapping
    /// with memory free (`blocks::Refusal`); nothing refused from then on.
    /// The store's own: no other store of the process meets it.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn refuse_blocks(&self, site: BlockSite, after: u64, times: u64) {
        let (roles, ways) = site.masks();
        if let Some(pool) = &self.shared.table_pool.0 {
            pool.refusal.arm(roles, ways, after, times);
        }
    }

    /// A test's: what the store counts itself holding of the memory, by
    /// owner (`StoreBytes`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn own_bytes(&self) -> Vec<(&'static str, u64)> {
        self.shared.own().by_owner().to_vec()
    }

    /// A test's: the makings of this store's blocks refused so far
    /// (`refuse_blocks`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn blocks_refused(&self) -> usize {
        self.shared
            .table_pool
            .0
            .as_ref()
            .map_or(0, |p| p.refusal.refused())
    }

    /// A test's: a reading of the seals' copies standing, their bytes with
    /// an early flush's segments' (`LandingCopy`) and
    /// their count (`CopyCharge`), that outlives the store: zero and zero
    /// once every table that held a copy is freed, the store's close
    /// included.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn copies_watch(&self) -> Box<dyn Fn() -> (u64, u64) + Send> {
        let room = self.shared.table_pool.2.clone();
        Box::new(move || {
            room.as_ref().map_or((0, 0), |r| {
                (
                    r.copies.load(AtomicOrdering::Relaxed) as u64,
                    r.copies_n.load(AtomicOrdering::Relaxed) as u64,
                )
            })
        })
    }

    /// A test's: whether a read may ask, or has asked, for the segments of a
    /// flush answered early (`Reader::ask_copy`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn copy_ask_open(&self) -> bool {
        self.shared.read_asks.load(AtomicOrdering::Acquire) & COPY_BITS != COPY_SHUT
    }

    /// A test's: the next seal's directory fsync for its names
    /// fails, its segments in place and published to nobody.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn fail_next_seal_dir_sync(&self) {
        self.shared
            .fail_seal_dir_sync
            .store(true, AtomicOrdering::Release);
    }

    /// A test's: a seal thread's next step that makes its segments durable
    /// fails, and with it the seal: nothing of it is published.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn fail_next_seal_sync(&self) {
        self.shared
            .fail_seal_sync
            .store(true, AtomicOrdering::Release);
    }

    /// A test's: with `on`, record from now, for `dir` and every file
    /// under it, every directory fsync that returned, every file fsync
    /// through the door's recorded calls that returned (`sync_file`,
    /// `sync_slot`), every open of a manifest slot for writing and the
    /// open's own reads, in the order they were made, each with its path;
    /// the record for `dir` so far. Off, the record returned and dropped:
    /// a test asks it off once it has read, so the record holds the calls
    /// on the directories of the tests reading it and nothing else. What
    /// an open made durable before the slot it writes, read from the calls
    /// themselves and not from the open's word for them
    /// (`open_synced_files`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn trace_dir_io(dir: &Path, on: bool) -> Vec<(&'static str, PathBuf)> {
        vault::trace_io(dir, on)
    }

    /// A test's: beside the record `trace_dir_io` keeps for `dir`, the
    /// descriptor each slot file was read through at an open (`read_slot`)
    /// and the one each slot fdatasync was made through (`sync_slot`): the
    /// call, the file's path in the filesystem, the descriptor's number and
    /// its open file description's offset, in order.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn trace_slot_descriptors(dir: &Path) -> Vec<(&'static str, PathBuf, i32, u64)> {
        vault::traced_descriptors(dir)
    }

    /// A test's: beside the record `trace_dir_io` keeps for `dir`, every
    /// fdatasync of the store's log files -- the live file's and a loose
    /// one's -- that returned, recorded where it was issued, after the call
    /// and not from the engine's bookkeeping, with the bytes the file held
    /// as it was issued, in order.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn traced_log_syncs(dir: &Path) -> Vec<(PathBuf, u64)> {
        // Beside the descriptors, under the call's own name, the length
        // where an offset would be (`vault::note_synced`).
        Db::trace_slot_descriptors(dir)
            .into_iter()
            .filter(|r| r.0 == "fdatasync")
            .map(|r| (r.1, r.3))
            .collect()
    }

    /// A test's: the files the open that made this store fsynced, the
    /// directory as `.`, in the order the fsyncs returned
    /// (`Shared::open_synced`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn open_synced_files(&self) -> Vec<String> {
        self.shared.open_synced.clone()
    }

    /// A test's: the live log's next write hands the file the first
    /// `after` bytes of what it writes and then fails, as a device error
    /// part way through the write would; at zero, a write that failed
    /// whole. The commit that makes the write answers the error.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn fail_next_wal_write(&mut self, after: usize) {
        self.wal.fail_next = Some(after);
    }

    /// A test's: the failure `fail_next_wal_write` armed, disarmed where
    /// no write of the log has taken it -- a commit whose batch went to an
    /// ordered run's file, or stayed held. Whether it was still armed:
    /// false says a write took it, the commit's own or one made behind
    /// the commit.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn fail_no_wal_write(&mut self) -> bool {
        self.wal.fail_next.take().is_some()
    }

    /// A test's: under a cipher, the live log's next record fails to
    /// seal, as a commit too large for one record would, and nothing of
    /// it is written. The commit that makes the write answers the error.
    #[cfg(feature = "cipher")]
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn fail_next_wal_seal(&mut self) {
        self.wal.fail_next = Some(SEAL_FAILS);
    }

    /// A test's: the next cut of a failed write's bytes back off the live
    /// log fails, as an ftruncate the device refused would.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn fail_next_wal_cut(&mut self) {
        self.wal.fail_cut = true;
    }

    /// A test's: the next fdatasync of the live log fails, and the frames
    /// it was to cover are lost, as Linux loses pages whose writeback
    /// failed and marks them clean: zeroed in the file (`Wal::lose_unsynced`),
    /// so a copy of the store is what a power cut after a later sync that
    /// succeeded leaves. The error is of the kind a writeback that ran
    /// out of space reports (`ErrorKind::StorageFull`), so a test can see
    /// the kind carried to every answer after it.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn fail_next_wal_sync(&mut self) {
        self.fail_log_sync |= FAIL_SYNC_LIVE;
    }

    /// A test's: `f` called on the writer's thread before every fdatasync
    /// of the live log file a sync by policy makes (`Db::sync_wal`), with
    /// the store as it stands there: this sync's writes made, the files
    /// before the live one synced, and nothing of the live file's frames
    /// behind a sync. The writer waits for it to return, so a test holds a
    /// commit between its write of the log and its sync for as long as the
    /// call takes, and reads or lets go from inside it what it means to
    /// have happen there. `None` stops it.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn watch_log_sync(&mut self, f: Option<LogSyncWatch>) {
        if f.is_some() {
            self.fail_log_sync |= WATCH_SYNC_LIVE;
        } else {
            self.fail_log_sync &= !WATCH_SYNC_LIVE;
        }
        self.log_sync_watch = f;
    }

    /// A test's: from `on`, record every fdatasync of a log file that
    /// answers `Ok` -- the live file's, a loose file's, a recycled file's
    /// pre-write -- with the file's length when it was issued, and every
    /// rewrite of a live file's header as chained, in order; off, record
    /// nothing and forget what was recorded. What a power cut keeps of
    /// a log file this life is at least what its last recorded sync
    /// covered, and a header rewritten after its file's last sync may be
    /// lost (`wal_syncs_traced`). A trace begins with the fdatasyncs the
    /// open made of the log: of each file it replayed, and of the live
    /// file where it cut a torn tail off it.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn trace_wal_syncs(&mut self, on: bool) {
        self.wal_trace = on.then(|| {
            self.wal_opened
                .iter()
                .map(|(p, len)| (p.clone(), Some(*len)))
                .collect()
        });
    }

    /// A test's: what `trace_wal_syncs` recorded, each with the file's
    /// real path: `Some(len)` an fdatasync that covered `len` bytes,
    /// `None` the header's kind rewritten chained.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn wal_syncs_traced(&self) -> Vec<(PathBuf, Option<u64>)> {
        self.wal_trace.clone().unwrap_or_default()
    }

    /// A test's: while `on`, the segment work waits ahead of the slot that
    /// names a landed seal's segments, as a slow device's sync holds it.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn hold_landing_slot(&self, on: bool) {
        self.set_seal_hold(SEAL_HOLD_SLOT, on);
    }

    /// A test's: while `on`, a slot a buffered drain leaves owed its
    /// fdatasync waits before that
    /// fdatasync, so the instant after the drain's answer can be copied;
    /// and each slot left owed while it is on is counted until a synced
    /// publish supersedes it (`owed_slots_held`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn hold_owed_slot(&self, on: bool) {
        self.set_seal_hold(SEAL_HOLD_OWED_SLOT, on);
    }

    /// A test's: while `on`, the ordered indexes the store writes behind
    /// their landings (`Options::ords_behind`) wait in memory, the segment
    /// work with them, so that what a crash finds without them can be
    /// looked at. A settle, a checkpoint and the close wait for the release.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn hold_ords_behind(&self, on: bool) {
        self.set_seal_hold(SEAL_HOLD_ORDS, on);
    }

    /// A test's: how many slots drains left owed their fdatasync while
    /// `hold_owed_slot` was on that no synced publish has superseded
    /// since -- a merge the drain joins publishes one before the answer.
    /// The slots a power cut may still take.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn owed_slots_held(&self) -> u64 {
        self.shared.owed_slots_held.load(AtomicOrdering::Acquire)
    }

    /// A test's: the next manifest slot write the segment work makes while
    /// a drain's slot is still owed its fdatasync writes the first half of
    /// its image and fails, as a device out of space part way would.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn tear_next_slot_write(&self) {
        self.shared.tear_slot.store(true, AtomicOrdering::Release);
    }

    /// A test's: the next fdatasync of a manifest slot the segment work
    /// makes -- a publish's own, or a drain's owed one -- fails, as a
    /// device error would.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn fail_next_slot_sync(&self) {
        self.shared
            .fail_slot_sync
            .store(true, AtomicOrdering::Release);
    }

    /// A test's: `f` called before every manifest slot write the segment
    /// work makes, with the slot it goes to and the sequences each slot
    /// file's last fdatasync covered, so a test can build what a power cut
    /// during the write leaves. `None` stops it.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn watch_slot_writes(&self, f: Option<SlotWatch>) {
        let on = f.is_some();
        *self
            .shared
            .slot_watch
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = f;
        if on {
            self.shared
                .slot_watching
                .fetch_or(SLOT_TOLD_TEST, AtomicOrdering::AcqRel);
        } else {
            self.shared
                .slot_watching
                .fetch_and(!SLOT_TOLD_TEST, AtomicOrdering::AcqRel);
        }
    }

    /// A test's: the next fdatasync of a log file a loose rotation closed
    /// (`Db::sync_wal`) fails.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn fail_next_loose_wal_sync(&mut self) {
        self.fail_log_sync |= FAIL_SYNC_LOOSE;
    }

    /// A test's: the write that chains the live file's header, once nothing
    /// before the file is loose (`Db::sync_wal`), is refused. Apart from a
    /// write of the log's frames (`fail_next_wal_write`), which is put back.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn fail_next_wal_header(&mut self) {
        self.fail_log_sync |= FAIL_CHAIN;
    }

    /// A test's: the next loose rotation is refused the handle it keeps of
    /// the file it closes (`Db::rotate_wal`), as at the process's limit of
    /// open files.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn fail_next_loose_wal_handle(&mut self) {
        self.fail_log_sync |= FAIL_KEEP_LOOSE;
    }

    /// A test's: under a cipher, the record at `record` (from 0) among the
    /// records of the live log's next sealed write fails to be written,
    /// those before it on the file, as a write refused part way through a
    /// commit sealed as several records would be (`log_records_at_most`).
    #[cfg(feature = "cipher")]
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn fail_wal_record(&mut self, record: usize) {
        self.wal.fail_record = Some(record);
    }

    /// A test's: the most plaintext a sealed log record of the live log
    /// file holds (`Wal::write_sealed`), so that a write past it is sealed
    /// as several records as one past 4 GiB is.
    #[cfg(feature = "cipher")]
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn log_records_at_most(&mut self, bytes: usize) {
        self.wal.record_max = bytes.clamp(1, RECORD_MAX);
    }

    /// A test's: the next fsync of the directory a rotation owes its new
    /// log file (`Db::wal_dir_barrier`) fails.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn fail_next_wal_dir_sync(&mut self) {
        self.fail_log_sync |= FAIL_SYNC_DIR;
    }

    /// A test's: the next guarding of the names a failed directory barrier
    /// was for fails at its first link (`link`) or at the directory's
    /// fsync after the links, and the store keeps the failure
    /// (`Db::guard_names`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn fail_next_dir_guard(&mut self, link: bool) {
        self.fail_guard = if link {
            GUARD_FAIL_LINK
        } else {
            GUARD_FAIL_SYNC
        };
    }

    /// A test's: at the next guarding of the names a failed directory
    /// barrier was for, each loose log file and loose run's temp name, the
    /// names a landing retires, is taken away
    /// before its link: retired as a landing retires it (`by_store`), or
    /// removed by someone else (`Db::guard_names`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn take_guarded_names(&mut self, by_store: bool) {
        self.fail_guard = if by_store {
            GUARD_RETIRED
        } else {
            GUARD_REMOVED
        };
    }

    /// A test's: the names given a guard after a failed directory barrier,
    /// over the store's life.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn dir_guards(&self) -> u64 {
        self.shared.dir_guards.load(AtomicOrdering::Relaxed)
    }

    /// A test's: whether the file at `path` stands guarded.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn is_guarded(path: &Path) -> bool {
        vault::guarded(path)
    }

    /// A test's: the writer's next directory barrier fails, as a device
    /// error in the fsync would -- a rotation's for its new log file, or
    /// a run of ordered ingest's for its temp name.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn fail_next_dir_barrier(&self) {
        self.shared
            .fail_dir_barrier
            .store(true, AtomicOrdering::Release);
    }

    /// A test's: the next seal's readable landing fails as a `Seg::open`
    /// that cannot read the segment would, so the queue behind it is seen
    /// to stop and a reopen to replay what the failed seal covered.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn fail_next_landing(&self) {
        self.shared
            .fail_landing
            .store(true, AtomicOrdering::Release);
    }

    /// A test's: the next write of the direct run's file -- the open run's,
    /// or with none open the next run's -- fails having written nothing, as
    /// a device's EIO or ENOSPC would.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn fail_next_run_write(&mut self) {
        self.run_fault(RUN_FAULT_WRITE);
    }

    /// A test's: the next two writes of the direct run's file (as
    /// `fail_next_run_write` names it) fail having written nothing: the
    /// second is the one the first's failure is answered by.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn fail_next_two_run_writes(&mut self) {
        self.run_fault(RUN_FAULT_TWICE);
    }

    /// A test's: the next write of the direct run's file (as
    /// `fail_next_run_write` names it) writes half of its first part and
    /// then fails, as a short write and an error would.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn fail_next_run_write_partial(&mut self) {
        self.run_fault(RUN_FAULT_PARTIAL);
    }

    /// A test's: the next write of the direct run's file (as
    /// `fail_next_run_write` names it) is short once -- its first
    /// `pwritev` writes half of its first part and answers that count --
    /// and is written whole by the loop after it, as a short write is.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn short_next_run_write(&mut self) {
        self.run_fault(RUN_FAULT_SHORT);
    }

    /// A test's: the next run of ordered ingest is refused as it begins,
    /// its note written in the head and the note's copy not.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn fail_next_run_note(&mut self) {
        self.run_fault_open = RUN_FAULT_NOTE;
    }

    /// A test's: the next fdatasync of the direct run's file (as
    /// `fail_next_run_write` names it) fails, having synced nothing.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn fail_next_run_sync(&mut self) {
        self.run_fault(RUN_FAULT_SYNC);
    }

    /// A test's: the failure `fail_next_run_write` armed, disarmed where
    /// no write of a run's file has taken it. Whether it was still armed.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn fail_no_run_write(&mut self) -> bool {
        let open = std::mem::take(&mut self.run_fault_open) != 0;
        match self.direct.as_mut() {
            Some(d) => {
                let armed = d.w.0.out.fault & RUN_FAULT_SEAM != 0;
                d.w.0.out.fault &= !RUN_FAULT_SEAM;
                armed || open
            }
            None => open,
        }
    }

    #[cfg(feature = "testing")]
    pub(super) fn run_fault(&mut self, f: u8) {
        match self.direct.as_mut() {
            Some(d) => d.w.0.out.fault = (d.w.0.out.fault & !RUN_FAULT_SEAM) | f,
            None => self.run_fault_open = f,
        }
    }

    /// A test's: the bytes of the open direct run's file that the writer's
    /// last successful fdatasync covered -- what a power cut leaves of it.
    /// `None` with no run open.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn run_synced_bytes(&self) -> Option<u64> {
        self.direct.as_ref().map(|d| d.w.0.out.synced)
    }

    /// A test's: the bytes of the open direct run's file that any
    /// fdatasync of it covered -- the writer's own, or its helper
    /// thread's behind it (`SegmentOptions::sync_ahead`), which syncs
    /// under any policy -- and how many fdatasyncs the helper has made.
    /// `None` with no run open.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn run_device_synced(&self) -> Option<(u64, u64)> {
        self.direct.as_ref().map(|d| {
            let out = &d.w.0.out;
            let helper = out
                .helper
                .as_ref()
                .map_or(0, |h| h.shared.synced.load(AtomicOrdering::Acquire));
            (
                out.synced.max(helper),
                out.flushes.load(AtomicOrdering::Relaxed),
            )
        })
    }

    /// A test's: whether the open direct run's helper keeps a failure, which
    /// the run's next commit answers. `None` with no run open, or no helper.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn run_helper_refused(&self) -> Option<bool> {
        let helper = self.direct.as_ref()?.w.0.out.helper.as_ref()?;
        Some(helper.shared.error.load(AtomicOrdering::Acquire) != 0)
    }

    /// A test's: the bytes the open direct run's file holds, and the bytes
    /// its writer holds for it -- records waiting for their marker, a
    /// buffer's bytes, a stream's tail short of a whole piece. `None` with
    /// no run open.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn run_written_and_held(&self) -> Option<(u64, u64)> {
        self.direct.as_ref().map(|d| {
            let w = &d.w.0;
            let held = w.batch_buf.len() + w.out.buf.len() + w.out.stream_held();
            (w.out.written, held as u64)
        })
    }

    /// A test's: `run_written_and_held` once the run's helper has written
    /// every piece it was asked for (`AlignedWriter::behind`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn run_pieces_written(&mut self) -> Option<(u64, u64)> {
        self.direct.as_mut()?.w.0.out.take_in(u64::MAX);
        self.run_written_and_held()
    }

    /// A test's: whether the open direct run's writer asks a call with
    /// nothing new for the run to look at it (`SegmentWriter::attends`):
    /// false once a sync has paid what a failed write owed. `None` with no
    /// run open.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn run_attends(&self) -> Option<bool> {
        self.direct.as_ref().map(|d| d.w.0.attends())
    }

    /// Whether the segment work's failure is kept and the seal queue
    /// stopped (`Shared::seal_wedged`), with the answer where this writer's
    /// next commit takes it, or kept by the writer already: the flag is up
    /// some instructions before the answer is there (`stop_over`), and a
    /// commit between the two is ordered before the failure and answers `Ok`.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn seals_wedged(&self) -> bool {
        self.shared.seal_wedged.load(AtomicOrdering::Acquire)
            && (self.lost.is_some()
                || !self
                    .shared
                    .maint_err
                    .load(AtomicOrdering::Acquire)
                    .is_null())
    }

    /// A test's: while `on`, the store writes as a release from before the
    /// rule that no partition holds a record with no value did -- a
    /// promotion takes a piece that holds one, and a slot says nothing of
    /// the partitions it names (`MANIFEST_CLEAN`) -- so that a test can
    /// leave the store such a release left.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn write_as_older_release(&self, on: bool) {
        self.shared.as_older.store(on, AtomicOrdering::Relaxed);
    }

    /// A test's: while `on`, every seal thread waits before it writes
    /// anything -- after it has published the frozen table's snapshot,
    /// where it does (a table `sync` handed
    /// gets none while it is live) -- so the table it writes, frozen or
    /// handed, stays what reads see for as long as the test wants a seal
    /// in flight. Lifted before a `settle`, a `flush` or the next seal,
    /// as `hold_seal_durable` is.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn hold_seal_landing(&self, on: bool) {
        self.shared
            .seal_landing_bound
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .0 = None;
        self.set_seal_hold(SEAL_HOLD_LANDING, on);
    }

    /// A test's: `hold_seal_landing(true)` that lifts itself at
    /// `deadline`, so that a writer which waits on a seal the hold keeps
    /// has an end: a seal thread waiting at the hold past the deadline
    /// lets the hold go and records that it did
    /// (`seal_landing_hold_expired`). `hold_seal_landing(false)` lets it
    /// go before then.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn hold_seal_landing_until(&self, deadline: std::time::Instant) {
        *self
            .shared
            .seal_landing_bound
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = (Some(deadline), false);
        self.set_seal_hold(SEAL_HOLD_LANDING, true);
    }

    /// A test's: whether a hold of `hold_seal_landing_until` lifted itself
    /// at its deadline since it was set.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn seal_landing_hold_expired(&self) -> bool {
        self.shared
            .seal_landing_bound
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .1
    }

    /// A test's: while `on`, the segment work's poll lands nothing while a
    /// seal's readable phase is due -- the seal's phases and a merge's
    /// landing alike -- so a seal thread that has signalled its segments
    /// readable and then returned, and a merge that has finished beside
    /// it, are met by one poll. The writer's own joins are not held.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn hold_readable_landing(&self, on: bool) {
        self.set_seal_hold(SEAL_HOLD_READABLE, on);
    }

    /// A test's: while `on`, the segment work's turn waits before its look
    /// at the table of a store kept in one file (`Maint::one_look`), with
    /// what the turn was handed read and nothing of the look read: a seal
    /// handed while it waits is one the look, let go, runs ahead of. The
    /// close's own look is not held.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn hold_one_look(&self, on: bool) {
        self.set_seal_hold(SEAL_HOLD_LOOK, on);
    }

    /// A test's: while `on`, the segment work's look that would sleep
    /// where it finds the store at rest -- the second in a row -- waits
    /// before it looks, counted in `IdleWakes::held`. The wait parks, as a
    /// wait in the turn's own work does, and takes the unpark of a job
    /// handed while it stands.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn hold_idle_sleep(&self, on: bool) {
        self.set_seal_hold(SEAL_HOLD_IDLE, on);
    }

    /// A test's: while `on`, a publish of the forms swaps them into their
    /// slots and leaves the position they are current to and their
    /// completeness where they were, as a reader finds them between the
    /// publish's slots and its position.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn hold_forms_position(&self, on: bool) {
        self.shared
            .forms_position_hold
            .store(on, AtomicOrdering::Release);
    }

    /// A test's: the kinds of wait, of every store of this process, that a
    /// checked build has asked whether the store's own thread holds nothing
    /// of a cache of plaintext through it (`pager::holds_nothing`). None in
    /// a build with no debug assertions.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn waits_asked() -> Vec<&'static str> {
        pager::waits_asked()
    }

    /// A test's: while `on`, a builder ahead waits with the first forms it
    /// has built in hand and none sent, so that the scan that started it
    /// returns with none of them installed, whichever thread runs first. A
    /// builder that is stopped or whose store is crashed waits no longer; and
    /// whoever stops it goes on once it has ended.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn hold_ahead(&self, on: bool) {
        self.shared.ahead_hold.store(on, AtomicOrdering::Release);
    }

    /// A test's: the store's segment work stopped where it stands until
    /// the answer is dropped. On a thread of its own
    /// (`Options::publish_in_background`), the thread takes this as its
    /// next job and waits in it, pinning nothing, so nothing lands, no
    /// manifest slot is written and no file is retired or swept while the
    /// answer lives; this returns once the thread is waiting, which is
    /// after any landing it was in has ended. Inline the segment work runs
    /// inside the writer's own calls, and nothing is asked. Seal and merge
    /// threads go on writing their own files, which nothing names until a
    /// landing. So a copy of the store's directory taken meanwhile is a
    /// state a process kill can leave. `None` where nothing was paused. A
    /// thread another of the test's holds keeps waiting
    /// (`hold_owed_slot`) is waited for, so a test pauses only where
    /// nothing it holds stops the thread.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn pause_segment_work(&self) -> Option<SegmentWorkPaused> {
        self.pause_asked()?()
    }

    /// A test's: `pause_segment_work` asked for, in the segment work's
    /// queue as this returns, and what waits until it is taken.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn pause_asked(&self) -> Option<impl FnOnce() -> Option<SegmentWorkPaused>> {
        let MaintHome::Away(a) = &self.maint else {
            return None;
        };
        let jobs = a.tx.as_ref()?;
        let (here_tx, here) = std::sync::mpsc::channel();
        let (until, until_rx) = std::sync::mpsc::channel();
        jobs.send(MaintJob::Pause(here_tx, until_rx)).ok()?;
        if let Some(t) = &a.thread {
            t.unpark();
        }
        Some(move || {
            here.recv().ok()?;
            Some(SegmentWorkPaused { _until: until })
        })
    }

    /// A test's: while `on`, a delete above the greatest key leaves the
    /// greatest key where it is, as a writer from before deletes raised it
    /// did, so a run can open on a key a delete in the log names: the store
    /// such a writer left, for the open that repairs it.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn emulate_unraised_deletes(&mut self, on: bool) {
        self.unraised_deletes = on;
    }

    /// A test's: the writer's block forms dropped as a look whose rebase
    /// is refused drops them (`drop_blocks`), in an operation of its own.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn drop_forms(&mut self) {
        self.r.drop_forms();
    }

    /// A test's: the writer's block forms dropped with the forms the
    /// state publishes of them left standing, as a drop leaves them that
    /// is made in an operation holding a state older than the one they
    /// were published into -- the upkeep thread's pass publishing into a
    /// landing's state the writer's operation had not reached -- and the
    /// cache still in use, as the commit's fill after it marks it.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn forget_forms_unretracted(&mut self) {
        self.r.forget_forms_unretracted();
    }

    /// A test's: the segment work's thread panics at its next look at its
    /// jobs, as a bug on it would. False where the segment work runs
    /// inline, or its thread is gone already.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn panic_segment_work(&self) -> bool {
        let MaintHome::Away(a) = &self.maint else {
            return false;
        };
        let Some(jobs) = a.tx.as_ref() else {
            return false;
        };
        if jobs.send(MaintJob::Panic).is_err() {
            return false;
        }
        if let Some(t) = &a.thread {
            t.unpark();
        }
        true
    }

    /// A test's: every handle's shared write waits `micros`, or until the
    /// hold is lifted (0, or `Reader::release_shared_writes`), between taking
    /// the state and writing the live table it holds
    /// (`Options::shared_writers`), so that a freeze lands inside the write.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn hold_shared_writes(&self, micros: u64) {
        self.shared
            .shared_write_hold_us
            .store(micros, AtomicOrdering::Relaxed);
    }

    /// Sharing on demand (`Atomicity::Write`), over the store's
    /// life: the shared tables the writer installed for handles that asked
    /// (`share`), the shared tables it left at the price of a freeze once
    /// their rent was paid (`unshare`), and the seals that made the next
    /// table the one writer's for want of a handle that writes.
    #[doc(hidden)]
    pub fn share_counts(&self) -> [u64; 3] {
        let c = &self.shared.share_counts;
        [
            c[0].load(AtomicOrdering::Relaxed),
            c[1].load(AtomicOrdering::Relaxed),
            c[2].load(AtomicOrdering::Relaxed),
        ]
    }

    /// The bytes of the shared tables made whole at their install,
    /// over the store's life.
    #[doc(hidden)]
    pub fn share_populated(&self) -> u64 {
        self.shared.share_populated.load(AtomicOrdering::Relaxed)
    }

    /// Whether the store takes a handle's write by sharing its live table
    /// on demand (`Atomicity::Write`): a handle's
    /// write is then answered `false` by the one writer's table, and made
    /// again after a commit it lands in a shared one.
    #[doc(hidden)]
    pub fn shares(&self) -> bool {
        self.shared.shares
    }

    /// Whether a shared table that may still be written stands in the
    /// store's state, live or frozen (`State::sharing`): the store is then
    /// read as one opened with `Options::shared_writers` is, its block
    /// cache standing down.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn sharing(&self) -> bool {
        let _op = self.look();
        self.r.sharing()
    }

    /// Whether the live table is a shared one, which a handle's write
    /// goes into: where a store that shares on demand has left it, the
    /// state may hold shared tables still on their way to the segments
    /// (`sharing`), and a handle's write asks again.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn live_shared(&self) -> bool {
        let _op = self.look();
        self.mem().shared.is_some()
    }

    /// A test's: the shared writes that have entered the wait
    /// `hold_shared_writes` sets, each counted as it begins to wait.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn shared_writes_held(&self) -> u64 {
        self.shared.shared_writes_held.load(AtomicOrdering::Acquire)
    }

    /// A test's: while `on`, a freeze's grace (`Db::close_shared`)
    /// waits between its read of the writers' list and its reads of their
    /// slots, so a handle on the list can be dropped inside it. The freeze
    /// is the writer's, so the hold is let go through a handle
    /// (`Reader::release_shared_grace`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn hold_shared_grace(&self, on: bool) {
        Db::set_hold_bit(&self.shared.shared_grace_hold, 1, on);
    }

    /// A test's: while `on`, the writer's leaving of a shared table
    /// (`Db::unshare`) waits where its look has found no handle that
    /// writes and before it closes the table, let go through a handle
    /// (`Reader::release_unshare`): for a handle's write that takes the
    /// table in between.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn hold_unshare(&self, on: bool) {
        Db::set_hold_bit(&self.shared.shared_grace_hold, 16, on);
    }

    /// A test's: while `on`, a freeze of a table that rewrites in place
    /// waits once it has closed and settled the table and before it
    /// publishes it frozen (`Db::close_shared`), let go through a handle
    /// (`Reader::release_shared_closed`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn hold_shared_closed(&self, on: bool) {
        Db::set_hold_bit(&self.shared.shared_grace_hold, 4, on);
    }

    /// A test's: while `on`, a merge's thread waits before it returns its
    /// outputs, so the merge is in flight for as long as the test says.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn hold_merge_landing(&self, on: bool) {
        Db::set_hold(&self.shared.merge_hold, MERGE_HOLD_LANDING, on);
    }
    /// A test's: while `on`, a merge's thread waits before it reads any of
    /// its inputs, which its plan has named already, so the merge stays in
    /// flight and unlanded for as long as the test says. The hold before
    /// the landing holds every merge that reaches it, the one a test means
    /// to let land included; this one holds a merge started after the test
    /// let that one go.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn hold_merge_start(&self, on: bool) {
        Db::set_hold(&self.shared.merge_hold, MERGE_HOLD_START, on);
    }

    /// A test's: while `on`, a merge's thread -- a partition merge's or a
    /// piece merge's -- waits once its outputs are written and named and
    /// before its fsync of the directory that makes the names durable.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn hold_merge_sync(&self, on: bool) {
        Db::set_hold(&self.shared.merge_hold, MERGE_HOLD_SYNC, on);
    }

    /// A test's: while `on`, the segment work waits before it plans the
    /// merges, with whatever landed before the plan published and counted
    /// out and no merge the plan would start in flight: the window in
    /// which a writer that waits on the merges for the pieces reads the
    /// plan as owed (`Db::pieces_past`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn hold_merge_plan(&self, on: bool) {
        Db::set_hold(&self.shared.plan_hold, PLAN_HOLD, on);
    }
    /// A test's: whether the segment work waits at `hold_merge_plan`.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn merge_plan_waits(&self) -> bool {
        self.shared.plan_hold.load(AtomicOrdering::Acquire) & PLAN_HOLD_WAITING != 0
    }

    /// A test's: whether a merge's thread waits at `hold_merge_sync`.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn merge_waits_at_sync(&self) -> bool {
        self.shared.merge_hold.load(AtomicOrdering::Acquire) & MERGE_HOLD_AT_SYNC != 0
    }

    /// A test's: while `on`, a merge the planner would start beside one
    /// still running waits for it and joins it first, instead of waiting
    /// for the next turn -- the window a landing falls in by chance between
    /// the planner's look at the partitions and the merge's start.
    /// `merge_plan_joining` says when the planner is in that wait.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn plan_joins_merge(&self, on: bool) {
        Db::set_hold(&self.shared.merge_hold, MERGE_HOLD_JOINS, on);
    }

    /// A test's: whether the planner is waiting to join a merge in flight
    /// under `plan_joins_merge`.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn merge_plan_joining(&self) -> bool {
        self.shared.merge_hold.load(AtomicOrdering::Acquire) & MERGE_HOLD_JOINING != 0
    }

    /// A test's: whether the segment work last found the store short of
    /// memory (`Options::forms_fit_when_short`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn forms_short(&self) -> bool {
        self.shared.forms_short.load(AtomicOrdering::Acquire)
    }

    /// A test's: whether the store's trim thread has started
    /// (`Shared::trimmer`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn trimmer_started(&self) -> bool {
        self.shared
            .trimmer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .trimmer
            .is_some()
    }

    #[cfg(feature = "testing")]
    pub(super) fn set_hold(hold: &std::sync::atomic::AtomicU8, bit: u8, on: bool) {
        if on {
            hold.fetch_or(bit, AtomicOrdering::AcqRel);
        } else {
            hold.fetch_and(!bit, AtomicOrdering::AcqRel);
        }
    }

    #[cfg(feature = "testing")]
    pub(super) fn set_seal_hold(&self, bit: u16, on: bool) {
        if on {
            self.shared.seal_hold.fetch_or(bit, AtomicOrdering::AcqRel);
        } else {
            self.shared
                .seal_hold
                .fetch_and(!bit, AtomicOrdering::AcqRel);
        }
    }

    /// Whether a seal and a merge are running right now: a seal handed to
    /// the segment work and not yet durable -- its segments may be
    /// published to readers already (`Shared::in_seal`) -- and a merge in
    /// flight. A crash experiment records the state it died in with these.
    #[doc(hidden)]
    pub fn in_flight(&self) -> (bool, bool) {
        (
            self.shared.in_seal.load(AtomicOrdering::Acquire) > 0,
            self.shared.in_merge.load(AtomicOrdering::Acquire) > 0,
        )
    }

    /// The live table's bytes as the seal threshold counts them: what the
    /// next commit holds against `Reader::seal_threshold`.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn live_table_bytes(&self) -> usize {
        self.mem_bytes
    }

    /// A test's: whether anything of the log is unsynced -- frames of the
    /// live file, a file a rotation left loose, or the directory entry of
    /// a new one: what a sync by policy syncs.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn wal_unsynced(&self) -> bool {
        self.wal.frames_unsynced() || !self.loose_wals.is_empty() || self.wal_dir_unsynced
    }

    /// A test's: `wal_unsynced` by its parts -- the live file's frames
    /// unsynced, the files rotations left loose, the directory entry a new
    /// file is owed -- and whether the live file holds nothing past its
    /// header, so that an entry owed alone owes no commit.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn wal_owed(&self) -> (bool, usize, bool, bool) {
        (
            self.wal.frames_unsynced(),
            self.loose_wals.len(),
            self.wal_dir_unsynced,
            self.wal.written <= self.wal.head,
        )
    }

    /// The live WAL: its path, the bytes of it behind a barrier, and the
    /// bytes written to it. Everything between the two is what a power loss
    /// may take; a crash experiment takes a random amount of it, because a process
    /// kill alone leaves the page cache intact and cannot tell `EveryN` from
    /// `Always`.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn wal_durable(&self) -> (PathBuf, u64, u64) {
        // Where the file is, which for a store under a cipher is not the
        // path the engine names it by.
        (
            vault::real(&self.wal.path),
            self.wal.synced,
            self.wal.written,
        )
    }

    /// The log's pre-writes and the writer's time on them in nanoseconds:
    /// the zeros' writes, made inline on the writer's thread.
    #[doc(hidden)]
    pub fn wal_ahead_counts(&self) -> (u64, u64) {
        (
            self.wal_ahead_done.0 + self.wal.ahead_writes,
            self.wal_ahead_done.1 + self.wal.ahead_wait_ns,
        )
    }

    /// The store's pool of blocks its tables gave back or its runs' helpers
    /// made: the bytes it holds, and the blocks its tables took from it and
    /// gave back to it over its life. Zeros where it keeps none.
    #[doc(hidden)]
    pub fn block_pool_counts(&self) -> (usize, usize, usize) {
        self.shared
            .block_pool
            .as_ref()
            .map_or((0, 0, 0), |p| p.counts())
    }

    /// The store's kept mappings for its pieces' own buffers: the bytes
    /// held now, and the blocks taken from them and given to them over the
    /// store's life. Zeros where it keeps none.
    #[doc(hidden)]
    pub fn piece_pool_counts(&self) -> (usize, usize, usize) {
        self.shared
            .piece_pool
            .as_ref()
            .map_or((0, 0, 0), |p| p.counts())
    }

    /// The blocks the store's tables asked of its pool that it held none
    /// of the length of, so mapped fresh, and their bytes, over its life.
    /// Zeros where it keeps none.
    pub(super) fn block_pool_misses(&self) -> (usize, usize) {
        self.shared
            .block_pool
            .as_ref()
            .map_or((0, 0), |p| p.misses())
    }

    /// Whether the store's pool of given-back blocks keeps blocks now;
    /// false where it has none.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn block_pool_on(&self) -> bool {
        self.shared.block_pool.as_ref().is_some_and(|p| p.is_on())
    }

    /// What the log holds in the process and what its holding has come to
    /// (`SyncPolicy::Explicit`): the bytes of committed batches held now,
    /// the bytes dropped unwritten behind a manifest on the device, the
    /// bytes written out by a spill, and the spills. Zeros under a policy
    /// that writes every commit. The held bytes are as the last commit,
    /// sync or rotation left them: a landing since has dropped nothing
    /// until the writer next looks.
    #[doc(hidden)]
    pub fn wal_held(&self) -> WalHeld {
        WalHeld {
            held: (self.wal.batch_at - self.wal.held_from) as u64,
            dropped: self.wal_held_done.0 + self.wal.held_dropped,
            spilled: self.wal_held_done.1 + self.wal.held_spilled,
            spills: self.wal_held_done.2 + self.wal.spills,
            pages: self.wal_held_done.3 + self.wal.pages,
        }
    }

    /// A test's: whether the run of ordered ingest in progress holds
    /// commits no sync has covered, none where no run is open; and the
    /// count of runs that closed so and that no sync by policy has
    /// reached since.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn runs_unsynced(&self) -> (Option<bool>, usize) {
        (
            self.direct.as_ref().map(|d| d.unsynced),
            self.loose_runs.len(),
        )
    }

    /// A test's: the segment work's next sync of the directory for a
    /// run's file made ahead fails, so that file is no spare
    /// (`Options::run_spare`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn fail_next_spare_sync(&self) {
        self.shared
            .fail_spare_sync
            .store(true, AtomicOrdering::Release);
    }

    /// A test's: a landing that has made the next run's file and synced
    /// the directory waits before it calls the file ready, for as long as
    /// this is set (`Options::run_spare`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn hold_spare_named(&self, on: bool) {
        self.shared
            .spare_named_hold
            .store(on, AtomicOrdering::Release);
    }

    /// A test's: the segment work makes the next run's file at its next
    /// turn with a sync of the directory for it alone, as it does once
    /// for a store opened (`Maint::run_spare_look`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn run_spare_look_again(&self) {
        self.shared
            .spare_run_first
            .store(true, AtomicOrdering::Release);
        self.shared.wake_work();
    }

    /// A test's: what stands for the next run of ordered ingest's file
    /// (`Options::run_spare`) -- 0 nothing, the option off; 1 its id
    /// reserved and the file not made; 2 the file made ahead and its name
    /// synced; 3 the file tried and not made; 4 the file made and its
    /// name behind no sync yet.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn run_spare_state(&self) -> u8 {
        match *self.shared.run_spare() {
            RunSpare::Off => 0,
            RunSpare::Wanted(_) => 1,
            RunSpare::Ready(_) => 2,
            RunSpare::Failed(_) => 3,
            RunSpare::Made(_) => 4,
        }
    }

    /// A test's: whether the temp name of the run of ordered ingest in
    /// progress is behind no directory barrier yet, none where no run is
    /// open; and the count of runs that closed loose whose names are
    /// behind none.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn run_names_unsynced(&self) -> (Option<bool>, usize) {
        (
            self.direct.as_ref().map(|d| !d.named),
            self.loose_runs.iter().filter(|r| !r.named).count(),
        )
    }

    /// The store left as a crash leaves it, for the tests and experiments
    /// that emulate one: nothing committed, joined, flushed or freed, and
    /// nothing of it in its directory once this returns -- the segment
    /// work's thread ended where it stood, a seal, a merge or a form
    /// file's build in flight run to its end with nobody to land it, and
    /// one under a test's hold held for good (`Life`) -- and its lock
    /// given up, as the kernel gives up a dead process's, so that the
    /// store opens again in this process. `mem::forget` alone keeps the
    /// lock, and the reopen is refused as a second open. The upkeep thread
    /// and the others that read the store's files end with it too, since
    /// a test may cut a file back once this returns, and so do the
    /// threads of an encrypted store's registration (`vault::crash`), and
    /// the handles' writes, each refused from here on (`end_writes`), and
    /// the trim thread, which looks at the room a merged segment leaves in
    /// a store of one file.
    #[doc(hidden)]
    pub fn crash(self) {
        let me = std::mem::ManuallyDrop::new(self);
        {
            let _op = me.op();
            me.end_writes();
        }
        // A dead process's record of the guards it made goes with it: the
        // open after finds them on disk.
        vault::forget_guards(&me.dir);
        // And the rest of them, before the lock: whoever opens the store
        // next shares its directory with nothing.
        let maint = match &me.maint {
            MaintHome::Away(a) => a.thread.as_ref(),
            MaintHome::Here(_) => None,
        };
        // The trim thread by its own word, and none started from here by a
        // handle's sweep.
        me.shared.end_trimmer();
        me.shared.life.end(|| {
            if let Some(t) = maint {
                t.unpark();
            }
            if let Some(t) = me.shared.upkeep.thread.get() {
                t.unpark();
            }
        });
        // No landing comes from here: a handle that outlives the store and
        // looks at its segments waits for none.
        me.shared.landing_paid();
        // And the threads of an encrypted store's registration, which run
        // on past a forget where a dead process's do not.
        vault::crash(&me.dir);
        // Then the table of a store in one file, against any thread of the
        // store's no count holds: a store opened after this one gives away
        // room such a thread was writing into. Shut before the counted
        // threads had ended, a landing the segment work was in the middle
        // of wrote its slot over a table that had stopped listing the
        // room it named, and the reopen refused a partition it called
        // missing.
        vault::kill_one(&me.dir);
        // And what a dead process holds no longer, now that nothing of the
        // store runs: the writer's descriptions of its directory and of
        // its live log file, and, where the segment work is inline, that
        // work's own (`Maint::give_up_dead`). Each
        // is closed and no owner's drop runs, since a death writes
        // nothing: the log's drop spills what it holds
        // (`SyncPolicy::Explicit`). A write-back error the kernel recorded
        // on a file only this store held open is gone with its last
        // description, as it is at a process's death.
        match &me.maint {
            MaintHome::Here(m) => {
                // SAFETY: the segment work is never dropped (`me`), and
                // nothing of it runs: its fields are read here once.
                unsafe { m.give_up_dead() };
            }
            // Its thread gave up its own (`Maint::run`) and has ended; the
            // jobs it never took, a closed run's writer among them, go
            // with the channel's last sender: dropped, they write nothing.
            // And its handle, as the upkeep's below: a thread that has ended
            // keeps its stack until somebody lets go of the handle, and a
            // test that crashes thousands of stores runs its process out of
            // mappings.
            // SAFETY: as above.
            MaintHome::Away(a) => unsafe {
                drop(std::ptr::read(&a.tx));
                drop(std::ptr::read(&a.handle));
            },
        }
        // SAFETY: `me` is never dropped, and nothing of the store runs:
        // each field is read here once and closed once.
        unsafe {
            drop(std::ptr::read(&me.upkeeper));
            drop(std::ptr::read(&me.dir_held));
            drop(std::ptr::read(&me.wal.file));
            drop(std::ptr::read(&me.loose_wals));
            // The runs of ordered ingest: the one open, its writer's file
            // and the thread that syncs beside it, which stops without a
            // sync (`WriterHelper::stop`), and those closed loose.
            if let Some(d) = &me.direct {
                drop(std::ptr::read(&d.w.0.out.helper));
                drop(std::ptr::read(&d.w.0.out.file));
                drop(std::ptr::read(&d.watch));
            }
            drop(std::ptr::read(&me.loose_runs));
            drop(std::ptr::read(&me.drain_run));
        }
        me.lock.release();
        // The lock's own descriptions last, `LOCK`'s and the directory's, as
        // the kernel closes a dead process's: given up above by its unlock.
        // SAFETY: as above.
        drop(unsafe { std::ptr::read(&me.lock.dir) });
        // SAFETY: as above.
        drop(unsafe { std::ptr::read(&me.lock.file) });
    }

    /// Commit what is staged, then `flush` and `settle`: every commit is
    /// durable once close returns, under every policy, since a flush is a
    /// durability point (`SyncPolicy`), and the segment work's own syncs
    /// and the log's retirement behind it are done. The log's files end as
    /// their headers: what the log held is in segments. A store dropped
    /// without its close is not closed: under `SyncPolicy::Explicit` what
    /// its log held goes to the file as it drops, unsynced.
    ///
    /// Every thread the store made is joined before close returns, and
    /// before a drop does, but for the one that gives a cipher's cache back,
    /// which a handle keeps until the last is dropped.
    ///
    /// A store gives the memory it freed back to the system through the C
    /// library's allocator (`malloc_trim`, on Linux with glibc), as it runs
    /// and once more here. The whole process shares that allocator: while
    /// it gives pages back, another thread's `malloc` or `free` may wait.
    ///
    /// Close is the store's last call, and answers what a call after it
    /// would have: a failure that waited for the next commit, a write
    /// refused or the segment work's, or one that work meets while it stops.
    /// Such a failure ends nothing: the flush and the settle go on past it,
    /// and behind them every commit is durable whatever close answers.
    /// Writes staged and not committed are committed here, behind a failure of
    /// the segment work's too, and are dropped with a refused write of their
    /// batch as a commit drops them, and what failed of
    /// a merge is work the next open does again. A failure the store keeps
    /// (`ErrorKind::Kept`), or a second one of the commit, the flush or the
    /// settle, is the answer and ends the close there, and leaves the commits
    /// as that failure leaves them (`SyncPolicy`). Of several failures, one the
    /// store keeps is the answer before any other, and its words tell of them
    /// all, since no call is left that would.
    ///
    /// A handle's read goes on past the close, over the store as it ended.
    /// Its write (`Reader::put`) is refused once the store has closed or
    /// dropped, and from inside the close.
    pub fn close(mut self) -> crate::Result<()> {
        self.shared.begin_close();
        let mut met = Met::default();
        if let Err(e) = self.close_inner(&mut met) {
            met.ended = Some(met.add(e));
        }
        self.close_ended(met)
    }

    /// The close past its settle, or past the failure that ended it: the
    /// refusal that waits for a call still, which a step that ended short of it
    /// left there, and then the store dropped, which joins every thread of it,
    /// and what the segment work has left since the close began, its stop
    /// included (`Shared::left_closing`).
    pub(super) fn close_ended(mut self, mut met: Met) -> crate::Result<()> {
        let shared = self.shared.clone();
        shared.begin_close();
        if let Some(e) = self.pending_err.take() {
            met.add(e.into());
        }
        drop(self);
        for e in shared.left_closing() {
            met.add_left(e);
        }
        met.answer()
    }

    /// A step of the close, made again once where it fails: a refusal that
    /// waited for a commit (`pending_err`) is the first try's answer, which
    /// does nothing past it, and is not the second's. Each is `met`'s. One the
    /// store keeps is every try's, and ends the close, as any the second try
    /// meets does; and a failure the step met by itself and meets again, of one
    /// kind and one code of the system's, is told by the second try alone, whose
    /// words may name another file. None of the segment work's that no step
    /// waited for is among them: those are left for the close's end.
    pub(super) fn close_step(
        &mut self,
        met: &mut Met,
        step: fn(&mut Db) -> crate::Result<()>,
    ) -> crate::Result<()> {
        let waited = self.pending_err.is_some();
        let Err(first) = step(self) else {
            return Ok(());
        };
        let of = |e: &crate::Error| (e.kind(), e.raw_os_error());
        let again = step(self);
        let met_again = |e: &crate::Error| !waited && of(e) == of(&first) && of(e).1.is_some();
        if !again.as_ref().is_err_and(met_again) {
            met.add(first);
        }
        again
    }

    /// The close up to its settle: `met` every failure that it went past
    /// (`close_step`), and the answer the one that ended it.
    fn close_inner(&mut self, met: &mut Met) -> crate::Result<()> {
        {
            // What is staged first: the tables made past it take no write,
            // the writer's own included.
            let _op = self.op();
            self.close_step(met, |db| Ok(db.commit_staged()?))?;
            // The live table closed, the flush freezes it whatever it holds
            // (`seal_live`), and the freeze waits out the handles' writes in
            // flight: what one answered is in what the flush seals.
            self.end_writes();
        }
        self.close_step(met, Db::flush)?;
        // A flush is answered before the slot's fdatasync and the WAL's
        // retirement, which follow on the segment work's thread and are
        // what offers the spare (`Maint::retire_covered`): wait for them,
        // or the spare is offered after it was taken here and outlives
        // the close.
        self.close_step(met, Db::settle_work)?;
        // Nothing will rotate into a spare again.
        if let Some(spare) = self.shared.take_spare() {
            let _ = vault::remove_file(spare);
        }
        // Nor begin a run in one (`Options::run_spare`): the one that
        // waits, or that a turn of the segment work is still making, is
        // removed by the drop once that thread is joined. Taken here, a
        // file the thread made a moment later outlived the close, as the
        // log's spare once did.
        self.shared
            .spare_run_off
            .store(true, AtomicOrdering::Release);
        Ok(())
    }
}

/// The parsing encoder's search at the controller's builds: a greedy parse
/// over four positions of each hash chain (`zlz4::Effort::of_chains`).
/// The parse buys its decode in fewer sequences and pays in the builder's
/// CPU, which is what put the install behind the load: the greedy parse
/// over four positions writes 0.91 of the greedy encoder's sequences in
/// 2.2 times its encode, where the lazy one over sixteen writes 0.84 in
/// 4.2 (`bench/examples/zdecode.rs --rhc N:0:8:1:0:1`), and the form's
/// pages at 0.973 and 0.957 of the greedy encoder's
/// (`bench/examples/zsize.rs --parse N`).
pub(super) const ZPARSE_CHAINS: u32 = 4;

/// What `Db::z_attach` sets on a form file it attaches beyond the file's
/// own shape, by name: a tuple of flags read by position lost the raw
/// drop to the decode timer's slot when a flag before them went.
pub(super) struct ZAttachLines {
    pub(super) drop_raw: bool,
    pub(super) time_decodes: bool,
}

/// Rounds `zpages_settle` makes at most over the partitions that lack a
/// form file: a merge that lands while one is built makes partitions the next
/// round gives theirs, and a store that keeps merging stops being waited
/// for.
pub(super) const ZSETTLE_ROUNDS: usize = 4;

/// The second form's building and attaching (`Options::zpages`), on the
/// calling thread: there is no builder thread, no controller and nothing
/// that retires a form file before its segment goes.
impl Db {
    /// Whether the form file of the segment named `seg` is in the store's
    /// directory, under the name the segment's gives it. For a store under
    /// a cipher the directory is the store's own table of names, which
    /// learns here of a form file an earlier open left beside the
    /// segment's envelope (`vault::companion`).
    pub(super) fn z_on_disk(dir: &Path, seg: &str) -> bool {
        let Some((id, end)) = Db::name_id(seg).zip(Db::name_end_seq(seg)) else {
            return false;
        };
        let name = zfile::zpg_name(id, end);
        vault::companion(dir, seg, &name);
        vault::is_file(dir.join(name))
    }

    /// Whether a form file's mapping is advised random: whenever the store
    /// advises its mappings at all. The mode the store is in at the moment
    /// of the attach is not asked (see `ZFile`'s `map`).
    pub(super) fn z_advise(opts: &Options) -> bool {
        opts.read_advice != ReadAdvice::Normal
    }

    /// `seg`'s form file attached from the file its name carries, if there is
    /// one that checks out against the segment: installed, counted, and
    /// true. A file that does not check out is counted by kind and left
    /// where it is, for a build to replace, and the segment is marked so
    /// that the build's round does not ask of the same file again and count
    /// it twice; no file is not a rejection.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn z_attach(
        dir: &Path,
        seg: &Seg,
        advise: bool,
        memo: bool,
        prefetch: bool,
        lines: ZAttachLines,
        stride: &zfile::StrideAttach,
        ev: &zfile::ZEvents,
    ) -> bool {
        let (Some(id), Some(end)) = (Db::name_id(&seg.name), Db::name_end_seq(&seg.name)) else {
            return false;
        };
        // A store under a cipher learns here of a form file an earlier
        // open left beside the segment's envelope.
        vault::companion(dir, &seg.name, &zfile::zpg_name(id, end));
        match zfile::ZFile::attach(
            &dir.join(zfile::zpg_name(id, end)),
            seg.blob.for_zfile(),
            id,
            end,
            advise,
            memo,
            prefetch,
            true,
            zpages::FenceSearch::Words,
            true,
            stride,
        ) {
            Ok(mut side) => {
                side.time_decodes = lines.time_decodes;
                side.own_decoder = true;
                side.flat_decoder = true;
                side.flat_slack = true;
                side.cursor_view = true;
                side.group_ahead = true;
                let installed = seg.z_install(side);
                if installed {
                    zfile::ZEvents::add(&ev.attached, 1);
                    if lines.drop_raw {
                        seg.drop_raw_pages(dir, ev);
                    }
                }
                installed
            }
            Err(r) => {
                ev.rejected(&r);
                if !matches!(r, zfile::Reject::Missing) {
                    seg.z_declined
                        .store(zfile::DECLINED_REFUSED, AtomicOrdering::Relaxed);
                }
                false
            }
        }
    }

    /// Give `seg` a form file: the file already there if it checks out, else
    /// one built from the segment's own bytes and attached, which is the
    /// reader's own check of what was built. A partition that cannot have
    /// one -- under the floor, with a record that lies in a block or with
    /// no record a page holds -- is counted by reason and not tried again by this
    /// segment; a build that fails is counted and not tried again either,
    /// and is not an error for the store: the partition is read raw.
    ///
    /// A segment whose file is gone by the time its build opens it was
    /// retired by a merge or a promotion that landed after the partitions
    /// were listed. That is a build outrun and not a build that failed: the
    /// merge's outputs are partitions of their own, given theirs by the next
    /// round, and the retired segment is not tried again.
    pub(super) fn z_give(&self, seg: &Seg) {
        let ev = &self.shared.z;
        let (Some(id), Some(end)) = (Db::name_id(&seg.name), Db::name_end_seq(&seg.name)) else {
            return;
        };
        let advise = Db::z_advise(&self.opts);
        // A file an attach refused was counted when it was, at open or in
        // an earlier call, and is replaced below.
        let refused = seg.z_declined.load(AtomicOrdering::Relaxed) == zfile::DECLINED_REFUSED;
        if !refused
            && Db::z_attach(
                &self.dir,
                seg,
                advise,
                self.opts.zpages_memo,
                self.opts.zpages_scan_prefetch,
                ZAttachLines {
                    drop_raw: z_drop_now(&self.opts, &self.shared),
                    time_decodes: self.opts.z_times_decodes(),
                },
                &self.opts.z_stride_attach(),
                ev,
            )
        {
            return;
        }
        // Read again, since the attach just asked may be the one that
        // refused the file: the build that declines removes it.
        let refused = seg.z_declined.load(AtomicOrdering::Relaxed) == zfile::DECLINED_REFUSED;
        let out = self.dir.join(zfile::zpg_name(id, end));
        let made = if self.shared.fail_zbuild.swap(false, AtomicOrdering::AcqRel) {
            Err(err("the form file's build was made to fail"))
        } else {
            zfile::build(&self.dir.join(&seg.name), &out, id, end, &{
                let mut plan = zfile::BuildPlan::new(
                    self.opts.zpages_min_bytes(),
                    self.opts.zpages_drop_behind,
                );
                plan.ahead = ZBUILD_AHEAD;
                plan.verify = seg.build_verify(&self.shared.store_checks);
                plan.group_bytes = zpages::ZGROUP_BYTES;
                plan.coding = self.opts.z_coding();
                plan.raw_tails = self.opts.zpages_raw_tails;
                plan.parse = true;
                plan.parse_chains = ZPARSE_CHAINS;
                plan.own_decode = true;
                plan.stride = self.opts.z_stride_ask();
                plan.stride_sparse = self.opts.zpages_stride_sparse;
                plan
            })
        };
        let failed = |why: u8| {
            zfile::ZEvents::add(&ev.build_failed, 1);
            seg.z_declined.store(why, AtomicOrdering::Relaxed);
            seg.z_schedule_retry(self.opts.zpages_retry_ms());
        };
        if let Ok(o) = &made {
            o.note_stride(&seg.z_stride_no);
        }
        match made {
            Ok(zfile::Outcome::Built(b)) => {
                match zfile::ZFile::attach(
                    &out,
                    seg.blob.for_zfile(),
                    id,
                    end,
                    advise,
                    self.opts.zpages_memo,
                    self.opts.zpages_scan_prefetch,
                    true,
                    zpages::FenceSearch::Words,
                    true,
                    &self.opts.z_stride_attach_built(&b),
                ) {
                    Ok(mut side) => {
                        side.time_decodes = self.opts.z_times_decodes();
                        side.own_decoder = true;
                        side.flat_decoder = true;
                        side.flat_slack = true;
                        side.cursor_view = true;
                        side.group_ahead = true;
                        if seg.z_install(side) {
                            ev.built(&b);
                            zfile::ZEvents::add(&ev.attached, 1);
                            if z_drop_now(&self.opts, &self.shared) {
                                seg.drop_raw_pages(&self.dir, ev);
                            }
                        }
                    }
                    Err(_) => {
                        // A file the builder wrote and the reader's own
                        // attach refuses: the build failed.
                        let _ = vault::remove_file(&out);
                        failed(zfile::DECLINED_FAILED);
                    }
                }
            }
            Ok(zfile::Outcome::Declined(d)) => {
                ev.declined(d);
                seg.z_declined.store(d.code(), AtomicOrdering::Relaxed);
                if refused {
                    // The file under the name was not this segment's, and
                    // no build is replacing it.
                    let _ = vault::remove_file(&out);
                }
            }
            // An inline build has no cancel flag; counted all the same.
            Ok(zfile::Outcome::Cancelled) => zfile::ZEvents::add(&ev.build_cancelled, 1),
            // Only a conversion asks for the stride form alone, and this
            // build is no conversion, a block file serving nothing here;
            // the reason is noted above.
            Ok(zfile::Outcome::NotStride(why)) => ev.stride_declined(why),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                zfile::ZEvents::add(&ev.build_orphaned, 1);
                seg.z_declined
                    .store(zfile::DECLINED_FAILED, AtomicOrdering::Relaxed);
            }
            // The build's failed sync kept, as the segment work keeps one
            // (`Maint::keep_sync_failure`), and the build not tried again.
            Err(e) if vault::is_sync_failure(&e) => {
                self.shared.wedge(KEPT_SYNC, &e);
                zfile::ZEvents::add(&ev.build_failed, 1);
                seg.z_declined
                    .store(zfile::DECLINED_FAILED, AtomicOrdering::Relaxed);
            }
            Err(_) => failed(zfile::DECLINED_FAILED),
        }
    }

    /// `seg`'s form file taken out of its cell and retired through the epoch
    /// -- a reader pinned before the take may be walking it, and the sweep
    /// frees it past every such pin -- and its file renamed to a dead name,
    /// which the sweep at the end of the settle removes; whether there was
    /// one. For a form file out of service after a page failed a check: what
    /// the rebuild replaces.
    pub(super) fn z_retire(&self, seg: &Seg) -> bool {
        let taken = z_take_cell(&self.shared, seg, false);
        if taken {
            z_dead_rename(&self.shared, &self.dir, seg);
        }
        taken
    }

    /// The form files in `dir` that none of the segments named `live`
    /// claims, the dead names of retired ones, and the temp names of builds
    /// that did not finish, removed; how many. Called where nothing is
    /// building: at open, and by the segment work at the end of
    /// `zpages_settle` (`Maint::z_sweep_settled`), the one side that starts
    /// builds.
    pub(super) fn z_sweep<'a>(dir: &Path, live: impl Iterator<Item = &'a str>) -> Result<u64> {
        let claimed: std::collections::HashSet<String> =
            live.filter_map(zfile::zpg_name_for).collect();
        Db::z_sweep_but(dir, &claimed)
    }

    /// `z_sweep` of every form file but the `claimed` names.
    pub(super) fn z_sweep_but(
        dir: &Path,
        claimed: &std::collections::HashSet<String>,
    ) -> Result<u64> {
        let mut removed = 0;
        for name in vault::names(dir)? {
            if matches!(name_kind(&name), Some((Named::Form, _)))
                && !claimed.contains(&name)
                && vault::remove_file(dir.join(&name)).is_ok()
            {
                removed += 1;
            }
        }
        Ok(removed)
    }

    /// Under `ZPages::Always`, every live partition given a form file
    /// (`z_give`), and this returns when they are: the segment work first
    /// waited for, so the partitions are the store's, then each partition
    /// without a form file in turn, on this thread, then the segment work
    /// again for a merge that landed meanwhile, whose outputs the next round
    /// gives theirs. A form file built for a partition a merge retired before
    /// this finished is counted and removed; at the end the directory holds
    /// the live segments' form files and no other, whatever a crash or a
    /// store that ran without the option left. Under any other option
    /// nothing is built or waited for. A failure the store keeps
    /// (`Db::lost`) is the answer under every option, as it is `settle`'s.
    ///
    /// A test's request for a conversion (`zpages_convert_ask`) is taken
    /// inside this where the segment work is inline, once the rounds are
    /// done, and its build waited for and taken in before this returns:
    /// there nothing else takes one. On a thread of its own the segment
    /// work takes one at a turn of its loop or of its answer to this
    /// (`Maint::z_step`).
    ///
    /// What the suite's `sync` calls after a flush under the arm: without
    /// it a flush returns before the segment work's later steps, and the
    /// arm would measure the raw form.
    #[doc(hidden)]
    pub fn zpages_settle(&mut self) -> crate::Result<()> {
        if self.opts.zpages != ZPages::Always {
            // Nothing is forced, and a failure the store keeps, one the
            // writer has not heard yet too, is this call's answer as it is
            // `settle`'s.
            if self.lost.is_some() || self.shared.seal_wedged.load(AtomicOrdering::Acquire) {
                return self.settle_work();
            }
            return Ok(());
        }
        // Where the segment work has a thread of its own, the builds are
        // its (`Maint::z_step`): this waits for every partition to have
        // its form file or its reason.
        if matches!(self.maint, MaintHome::Away(_)) {
            self.settle_work()?;
            self.maint_request(MaintAsk::ZSettle)?;
            return self.z_settle_end().map_err(crate::Error::from);
        }
        for _ in 0..ZSETTLE_ROUNDS {
            self.settle_work()?;
            // The segments are held past the pin: a build is seconds, and a
            // pin held across one keeps every state a landing replaces
            // alive.
            // The partitions to give one: those with none and no reason
            // against it, those whose build failed and whose backoff has
            // passed, and those whose form file a check took out of service.
            let todo: Vec<std::sync::Arc<Seg>> = {
                let _op = self.op();
                self.segs()
                    .iter()
                    .filter(|s| {
                        let why = s.z_declined.load(AtomicOrdering::Relaxed);
                        s.level > 0
                            && match s.z.get() {
                                Some(z) => {
                                    z.damaged()
                                        || (self.opts.zpages_warm
                                            && !s.z_warmed.load(AtomicOrdering::Relaxed))
                                }
                                None => {
                                    why == 0
                                        || why == zfile::DECLINED_REFUSED
                                        || (why == zfile::DECLINED_FAILED && s.z_retry_due())
                                }
                            }
                    })
                    .cloned()
                    .collect()
            };
            if todo.is_empty() {
                // Every partition has its form file or its reason, unless a
                // merge the settle's joins started is still to land: its
                // outputs are partitions nobody has looked at.
                if self.shared.in_merge.load(AtomicOrdering::Acquire) > 0 {
                    continue;
                }
                break;
            }
            for seg in &todo {
                let ev = &self.shared.z;
                if seg.z.get().is_some_and(|z| z.damaged()) {
                    // Retired, and built again up to the bound; past it the
                    // partition is left raw for the segment's life.
                    self.z_retire(seg);
                    if seg.z_rebuilds.load(AtomicOrdering::Relaxed) < zfile::ZREBUILDS {
                        seg.z_rebuilds.fetch_add(1, AtomicOrdering::Relaxed);
                        zfile::ZEvents::add(&ev.rebuilds, 1);
                        self.z_give(seg);
                    } else {
                        zfile::ZEvents::add(&ev.declined_damage, 1);
                        seg.z_declined
                            .store(zfile::DECLINED_DAMAGE, AtomicOrdering::Relaxed);
                    }
                } else if seg.z.get().is_some() {
                    // Attached and cold to this process: warmed here, as
                    // an inline build runs here.
                    seg.z_warmed.store(true, AtomicOrdering::Relaxed);
                    if let (Some(id), Some(end)) =
                        (Db::name_id(&seg.name), Db::name_end_seq(&seg.name))
                    {
                        let path = self.dir.join(zfile::zpg_name(id, end));
                        let fits = match &self.maint {
                            MaintHome::Here(m) => m.z_warm_fits(),
                            MaintHome::Away(_) => true,
                        };
                        if let Ok(w) = zfile::warm_file(&path, None, fits) {
                            ev.warmed(&w);
                        }
                    }
                } else if seg.z_declined.load(AtomicOrdering::Relaxed) == zfile::DECLINED_FAILED {
                    zfile::ZEvents::add(&ev.build_retries, 1);
                    self.z_give(seg);
                } else {
                    self.z_give(seg);
                }
            }
            self.settle_work()?;
            let live: Vec<String> = {
                let _op = self.op();
                self.segs()
                    .iter()
                    .filter_map(|s| zfile::zpg_name_for(&s.name))
                    .collect()
            };
            for seg in &todo {
                let Some(name) = zfile::zpg_name_for(&seg.name) else {
                    continue;
                };
                if seg.z.get().is_some() && !live.contains(&name) {
                    let _ = vault::remove_file(self.dir.join(&name));
                    zfile::ZEvents::add(&self.shared.z.build_orphaned, 1);
                }
            }
        }
        // A test's request for a conversion (`Db::zpages_convert_ask`),
        // taken here with every partition given its file, as the segment
        // work's own thread takes one at the end of its turn
        // (`Maint::z_step`): inline no turn of the segment work reads the
        // request, so one made of a store opened so stood for the store's
        // life, taken by nothing and counted by nothing, through every
        // settle of the form after it. Its build is on the builder's
        // thread, and the sweep below waits for it and takes it in.
        self.with_maint(|m| {
            m.z_convert_asked();
            Ok(())
        })?;
        // A build that finished after the landing that retired its segment
        // wrote a file nothing claims, and so did a build the rounds ran
        // out before.
        self.z_settle_end().map_err(crate::Error::from)
    }

    /// The end of `zpages_settle`, whichever home the segment work has: the
    /// form files no live segment claims swept, by the segment work
    /// (`Maint::z_sweep_settled`) -- on its own thread the `ZSettle`
    /// answer has swept already, inline it is swept here.
    pub(super) fn z_settle_end(&mut self) -> Result<()> {
        if matches!(self.maint, MaintHome::Here(_)) {
            self.with_maint(|m| m.z_sweep_settled())?;
        }
        Ok(())
    }

    /// A test's: `why` kept as the store's damage (`StoreChecks::keep`)
    /// with no piece failed: a liar for the sites that read the damage
    /// apart from the pieces' checks, which a real failure reaches only
    /// with a piece that keeps its segment on its checks for life.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn keep_damage(&self, why: &str) {
        self.shared.store_checks.keep(why.to_string());
    }

    /// A test's: the next rank of the segments a return to the plain
    /// mapping publishes fails, as a key's read failing would.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn fail_next_return_rank(&self) {
        self.shared
            .fail_return_rank
            .store(true, AtomicOrdering::Release);
    }

    /// A test's: the next form file build fails as a write error would.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn fail_next_zpage_build(&self) {
        self.shared.fail_zbuild.store(true, AtomicOrdering::Release);
    }

    /// `Options::scan_forms_off_unreused`: the times a handle gave its
    /// forms up for the merge path, the times one took them back, and the
    /// scans made without them, over every handle of the store.
    #[doc(hidden)]
    pub fn forms_off_counts(&self) -> [u64; 3] {
        [
            self.shared.forms_off_entries.load(AtomicOrdering::Relaxed),
            self.shared.forms_off_exits.load(AtomicOrdering::Relaxed),
            self.shared.forms_off_scans.load(AtomicOrdering::Relaxed),
        ]
    }

    /// `Options::scan_forms_off_stale_writes`: the times the writer took
    /// its forms back at a commit, its reading of the scans gone stale.
    #[doc(hidden)]
    pub fn forms_off_stale_exits(&self) -> u64 {
        self.shared.forms_off_stale.load(AtomicOrdering::Relaxed)
    }

    /// A test's: the `nth` partition a form file serves, counted round the
    /// served ones, is converted to the form it is not served in at the
    /// segment work's next turn with the builder free -- a stride file's to
    /// the block form, a block file's to the stride form where the form has
    /// kept no reason against it (`Maint::z_convert`). Where the segment
    /// work is inline (`Options::publish_in_background` off) it has no turn
    /// of its own, and the request is taken by the next settle of the form
    /// (`zpages_settle`). The seam the differential fuzz moves a
    /// store's partitions between the forms by, under the forced form,
    /// where no policy would (`Options::zpages_stride_convert` is the
    /// controller's); a request not yet taken is replaced.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn zpages_convert_ask(&self, nth: usize) {
        self.shared
            .z_convert_ask
            .store(nth as u64 + 1, AtomicOrdering::Release);
        self.shared.wake_work();
    }

    /// A test's: every partition a form file serves is taken, at the segment
    /// work's next look, as one whose raw pages were dropped then, so that
    /// its ordered index's second drop comes due on the controller's clock
    /// from a moment the test chose (`Options::zpages_drop_again`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn zpages_redrop_owe(&self) {
        self.shared
            .z_redrop_owe
            .store(true, AtomicOrdering::Release);
        self.shared.wake_work();
    }

    /// A test's: the gate word set by hand, so a store under `Always` can be
    /// read with the gate at the raw form, as the controller's trial reads
    /// it, with its form files attached.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn zgate_set(&self, gate: u8) {
        self.shared.zgate.store(gate);
        self.shared.wake_work();
        if let Some(pool) = &self.shared.block_pool {
            pool.set_on(gate == zselect::GATE_RAW);
        }
    }

    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn hold_zpage_rename(&self, on: bool) {
        Db::set_zhold(&self.shared.zbuild_hold, ZHOLD_RENAME, on);
    }

    /// A test's: while `on`, a build that has ended, or failed, waits
    /// before the segment work takes it in (`ZHOLD_END`). Lifted before
    /// any settle of the form or the close, which wait for the build.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn hold_zpage_end(&self, on: bool) {
        Db::set_zhold(&self.shared.zbuild_hold, ZHOLD_END, on);
    }

    /// Whether a build that has ended is parked there.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn zpage_end_held(&self) -> bool {
        let h = self.shared.zbuild_hold.load(AtomicOrdering::Acquire);
        (h >> ZHOLD_WAITING) & h & ZHOLD_END != 0
    }

    /// Whether the builder's thread is parked at one of the holds. A test
    /// that lands something under a hold waits for this first: a build
    /// that has started is in its pages until it reaches the rename, and a
    /// merge landed before then cancels it, which one run in twelve beside
    /// a build did.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn zpage_build_waiting(&self) -> bool {
        let at = (ZHOLD_START | ZHOLD_RENAME) << ZHOLD_WAITING;
        self.shared.zbuild_hold.load(AtomicOrdering::Acquire) & at != 0
    }

    /// Whether the builder's thread is parked at a hold that is still set.
    /// A hold lifted leaves its thread's waiting bit standing until the
    /// thread wakes, which on a busy machine can be a while: a test that
    /// reads such a build as held, and moves the injected clock under it as
    /// it may under a held one, moves it under a build about to run.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn zpage_build_held(&self) -> bool {
        let h = self.shared.zbuild_hold.load(AtomicOrdering::Acquire);
        (h >> ZHOLD_WAITING) & h & (ZHOLD_START | ZHOLD_RENAME) != 0
    }

    #[cfg(feature = "testing")]
    pub(super) fn set_zhold(hold: &std::sync::atomic::AtomicU8, bit: u8, on: bool) {
        if on {
            hold.fetch_or(bit, AtomicOrdering::AcqRel);
        } else {
            hold.fetch_and(!bit, AtomicOrdering::AcqRel);
        }
    }

    /// What the last refusal of a form file said, kind first, or empty: the
    /// counts say a file was refused and a test wants the check that
    /// refused it.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn zpage_last_reject(&self) -> String {
        self.shared
            .z
            .last_reject
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default()
    }

    /// The live partitions that hold a form file: the segment's file name,
    /// the form file's attach number, its pages, and whether it is out of
    /// service.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn zpage_form_files(&self) -> Vec<(String, u64, usize, bool)> {
        self.await_landing();
        let _op = self.look();
        self.segs()
            .iter()
            .filter_map(|s| {
                let z = s.z.get()?;
                Some((s.name.clone(), z.id(), z.pages(), z.damaged()))
            })
            .collect()
    }
}
