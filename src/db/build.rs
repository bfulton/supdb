//! Building a block of the cache from the segments and the memtable.

use super::*;
use crate::bytes::misread;
use std::cell::Cell;

/// `Blob::key_at` through the door, copied into `out`: the boundary key of
/// a join the segment work makes (`bound_pieces_of`), from the raw file
/// whichever form serves the partition, where a handle's own join asks
/// `Reader::cache_key_at`.
pub(super) fn raw_key_into(seg: &Seg, rank: usize, out: &mut Vec<u8>) -> bool {
    match seg.raw().key_at(rank) {
        Some(k) => {
            out.clear();
            out.extend_from_slice(k);
            true
        }
        None => false,
    }
}

/// The key at `r` of the piece `p` for a walk that lays its ranks against a
/// partition's blocks, `lost` told of a rank whose record does not read: the
/// walk stops there as if the key were not below the boundary, and what it
/// answers is no bound for this block or a later one (`bounds_read`). In
/// place at each call, as the walk's own read of the key was.
#[inline(always)]
pub(super) fn key_or_lost<'a>(
    p: &'a Seg,
    r: usize,
    lost: &Cell<Option<usize>>,
) -> Option<&'a [u8]> {
    let key = p.raw().key_at(r);
    if key.is_none() {
        lost.set(Some(r));
    }
    key
}

/// The damage of the record a walk by `key_or_lost` met, where it met one.
pub(super) fn bounds_read(p: &Seg, lost: &Cell<Option<usize>>) -> Result<()> {
    lost.get().map_or(Ok(()), |r| lost_at(p, r))
}

/// Counts of the out-of-core asks a handle's slot has no room for: each is
/// bumped once a block's build or a bounds walk, and only where the store
/// is out of core or under an arm off by default, so a store-wide word on
/// a line no slot shares costs nothing a slot's would not. The slot's
/// three lines are full (`Slot`), and a handle's per-operation counters
/// are what they are for.
#[derive(Default)]
#[repr(align(128))]
pub(super) struct AskCounts {
    /// Piece runs whose directory words a block's build asked for, and
    /// those submitted (`Blob::willneed_dir`).
    pub(super) dir_runs: AtomicU64,
    pub(super) dir_submitted: AtomicU64,
    /// Pieces whose heads a bounds walk asked for, at a landing or a
    /// table's making, and those submitted (`ask_bounds_heads`).
    pub(super) bounds_heads: AtomicU64,
    pub(super) bounds_submitted: AtomicU64,
    /// Block boundaries a bounds walk placed by the boundary's head with
    /// no record read (`Options::bounds_by_heads`), and the boundary
    /// records the walks read: every boundary whose head is not its key
    /// with the option off, and under it those a key of the source fell
    /// inside the head's bracket of.
    pub(super) bounds_by_head: AtomicU64,
    pub(super) bounds_records: AtomicU64,
    /// Bounds walks a landing made before its publish, a piece against a
    /// partition each, and the landings that left theirs, or the rest of
    /// them, to a reader because no table stood to read them
    /// (`Options::land_bounds_read`).
    pub(super) land_bounds: AtomicU64,
    pub(super) land_bounds_left: AtomicU64,
    /// Bounds walks of every kind, a landing's and a reader's own
    /// (`block_bounds_of`): a reader's are these less the landing's.
    pub(super) bounds_walks: AtomicU64,
}

/// The most heads a bounds walk asks for at once
/// (`ask_bounds_heads`): eight megabytes, a million keys, past
/// which the walk reads as it goes.
pub(super) const BOUNDS_ASK_HEADS: usize = 1 << 20;

/// The heads of the piece `p` a walk of its keys against partition `seg`'s
/// block boundaries will read (`block_bounds_of`), asked of the kernel
/// together ahead of it (`ask_bounds_heads`): the piece's
/// ranks from where the partition's lower fence falls to where its upper
/// one does, by the top level's strides in memory, at most
/// `BOUNDS_ASK_HEADS`. The walk reads them in order and the heads are
/// advised random, so it took a fault a page. Counted on the store.
pub(super) fn ask_bounds_heads(shared: &Shared, seg: &Seg, p: &Seg) {
    let n = p.ord.len();
    let lo = if seg.lo.is_empty() {
        0
    } else {
        p.ord.stride_window(&seg.lo).map_or(0, |w| w.0)
    };
    let hi = match &seg.hi {
        Some(h) => p.ord.stride_window(h).map_or(n, |w| w.1),
        None => n,
    };
    let hi = hi.min(lo.saturating_add(BOUNDS_ASK_HEADS));
    shared
        .asks
        .bounds_heads
        .fetch_add(1, AtomicOrdering::Relaxed);
    if p.ord.willneed_heads(lo, hi) > 0 {
        shared
            .asks
            .bounds_submitted
            .fetch_add(1, AtomicOrdering::Relaxed);
    }
}

/// The first rank of the piece `p` at or past `from` whose key is not below
/// `bound`, or `end` where every key before it is, in a store under a cipher:
/// a bounds walk's step over it (`OrdIndex::advance_below_to`). Where the
/// bound's heads begin in a stride past `end`, it answers that stride's
/// first rank. The heads between are passed by the top level, which is in
/// memory from the first seek on, so that a step reads a stride of them and
/// the keys that tie however far it goes, with a rest before each key
/// (`Reader::bounds_rest`).
pub(super) fn advance_piece(
    p: &Seg,
    from: usize,
    end: usize,
    bound: &[u8],
    rd: &Reader,
    lost: &Cell<Option<usize>>,
) -> usize {
    let from = p.ord.stride_window(bound).map_or(from, |w| from.max(w.0));
    p.ord.advance_below_to(from, end, bound, |r| {
        rd.bounds_rest();
        key_or_lost(p, r, lost)
    })
}

/// The boundaries an upkeep pass's bounds walk places between two looks for
/// the ask to give the forms up.
pub(super) const BOUNDS_LOOK: u32 = 256;

/// The look an upkeep pass makes inside a walk of a partition's bounds
/// (`Reader::abandon_asked`), whose pin holds every table that lands behind
/// it, and whose walk is as long as the partition. Given up, the walk goes to
/// its end placing nothing (`over`), and its bounds are no one's (`done`). A
/// walk of any other handle's looks at nothing.
struct BoundsLook<'a> {
    rd: &'a Reader,
    walked: Cell<u32>,
    left: Cell<bool>,
}

impl<'a> BoundsLook<'a> {
    fn new(rd: &'a Reader) -> BoundsLook<'a> {
        BoundsLook {
            rd,
            walked: Cell::new(0),
            left: Cell::new(false),
        }
    }

    /// `advance`'s answer up to `end`, or `end` once the walk is given up,
    /// past which no boundary is read (`block_bounds_of`).
    fn over(&self, end: usize, advance: impl FnOnce() -> usize) -> usize {
        let n = self.walked.get() + 1;
        self.walked.set(n);
        if n.is_multiple_of(BOUNDS_LOOK) && self.rd.understudy && self.rd.abandon_asked() {
            self.left.set(true);
        }
        if self.left.get() {
            end
        } else {
            advance()
        }
    }

    fn done(&self, at: Vec<u32>) -> Result<Vec<u32>> {
        if self.left.get() {
            return Err(std::io::ErrorKind::Interrupted.into());
        }
        Ok(at)
    }
}

/// The bounds of the piece `p` against the partition `seg` as an upkeep pass
/// walks them in a store in the clear, with its look (`BoundsLook`). Out of
/// line, so that a read walks as it would with no look in the build.
#[cold]
#[inline(never)]
fn piece_bounds_looked(rd: &Reader, seg: &Seg, p: &Seg) -> Result<Vec<u32>> {
    let (lost, look) = (Cell::new(None), BoundsLook::new(rd));
    let at = block_bounds_of(
        seg,
        seg.blocks(),
        p.blob.keys(),
        rd.bounds_by_heads(),
        |k| p.ord.seek(p.cursor_from(k), |r| key_or_lost(p, r, &lost)),
        |i, end, bound| {
            look.over(end, || {
                p.ord
                    .advance_below_to(i, end, bound, |r| key_or_lost(p, r, &lost))
            })
        },
        |r, out| rd.cache_key_at(seg, r, out),
    )?;
    bounds_read(p, &lost)?;
    look.done(at)
}

/// `piece_bounds_looked` for the snapshot's keys (`BuildCtx::snap_bounds`).
#[cold]
#[inline(never)]
fn snap_bounds_looked(rd: &Reader, seg: &Seg, unsealed: &Snapshot) -> Result<Vec<u32>> {
    let look = BoundsLook::new(rd);
    let at = block_bounds_of(
        seg,
        seg.blocks(),
        unsealed.len(),
        rd.bounds_by_heads(),
        |k| unsealed.seek(k),
        |i, end, bound| look.over(end, || unsealed.advance_below(i, end, bound)),
        |r, out| rd.cache_key_at(seg, r, out),
    )?;
    look.done(at)
}

/// The bounds of the piece `p` against the partition `seg` in a store under
/// a cipher: the walk a store in the clear makes, with a rest before each
/// key it reads, `key_at` reading the partition's. Out of line, and asked
/// for once a walk, so that a store in the clear walks as it would with no
/// cipher in the build.
#[cold]
#[inline(never)]
pub(super) fn piece_bounds_rested(
    seg: &Seg,
    p: &Seg,
    by_heads: (bool, &AskCounts),
    rd: &Reader,
    key_at: &dyn Fn(usize, &mut Vec<u8>) -> bool,
) -> Result<Vec<u32>> {
    let (lost, look) = (Cell::new(None), BoundsLook::new(rd));
    let at = block_bounds_of(
        seg,
        seg.blocks(),
        p.blob.keys(),
        by_heads,
        |k| p.ord.seek(p.cursor_from(k), |r| key_or_lost(p, r, &lost)),
        |i, end, bound| look.over(end, || advance_piece(p, i, end, bound, rd, &lost)),
        |r, out| {
            rd.bounds_rest();
            key_at(r, out)
        },
    )?;
    bounds_read(p, &lost)?;
    look.done(at)
}

/// `piece_bounds_rested` for the snapshot's keys (`BuildCtx::snap_bounds`),
/// which are in memory.
#[cold]
#[inline(never)]
fn snap_bounds_rested(rd: &Reader, seg: &Seg, unsealed: &Snapshot) -> Result<Vec<u32>> {
    let look = BoundsLook::new(rd);
    let at = block_bounds_of(
        seg,
        seg.blocks(),
        unsealed.len(),
        rd.bounds_by_heads(),
        |k| unsealed.seek(k),
        |i, end, bound| look.over(end, || unsealed.advance_below(i, end, bound)),
        |r, out| {
            rd.bounds_rest();
            rd.cache_key_at(seg, r, out)
        },
    )?;
    look.done(at)
}

/// What a landing's walk of a piece's bounds waited for the device in the
/// boundary records it read, which the forms the bounds are for owe beside
/// what the writer and the reads waited (`Db::unscanned_look`): the thread's
/// wall less its time on a core, from the first record on, where it took a
/// fault in them. Such a record is one the heads alone do not place a key
/// against (`block_bounds_of`), as the boundary's own key written again is, and
/// under a bound the forms themselves keep it out. A walk that reads none, as
/// over keys whose heads are the whole of them, stamps nothing.
///
/// Told a stretch of records at a time (`RECORDS_TOLD`), beside what the scans
/// pay back meanwhile: told at a walk's end, the waits of a large partition's
/// were set against the scans since the last commit alone.
pub(super) struct RecordWaits<'a> {
    rd: &'a Reader,
    /// The records read of the stretch in progress, and the thread's faults,
    /// where they can be read, and its stamp (`zstamp`) ahead of the first.
    read: Cell<u32>,
    from: Cell<Option<(u64, (u64, std::time::Instant))>>,
}

/// The boundary records a landing's walk reads between two tellings of what
/// they waited, each of which reads the clocks and the thread's faults twice.
pub(super) const RECORDS_TOLD: u32 = 64;

impl<'a> RecordWaits<'a> {
    pub(super) fn new(rd: &'a Reader) -> RecordWaits<'a> {
        RecordWaits {
            rd,
            read: Cell::new(0),
            from: Cell::new(None),
        }
    }

    /// A record is about to be read.
    #[inline]
    pub(super) fn reading(&self) {
        let n = self.read.get();
        if n.is_multiple_of(RECORDS_TOLD) {
            self.begin();
        }
        self.read.set(n + 1);
    }

    #[cold]
    #[inline(never)]
    fn begin(&self) {
        self.over();
        let faults = self.rd.zcensus_faults();
        if let Some(i) = self.rd.opts.inject() {
            i.take_faults();
        }
        self.from.set(faults.map(|faults| (faults, zstamp())));
    }

    /// The stretch is over, and with the walk's last the walk.
    pub(super) fn over(&self) {
        let Some((before, (c0, t0))) = self.from.take() else {
            return;
        };
        let (cpu, wall, after) = self.rd.zcensus_since(c0, t0);
        if after.is_some_and(|after| before < after) {
            let wall = wall.as_nanos().min(u64::MAX as u128) as u64;
            self.rd
                .shared
                .fault_ns
                .fetch_add(wall.saturating_sub(cpu), AtomicOrdering::Relaxed);
        }
    }
}

/// The bounds of every level-0 piece in `segs` against every partition
/// whose range it meets, where the piece has none against that partition
/// yet: the same walk `BuildCtx::table_bounds` makes when a table is made,
/// and the same cache. With `ask`, out of core, each walk's heads are
/// asked for first (`ask_bounds_heads`); `by_heads` is the walk's
/// (`block_bounds_of`), and `walks` counts the walks made. `rd` is the
/// handle whose pin the walks read under, which rests as they go
/// (`Reader::bounds_rest`), and whose store owes what they waited
/// (`RecordWaits`). Whether all were made: none is from where `unread`,
/// asked ahead of each, says that nobody is left to read them, since what one
/// waited for may have had the forms given up that the rest are for
/// (`Db::unscanned_look`).
pub(super) fn bound_pieces_of(
    segs: &[std::sync::Arc<Seg>],
    ask: Option<&Shared>,
    by_heads: (bool, &AskCounts),
    walks: &AtomicU64,
    rd: &Reader,
    unread: &dyn Fn() -> bool,
) -> Result<bool> {
    let (parts, l0) = segs.split_at(segs.partition_point(|s| s.level > 0));
    for (seg, met) in parts.iter().zip(pieces_met(parts, l0).iter()) {
        let nblocks = seg.blocks();
        let against = seg.blob.id();
        for p in met.map(|j| &l0[j]) {
            if p.bounds.get(against).is_some() {
                continue;
            }
            if unread() {
                return Ok(false);
            }
            if let Some(shared) = ask {
                ask_bounds_heads(shared, seg, p);
            }
            walks.fetch_add(1, AtomicOrdering::Relaxed);
            let (lost, waits) = (Cell::new(None), RecordWaits::new(rd));
            let record = |r: usize, out: &mut Vec<u8>| {
                waits.reading();
                raw_key_into(seg, r, out)
            };
            let at = if rd.shared.pager.is_some() {
                piece_bounds_rested(seg, p, by_heads, rd, &record)
            } else {
                block_bounds_of(
                    seg,
                    nblocks,
                    p.blob.keys(),
                    by_heads,
                    |k| p.ord.seek(p.cursor_from(k), |r| key_or_lost(p, r, &lost)),
                    |i, end, bound| {
                        p.ord
                            .advance_below_to(i, end, bound, |r| key_or_lost(p, r, &lost))
                    },
                    record,
                )
            };
            waits.over();
            match at {
                Ok(at) if lost.get().is_none() => p.bounds.put(against, std::sync::Arc::new(at)),
                Ok(_) => {}
                // A landing is not refused over a standing piece's damage:
                // the scan that needs the bounds takes them, and answers it.
                Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {}
                Err(e) => return Err(e),
            }
        }
    }
    Ok(true)
}

/// A block's run of each base, oldest first, with the cuts its bounds
/// carry: `None` past the bases or for a base without bounds.
pub(super) type FrozenRuns<'c> = [Option<(std::ops::Range<usize>, Cuts<'c>)>; MAX_FROZEN];

/// What building a cached block reads, and nothing the cache keeps: the
/// segments, the live and the frozen memtables, and whether any source holds
/// a tombstone. A handle makes one over the state it holds for every build
/// and every settle; the builder ahead of the reader is a handle holding the
/// state as of a commit, and the store splices in the keys written after that
/// commit when it installs a block.
pub(super) struct BuildCtx<'s> {
    /// The handle the build reads a covered partition through: its memo of
    /// decoded groups and the gate, for the form file's dispatch
    /// (`Reader::cache_scan` and its kin).
    pub(super) rd: &'s Reader,
    /// The watermark the live memtable's chains are walked under.
    pub(super) wm: u64,
    pub(super) mem: &'s MemTable,
    /// The frozen tables, oldest first.
    pub(super) frozen: &'s [std::sync::Arc<MemTable>],
    pub(super) tombs: bool,
    /// Overlay keys from which a block is built as a merged copy rather
    /// than as resolved deltas: `CACHE_DENSE`, or one for the writer
    /// under canonical forms, whose readers walk a form as the one
    /// structure over the block and never merge it with a source.
    pub(super) dense_from: usize,
    /// The handle's stale set, held for the build: see `Snapshot::vals`.
    pub(super) stale: std::cell::Ref<'s, SlotSet>,
    /// Where `take_offs` keeps the chain-offset scratch between uses.
    pub(super) offs: Option<&'s std::cell::RefCell<Vec<usize>>>,
    /// Whether a block the unsealed run covers is copied now or walked. A
    /// read's first touch walks it: every partition record under a run that
    /// covers the block is masked by its update's tombstone, so a copy of
    /// such a block is a copy of the run, and the walk streams the run
    /// itself. The writer's fill at a commit, the builder ahead and a
    /// promotion copy, since they run where no read waits or for a block
    /// whose reads have repaid it.
    pub(super) copy_dense: bool,
    /// A block wide by its count built as a copy, kept past the wide bound
    /// (`Options::forms_copy_hot_wide`), where the build would answer the
    /// wide form.
    pub(super) wide_copy: bool,
    /// See `Options::forms_to_fit`.
    pub(super) fit: bool,
}

impl<'s> BuildCtx<'s> {
    /// Whether a copy this context builds is one stream of fixed-size
    /// records where its entries allow it (`Options::copy_packed`).
    pub(super) fn packs(&self) -> bool {
        self.rd.opts.copy_packed
    }
    /// A copy as its build finished it, counted where it came out packed.
    /// None where it came to more than a form holds.
    pub(super) fn built(&self, build: CopyBuild) -> Option<CachedBlock> {
        self.refused(build.refused);
        let blk = build.finish()?;
        if blk.fixed.is_some() {
            self.rd.fs().copy_packs.add(0, 1);
        }
        Some(blk)
    }
    /// The values a build was handed past what its form holds, counted
    /// (`Reader::form_bounds`): a long run is refused by its extents, and
    /// what comes to one is a memtable's chain or a sum of short runs.
    pub(super) fn refused(&self, _n: u64) {
        #[cfg(feature = "testing")]
        if _n > 0 {
            self.rd
                .shared
                .forms_refused
                .fetch_add(_n, AtomicOrdering::Relaxed);
        }
    }
    /// The form of a block whose keys are too many, or whose values too
    /// many bytes (`heavy`), for one that copies them: walked in its
    /// sources, a scan's window at a time.
    fn wide_form(&self, table: &BlockTable, b: usize, covered: bool, heavy: bool) -> Cached {
        Cached::Wide(WideBlock {
            sorted: self.sorted_filed(&table.added[b]),
            seen: table.added[b].len(),
            covered,
            walks: 0,
            rent_keys: 0,
            heavy,
            short: false,
            counted_by: CountedBy::new(),
        })
    }
    /// Whether the runs the overlay's keys hold in the level-0 pieces are
    /// few enough bytes for a form to copy, by the extents alone: a long
    /// run is found by its length and not by reading it. Taken off `left`,
    /// the bytes the form may still hold. A piece whose every run lies in
    /// its index has none long.
    pub(super) fn held_fits(src: Sources, ov: &Overlay, left: &mut usize) -> bool {
        ov.held.iter().all(|&(_, j, rank, _)| {
            let p = &src.l0[j];
            !p.blob.has_blocks()
                || p.raw()
                    .exts_at(rank)
                    .is_none_or(|(_, exts)| run_fits(run_bytes(&exts), left))
        })
    }
    /// Whether a copy of the ranks under the overlay reads few enough bytes
    /// from the segments for a form to hold, by the extents alone. A record
    /// the overlay masks is counted with the rest.
    fn copy_fits(
        src: Sources,
        pr: &mut PartReader<'_>,
        ranks: std::ops::Range<usize>,
        ov: &Overlay,
        left: &mut usize,
    ) -> bool {
        BuildCtx::held_fits(src, ov, left)
            && (!src.seg.blob.has_blocks() || ranks.into_iter().all(|r| pr.run_fits(r, left)))
    }
    /// Where a partition's block boundaries fall in every level-0 piece
    /// meeting its range, `met` of `l0`, oldest first (`pieces_met`,
    /// `State::pieces_met_at`): the source map a table starts from beside the
    /// snapshot's (`snap_bounds`).
    pub(super) fn table_bounds(
        &self,
        seg: &Seg,
        l0: &[std::sync::Arc<Seg>],
        met: impl IntoIterator<Item = usize>,
    ) -> Result<(PieceBounds, PieceRanks)> {
        let nblocks = seg.blocks();
        let against = seg.blob.id();
        let mut pieces = Vec::new();
        let mut ranks = Vec::new();
        for j in met {
            let p = &l0[j];
            let at = match p.bounds.get(against) {
                Some(at) => at,
                None => {
                    if out_of_core(&self.rd.opts, self.rd.shared.zgate.load()) {
                        ask_bounds_heads(&self.rd.shared, seg, p);
                    }
                    let by_heads = self.rd.bounds_by_heads();
                    let at = std::sync::Arc::new(if self.rd.shared.pager.is_some() {
                        let key_at = |r, out: &mut _| self.rd.cache_key_at(seg, r, out);
                        piece_bounds_rested(seg, p, by_heads, self.rd, &key_at)?
                    } else if self.rd.understudy {
                        piece_bounds_looked(self.rd, seg, p)?
                    } else {
                        let lost = Cell::new(None);
                        let at = block_bounds_of(
                            seg,
                            nblocks,
                            p.blob.keys(),
                            by_heads,
                            |k| p.ord.seek(p.cursor_from(k), |r| key_or_lost(p, r, &lost)),
                            |i, end, bound| {
                                p.ord
                                    .advance_below_to(i, end, bound, |r| key_or_lost(p, r, &lost))
                            },
                            |r, out| self.rd.cache_key_at(seg, r, out),
                        )?;
                        bounds_read(p, &lost)?;
                        at
                    });
                    p.bounds.put(against, at.clone());
                    at
                }
            };
            pieces.push((j, at));
            // Ranks against another partition are no ranks.
            ranks.push(p.ranks.get(against));
        }
        Ok((pieces, ranks))
    }
    /// The snapshot's positions at a partition's fences: what the bounds
    /// hold at their two ends, without the walk between.
    pub(super) fn snap_span(seg: &Seg, unsealed: &Snapshot) -> (u32, u32) {
        let lo = if seg.lo.is_empty() {
            0
        } else {
            unsealed.seek(&seg.lo)
        };
        let hi = match &seg.hi {
            Some(h) => unsealed.seek(h).max(lo),
            None => unsealed.len(),
        };
        (lo as u32, hi as u32)
    }

    /// A cut carried with a key, as `cut_at` would answer it for a walk
    /// standing at `rank` and ending at `end`.
    pub(super) fn cut_known(cut: u32, rank: usize, end: usize) -> (usize, Ordering) {
        let c = (cut >> 1) as usize;
        debug_assert!(
            cfg!(supdb_guided) || misread() || c >= rank,
            "an overlay key's cut is behind the walk"
        );
        let c = c.max(rank);
        if c >= end {
            (end, Ordering::Greater)
        } else if cut & 1 == 1 {
            (c, Ordering::Equal)
        } else {
            (c, Ordering::Greater)
        }
    }
    /// Where the snapshot's keys fall against the partition's block
    /// boundaries, resting as it goes (`Reader::bounds_rest`): a caller with
    /// a cursor over the partition puts it down first (`Reader::snap_ahead`).
    pub(super) fn snap_bounds(
        rd: &Reader,
        seg: &Seg,
        nblocks: usize,
        unsealed: &Snapshot,
    ) -> Result<std::sync::Arc<SnapBounds>> {
        let against = seg.blob.id();
        if let Some(at) = unsealed.bounds.get(against) {
            return Ok(at);
        }
        let at = if rd.shared.pager.is_some() {
            snap_bounds_rested(rd, seg, unsealed)?
        } else if rd.understudy {
            snap_bounds_looked(rd, seg, unsealed)?
        } else {
            block_bounds_of(
                seg,
                nblocks,
                unsealed.len(),
                rd.bounds_by_heads(),
                |k| unsealed.seek(k),
                |i, end, bound| unsealed.advance_below(i, end, bound),
                |r, out| rd.cache_key_at(seg, r, out),
            )?
        };
        let sb = std::sync::Arc::new(SnapBounds::new(at));
        unsealed.bounds.put(against, sb.clone());
        Ok(sb)
    }
    /// The memtables' keys of a block, in order: a run of the
    /// snapshot's live entries, a run of each base's frozen ones, and the
    /// filed keys, merged, a key more than one of them holds folded into
    /// one. The filed keys are put in key order here unless `sorted` says
    /// they are, with their keys resolved once; sorting the slots through
    /// a key read per compare cost a dense block's build measurably.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn overlay_mem<'a>(
        &'a self,
        unsealed: &'a Snapshot,
        snap: std::ops::Range<usize>,
        cuts: Cuts<'_>,
        frozen: &FrozenRuns<'_>,
        filed: &[(u32, u32)],
        sorted: bool,
        cap: usize,
    ) -> Result<Vec<Over<'a>>> {
        if cap != usize::MAX && sorted {
            return self.overlay_mem_capped(unsealed, snap, cuts, frozen, filed, cap);
        }
        let run = |s: &'a Snapshot,
                   r: std::ops::Range<usize>,
                   cuts: Cuts<'_>,
                   uk: &dyn Fn(&SnapKey) -> UKey| {
            let mut out: Vec<Over<'a>> = Vec::with_capacity(r.len());
            for i in r {
                let (k, sk) = s
                    .get(i)
                    .ok_or_else(|| err("block cache: a snapshot bound did not resolve"))?;
                out.push(Over {
                    key: k,
                    sk: Some(uk(sk)),
                    cut: cuts.of(i),
                    pieces: 0..0,
                });
            }
            Ok::<_, std::io::Error>(out)
        };
        // The bases oldest first, then the live run: a key's cut is the
        // first list's that knows it.
        let mut out: Vec<Over<'a>> = Vec::new();
        for (i, (base, f)) in unsealed.bases.iter().zip(frozen).enumerate() {
            let Some((fr, fcuts)) = f else { continue };
            if fr.is_empty() {
                continue;
            }
            let fout = run(base, fr.clone(), *fcuts, &|e| {
                debug_assert_eq!(e.mem, u32::MAX, "a base holds no live entry");
                UKey::frozen(i, e.frozen, e.frun)
            })?;
            out = if out.is_empty() {
                fout
            } else {
                Self::fold_overs(out, fout, UKey::merge, cap)
            };
        }
        let lout = run(unsealed, snap, cuts, &|e| {
            debug_assert_eq!(e.frozen, u32::MAX, "a live run holds no frozen entry");
            UKey::live(e.mem, e.lrun)
        })?;
        out = if out.is_empty() {
            lout
        } else if lout.is_empty() {
            out
        } else {
            Self::fold_overs(out, lout, UKey::merge, cap)
        };
        if filed.is_empty() {
            return Ok(out);
        }
        let key_of = |slot: u32| self.mem.key_of(self.mem.entry(slot as usize));
        let mut fresh: Vec<Over> = filed
            .iter()
            .map(|&(i, cut)| Over {
                key: key_of(i),
                sk: Some(UKey::live(i, NO_RUN)),
                cut,
                pieces: 0..0,
            })
            .collect();
        if !sorted {
            fresh.sort_by(|x, y| x.key.cmp(y.key));
        }
        if out.is_empty() {
            return Ok(fresh);
        }
        // A key in both is one key: the snapshot's entry names its frozen
        // slots, the side list's the live slot created since, and the live
        // one's tombstone must cut the frozen values. Merged as two entries
        // they came out as two keys, the tombstone cutting nothing, and the
        // test that scans between a seal and a live delete found it.
        Ok(Self::fold_overs(out, fresh, UKey::merge, cap))
    }
    /// `overlay_mem` for a walk that takes at most `cap` of its keys, with
    /// the filed keys in key order: the sources merged by their heads and
    /// stopped at the `cap`th key, where each source's window was listed
    /// whole and the lists folded. A key's
    /// entry is folded from its sources in `overlay_mem`'s order -- the
    /// bases oldest first, the live run, the keys filed since -- and its cut
    /// is the first of theirs a source knows.
    pub(super) fn overlay_mem_capped<'a>(
        &'a self,
        unsealed: &'a Snapshot,
        snap: std::ops::Range<usize>,
        cuts: Cuts<'_>,
        frozen: &FrozenRuns<'_>,
        filed: &[(u32, u32)],
        cap: usize,
    ) -> Result<Vec<Over<'a>>> {
        // A source: a run of a snapshot (a base's, `Some(i)`, or the live
        // one's) or the filed keys, with its head's key and prefix.
        enum Run<'s, 'c> {
            Snap(&'s Snapshot, Option<usize>, Cuts<'c>),
            Filed(&'c [(u32, u32)]),
        }
        // A source and its head: the key, its prefix, its entry and its cut,
        // read once as the head moves onto it.
        struct Src<'s, 'c> {
            run: Run<'s, 'c>,
            at: usize,
            end: usize,
            key: &'s [u8],
            pre: (u64, u64),
            uk: UKey,
            cut: u32,
        }
        let key_of = |slot: u32| self.mem.key_of(self.mem.entry(slot as usize));
        let load = |src: &mut Src<'a, '_>| -> Result<()> {
            match src.run {
                Run::Snap(s, base, sc) => {
                    let (k, e) = s
                        .get(src.at)
                        .ok_or_else(|| err("block cache: a snapshot bound did not resolve"))?;
                    src.key = k;
                    src.uk = match base {
                        Some(i) => {
                            debug_assert_eq!(e.mem, u32::MAX, "a base holds no live entry");
                            UKey::frozen(i, e.frozen, e.frun)
                        }
                        None => {
                            debug_assert_eq!(
                                e.frozen,
                                u32::MAX,
                                "a live run holds no frozen entry"
                            );
                            UKey::live(e.mem, e.lrun)
                        }
                    };
                    src.cut = sc.of(src.at);
                }
                Run::Filed(f) => {
                    let (slot, c) = f[src.at];
                    src.key = key_of(slot);
                    src.uk = UKey::live(slot, NO_RUN);
                    src.cut = c;
                }
            }
            src.pre = key_prefix(src.key);
            Ok(())
        };
        let mut runs: Vec<(Run<'a, '_>, std::ops::Range<usize>)> =
            Vec::with_capacity(MAX_FROZEN + 2);
        for (i, (base, f)) in unsealed.bases.iter().zip(frozen).enumerate() {
            if let Some((fr, fcuts)) = f {
                runs.push((Run::Snap(base, Some(i), *fcuts), fr.clone()));
            }
        }
        runs.push((Run::Snap(unsealed, None, cuts), snap));
        runs.push((Run::Filed(filed), 0..filed.len()));
        let mut srcs: Vec<Src<'a, '_>> = Vec::with_capacity(runs.len());
        for (run, r) in runs {
            if r.start < r.end {
                let mut src = Src {
                    run,
                    at: r.start,
                    end: r.end,
                    key: &[],
                    pre: (0, 0),
                    uk: UKey::NONE,
                    cut: u32::MAX,
                };
                load(&mut src)?;
                srcs.push(src);
            }
        }
        let mut out: Vec<Over<'a>> = Vec::with_capacity(cap.min(64));
        while out.len() < cap && !srcs.is_empty() {
            // The least head, by prefix and then by key.
            let mut l = 0usize;
            for i in 1..srcs.len() {
                let (h, m) = (&srcs[i], &srcs[l]);
                let less = match h.pre.cmp(&m.pre) {
                    Ordering::Less => true,
                    Ordering::Greater => false,
                    Ordering::Equal => h.key < m.key,
                };
                if less {
                    l = i;
                }
            }
            let (k, kp) = (srcs[l].key, srcs[l].pre);
            let mut sk: Option<UKey> = None;
            let mut cut = u32::MAX;
            let mut spent = false;
            for (i, src) in srcs.iter_mut().enumerate() {
                if i != l && (src.pre != kp || src.key != k) {
                    continue;
                }
                sk = Some(match sk {
                    Some(prev) => UKey::merge(prev, src.uk),
                    None => src.uk,
                });
                if cut == u32::MAX {
                    cut = src.cut;
                }
                src.at += 1;
                if src.at < src.end {
                    load(src)?;
                } else {
                    spent = true;
                }
            }
            if spent {
                srcs.retain(|s| s.at < s.end);
            }
            out.push(Over {
                key: k,
                sk,
                cut,
                pieces: 0..0,
            });
        }
        Ok(out)
    }
    /// Two key-ordered lists of overlay keys, each holding a key once,
    /// merged into one where a key both hold is one entry: `fold` makes
    /// its entry from the first list's and the second's, and its cut is
    /// whichever of theirs is known, the first list's first.
    pub(super) fn fold_overs<'a>(
        a: Vec<Over<'a>>,
        b: Vec<Over<'a>>,
        fold: impl Fn(UKey, UKey) -> UKey,
        cap: usize,
    ) -> Vec<Over<'a>> {
        let mut merged = Vec::with_capacity((a.len() + b.len()).min(cap));
        let (mut a, mut b) = (a.into_iter().peekable(), b.into_iter().peekable());
        // The first `cap` keys of the merge are the first `cap` of either
        // list's merged, so the merge stops there.
        while merged.len() < cap {
            match (a.peek(), b.peek()) {
                (None, None) => break,
                (Some(_), None) => merged.push(a.next().unwrap()),
                (None, Some(_)) => merged.push(b.next().unwrap()),
                (Some(x), Some(y)) => match x.key.cmp(y.key) {
                    Ordering::Less => merged.push(a.next().unwrap()),
                    Ordering::Greater => merged.push(b.next().unwrap()),
                    Ordering::Equal => {
                        let (x, y) = (a.next().unwrap(), b.next().unwrap());
                        let (xs, ys) =
                            (x.sk.expect("a memtable key"), y.sk.expect("a memtable key"));
                        merged.push(Over {
                            key: x.key,
                            sk: Some(fold(xs, ys)),
                            cut: if x.cut != u32::MAX { x.cut } else { y.cut },
                            pieces: 0..0,
                        });
                    }
                },
            }
        }
        merged
    }
    /// The filed entries of a block in key order.
    pub(super) fn sorted_filed(&self, filed: &[(u32, u32)]) -> Vec<(u32, u32)> {
        let key_of = |slot: u32| self.mem.key_of(self.mem.entry(slot as usize));
        let mut v = filed.to_vec();
        v.sort_by(|x, y| key_of(x.0).cmp(key_of(y.0)));
        v
    }
    /// The memtables' keys and the pieces' over given runs, folded by key
    /// with the pieces holding it oldest first.
    pub(super) fn overlay_runs<'a>(
        &'a self,
        src: Sources<'a>,
        mem: Vec<Over<'a>>,
        pieces: &[PieceRun<'_>],
        snap: &'a Snapshot,
        cap: usize,
    ) -> Result<Overlay<'a>> {
        let stale: &'a SlotSet = &self.stale;
        let mut held: Vec<(&[u8], usize, usize, u32)> = Vec::new();
        // Each key's leading sixteen bytes as two words, and where each
        // piece's run starts and ends in `held`.
        let mut pre: Vec<(u64, u64)> = Vec::new();
        let mut runs: Vec<(usize, usize)> = Vec::with_capacity(pieces.len());
        // Out of core, every piece's records over the block asked for
        // before any is read: a block's updates sit in as many pieces as
        // touched its range, a page in each, and read one fault at a time
        // each page was a device round trip of its own
        // (`Reader::pieces_willneed`).
        if self.rd.pieces_willneed() {
            // The directory words first, every piece's together: the
            // record asks below read them, a cold page each -- fifteen
            // thousand of the full-rewrite pass's eighty-five thousand
            // major faults at ten million keys under 1.25 GiB were those
            // reads.
            for (j, run, _) in pieces {
                if run.start < run.end {
                    let n = src.l0[*j]
                        .raw()
                        .willneed_dir(run.start, run.end - run.start);
                    let asks = &self.rd.shared.asks;
                    asks.dir_runs.fetch_add(1, AtomicOrdering::Relaxed);
                    if n > 0 {
                        asks.dir_submitted.fetch_add(1, AtomicOrdering::Relaxed);
                    }
                }
            }
        }
        if self.rd.pieces_willneed() {
            for (j, run, _) in pieces {
                if run.start < run.end {
                    let n = src.l0[*j].raw().willneed_ranks(
                        run.start,
                        run.end - run.start,
                        WILLNEED_CAP,
                    );
                    self.rd.zbump(|s| &s.zwillneeds);
                    if n > 0 {
                        self.rd.zbump(|s| &s.zwillneedasks);
                    }
                }
            }
        }
        if cap != usize::MAX {
            return Self::overlay_capped(src, mem, pieces, snap, stale, cap);
        }
        for (j, run, ranks) in pieces {
            let p = &src.l0[*j];
            let start = held.len();
            for r in run.clone() {
                let k = p
                    .raw()
                    .key_at(r)
                    .ok_or_else(|| err("block cache: a rank did not resolve"))?;
                let cut = ranks.map_or(u32::MAX, |v| v[r]);
                pre.push(key_prefix(k));
                held.push((k, *j, r, cut));
            }
            if held.len() > start {
                runs.push((start, held.len()));
            }
        }
        if held.is_empty() {
            return Ok(Overlay {
                over: mem,
                held,
                snap,
                stale,
                cut: false,
            });
        }
        // The pieces' runs, each in key order already, merged on their
        // keys' leading sixteen bytes as two words (`merge_runs`).
        if runs.len() > 1 {
            held = merge_runs(&held, &pre, &mut runs);
        }
        let mut over: Vec<Over> = Vec::with_capacity(mem.len() + held.len());
        let mut mem = mem.into_iter().peekable();
        let mut h = 0usize;
        while mem.peek().is_some() || h < held.len() {
            let take_mem = h >= held.len() || mem.peek().is_some_and(|m| m.key < held[h].0);
            if take_mem {
                over.push(mem.next().unwrap());
                continue;
            }
            let k = held[h].0;
            let from = h;
            let mut cut = u32::MAX;
            while h < held.len() && held[h].0 == k {
                if cut == u32::MAX {
                    cut = held[h].3;
                }
                h += 1;
            }
            let sk = if mem.peek().is_some_and(|m| m.key == k) {
                let m = mem.next().unwrap();
                if cut == u32::MAX {
                    cut = m.cut;
                }
                m.sk
            } else {
                None
            };
            over.push(Over {
                key: k,
                sk,
                cut,
                pieces: from as u32..h as u32,
            });
        }
        Ok(Overlay {
            over,
            held,
            snap,
            stale,
            cut: false,
        })
    }
    /// `overlay_runs` for a walk that takes at most `cap` of the overlay's
    /// keys: the memtables' keys and the pieces' runs merged by their
    /// heads, each piece's key read as its
    /// head moves, and stopped at the `cap`th key. The keys and the piece
    /// entries are `overlay_runs`' first `cap`, in its order: a key's
    /// pieces oldest first and its cut the first of theirs a source knows,
    /// then the memtables'.
    pub(super) fn overlay_capped<'a>(
        src: Sources<'a>,
        mem: Vec<Over<'a>>,
        pieces: &[PieceRun<'_>],
        snap: &'a Snapshot,
        stale: &'a SlotSet,
        cap: usize,
    ) -> Result<Overlay<'a>> {
        let key_at = |j: usize, r: usize| {
            src.l0[j]
                .raw()
                .key_at(r)
                .ok_or_else(|| err("block cache: a rank did not resolve"))
        };
        // Each piece's head: its index in `pieces`, rank, end, and key with
        // the key's leading sixteen bytes, oldest piece first.
        struct Head<'k> {
            at: usize,
            rank: usize,
            end: usize,
            key: &'k [u8],
            pre: (u64, u64),
        }
        let mut heads: Vec<Head<'a>> = Vec::with_capacity(pieces.len());
        for (at, (j, run, _)) in pieces.iter().enumerate() {
            if run.start < run.end {
                let key = key_at(*j, run.start)?;
                heads.push(Head {
                    at,
                    rank: run.start,
                    end: run.end,
                    key,
                    pre: key_prefix(key),
                });
            }
        }
        // The heads in order, by prefix, key and then piece, oldest first:
        // a key's pieces are the heads that lead, and a head that moves
        // finds its place from the front, where a piece whose keys run past
        // the others' stays in one compare.
        let ord = |a: &Head, b: &Head| match a.pre.cmp(&b.pre) {
            Ordering::Equal => a
                .key
                .cmp(b.key)
                .then_with(|| pieces[a.at].0.cmp(&pieces[b.at].0)),
            o => o,
        };
        heads.sort_by(ord);
        let mut held: Vec<(&'a [u8], usize, usize, u32)> = Vec::with_capacity(cap.min(256));
        let mut over: Vec<Over<'a>> = Vec::with_capacity(cap.min(mem.len() + 64));
        let mut mem = mem.into_iter().peekable();
        while over.len() < cap {
            let Some(h0) = heads.first() else {
                // No piece left: the rest is the memtables'.
                match mem.next() {
                    Some(m) => {
                        over.push(m);
                        continue;
                    }
                    None => break,
                }
            };
            let (k, kp) = (h0.key, h0.pre);
            if mem.peek().is_some_and(|m| m.key < k) {
                over.push(mem.next().unwrap());
                continue;
            }
            let mut n = 1usize;
            while n < heads.len() && heads[n].pre == kp && heads[n].key == k {
                n += 1;
            }
            let from = held.len();
            let mut cut = u32::MAX;
            for h in &mut heads[..n] {
                let (j, _, ranks) = &pieces[h.at];
                let c = ranks.map_or(u32::MAX, |v| v[h.rank]);
                if cut == u32::MAX {
                    cut = c;
                }
                held.push((h.key, *j, h.rank, c));
                h.rank += 1;
                if h.rank < h.end {
                    h.key = key_at(*j, h.rank)?;
                    h.pre = key_prefix(h.key);
                }
            }
            if n == 1 && heads[0].rank < heads[0].end {
                let mut i = 0usize;
                while i + 1 < heads.len() && ord(&heads[i + 1], &heads[i]) == Ordering::Less {
                    heads.swap(i, i + 1);
                    i += 1;
                }
            } else {
                heads.retain(|h| h.rank < h.end);
                heads.sort_by(ord);
            }
            let sk = if mem.peek().is_some_and(|m| m.key == k) {
                let m = mem.next().unwrap();
                if cut == u32::MAX {
                    cut = m.cut;
                }
                m.sk
            } else {
                None
            };
            over.push(Over {
                key: k,
                sk,
                cut,
                pieces: from as u32..held.len() as u32,
            });
        }
        Ok(Overlay {
            over,
            held,
            snap,
            stale,
            cut: false,
        })
    }
    /// Every key above the partition in block `b`, from the table's bounds;
    /// nothing is seeked. Block `b`'s filed keys with every cut a settle left
    /// unresolved resolved: through the same exact resolve the settle would
    /// have made, for this block alone, where the build reads its groups
    /// anyway. The list as it is where it holds none.
    pub(super) fn filed_cuts<'f>(
        &self,
        src: Sources<'_>,
        b: usize,
        filed: &'f [(u32, u32)],
    ) -> std::borrow::Cow<'f, [(u32, u32)]> {
        // A covered partition's filed cuts are found where the build's cursor stops at each key, as the
        // snapshot keys' are (`SnapBounds::cuts_of`); `LAZY_CUT` is the
        // search the overlay asks for.
        if !filed.iter().any(|&(_, c)| c == LAZY_CUT) || self.rd.zc(src.seg).is_some() {
            return std::borrow::Cow::Borrowed(filed);
        }
        let mut n = 0u64;
        let out: Vec<(u32, u32)> = filed
            .iter()
            .map(|&(slot, cut)| {
                if cut != LAZY_CUT {
                    return (slot, cut);
                }
                n += 1;
                let key = self.mem.key_of(self.mem.entry(slot as usize));
                let (bb, cut) = self.rd.cache_owner_of(src.seg, key, 0);
                debug_assert!(
                    cfg!(supdb_guided) || bb == b || cut == LAZY_CUT,
                    "a key filed by its span resolved to another block"
                );
                (slot, cut)
            })
            .collect();
        let fs = self.rd.fs();
        fs.lazy_cuts.add(1, n);
        std::borrow::Cow::Owned(out)
    }

    pub(super) fn overlay_all<'a>(
        &'a self,
        src: Sources<'a>,
        table: &BlockTable,
        b: usize,
        unsealed: &'a Snapshot,
    ) -> Result<Overlay<'a>> {
        let sb = table.snap_at(self.rd, src.seg, unsealed)?;
        let snap = sb.live.at[b] as usize..sb.live.at[b + 1] as usize;
        let cuts = sb.live.cuts_of(self.rd, b, src.seg, unsealed)?;
        let mut frozen: FrozenRuns<'_> = Default::default();
        for (i, (f, base)) in frozen.iter_mut().zip(&unsealed.bases).enumerate() {
            *f = match &sb.bases[i] {
                Some(fb) => Some((
                    fb.at[b] as usize..fb.at[b + 1] as usize,
                    fb.cuts_of(self.rd, b, src.seg, base)?,
                )),
                None => None,
            };
        }
        let filed = self.filed_cuts(src, b, &table.added[b]);
        let mem = self.overlay_mem(unsealed, snap, cuts, &frozen, &filed, false, usize::MAX)?;
        let pieces: Vec<PieceRun<'_>> = table
            .pieces
            .iter()
            .zip(&table.piece_ranks)
            .map(|((j, at), ranks)| {
                (
                    *j,
                    at[b] as usize..at[b + 1] as usize,
                    ranks.as_ref().map(|v| v.as_slice()),
                )
            })
            .collect();
        self.overlay_runs(src, mem, &pieces, unsealed, usize::MAX)
    }
    /// Every source's run over block `b`, summed: the entries a copy's
    /// merge reads (`Reader::copy_room`).
    pub(super) fn overlay_sum(table: &BlockTable, b: usize) -> usize {
        let bounds = table.snap_at.get();
        let snap = bounds.map_or(0, |sb| sb.live.over(b));
        let frozen: usize =
            bounds.map_or(0, |sb| sb.bases.iter().flatten().map(|f| f.over(b)).sum());
        let pieces: usize = table
            .pieces
            .iter()
            .map(|(_, at)| (at[b + 1] - at[b]) as usize)
            .sum();
        snap + frozen + table.added[b].len() + pieces
    }
    /// A floor under how many keys above the partition block `b` has, from
    /// the table's bounds alone: its largest source's run over it. Summing
    /// the runs was tried first, and a key updated in every seal is in every
    /// piece, so the sum counted it once per piece: with seven pieces over a
    /// range it called every hot block wide, and a wide block's walk merges
    /// every source for every scan through it. Any one source holds distinct
    /// keys, so its run is a floor; a block can hold more than the floor,
    /// spread thin across its sources, and the merge at `l0_trigger` bounds
    /// how thin.
    pub(super) fn overlay_count(table: &BlockTable, b: usize) -> usize {
        // Without the bounds the floor is under the filed keys and the
        // pieces alone, which is what the settle asks of it: whoever asks
        // whether a block is clean takes them first (`BlockTable::overlaid`).
        let runs = table.snap_at.get().map_or(0, |sb| {
            let bases = sb.bases.iter().flatten().map(|f| f.over(b));
            bases.fold(sb.live.over(b), usize::max)
        });
        let pieces = table
            .pieces
            .iter()
            .map(|(_, at)| (at[b + 1] - at[b]) as usize);
        runs.max(table.added[b].len())
            .max(pieces.max().unwrap_or(0))
    }
    /// A wide block's keys above the partition from `cursor` on, at most
    /// `limit` from each source and no more than `WIDE_WINDOW`: each source
    /// seeked to the cursor inside the block's run of it, and the runs merged
    /// as a build merges whole ones. What a scan of a wide block walks, and
    /// all it ever assembles of the block, whose length is the rent the walk
    /// pays (`Reader::wide_copy_pays`). Out of line, as `resnap` is: a build
    /// without the `cipher` feature inlined both into `scan_blocks`, whose
    /// loop over the partitions then loaded and spilled their snapshot's
    /// fields ahead of every scan, used on paths the scan did not take
    /// (`cost`, the `scan` probe).
    #[inline(never)]
    pub(super) fn overlay_window<'a>(
        &'a self,
        src: Sources<'a>,
        table: &BlockTable,
        b: usize,
        unsealed: &'a Snapshot,
        wide: &WideBlock,
        window: (&[u8], usize),
    ) -> Result<Overlay<'a>> {
        let (cursor, limit) = (window.0, window.1.min(WIDE_WINDOW));
        let window_of =
            |s: &Snapshot, s0: usize, s1: usize| BuildCtx::window_of(s, s0, s1, cursor, limit);
        let mut frontier: Option<&[u8]> = None;
        // Under a cipher the walk of the bounds rests, and the scan's cursor
        // stands: they are walked before it (`Reader::snap_ahead`).
        debug_assert!(
            self.rd.shared.pager.is_none() || table.snap_at.get().is_some(),
            "bounds walked under a standing cursor"
        );
        let sb = table.snap_at(self.rd, src.seg, unsealed)?;
        let live = &sb.live;
        let snap = window_of(unsealed, live.at[b] as usize, live.at[b + 1] as usize);
        Self::snap_cut(&mut frontier, unsealed, &snap, live.at[b + 1] as usize);
        let cuts = live.cuts_of(self.rd, b, src.seg, unsealed)?;
        let mut frozen: FrozenRuns<'_> = Default::default();
        for (i, (f, base)) in frozen.iter_mut().zip(&unsealed.bases).enumerate() {
            *f = match &sb.bases[i] {
                Some(fb) => {
                    let w = window_of(base, fb.at[b] as usize, fb.at[b + 1] as usize);
                    Self::snap_cut(&mut frontier, base, &w, fb.at[b + 1] as usize);
                    Some((w, fb.cuts_of(self.rd, b, src.seg, base)?))
                }
                None => None,
            };
        }
        let key_of = |slot: u32| self.mem.key_of(self.mem.entry(slot as usize));
        let f0 = wide.sorted.partition_point(|&(i, _)| key_of(i) < cursor);
        let f1 = wide.sorted.len().min(f0.saturating_add(limit));
        let filed = &wide.sorted[f0..f1];
        Self::cut_last(
            &mut frontier,
            f1 < wide.sorted.len(),
            filed.last().map(|&(i, _)| key_of(i)),
        );
        // A scan's walk takes at most `limit` of the overlay's keys, and the
        // window merges its sources only as far as the scan reads: merged
        // from every source in full, a scan starting among the inserts above
        // the store merged a limit from each of nine or ten pieces for the
        // limit it emitted, 28,000 instructions a scan on the scrambled E at
        // a hundred thousand keys, and about half that capped.
        let cap = limit;
        let mem = self.overlay_mem(unsealed, snap, cuts, &frozen, filed, true, cap)?;
        let pieces: Vec<PieceRun<'_>> = table
            .pieces
            .iter()
            .zip(&table.piece_ranks)
            .map(|((j, at), ranks)| {
                let p = &src.l0[*j];
                let (r0, r1) = (at[b] as usize, at[b + 1] as usize);
                // In the block's own run, by the records it is made of alone:
                // one the search stops at that does not read is the first the
                // merge below reads, and its damage.
                let (r, _) =
                    (p.ord).seek_in_exact(r0, r1, p.cursor_from(cursor), |i| p.raw().key_at(i));
                let end = r1.min(r.saturating_add(limit));
                Self::cut_last(
                    &mut frontier,
                    end < r1,
                    end.checked_sub(1).and_then(|i| p.raw().key_at(i)),
                );
                (*j, r..end, ranks.as_ref().map(|v| v.as_slice()))
            })
            .collect();
        // The memtables' keys capped at `cap` before the pieces' runs are
        // laid beside them: a capped list is a source cut at its last key.
        if mem.len() >= cap {
            Self::cut_last(&mut frontier, true, mem.last().map(|o| o.key));
        }
        let mut ov = self.overlay_runs(src, mem, &pieces, unsealed, cap)?;
        // And the merge of the two capped at `cap` again.
        if ov.over.len() >= cap {
            Self::cut_last(&mut frontier, true, ov.over.last().map(|o| o.key));
        }
        Self::window_cut(&mut ov, frontier);
        Ok(ov)
    }
    /// The oldest source whose values for an overlay key are live: 0 with no
    /// tombstone in the way, else one past the newest source holding one.
    /// Sources are numbered oldest to newest -- the partition 0, level-0
    /// pieces 1 through their count, the frozen memtables oldest first, the
    /// live one. `look` is the live chain's, the one its values are then read
    /// from; `None` where the snapshot carries the key's run or the live
    /// table lacks the key.
    pub(super) fn oldest_live(
        &self,
        em: &Emit,
        ov: &Overlay,
        o: &Over,
        held: &[(&[u8], usize, usize, u32)],
        src: Sources,
        look: Option<&Look<'_>>,
    ) -> usize {
        let nc = src.l0.len();
        let mut start = 0usize;
        // Asked with a look in hand as well where a write may land under this
        // read: what `tombs` answered when the context was made is of the
        // chain as it stood then.
        if em.tombs || (look.is_some() && self.rd.unbounded()) {
            if let Some(sk) = o.sk {
                let live_tomb = match look {
                    Some(l) => self.mem.look_tomb(l, self.wm),
                    None => sk.mem != u32::MAX && ov.snap.run_has_tomb(sk.lrun, self.wm),
                };
                let nf = self.frozen.len();
                if live_tomb {
                    start = nc + 1 + nf;
                } else {
                    // The frozen tables newest first: the newest holding
                    // a tombstone is the cut.
                    for (i, fr) in self.frozen.iter().enumerate().rev() {
                        let (slot, run) = sk.fz[i];
                        let tomb = slot != u32::MAX
                            && if run != NO_RUN {
                                ov.snap.frozen_run_has_tomb(i, run, SEE_ALL)
                            } else {
                                fr.has_tomb(fr.entry(slot as usize), SEE_ALL)
                            };
                        if tomb {
                            start = nc + 1 + i;
                            break;
                        }
                    }
                }
            }
            if start == 0 {
                for &(_, j, rank, _) in held.iter().rev() {
                    let p = &src.l0[j];
                    if !p.tombs {
                        continue;
                    }
                    // A record that does not read cuts too: its own read says
                    // so, before a value it may have deleted is handed over.
                    let cuts = (p.raw().exts_at(rank))
                        .is_none_or(|(_, exts)| exts.iter().any(|e| e.is_tombstone()));
                    if cuts {
                        start = j + 1;
                        break;
                    }
                }
            }
        }
        start
    }
    /// One overlay key emitted as `scan_merged` emits it. Sources are
    /// numbered oldest to newest -- the partition 0, level-0 pieces 1 through
    /// their count, the frozen memtables oldest first, the live one -- and
    /// the newest that holds a tombstone for the key cuts every older one.
    /// `part` names the partition's own record for the key, if it has one,
    /// and the block's reader to read it through. Whether a value was handed
    /// over: a key a delete left none of is no key of a scan's.
    pub(super) fn emit_over<F: FnMut(&[u8], &[u8])>(
        &self,
        f: &mut F,
        em: &mut Emit,
        ov: &Overlay,
        oi: usize,
        part: Option<(usize, &mut PartReader<'_>)>,
        src: Sources,
    ) -> Result<bool> {
        let mut answered = false;
        let mut f = |k: &[u8], v: &[u8]| {
            answered = true;
            f(k, v)
        };
        let o = &ov.over[oi];
        let held = &ov.held[o.pieces.start as usize..o.pieces.end as usize];
        let nc = src.l0.len();
        let key = o.key;
        // A key no partition record of its own and one source holds emits
        // that source whatever the search finds: the search names the
        // oldest source to emit, and a lone source is at or past it. The
        // search for every key was a third of the overlay's 620
        // instructions a key on the scrambled E's inserts above the store.
        let lone = part.is_none()
            && held.len()
                + o.sk.map_or(0, |sk| {
                    usize::from(sk.mem != u32::MAX)
                        + sk.fz[..self.frozen.len()]
                            .iter()
                            .filter(|&&(slot, _)| slot != u32::MAX)
                            .count()
                })
                <= 1;
        // The live chain, unless the snapshot carries its run.
        let look = o
            .sk
            .as_ref()
            .filter(|sk| sk.mem != u32::MAX && (sk.lrun == NO_RUN || ov.stale.contains(&sk.mem)))
            .map(|sk| self.mem.look(self.mem.entry(sk.mem as usize)));
        let start = if lone {
            0
        } else {
            self.oldest_live(em, ov, o, held, src, look.as_ref())
        };
        #[cfg(test)]
        if look.is_some() && !lone {
            race_held::emit_of_older();
        }
        if start == 0 {
            if let Some((r, pr)) = part {
                pr.values_at(r, &mut |v| f(key, v))?;
            }
        }
        for &(_, j, rank, _) in held {
            if j + 1 >= start {
                src.l0[j]
                    .raw()
                    .values_at(rank, |v| f(key, v))
                    .map_err(|e| src.l0[j].said("block cache read", e))?;
            }
        }
        if let Some(sk) = o.sk {
            for (i, fr) in self.frozen.iter().enumerate() {
                let (slot, run) = sk.fz[i];
                if slot == u32::MAX || nc + 1 + i < start {
                    continue;
                }
                if run != NO_RUN {
                    ov.snap.frozen_run_values(i, run, SEE_ALL, |v| f(key, v));
                } else {
                    let e = fr.entry(slot as usize);
                    fr.live_offs_into(e, &mut em.scratch, SEE_ALL);
                    for &off in em.scratch.iter() {
                        f(key, fr.value_at(off));
                    }
                }
            }
            if let Some(l) = &look {
                self.mem
                    .look_values(l, self.wm, &mut em.scratch, |v| f(key, v));
            } else if sk.mem != u32::MAX {
                ov.snap.run_values(sk.lrun, self.wm, |v| f(key, v));
            }
        }
        Ok(answered)
    }
    /// The walk over the partition's ranks with the overlay's keys laid over:
    /// the walk `scan_partitions` makes, on a block, with every source.
    /// `on_key` sees every key once before its values, tombstone-only keys
    /// included, which is what a copy needs and a caller's closure does not.
    /// Answers the keys that handed over a value, which a scan's limit
    /// counts, and whether every overlay key it emitted replaced a partition
    /// record of its own, which is `copy_block`'s identity.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn walk_block<F: FnMut(&[u8], &[u8]), K: FnMut(&[u8])>(
        &self,
        src: Sources,
        pr: &mut PartReader<'_>,
        ranks: std::ops::Range<usize>,
        ov: &Overlay,
        limit: usize,
        mut on_key: K,
        mut f: F,
    ) -> Result<(usize, bool)> {
        let mut oi = 0usize;
        let hi = ranks.end;
        let mut seen = 0usize;
        let mut rank = ranks.start;
        let mut em: Option<Emit> = None;
        let mut all_same = true;
        while seen < limit {
            let end = rank.saturating_add(limit - seen).min(hi);
            let next = ov.over.get(oi);
            // A cut window holds nothing past its last key.
            if next.is_none() && ov.cut {
                break;
            }
            // The records below the next overlay key, and the key's cut:
            // the run to a cut a source carried, or the run until the key,
            // whose end is the cut, where the build searches.
            let mut g = |k: &[u8], v: &[u8]| {
                on_key(k);
                f(k, v)
            };
            let (bound, at_bound) = match next {
                Some(o) if o.cut != u32::MAX => {
                    let (bound, at) = BuildCtx::cut_known(o.cut, rank, end);
                    if bound > rank {
                        pr.scan(rank, bound - rank, &mut g)?;
                    }
                    (bound, at)
                }
                Some(o) if end > rank => pr.scan_until(rank, end, o.key, &mut g)?,
                _ => {
                    if end > rank {
                        pr.scan(rank, end - rank, &mut g)?;
                    }
                    (end, Ordering::Greater)
                }
            };
            if bound > rank {
                seen += bound - rank;
                rank = bound;
                if seen >= limit {
                    break;
                }
            }
            let Some(o) = next else { break };
            let same = rank < hi && at_bound == Ordering::Equal;
            all_same &= same;
            let em = em.get_or_insert_with(|| Emit {
                tombs: self.tombs,
                scratch: self.take_offs(),
            });
            on_key(o.key);
            let answered =
                self.emit_over(&mut f, em, ov, oi, same.then_some((rank, &mut *pr)), src)?;
            if same {
                rank += 1;
            }
            oi += 1;
            seen += usize::from(answered);
        }
        if let Some(em) = em {
            self.give_offs(em.scratch);
        }
        Ok((seen, all_same))
    }
    /// The cached form of block `b`, built on its first touch:
    /// `Clean` with no key above the partition in its range, resolved
    /// deltas with a few, and a merged copy when it is dense with them.
    ///
    /// Building on the first touch was measured against walking the block
    /// through its overlay once and building on the second: on one store
    /// of three million keys, five of every six blocks E touched it
    /// touched again, and each of those paid the overlay twice. At thirty
    /// million, where a copy's build is sixty microseconds of cold reads,
    /// the same variant left a sixth of the blocks E touched unbuilt after
    /// its pass and gained three to four percent on that pass, nothing on
    /// the next, which built every one of them: inside the spread, for a
    /// form more and a walk twice. Fetching every overlay key's memtable
    /// entry and newest chunk ahead of the build, in two sweeps so the
    /// misses overlap, was measured the same way and moved nothing: the
    /// build's cost is not those misses. Timed apart at thirty million, a
    /// copy's build is the pieces' key runs merged, the copy's three
    /// buffers allocated -- fresh heap pages faulted in as the cache
    /// grows, a quarter of the build -- eleven record walks between the
    /// overlay's keys, and twenty keys' values read from their sources,
    /// each a few microseconds and none the most of it.
    pub(super) fn materialize(
        &self,
        src: Sources,
        pr: Option<&mut PartReader<'_>>,
        table: &BlockTable,
        b: usize,
        unsealed: &Snapshot,
    ) -> Result<Cached> {
        if let Some(lost) = table.lost_over(b) {
            lost_at(src.seg, lost)?;
        }
        // Through the cursor a caller lends, else through one of this
        // build's own. The scan's walk lends none, though it holds one
        // across the partition (`Options::zpages_scan_cursor`): a build
        // moves the cursor to its keys' cuts and the walk after it starts
        // behind them, and placed afresh there the cursor decoded the group
        // it held again -- E at ten million keys under 1.25 GiB opened 6%
        // more groups with the memo hit a tenth less often -- where a
        // build's own cursor leaves its groups in the memo for the walk.
        match pr {
            Some(p) => self.materialize_with(src, p, table, b, unsealed),
            None => {
                let mut own = PartReader::new(self.rd, src.seg);
                self.materialize_with(src, &mut own, table, b, unsealed)
            }
        }
    }

    #[inline(always)]
    pub(super) fn materialize_with(
        &self,
        src: Sources,
        pr: &mut PartReader<'_>,
        table: &BlockTable,
        b: usize,
        unsealed: &Snapshot,
    ) -> Result<Cached> {
        let keys = src.seg.blob.keys();
        let lo = b * CACHE_BLOCK;
        let hi = ((b + 1) * CACHE_BLOCK).min(keys);
        let sb = table.snap_at(self.rd, src.seg, unsealed)?;
        let live = (sb.live.at[b + 1] - sb.live.at[b]) as usize;
        // Each base's entries over the block, and whether every base
        // with any carries its chains.
        let mut frozen = 0usize;
        let mut frozen_runs = true;
        for (i, base) in unsealed.bases.iter().enumerate() {
            let n = sb.bases[i].as_ref().map_or(0, |f| f.over(b));
            frozen += n;
            frozen_runs &= n == 0 || base.runs;
        }
        let floor = BuildCtx::overlay_count(table, b);
        // The runs cover the block when their entries over it are most of
        // its keys: three quarters, a fraction the walk-against-copy
        // pricing in `docs/measurements.md`, "Reading", puts between. The
        // snapshot has to carry its chains for the walk to stream them,
        // and so does each base that has keys over the block.
        let over: usize = live
            + frozen
            + table
                .pieces
                .iter()
                .map(|(_, at)| (at[b + 1] - at[b]) as usize)
                .sum::<usize>();
        let runs = unsealed.runs && frozen_runs;
        let covered = !self.copy_dense && runs && over * 4 >= (hi - lo) * 3;
        // Nothing over the block in any source: clean, without an overlay
        // built to find that out. The first scans after a burst
        // materialize every block they walk that has no form, and three
        // blocks of five had no key over them: the overlay cost about 450
        // instructions each to come back empty, 48,000 of a pass of a
        // hundred scans after a burst of a hundred writes at ten thousand
        // keys, a tenth of what the pass paid over the sealed walk.
        if over == 0 && floor == 0 && table.added.get(b).is_none_or(|l| l.is_empty()) {
            return Ok(Cached::Clean);
        }
        if self.rd.short_of_room() {
            let mut wide = self.wide_form(table, b, false, true);
            if let Cached::Wide(w) = &mut wide {
                w.short = true;
            }
            // The turn this ask took is the walk's to count, which comes
            // next: a build and its first walk are one visit.
            let turns = &self.rd.fs().short_turns;
            turns.set(turns.get().saturating_sub(1));
            return Ok(wide);
        }
        if (floor > WIDE && !self.wide_copy) || covered {
            return Ok(self.wide_form(table, b, floor <= WIDE, false));
        }
        let ov = self.overlay_all(src, table, b, unsealed)?;
        if ov.over.is_empty() {
            return Ok(Cached::Clean);
        }
        if ov.over.len() < self.dense_from {
            return Ok(match self.deltas_for(src, pr, lo..hi, &ov)? {
                Some(sb) => Cached::Sparse(sb),
                None => self.wide_form(table, b, false, true),
            });
        }
        let mut room = form_room(hi - lo + ov.over.len());
        if self.wide_copy {
            room = room.min(self.rd.copy_part());
        }
        let Some(mut cb) = self.copy_block(src, pr, lo..hi, &ov, room)? else {
            return Ok(self.wide_form(table, b, false, true));
        };
        cb.wide = self.wide_copy && floor > WIDE;
        Ok(Cached::Block(cb))
    }
    /// The chain-offset scratch `emit_over` fills, taken from the forms
    /// state and given back after the walk or the build that used it:
    /// `live_offs_into` allocates nothing after its buffer has grown
    /// once, and a buffer made fresh for every block grew once per block
    /// -- 57 growths a pass of a hundred scans after a burst of a hundred
    /// writes, each a malloc. A context without a home for it, or one
    /// taken already, works from an empty one, which is only the old
    /// cost.
    pub(super) fn take_offs(&self) -> Vec<usize> {
        self.offs
            .map(|o| std::mem::take(&mut *o.borrow_mut()))
            .unwrap_or_default()
    }
    pub(super) fn give_offs(&self, v: Vec<usize>) {
        if let Some(o) = self.offs {
            *o.borrow_mut() = v;
        }
    }
    /// The overlay's keys resolved against the partition once: where each
    /// cuts the walk, and its values from every source that holds it, the
    /// partition's own for an equal key first, packed into one block; none
    /// where they are more bytes than a form copies.
    pub(super) fn deltas_for(
        &self,
        src: Sources,
        pr: &mut PartReader<'_>,
        ranks: std::ops::Range<usize>,
        ov: &Overlay,
    ) -> Result<Option<SparseBlock>> {
        let hi = ranks.end;
        let room = form_room(ov.over.len());
        let mut left = room;
        if !BuildCtx::held_fits(src, ov, &mut left) {
            return Ok(None);
        }
        let blocks = src.seg.blob.has_blocks();
        let mut em = Emit {
            tombs: self.tombs,
            scratch: self.take_offs(),
        };
        self.prefetch_overlay(ov);
        // Sized once from the key count: a buffer grown by doubling from
        // empty reallocates several times for a block of a few keys.
        let mut blk = SparseBlock {
            keys: Vec::with_capacity(ov.over.len() * 24),
            ents: Vec::with_capacity(ov.over.len()),
            vals: Vec::with_capacity(ov.over.len() * 128),
            refused: None,
            counted_by: CountedBy::new(),
        };
        let mut rank = ranks.start;
        let mut fits = true;
        let mut refused = 0u64;
        for (oi, o) in ov.over.iter().enumerate() {
            let (cut, at) = if o.cut != u32::MAX {
                BuildCtx::cut_known(o.cut, rank, hi)
            } else {
                pr.cut(rank, hi, o.key)
            };
            let same = cut < hi && at == Ordering::Equal;
            if !same && at == Ordering::Less {
                lost_at(src.seg, cut)?;
            }
            if same && blocks && !pr.run_fits(cut, &mut left) {
                fits = false;
                break;
            }
            let key_at = blk.keys.len() as u32;
            blk.keys.extend_from_slice(o.key);
            let at = blk.vals.len() as u32;
            // The run's end at the most.
            let end = (blk.vals.len() + FORM_RUN_MAX).min(room.saturating_sub(blk.keys.len()));
            let vals = &mut blk.vals;
            self.emit_over(
                &mut |_, v: &[u8]| {
                    if vals.len() + 4 + v.len() > end {
                        refused += 1;
                        return;
                    }
                    vals.extend_from_slice(&(v.len() as u32).to_le_bytes());
                    vals.extend_from_slice(v);
                },
                &mut em,
                ov,
                oi,
                same.then_some((cut, &mut *pr)),
                src,
            )?;
            if refused > 0 {
                break;
            }
            blk.ents.push(DeltaEnt {
                key: (key_at, o.key.len() as u32),
                cut: cut as u32,
                same,
                run: (at, blk.vals.len() as u32 - at),
            });
            rank = cut + same as usize;
        }
        self.give_offs(em.scratch);
        self.refused(refused);
        if !fits || refused > 0 {
            return Ok(None);
        }
        if self.fit {
            blk.fit();
        }
        Ok(Some(blk))
    }
    /// A run's positions over a block from the cursor on, at most
    /// `limit` of them: `s0..s1` are the run's positions over the block.
    pub(super) fn window_of(
        s: &Snapshot,
        s0: usize,
        s1: usize,
        cursor: &[u8],
        limit: usize,
    ) -> std::ops::Range<usize> {
        let mut lo = s0;
        let mut hi = s1;
        while lo < hi {
            let m = lo + (hi - lo) / 2;
            if s.get(m).is_some_and(|(k, _)| k < cursor) {
                lo = m + 1;
            } else {
                hi = m;
            }
        }
        lo..s1.min(lo.saturating_add(limit))
    }
    /// The least of the last keys of the sources' windows that were cut
    /// short of their sources, `last` one of them where its window was cut:
    /// what `window_cut` cuts at.
    pub(super) fn cut_last<'k>(frontier: &mut Option<&'k [u8]>, cut: bool, last: Option<&'k [u8]>) {
        if let (true, Some(k)) = (cut, last) {
            if frontier.is_none_or(|f| k < f) {
                *frontier = Some(k);
            }
        }
    }
    /// `cut_last` for a window `w` of a snapshot's run that ends at `end`.
    pub(super) fn snap_cut<'k>(
        frontier: &mut Option<&'k [u8]>,
        s: &'k Snapshot,
        w: &std::ops::Range<usize>,
        end: usize,
    ) {
        let last = w.end.checked_sub(1).and_then(|i| s.get(i)).map(|(k, _)| k);
        Self::cut_last(frontier, w.end < end, last);
    }
    /// A scan's window made whole up to where it is cut: `frontier` the
    /// least of the last keys of its sources' windows that were cut short
    /// of their sources (`cut_last`), every key of every source up to it
    /// is in the window, and the keys past it are taken out, the window
    /// marked cut. A window of `limit` keys from each source held enough
    /// for a scan of `limit` while every key counted; a key a delete left
    /// no value of counts nothing, so the walk over a cut window stops at
    /// its last key and the scan resumes above it (`Reader::scan_blocks_resumed`).
    pub(super) fn window_cut(ov: &mut Overlay<'_>, frontier: Option<&[u8]>) {
        if let Some(f) = frontier {
            let keep = ov.over.partition_point(|o| o.key <= f);
            ov.over.truncate(keep);
            debug_assert!(
                cfg!(supdb_guided) || ov.over.last().is_some_and(|o| o.key == f),
                "a cut window holds the key it is cut at"
            );
            ov.cut = true;
        }
    }
    /// The walk over ranks `from..hi` with the block's resolved keys slipped
    /// in at their cuts; only keys not below `cursor` are emitted, which is
    /// every one after the first block.
    ///
    /// Never inlined, so that the loop has the registers to itself, as
    /// `CachedBlock::walk` does, and a key of one value, the common one,
    /// handed over by a compare ahead of the loop over several.
    #[inline(never)]
    pub(super) fn walk_deltas<F: FnMut(&[u8], &[u8])>(
        &self,
        pr: &mut PartReader<'_>,
        ranks: std::ops::Range<usize>,
        blk: &SparseBlock,
        cursor: &[u8],
        limit: usize,
        mut f: F,
    ) -> Result<usize> {
        let hi = ranks.end;
        let mut seen = 0usize;
        let mut rank = ranks.start;
        // Every block after a scan's first is walked from its start, and
        // the search below answered zero for each of them at the cost of
        // a search.
        let di = if cursor.is_empty() {
            0
        } else {
            select_lower_bound(blk.ents.len(), |i| blk.key(&blk.ents[i]) < cursor)
        };
        for e in &blk.ents[di..] {
            let cut = (e.cut as usize).max(rank);
            if cut > rank && seen < limit {
                let want = (cut - rank).min(limit - seen);
                let got = pr.scan_run(rank, want, &mut f)?;
                seen += got;
                rank += got;
            }
            if seen >= limit {
                return Ok(seen);
            }
            let k = blk.key(e);
            match blk.one_value(e) {
                Some(v) => f(k, v),
                None => blk.each_value(e, |v| f(k, v)),
            }
            seen += usize::from(e.holds_values());
            if e.same {
                rank += 1;
            }
        }
        if seen < limit && rank < hi {
            let want = (hi - rank).min(limit - seen);
            seen += pr.scan_run(rank, want, &mut f)?;
        }
        Ok(seen)
    }
    /// The memtable lines an overlay's emits will miss, fetched in two sweeps
    /// so the misses overlap instead of following one another key by key:
    /// every key's entry, then the chunk at its head with the line before it,
    /// where the tombstone a put leaves sits. At three hundred thousand keys,
    /// with nothing sealed since the mixes, every overlay value is in the
    /// memtable, and a copy's build spent 15 of its 23 us emitting 33 keys:
    /// two misses a key into a 5 MB arena.
    pub(super) fn prefetch_overlay(&self, ov: &Overlay) {
        // A key read from its run streams the snapshot's arena; only the
        // chains are chased. Fetching the runs and the pieces' records
        // ahead as well was measured on the pass over emptied tables at
        // ten thousand keys, timers on the builds, and moved nothing:
        // the run's cost there was its parse, see `SnapArena::copy_run`.
        let chased = |sk: &UKey, each: &mut dyn FnMut(&MemTable, u32)| {
            if sk.mem != u32::MAX && (sk.lrun == NO_RUN || ov.stale.contains(&sk.mem)) {
                each(self.mem, sk.mem);
            }
            for (fr, &(slot, run)) in self.frozen.iter().zip(&sk.fz) {
                if slot != u32::MAX && run == NO_RUN {
                    each(fr, slot);
                }
            }
        };
        for o in &ov.over {
            let Some(sk) = o.sk else { continue };
            chased(&sk, &mut |t, slot| {
                if (slot as usize) < t.len() {
                    t.prefetch_entry(slot as usize);
                }
            });
        }
        for o in &ov.over {
            let Some(sk) = o.sk else { continue };
            chased(&sk, &mut |t, slot| {
                if (slot as usize) < t.len() {
                    // Through the table, which knows whether the head is
                    // a chunk in its arena or a reference into its run.
                    t.prefetch_chunk(MemTable::head(t.entry(slot as usize)), 192);
                }
            });
        }
    }
    /// The copy of block `b` built from the sources whatever the size of
    /// the overlay over it, where `materialize` builds a sparse form or
    /// none for a small one: what the conversion from a form is held to in
    /// the checked profile.
    #[cfg(debug_assertions)]
    pub(super) fn copy_of_sources(
        &self,
        src: Sources,
        table: &BlockTable,
        b: usize,
        unsealed: &Snapshot,
    ) -> Result<CachedBlock> {
        let lo = b * CACHE_BLOCK;
        let hi = ((b + 1) * CACHE_BLOCK).min(src.seg.blob.keys());
        let ov = self.overlay_all(src, table, b, unsealed)?;
        let mut pr = PartReader::new(self.rd, src.seg);
        let blk = self.copy_block(src, &mut pr, lo..hi, &ov, usize::MAX)?;
        blk.ok_or_else(|| err("block cache: a copy with no bound was refused"))
    }
    /// The merged copy of the ranks with the overlay laid over them; none
    /// where its keys and values come to more than `room` bytes or one key's
    /// to more than a form copies (`FORM_RUN_MAX`), and a copy whatever they
    /// come to where `room` is `usize::MAX`. A function of its own in every
    /// build, so that its instructions are counted under its name whatever
    /// its callers come to (`scripts/cost.sh`).
    #[inline(never)]
    pub(super) fn copy_block(
        &self,
        src: Sources,
        pr: &mut PartReader<'_>,
        ranks: std::ops::Range<usize>,
        ov: &Overlay,
        room: usize,
    ) -> Result<Option<CachedBlock>> {
        if room != usize::MAX && !BuildCtx::copy_fits(src, pr, ranks.clone(), ov, &mut { room }) {
            return Ok(None);
        }
        // Every key once, then its values: the walk's `on_key` opens an
        // entry on a key change, and a key without values still gets one.
        // The two closures never run at once; the cell is for the borrow
        // checker.
        self.prefetch_overlay(ov);
        let n = ranks.len() + ov.over.len();
        let (lo, hi) = (ranks.start, ranks.end);
        let blk = std::cell::RefCell::new(CopyBuild::new(
            src.seg.keyseq,
            (n * 16, n * 128, n),
            self.packs(),
            room,
        ));
        let mut current: Vec<u8> = Vec::with_capacity(32);
        let mut open = false;
        let (_, all_same) = self.walk_block(
            src,
            pr,
            ranks,
            ov,
            usize::MAX,
            |k| {
                if !open || current.as_slice() != k {
                    let mut b = blk.borrow_mut();
                    if open {
                        b.end();
                    }
                    b.begin(k);
                    current.clear();
                    current.extend_from_slice(k);
                    open = true;
                }
            },
            |_k, v| blk.borrow_mut().push(v),
        )?;
        let mut build = blk.into_inner();
        if open {
            build.end();
        }
        let Some(mut blk) = self.built(build) else {
            return Ok(None);
        };
        // Every overlay key an update of a record at its cut, and a key
        // emitted per record: a tombstone that took a record out leaves the
        // copy searched. The walk answers each key's cut exactly, carried or
        // searched for.
        let updates = all_same;
        blk.identity = updates && blk.len() == hi - lo;
        if self.fit {
            blk.fit();
        }
        Ok(Some(blk))
    }
    /// The merged copy of the ranks with a sparse form's deltas laid over
    /// them: the form's keys at their cuts, each with the run the form
    /// holds, and the partition's records between, streamed. What
    /// `copy_block` builds over the overlay, from the form instead of
    /// from the sources. None where it comes to more than a form holds.
    pub(super) fn copy_from_deltas(
        &self,
        src: Sources,
        ranks: std::ops::Range<usize>,
        sb: &SparseBlock,
    ) -> Result<Option<CachedBlock>> {
        let seg = src.seg;
        let (lo, hi) = (ranks.start, ranks.end);
        let mut pr = PartReader::new(self.rd, seg);
        let room = form_room(hi - lo + sb.ents.len());
        let mut left = room;
        if seg.blob.has_blocks() && !ranks.into_iter().all(|r| pr.run_fits(r, &mut left)) {
            return Ok(None);
        }
        // Sized to the form plus the records it does not replace: a copy
        // with room for a record's worth more per record fits no chunk the
        // forms before it freed and faults in fresh pages for the whole
        // burst.
        let kept = (hi - lo).saturating_sub(sb.ents.iter().filter(|e| e.same).count());
        let mut blk = CopyBuild::new(
            seg.keyseq,
            (
                sb.keys.len() + kept * 16,
                sb.vals.len() + kept * 128,
                sb.ents.len() + kept,
            ),
            self.packs(),
            room,
        );
        // Every key once, then its values, as `copy_block` opens them: an
        // entry opens on a key change, and a key without values -- a
        // record a delta deleted -- still gets one.
        let mut current: Vec<u8> = Vec::with_capacity(32);
        let mut open = false;
        let mut rank = lo;
        let mut updates = true;
        let mut stream = |blk: &mut CopyBuild,
                          current: &mut Vec<u8>,
                          open: &mut bool,
                          from: usize,
                          want: usize|
         -> Result<()> {
            let mut rec = |k: &[u8], v: &[u8]| {
                if !*open || current.as_slice() != k {
                    if *open {
                        blk.end();
                    }
                    blk.begin(k);
                    current.clear();
                    current.extend_from_slice(k);
                    *open = true;
                }
                blk.push(v);
            };
            pr.scan(from, want, &mut rec)?;
            Ok(())
        };
        for e in &sb.ents {
            let cut = (e.cut as usize).clamp(rank, hi);
            if cut > rank {
                stream(&mut blk, &mut current, &mut open, rank, cut - rank)?;
                rank = cut;
            }
            let k = sb.key(e);
            if !open || current.as_slice() != k {
                if open {
                    blk.end();
                }
                blk.begin(k);
                current.clear();
                current.extend_from_slice(k);
                open = true;
            }
            sb.each_value(e, |v| blk.push(v));
            if e.same {
                rank += 1;
            } else {
                updates = false;
            }
        }
        if rank < hi {
            stream(&mut blk, &mut current, &mut open, rank, hi - rank)?;
        }
        if open {
            blk.end();
        }
        let Some(mut blk) = self.built(blk) else {
            return Ok(None);
        };
        // Every delta an update of a record, and a key emitted per record:
        // `copy_block`'s rule, which the form's cuts answer exactly.
        blk.identity = updates && blk.len() == hi - lo;
        if self.fit {
            blk.fit();
        }
        // A test's: what the copy holds and has room for (`race_held`).
        #[cfg(test)]
        race_held::copied_from_deltas(self.fit, &blk);
        Ok(Some(blk))
    }
    /// The first rank in `rank..end` whose key is not below `uk`, or `end`,
    /// with how that rank's key compares to `uk` -- `Equal` for the key
    /// itself, `Greater` for a key past it, and `Less`, which no cut is, for
    /// a rank whose record does not read, which sorts as "not less" the way
    /// the seek's damage rule has it and whose caller answers the damage
    /// (`cut_reads`).
    ///
    /// Searched over the ordered index's heads for the window -- sixty-four
    /// eight-byte heads in eight lines, hot after the block's first build
    /// -- which answer the comparison the emit needs too where a head is a
    /// whole key, and one key read for it otherwise
    /// (`OrdIndex::seek_in_exact`). Before this the search read the
    /// records: the rank itself first, then the window's last key, then a
    /// gallop from the rank and a binary search over the gap it landed in,
    /// a parsed key at every probe; at 300k keys a sparse block's build
    /// was 3 us, most of it here, and a fifth of E's first pass. Then it
    /// read the one key at the cut for the compare, a record page a sparse
    /// build touches for nothing else: with the pieces' cuts found at the
    /// builds, under a bound that was a
    /// major fault per overlay key, a quarter more over the ten-percent lag
    /// pass at ten million keys. The second answer is whether the compare
    /// read a record.
    pub(super) fn cut_at(
        seg: &Seg,
        rank: usize,
        end: usize,
        uk: &[u8],
    ) -> ((usize, Ordering), bool) {
        let (r, exact) = seg
            .ord
            .seek_in_exact(rank, end, uk, |i| seg.raw().key_at(i));
        if r >= end {
            return ((end, Ordering::Greater), false);
        }
        match exact {
            Some(true) => ((r, Ordering::Equal), false),
            Some(false) => ((r, Ordering::Greater), false),
            None => {
                let at = seg.raw().key_at(r).map_or(Ordering::Less, |k| k.cmp(uk));
                ((r, at), true)
            }
        }
    }
}

/// A cut found in `seg` (`BuildCtx::cut_at`, `Reader::cache_cut`), or the
/// damage where the record it stands at does not read: a key put before that
/// record may belong after it.
#[inline]
pub(super) fn cut_reads(seg: &Seg, cut: (usize, Ordering)) -> Result<(usize, Ordering)> {
    if cut.1 == Ordering::Less {
        lost_at(seg, cut.0)?;
    }
    Ok(cut)
}

/// The damage of the record at `rank` of `seg`, where a walk read no key and
/// `rank` is not past the last one.
#[cold]
#[inline(never)]
pub(super) fn lost_at(seg: &Seg, rank: usize) -> Result<()> {
    (seg.raw().ends_at(rank)).map_err(|e| seg.said("segment scan read", e))
}

/// The bytes of the runs a record's extents name.
pub(super) fn run_bytes(exts: &[crate::index::Ext]) -> u64 {
    exts.iter().map(|e| e.len as u64).sum()
}

/// Whether a run of `bytes` is one a form may copy, and fits in what is
/// `left` of the form's, which it is taken off.
fn run_fits(bytes: u64, left: &mut usize) -> bool {
    if bytes > FORM_RUN_MAX.min(*left) as u64 {
        return false;
    }
    *left -= bytes as usize;
    true
}

/// The most records a held cursor steps over to reach the rank a read
/// asks for before it is placed afresh (`PartReader::cursor_at`).
pub(super) const CURSOR_STEP: usize = 16;

/// A block's reads of its partition through one cursor: the records between the overlay's
/// keys (`scan`), each key's cut where the records below it end
/// (`scan_until`) or where the cursor moved to it stands (`cut`), and the
/// record an overlay key replaces (`values_at`), all by the form file's
/// cursor held across the block (`zfile::ZCursor`), which opens each group
/// it crosses once. The shape before opened a cursor for every run between
/// two keys (`Reader::cache_scan`), sought every cut from the fence
/// (`cache_cut`) and read every replaced record by rank (`cache_values`),
/// each opening the key's group again: three opens a key over the one the
/// walk needs. The runs are consecutive, so the cursor stands where the
/// next begins, less the record an overlay key was emitted in place of,
/// which it steps over. Where the cell holds no form file in service,
/// under the arm, or once the cursor fell back, the reads are the
/// dispatch's as before; the cursor's counts are filed on the handle's
/// line as a partition walk's are (`pwalk_close`), when the reader drops.
pub(super) struct PartReader<'a> {
    pub(super) rd: &'a Reader,
    pub(super) seg: &'a Seg,
    pub(super) cur: Option<zfile::ZCursor<'a>>,
    /// The rank the cursor stands at; `usize::MAX` until a run placed it.
    pub(super) at: usize,
    /// Whether the held cursor serves: the option, the cell, no fall.
    pub(super) on: bool,
    /// The records the scan this reader serves still wants of the
    /// partition, the run in hand included (`wants`): what its runs tell
    /// the cursor is ahead of them. `usize::MAX` for a reader with no scan
    /// behind it -- a build's -- whose runs are all it reads.
    pub(super) left: usize,
}

impl<'a> PartReader<'a> {
    pub(super) fn new(rd: &'a Reader, seg: &'a Seg) -> PartReader<'a> {
        let on = rd.zc(seg).is_some();
        PartReader {
            rd,
            seg,
            cur: None,
            at: usize::MAX,
            on,
            left: usize::MAX,
        }
    }

    /// The scan this reader serves wants `left` records more, at most:
    /// said at each block the scan walks, where its count is exact, and
    /// run down by what the runs hand over, which leaves it over by the
    /// unsealed keys emitted between them.
    pub(super) fn wants(&mut self, left: usize) {
        self.left = left;
    }

    /// What a run of `n` and whatever follows it wants of the cursor.
    pub(super) fn want_for(&self, n: usize) -> usize {
        if self.left == usize::MAX {
            n
        } else {
            self.left.max(n)
        }
    }

    /// A run handed `got` records over.
    pub(super) fn took(&mut self, got: usize) {
        if self.left != usize::MAX {
            self.left = self.left.saturating_sub(got);
        }
    }

    /// The cursor at `rank`: the held one where it stands there or within
    /// a block before it -- the records overlay keys were emitted in place
    /// of, stepped over -- else one placed afresh, the held one's counts
    /// filed. None where the form file does not serve.
    pub(super) fn cursor_at(
        &mut self,
        rank: usize,
        want: usize,
    ) -> Option<&mut zfile::ZCursor<'a>> {
        if !self.on {
            return None;
        }
        let (fell, near) = match &self.cur {
            // Behind the rank by a few records -- the ones overlay keys
            // were emitted in place of -- the cursor steps over them; by
            // more, as across a block the scan walked as a copy, it is
            // placed afresh, since each step across a group decodes it and
            // a placement is one rank search and one group.
            Some(c) => (
                c.fell_back(),
                self.at <= rank && rank - self.at <= CURSOR_STEP,
            ),
            None => (false, false),
        };
        if fell {
            self.close();
            self.on = false;
            return None;
        }
        if near {
            let from = self.at;
            let c = self.cur.as_mut().expect("held");
            for _ in from..rank {
                c.advance();
            }
            self.at = rank;
            return self.cur.as_mut();
        }
        let Some(z) = self.rd.zc(self.seg) else {
            self.close();
            self.on = false;
            return None;
        };
        self.close();
        // Placed for the run the caller is about to walk: the group the
        // rank falls in is decoded only as far as the run reads where that
        // is short of it (`ZCursor::at_wanting`).
        self.cur = Some(zfile::ZCursor::at_wanting(
            &self.rd.zmemo,
            z,
            self.seg.blob.for_zfile(),
            rank,
            want,
        ));
        self.at = rank;
        self.cur.as_mut()
    }

    /// `Reader::cache_scan`: the `n` records from `rank` to `f`, through the
    /// cursor where it serves. A run that stops short of `n` is the raw
    /// form's own damage, named as the dispatch names it.
    ///
    /// A partition with no form file in service goes to its records from
    /// here, and the cursor's walk is out of line. A walk beside deltas
    /// comes by `scan_run`.
    #[inline]
    pub(super) fn scan<F: FnMut(&[u8], &[u8])>(
        &mut self,
        rank: usize,
        n: usize,
        f: &mut F,
    ) -> Result<usize> {
        if n == 0 {
            return Ok(0);
        }
        if !self.on {
            return self.rd.cache_scan(self.seg, rank, n, f);
        }
        self.scan_held(rank, n, f)
    }

    /// `scan` for a run between two deltas, which is not empty. Out of line,
    /// with no frame of its own: a block whose every record is a delta has no
    /// run, and its walk was slower with this dispatch inlined into it.
    #[inline(never)]
    pub(super) fn scan_run<F: FnMut(&[u8], &[u8])>(
        &mut self,
        rank: usize,
        n: usize,
        f: &mut F,
    ) -> Result<usize> {
        debug_assert!(n > 0, "an empty run between two deltas was walked");
        if !self.on {
            return self.rd.cache_scan(self.seg, rank, n, f);
        }
        self.scan_held(rank, n, f)
    }

    /// `scan` through the cursor.
    #[inline(never)]
    fn scan_held<F: FnMut(&[u8], &[u8])>(
        &mut self,
        rank: usize,
        n: usize,
        f: &mut F,
    ) -> Result<usize> {
        let want = self.want_for(n);
        let Some(c) = self.cursor_at(rank, want) else {
            return self.rd.cache_scan(self.seg, rank, n, f);
        };
        let (got, _) = c
            .walk_run_ahead(None, n, want - n, f)
            .map_err(|e| self.seg.said("segment scan", e))?;
        self.at = rank + got;
        self.took(got);
        if got < n {
            return Err(self.seg.stopped_short());
        }
        Ok(got)
    }

    /// `Reader::cache_scan` to the cut of `key` and `Reader::cache_cut` in
    /// one: the records from `rank` whose keys are below `key`, at most
    /// `end - rank` of them, to `f`, and the cut as `cache_cut(seg, rank,
    /// end, key)` answers it -- the first rank in `rank..end` whose key is
    /// not below `key`, or `end`, with how that key compares.
    pub(super) fn scan_until<F: FnMut(&[u8], &[u8])>(
        &mut self,
        rank: usize,
        end: usize,
        key: &[u8],
        f: &mut F,
    ) -> Result<(usize, Ordering)> {
        if end <= rank {
            return Ok((end, Ordering::Greater));
        }
        let want = self.want_for(end - rank);
        let Some(c) = self.cursor_at(rank, want) else {
            let (cut, at) = cut_reads(self.seg, self.rd.cache_cut(self.seg, rank, end, key))?;
            if cut > rank {
                self.rd.cache_scan(self.seg, rank, cut - rank, f)?;
            }
            return Ok((cut, at));
        };
        let (got, at) = c
            .walk_run_ahead(Some(key), end - rank, want - (end - rank), f)
            .map_err(|e| self.seg.said("segment scan", e))?;
        self.at = rank + got;
        self.took(got);
        Ok(if got >= end - rank {
            (end, Ordering::Greater)
        } else {
            (rank + got, at)
        })
    }

    /// `Reader::cache_cut`, by the cursor moved to the key from the group it
    /// holds, emitting nothing (`ZCursor::skip_to`): the first rank in
    /// `rank..end` whose key is not below `key`, or `end`, with how that
    /// key compares; the cursor then stands on the record, for `values_at`.
    pub(super) fn cut(&mut self, rank: usize, end: usize, key: &[u8]) -> (usize, Ordering) {
        if end <= rank {
            return (end, Ordering::Greater);
        }
        if self.on && self.cur.is_none() {
            match self.rd.zc(self.seg) {
                Some(z) => {
                    self.cur = Some(zfile::ZCursor::unplaced(
                        &self.rd.zmemo,
                        z,
                        self.seg.blob.for_zfile(),
                    ));
                    self.at = usize::MAX;
                }
                None => self.on = false,
            }
        }
        if self.on {
            let answered = self
                .cur
                .as_mut()
                .and_then(|c| c.skip_to(key).map(|at| (c.rank(), at)));
            match answered {
                Some((r, at)) => {
                    self.at = r;
                    // The cursor answers for the partition: a rank below
                    // `rank` means the key at `rank` is past `key`, as
                    // `ZFile::cut_in` has it.
                    return if r < rank {
                        (rank, Ordering::Greater)
                    } else if r >= end {
                        (end, Ordering::Greater)
                    } else {
                        (r, at)
                    };
                }
                None => {
                    self.close();
                    self.on = false;
                }
            }
        }
        self.rd.cache_cut(self.seg, rank, end, key)
    }

    /// `Reader::cache_values` of the record at `rank`: from the cursor where
    /// it stands on the record, its group open already. A test and two
    /// calls: its two reads, each with an error arm, inlined here put
    /// spills in `Reader::scan_blocks`, which only builds a `PartReader`,
    /// and the whole of it out of line put one in `BuildCtx::copy_block`,
    /// which calls it a key (the scan and land probes of `cost`).
    pub(super) fn values_at<F: FnMut(&[u8])>(&mut self, rank: usize, f: &mut F) -> Result<u64> {
        if self.on && self.at == rank {
            if let Some(c) = self.cur.as_mut().filter(|c| !c.fell_back()) {
                return cursor_values(c, self.seg, f);
            }
        }
        self.rd.cache_values(self.seg, rank, f)
    }

    /// Whether the record at `rank` holds a run a form may copy, and one
    /// that fits what `left` says of the form's bytes, which it is taken
    /// off: by the record's extents, with none of its values read.
    #[inline(never)]
    pub(super) fn run_fits(&mut self, rank: usize, left: &mut usize) -> bool {
        let bytes = match self.cursor_at(rank, 1) {
            Some(c) => c.run_bytes(),
            None => self.seg.raw().exts_at(rank).map(|(_, e)| run_bytes(&e)),
        };
        // A record that does not resolve is the read's to name.
        bytes.is_none_or(|n| run_fits(n, left))
    }

    /// The cursor's counts filed on the handle's line, as a partition
    /// walk's are.
    pub(super) fn close(&mut self) {
        if let Some(c) = self.cur.take() {
            self.rd.pwalk_close(Some(PWalk::Z(c)));
        }
        self.at = usize::MAX;
    }
}

/// `PartReader::values_at` from its cursor, standing on the record: out of
/// the line of every walk that holds a `PartReader`, with its error arm.
#[inline(never)]
pub(super) fn cursor_values<F: FnMut(&[u8])>(
    c: &mut zfile::ZCursor<'_>,
    seg: &Seg,
    f: &mut F,
) -> Result<u64> {
    // A run that ended at a group's last record left the next group to the
    // next read; a record read there is its first.
    c.resume();
    c.values(f).map_err(|e| seg.said("block cache read", e))
}

impl Drop for PartReader<'_> {
    fn drop(&mut self) {
        self.close();
    }
}

/// `Reader::scan_merged`'s walk of one partition: through its form file
/// (`zfile::ZCursor`) where the cell holds one in service, by the raw
/// form's rank and key otherwise. A local of one scan's walk, held on the
/// stack in an `Option` and in no collection, so the cursor's size is the
/// stack's; a box for it would be an allocation per partition a merge walk
/// enters.
#[allow(clippy::large_enum_variant)]
pub(super) enum PWalk<'a> {
    Raw {
        seg: &'a Seg,
        rank: usize,
        key: Option<&'a [u8]>,
    },
    Z(zfile::ZCursor<'a>),
}

/// Where an unsealed key's emit reads the partition's own values from
/// (`Reader::emit_unsealed`): the record at a rank, through the form or
/// the raw form as the dispatch decides, or the record a cursor stands on,
/// whose group the cursor holds already.
pub(super) enum PartVals<'a, 'b> {
    Rank(&'a Seg, usize),
    Cursor(&'a zfile::ZCursor<'b>),
}

impl PWalk<'_> {
    /// The damage where the position has no key and is not past the
    /// partition's end: asked wherever the walk is placed or moved, so that
    /// `key` is `None` at the end alone.
    #[inline]
    pub(super) fn stands(&self) -> Result<()> {
        match self {
            PWalk::Raw { key: Some(_), .. } => Ok(()),
            PWalk::Raw { seg, rank, .. } => lost_at(seg, *rank),
            PWalk::Z(c) if c.key().is_some() => Ok(()),
            PWalk::Z(c) => c.ends().map_err(|e| vault::context(e, "segment scan read")),
        }
    }

    /// The key at the position, `None` past the partition's end (`stands`).
    pub(super) fn key(&self) -> Option<&[u8]> {
        match self {
            PWalk::Raw { key, .. } => *key,
            PWalk::Z(c) => c.key(),
        }
    }

    /// The values at the position, handed to `f`.
    pub(super) fn values<F: FnMut(&[u8])>(&self, f: &mut F) -> Result<u64> {
        match self {
            PWalk::Raw { seg, rank, .. } => seg
                .raw()
                .values_at(*rank, &mut *f)
                .map_err(std::io::Error::from),
            PWalk::Z(c) => c.values(f),
        }
        .map_err(|e| vault::context(e, "segment scan read"))
    }

    /// One key on, or the damage as `stands` has it.
    pub(super) fn advance(&mut self) -> Result<()> {
        match self {
            PWalk::Raw { seg, rank, key } => {
                let s = *seg;
                *rank += 1;
                *key = s.raw().key_at(*rank);
                if key.is_none() {
                    return lost_at(s, *rank);
                }
            }
            PWalk::Z(c) => {
                c.advance();
                if c.key().is_none() {
                    return c.ends().map_err(|e| vault::context(e, "segment scan read"));
                }
            }
        }
        Ok(())
    }
}
