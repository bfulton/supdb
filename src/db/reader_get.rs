//! Point reads, and the calls a scan starts by.

use super::*;
use crate::ordindex::Stands;

impl Reader {
    /// The memtable bytes at which the next commit seals: the larger of
    /// `seal_bytes` and the store's size over four times `l0_trigger`,
    /// capped by `seal_max_pct` of the store's size. The store's size is
    /// its partitions' key and value bytes in file bytes at the calibrated
    /// ratio (`DATA_PER_FILE`).
    #[doc(hidden)]
    pub fn seal_threshold(&self) -> usize {
        let _e = self.entered();
        self.threshold_for(false)
    }

    /// `seal_threshold`, or with `idle` -- the idle seals on and the store
    /// not being read by key -- `seal_bytes` alone: the cap keeps the
    /// backlog small by sealing sooner, which the idle seals do already,
    /// and would only cut the pieces finer. While the store is read by key
    /// the idle seals are off and the cap stands, so a backlog a
    /// point-read phase leaves is the cap's and not `seal_bytes` of one;
    /// see `Options::seal_idle`. Inside an operation of the caller's,
    /// which holds the state it reads: the commit's own (`Db::op`), where
    /// a start of its own was a nested one's and its end a nested one's,
    /// each asking the depth's marks for nothing.
    #[inline(never)]
    pub(super) fn threshold_for(&self, idle: bool) -> usize {
        debug_assert!(
            self.depth.get() > 0,
            "the threshold is read inside an operation"
        );
        let st = self.state();
        // The store's size over `4 * l0_trigger`, through the divisor the
        // open made of the two (`Shared::seal_div`).
        let grown = st.data_bytes.saturating_mul(DATA_PER_FILE.1) / self.shared.seal_div;
        // Held to what a table's records are held to, as the option is at
        // the open (`hold_seal_under_recs`): a table past it is full at the
        // next look at its records whatever this says, and the look comes
        // once in a log block's writes, which of large values are more than
        // the value arena addresses.
        let base = self.opts.seal_bytes.max(
            usize::try_from(grown)
                .unwrap_or(usize::MAX)
                .min(recs_bound(&self.opts)),
        );
        // What a bound gives the tables is not a threshold of this: a
        // table is sealed once its blocks reach the room the platform read
        // as it was made (`Options::room_top`, `Db::room_floor`).
        if idle {
            return base;
        }
        let pct = self.opts.seal_max_pct;
        if pct == 0 {
            return base;
        }
        let sized = st.data_bytes.saturating_mul(DATA_PER_FILE.1) / DATA_PER_FILE.0;
        let store = usize::try_from(sized).unwrap_or(usize::MAX);
        // Nothing sealed yet is nothing to take a share of, and the floor
        // keeps a store of a few kilobytes off a seal a commit.
        match store / 100 * pct {
            0 => base,
            cap => base.min(cap.max(SEAL_CAP_FLOOR)),
        }
    }

    /// Order `pieces` by first key and check the chain: every piece's first
    /// key, taken as a fence, must lie strictly above what came before it
    /// (the partition's last key, then the previous piece's last key) and
    /// inside the range. Returns each piece's fence boundary, or `None` when
    /// something overlaps, or a piece's first or last key does not read, and
    /// a merge is what is needed: it refuses a damaged input by its name.
    pub(super) fn promotion_chain(
        &self,
        range: &Fence,
        floor: Option<Vec<u8>>,
        pieces: &mut [usize],
    ) -> Option<Vec<Vec<u8>>> {
        self.reads_pinned();
        if pieces.is_empty() {
            return None;
        }
        // An empty piece has nothing to promote; leave it to the merge.
        if pieces.iter().any(|&si| self.segs()[si].blob.keys() == 0) {
            self.z_refused("promotion: an empty piece");
            return None;
        }
        // Nor a piece that holds a record with no value, a delete of a key
        // nothing was written to after it: the merge leaves such a key out,
        // and a partition holds none (`Seg::bare`), so that its walks count
        // its records as the keys a scan answers.
        let older = self.shared.as_older.load(AtomicOrdering::Relaxed);
        if let Some(&si) = pieces.iter().find(|&&si| self.segs()[si].bare && !older) {
            self.z_refused(&format!(
                "promotion: {} holds a key with no value",
                self.segs()[si].name
            ));
            return None;
        }
        // Each piece's first and last key where they lie, which the caller's
        // pin holds, in the order of the first.
        let mut ends = Vec::with_capacity(pieces.len());
        for &si in pieces.iter() {
            let s = &self.segs()[si];
            match (s.first_key(), s.last_key()) {
                (Ok(Some(first)), Ok(last)) => ends.push((first, last, si)),
                (first, last) => {
                    self.z_refused(&format!(
                        "promotion: an end of {} does not read: {:?} {:?}",
                        s.name,
                        first.err(),
                        last.err()
                    ));
                    return None;
                }
            }
        }
        ends.sort_by_key(|&(first, ..)| first);
        for (at, (_, _, si)) in pieces.iter_mut().zip(&ends) {
            *at = *si;
        }
        let mut bounds = Vec::with_capacity(pieces.len());
        let mut prev_last = floor.as_deref();
        for (first, last, si) in ends {
            // Strictly above everything before it: the fence that opens
            // at the piece's first key above the last key before it.
            if prev_last.is_some_and(|pl| pl >= first) {
                self.z_refused(&format!(
                    "promotion: {} first {} not above {}",
                    self.segs()[si].name,
                    String::from_utf8_lossy(first),
                    String::from_utf8_lossy(prev_last.unwrap_or_default())
                ));
                return None;
            }
            // Strictly above the range's lower fence too, since the
            // partition keeps `[range.0, bounds[0])`: an empty partition
            // has no last key to stand above, and a first piece whose
            // first key was the fence itself closed it at its own lower
            // fence -- a partition of no width, sharing its lower fence
            // with the one after it, that took that one's pieces in every
            // scan across the boundary and listed their values twice
            // (`tests/fences.rs`). So the fence is taken above whichever
            // of the two is higher, and a key that is the range's lower
            // fence, the empty key over the open one among them, has none.
            let below: &[u8] = match prev_last {
                Some(pl) if pl > range.0.as_slice() => pl,
                _ => &range.0,
            };
            let b = match fence_above(below, first) {
                Some(b) if range.1.as_ref().is_none_or(|h| b < h.as_slice()) => b.to_vec(),
                Some(_) => {
                    self.z_refused(&format!(
                        "promotion: {} first {} outside the range",
                        self.segs()[si].name,
                        String::from_utf8_lossy(first)
                    ));
                    return None;
                }
                None if first <= range.0.as_slice() => {
                    self.z_refused(&format!(
                        "promotion: {} first {} outside the range",
                        self.segs()[si].name,
                        String::from_utf8_lossy(first)
                    ));
                    return None;
                }
                None => {
                    self.z_refused(&format!(
                        "promotion: {} first {} parts from the key before it past a fence's length",
                        self.segs()[si].name,
                        String::from_utf8_lossy(first)
                    ));
                    return None;
                }
            };
            bounds.push(b);
            prev_last = last;
        }
        Some(bounds)
    }

    /// The controller's trace of a promotion refused, one line: what the
    /// builds ahead at landing wait behind is the merge a refusal makes.
    pub(super) fn z_refused(&self, why: &str) {
        // The flag the segment work reads at its start, read here per
        // refusal: a promotion is decided once a landing.
        if switch!("SUPDB_ZPAGES_TRACE") {
            eprintln!("zpromote refused: {why}");
        }
    }

    pub(super) fn l0_len(&self) -> usize {
        self.segs().iter().filter(|s| s.level == 0).count()
    }

    /// Will this scan walk enough contiguous bytes for readahead to pay?
    ///
    /// The span is the limit times what a key costs on disk, taken from the
    /// segments themselves rather than assumed (`Db::mean_key_bytes_of`). It
    /// does not need to be tight: the crossing it is compared against is flat
    /// for a factor of three either side.
    ///
    /// `None` where the span is nought, which one test asks of both: the
    /// scan is of no key, or nothing is sealed, and a scan answered from the
    /// memtable touches no mapping, so the segments are left as they are.
    #[inline(always)]
    pub(super) fn scan_wants_readahead(&self, limit: usize) -> Option<bool> {
        match limit.saturating_mul(self.state().mean_key_bytes) {
            0 => None,
            n => Some(n >= self.opts.scan_readahead_bytes),
        }
    }

    /// A read, scan or point, for the read mode the idle seals follow
    /// (`Options::seal_idle`): the writer's counted in a cell of its own,
    /// a handle's said once per commit, so no read writes a shared line
    /// more than once a commit.
    #[inline]
    pub(super) fn note_read(&self, scan: bool) {
        let m = &self.mode_note;
        if self.slot.is_none() {
            if scan {
                m.scans.set(m.scans.get() + 1);
            } else {
                m.points.set(m.points.get() + 1);
                // The first point read since a commit that found the store
                // far from them says so at once, since the cache's grant of
                // the records' place is taken back on it
                // (`Options::scan_cache_copies_fit`).
                if !m.near_out.get() {
                    m.near_out.set(true);
                    self.shared.points_far.store(false, AtomicOrdering::Release);
                }
            }
            // The first read since a quiet commit ends the write-only
            // stretch for the segment work (`Shared::write_quiet`), once.
            if m.quiet_out.get() {
                m.quiet_out.set(false);
                self.shared
                    .write_quiet
                    .store(false, AtomicOrdering::Release);
            }
            return;
        }
        let now = (self.state().gen, self.mem().log_mark());
        let (at, shared) = if scan {
            (&m.scan_at, &self.shared.mode_scans)
        } else {
            (&m.point_at, &self.shared.mode_points)
        };
        if at.get() != now {
            at.set(now);
            shared.fetch_add(1, AtomicOrdering::Relaxed);
            // A handle's point read brings point reads near, said once a
            // commit as its count is (`Shared::points_far`).
            if !scan && self.shared.points_far.load(AtomicOrdering::Relaxed) {
                self.shared.points_far.store(false, AtomicOrdering::Release);
            }
            // A handle's read ends the write-only stretch too, said once a
            // commit as its count is.
            self.shared
                .write_quiet
                .store(false, AtomicOrdering::Release);
        }
    }

    /// Put the segment mappings in `random` if they are not already there.
    ///
    /// A no-op unless the mode actually changes, so the steady state costs a
    /// `Cell` load and a compare. On a change it is one `madvise` per live
    /// segment -- a cost priced over a store of several segments, since the
    /// earlier measurement was over a single mapping.
    #[inline]
    pub(super) fn advise(&self, random: bool) {
        if self.opts.read_advice != ReadAdvice::Adaptive || self.shared.advised_far() == random {
            return;
        }
        self.advise_switch(random);
    }

    /// `advise` where the mode changes: out of line, since every read asks
    /// and one in a phase switches, and the call alone was 23
    /// instructions of a point read.
    #[cold]
    #[inline(never)]
    pub(super) fn advise_switch(&self, random: bool) {
        let word = &self.shared.advice;
        if random {
            word.fetch_or(ADVICE_FAR, AtomicOrdering::AcqRel);
            self.far_again();
        } else {
            word.fetch_and(!ADVICE_FAR, AtomicOrdering::AcqRel);
        }
    }

    /// The advice of a scan from `from`: the phase, and for a `long` one,
    /// long enough to want readahead, the segments it reads first. Each
    /// partition after them is asked of as the walk moves on to it
    /// (`scan_enter`). The walk finds its first partition again: asked of
    /// there, every short scan paid for the question. And a long one's pin is
    /// given its end here (`scan_ends`), for the same reason.
    #[cold]
    #[inline(never)]
    pub(super) fn advise_scan(&self, long: bool, from: &[u8]) {
        self.advise(!long);
        if long {
            self.scan_ends();
            let np = self.state().parts;
            self.scan_enters(self.first_reaching(np, from));
        }
    }

    /// Which phase the store advises its segment mappings by: `true` is
    /// reads far apart, which are advised `MADV_RANDOM` but while the page
    /// cache has room standing unused for what they bring in
    /// (`Maint::fill_look`) or the writer commits with nobody reading
    /// (`Maint::quiet_look`).
    ///
    /// The store's own record of what it last asked for, which is what a
    /// check needs to compare against the mappings themselves -- the
    /// interesting failure is the two disagreeing.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn advice_random(&self) -> bool {
        self.shared.advised_far()
    }

    /// Whether a segment opened now is advised `MADV_RANDOM`: as the store's
    /// first ones were, but while a fill stands. A long scan leaves the
    /// kernel's advice to those it walks (`scan_enters`).
    pub(super) fn opens_random(&self) -> bool {
        self.opts.read_advice.starts_random()
            && self.shared.advice.load(AtomicOrdering::Relaxed) & ADVICE_FILL == 0
    }

    /// Whether every piece is cut at a partition's fences, for a test to
    /// know which store it reads: `false` whenever a piece spans ranges.
    #[doc(hidden)]
    pub fn pieces_aligned(&self) -> bool {
        let _entered = self.entered();
        self.state().l0_aligned
    }

    /// The level-0 pieces standing that hold ranks or bounds against a
    /// partition, and the pieces standing.
    /// For a test.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn pieces_ranked(&self) -> (usize, usize) {
        self.await_landing();
        let _entered = self.entered();
        let (mut ranked, mut n) = (0, 0);
        for s in self.segs().iter().filter(|s| s.level == 0) {
            let mut any = false;
            s.ranks.each(|_| any = true);
            s.bounds.each(|_| any = true);
            ranked += usize::from(any);
            n += 1;
        }
        (ranked, n)
    }

    /// The level-0 pieces standing that hold ranks against a partition,
    /// those that hold bounds against one, and the pieces standing.
    /// For a test.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn pieces_with_ranks(&self) -> (usize, usize, usize) {
        self.await_landing();
        let _entered = self.entered();
        let (mut ranked, mut bounded, mut n) = (0, 0, 0);
        for s in self.segs().iter().filter(|s| s.level == 0) {
            let (mut r, mut b) = (false, false);
            s.ranks.each(|_| r = true);
            s.bounds.each(|_| b = true);
            ranked += usize::from(r);
            bounded += usize::from(b);
            n += 1;
        }
        (ranked, bounded, n)
    }

    /// The merges' inputs over the store's life by where the first pass
    /// read their keys: off the ordered index's heads, and off the records.
    #[doc(hidden)]
    pub fn merge_key_sources(&self) -> (u64, u64) {
        (
            self.shared.merge_head_inputs.load(AtomicOrdering::Relaxed),
            self.shared
                .merge_record_inputs
                .load(AtomicOrdering::Relaxed),
        )
    }

    /// The windows the merges' second passes asked the kernel for ahead of
    /// their walks over the store's life, and their bytes
    /// (`Options::merge_read_ahead_cipher`).
    #[doc(hidden)]
    pub fn merge_ahead(&self) -> (u64, u64) {
        (
            self.shared.merge_ahead_asks.load(AtomicOrdering::Relaxed),
            self.shared.merge_ahead_bytes.load(AtomicOrdering::Relaxed),
        )
    }

    /// The outputs merges ended ahead of a key whose record could take
    /// them past the key section's limit, over the store's life
    /// (`Emitter::cut`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn merge_cap_cuts(&self) -> u64 {
        self.shared.merge_cap_cuts.load(AtomicOrdering::Relaxed)
    }

    /// The times the writers of seals and merges went from holding their
    /// blocks to holding their records, or back, over the store's life
    /// (`SegmentWriter::hold_records`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn writer_turns(&self) -> u64 {
        self.shared.writer_turns.load(AtomicOrdering::Relaxed)
    }

    /// A test's: each merge started from here on ends its outputs ahead
    /// of a key once their records pass `at` bytes, short of the key
    /// section's limit, which it leaves alone (`Emitter::cut`; the table's
    /// bound and the seals untouched). A cut is right between any two
    /// keys, so this puts the cut, its joins, the outputs' ids and their
    /// landings under a test whose stores are far smaller than the limit.
    /// An output's first key is always taken. `None` cuts at the limit
    /// alone. Held by the store's open life, not its options: an option
    /// grew every clone of them, which the land probe counts.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn set_merge_cut_bytes(&self, at: Option<usize>) {
        self.shared
            .merge_cut_bytes
            .store(at.unwrap_or(0), AtomicOrdering::Relaxed);
    }

    /// The merge outputs whose writers started a helper thread, the first
    /// time the output passed the stride (`SegmentOptions::sync_ahead`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn merge_helpers(&self) -> u64 {
        self.shared.merge_helpers.load(AtomicOrdering::Relaxed)
    }

    /// How many segments' ordered companions were advised `MADV_RANDOM`, and
    /// how many there are.
    ///
    /// The companion is the mapping the advice policy missed. `advise` walks
    /// the segments and a companion is not one of them, so it sat on the
    /// kernel's default readahead however the store was configured, and
    /// nothing anywhere said so -- the only symptom was a scan that lost 12%
    /// out of core. A check needs to be able to ask.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn ords_advised(&self) -> (usize, usize) {
        self.await_landing();
        let _entered = self.entered();
        (
            self.segs().iter().filter(|s| s.ord.advised()).count(),
            self.segs().len(),
        )
    }

    /// How many form files' mappings were advised `MADV_RANDOM`, and how many
    /// form files there are.
    ///
    /// The form file is the other mapping the advice policy can miss, and the
    /// ordered companion's rule is its own: `advise`'s walk is the segments',
    /// so a form file is advised once, at attach, and not by the mode the store
    /// is in at that moment -- only point reads and counts reach it, and
    /// they are random in both phases. Every form file of a store that advises
    /// its mappings is random, then, and none of one that does not
    /// (`ReadAdvice::Normal`). A check needs to be able to ask, as
    /// `ords_advised` lets it ask of the companions, and the kernel's own
    /// answer is the mapping's `VmFlags`.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn zpages_advised(&self) -> (usize, usize) {
        self.await_landing();
        let _entered = self.entered();
        let (mut advised, mut total) = (0, 0);
        for z in self.segs().iter().filter_map(|s| s.z.get()) {
            total += 1;
            advised += usize::from(z.advised());
        }
        (advised, total)
    }

    /// A test's: the raw form's touches through `Seg::raw` on segments with
    /// a form file installed, and the reads a cursor over a stride file
    /// made through the form file's door (`ZFile::raw_reads`), summed over
    /// the live segments and the files their cells hold; a build without
    /// debug assertions counts none (`SegBlob`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn raw_touches(&self) -> u64 {
        self.await_landing();
        let _entered = self.entered();
        self.segs()
            .iter()
            .map(|s| {
                s.raw_touches.load(AtomicOrdering::Relaxed) + s.z.get().map_or(0, |z| z.raw_reads())
            })
            .sum()
    }

    /// The partitions the hot-raw policy holds raw, by lower fence, with
    /// the reads counted on them (`Seg::hot_read`, `Seg::hot_scan`), for a
    /// test.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn zpage_raw_heat(&self) -> Vec<(Vec<u8>, u64)> {
        self.await_landing();
        let _entered = self.entered();
        self.segs()
            .iter()
            .filter(|s| {
                s.level > 0 && s.z_declined.load(AtomicOrdering::Relaxed) == zfile::DECLINED_HOT_RAW
            })
            .map(|s| {
                (
                    s.lo.clone(),
                    16 * s.hot_reads16.load(AtomicOrdering::Relaxed),
                )
            })
            .collect()
    }

    /// Each partition's form file as it stands, with the groups read from
    /// it over its life (`ZHeat`): a listing for a probe of which
    /// partitions the reads go to, which allocates and pins the state for
    /// its walk, so it is read between passes and not inside one.
    ///
    /// A raw-tailed file holds about half again the bytes a key of a
    /// block-coded one at the suite's shape, and the decodes are counted in
    /// sixteens (`ZFile::decodes16`). The suite's per-mix heat line
    /// (`SUPDB_MIX_HEAT`) says by it where the decodes land.
    #[doc(hidden)]
    pub fn zpage_heat(&self) -> Vec<ZHeat> {
        self.await_landing();
        let _entered = self.entered();
        let mut out = Vec::new();
        for seg in self.segs().iter().filter(|s| s.level > 0) {
            if let Some(z) = seg.z.get() {
                // A stride file reports itself here as a block file with no
                // decode: not the record coding's (`coded` false, as
                // `ZFile::coded` answers for it), and no group decoded,
                // since its reads are counted on the handle's line (the
                // slot's `zstride`, `zfile::StrideTally::reads`) and never
                // as a decode; its opens are its reads as the groups a
                // block file would have opened, counted only where the
                // store converts between the forms
                // (`Options::zpages_stride_convert`). A report, which the
                // suite prints a mix's heat by; the census by form is a
                // later step's.
                out.push(ZHeat {
                    lo: seg.lo.clone(),
                    keys: seg.raw().keys() as u64,
                    file_bytes: z.file_bytes(),
                    decodes: 16 * z.decodes16.load(AtomicOrdering::Relaxed),
                    decode_ns: 16 * z.decode_ns16.load(AtomicOrdering::Relaxed),
                    coded: z.coded(),
                    stride: z.is_stride(),
                    opens: 16 * z.opens16.load(AtomicOrdering::Relaxed),
                });
            }
        }
        out
    }

    /// A test's: the bounds every level-0 piece holds against every
    /// partition (`block_bounds_of`), as the partition's place among the
    /// partitions, the piece's among the pieces, and the bounds; nothing
    /// for a pair no walk has been made for.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn piece_bounds(&self) -> Vec<(usize, usize, Vec<u32>)> {
        self.await_landing();
        let _entered = self.entered();
        let segs = self.segs();
        let np = segs.partition_point(|s| s.level > 0);
        let mut out = Vec::new();
        for (pi, seg) in segs[..np].iter().enumerate() {
            for (j, p) in segs[np..].iter().enumerate() {
                if let Some(at) = p.bounds.get(seg.blob.id()) {
                    out.push((pi, j, at.to_vec()));
                }
            }
        }
        out
    }

    /// What the second form (`Options::zpages`) has done over the store's
    /// life, whichever handle did it: the reads and counts it answered, the
    /// reads of a partition that went to the raw form and why, the scans it
    /// stood aside for, what building and attaching form files did, and the
    /// form files as the segments hold them now. Zero throughout without the
    /// option, but for the partitions it counts and the files the open's
    /// sweep removed, which runs under either setting.
    ///
    /// Read from the slots, the store's shared words and the live segments
    /// alone: the reads' counts are on the slots' lines, which a handle's
    /// release leaves where they are, so a threaded pass's handles dropped
    /// before the counters are read are in the sum.
    #[doc(hidden)]
    pub fn zpage_counts(&self) -> ZCounts {
        self.await_landing();
        let _entered = self.entered();
        let rd = &self.shared.readers;
        let ev = &self.shared.z;
        let get = |c: &AtomicU64| c.load(AtomicOrdering::Relaxed);
        let mut c = ZCounts {
            reads: rd.stat(|s| &s.zreads),
            counts: rd.stat(|s| &s.zcounts),
            stride_reads: rd.stat(|s| &s.zstride.reads),
            stride_page_checks: rd.stat(|s| &s.zstride.checks),
            stride_cursor_reads: rd.stat(|s| &s.zstride.cursor),
            stride_direct_steps: rd.stat(|s| &s.zstride.direct),
            decodes: rd.stat(|s| &s.zdecodes),
            inplace_groups: rd.stat(|s| &s.zinplace),
            rawserves: rd.stat(|s| &s.zraw),
            fallbacks: rd.stat(|s| &s.zfallbacks),
            cuts: rd.stat(|s| &s.zcuts),
            cut_records: rd.stat(|s| &s.zcutrecs),
            piece_willneeds: rd.stat(|s| &s.zwillneeds),
            block_willneeds: rd.stat(|s| &s.zblkwillneeds),
            willneed_asks: rd.stat(|s| &s.zwillneedasks),
            head_asks: rd.stat(|s| &s.zheadasks),
            head_submitted: rd.stat(|s| &s.zheadsubmitted),
            dir_willneeds: get(&self.shared.asks.dir_runs),
            dir_asks: get(&self.shared.asks.dir_submitted),
            bounds_head_asks: get(&self.shared.asks.bounds_heads),
            bounds_head_submitted: get(&self.shared.asks.bounds_submitted),
            bounds_by_head: get(&self.shared.asks.bounds_by_head),
            bounds_records: get(&self.shared.asks.bounds_records),
            land_bound_walks: get(&self.shared.asks.land_bounds),
            land_bounds_left: get(&self.shared.asks.land_bounds_left),
            bounds_walks: get(&self.shared.asks.bounds_walks),
            nopage_reads: rd.stat(|s| &s.znopage),
            scans: rd.stat(|s| &s.zscanz),
            scan_groups: rd.stat(|s| &s.zscangroups),
            nopage_scans: rd.stat(|s| &s.znopagescans),
            raw_scans: rd.stat(|s| &s.zscans),
            memo_hits: rd.stat(|s| &s.zmemohits),
            memo_misses: rd.stat(|s| &s.zmemomisses),
            point_parts: rd.stat(|s| &s.zparts),
            point_part_bytes: rd.stat(|s| &s.zpartbytes),
            point_part_of: rd.stat(|s| &s.zpartof),
            point_admits: rd.stat(|s| &s.zadmits),
            point_key_hits: rd.stat(|s| &s.zkeyhits),
            walk_owned: rd.stat(|s| &s.zowned),
            walk_parts: rd.stat(|s| &s.zwparts),
            walk_part_bytes: rd.stat(|s| &s.zwpartbytes),
            walk_part_of: rd.stat(|s| &s.zwpartof),
            prefetches: rd.stat(|s| &s.zprefetches),
            scan_views: rd.stat(|s| &s.zviews),
            group_aheads: rd.stat(|s| &s.zaheads),
            cursor_steps: rd.stat(|s| &s.zsteps),
            builds: get(&ev.builds),
            build_pages: get(&ev.build_pages),
            build_bytes: get(&ev.build_bytes),
            build_stored: get(&ev.build_stored),
            build_group_bytes: get(&ev.build_group_bytes),
            build_calls: get(&ev.build_calls),
            build_failed: get(&ev.build_failed),
            build_orphaned: get(&ev.build_orphaned),
            build_retries: get(&ev.build_retries),
            rebuilds: get(&ev.rebuilds),
            declined_damage: get(&ev.declined_damage),
            build_starts: get(&ev.build_starts),
            build_collected: get(&ev.build_collected),
            warm_starts: get(&ev.warm_starts),
            warm_collected: get(&ev.warm_collected),
            job_ends: get(&ev.job_ends),
            build_io_class: get(&ev.build_io_class),
            build_io_level: get(&ev.build_io_level),
            warm_io_class: get(&ev.warm_io_class),
            warm_io_level: get(&ev.warm_io_level),
            build_cpu_idle: get(&ev.build_cpu_idle),
            build_ahead_bytes: get(&ev.build_ahead_bytes),
            build_cancelled: get(&ev.build_cancelled),
            prebuilt: get(&ev.prebuilt),
            finish_starts: get(&ev.finish_starts),
            finish_builds: get(&ev.finish_builds),
            finish_failed: get(&ev.finish_failed),
            finish_waits: get(&ev.finish_waits),
            finish_live: self.shared.z_finish_live.load(AtomicOrdering::Acquire) as u64,
            ahead_paired: get(&ev.ahead_paired),
            ahead_cold: get(&ev.ahead_cold),
            ahead_recoded: get(&ev.ahead_recoded),
            ahead_swapped: get(&ev.ahead_swapped),
            dropped_asks: get(&ev.dropped_asks),
            dropped_ask_bytes: get(&ev.dropped_ask_bytes),
            convert_dropped: get(&ev.convert_dropped),
            convert_ask_unserved: get(&ev.convert_ask_unserved),
            convert_ask_unmoved: get(&ev.convert_ask_unmoved),
            job_end_drives: get(&ev.job_end_drives),
            cross_raw_asks: get(&ev.cross_raw_asks),
            cross_ask_bytes: get(&ev.cross_ask_bytes),
            buy_crosses: get(&ev.buy_crosses),
            land_budget_reads: get(&ev.land_budget_reads),
            raw_redrops: get(&ev.raw_redrops),
            raw_redrop_before: get(&ev.raw_redrop_before),
            raw_redrop_after: get(&ev.raw_redrop_after),
            raw_redrop_busy: get(&ev.raw_redrop_busy),
            raw_redrops_owed: get(&ev.raw_redrops_owed),
            raw_redrops_short: get(&ev.raw_redrops_short),
            cover_looks: get(&ev.cover_looks),
            build_synced: get(&ev.build_synced),
            drops_again: get(&ev.drops_again),
            drops_short: get(&ev.drops_short),
            build_nopage: get(&ev.build_nopage),
            warms: get(&ev.warms),
            warm_bytes: get(&ev.warm_bytes),
            warm_skipped: get(&ev.warm_skipped),
            warms_unfit: get(&ev.warms_unfit),
            warm_us: get(&ev.warm_us),
            declined_small: get(&ev.declined_small),
            declined_small_bytes: get(&ev.declined_small_bytes),
            declined_block_backed: get(&ev.declined_block_backed),
            declined_oversize: get(&ev.declined_oversize),
            declined_incompressible: get(&ev.declined_incompressible),
            declined_unplaceable: get(&ev.declined_unplaceable),
            attached: get(&ev.attached),
            rejected_damage: get(&ev.rejected_damage),
            rejected_identity: get(&ev.rejected_identity),
            swept: get(&ev.swept),
            gate: self.shared.zgate.load(),
            phase: get(&ev.phase) as u8,
            auto_inert: u64::from(z_auto_inert(&self.opts)),
            sel_steps: get(&ev.sel_steps),
            tick_ends: get(&ev.tick_ends),
            sel_s1: get(&ev.sel_s1),
            sel_switches: get(&ev.sel_switches),
            sel_trials: get(&ev.sel_trials),
            sel_trials_back: get(&ev.sel_trials_back),
            census_windows: rd.stat(|s| &s.zcwindows),
            census_commit_windows: rd.stat(|s| &s.zccommit),
            census_mixed: rd.stat(|s| &s.zcmixed),
            census_moved: rd.stat(|s| &s.zcmoved),
            census_reads: rd.stat(|s| &s.zcreads),
            census_read_faults: rd.stat(|s| &s.zcrflt),
            census_scans: rd.stat(|s| &s.zcscans),
            census_scan_faults: rd.stat(|s| &s.zcsflt),
            census_scan_keys: rd.stat(|s| &s.zcskeys),
            census_stamped: rd.stat(|s| &s.zcstamped),
            census_busy_ns: rd.stat(|s| &s.zcfwall),
            census_cpu_ns: rd.stat(|s| &s.zcfcpu),
            census_read_wait_ns: get(&ev.read_waits),
            census_t_f_ns: get(&ev.census_costs[0]),
            census_t_hit_ns: get(&ev.census_costs[1]),
            census_t_hit_scan_ns: get(&ev.census_costs[2]),
            census_t_z_ns: get(&ev.census_costs[3]),
            census_t_z_scan_ns: get(&ev.census_costs[4]),
            sel_t_f_ns: get(&ev.sel_costs[0]),
            sel_t_hit_ns: get(&ev.sel_costs[1]),
            sel_t_hit_scan_ns: get(&ev.sel_costs[2]),
            sel_t_z_ns: get(&ev.sel_costs[3]),
            sel_t_z_scan_ns: get(&ev.sel_costs[4]),
            sel_threads: get(&ev.sel_threads),
            sel_mixed: get(&ev.sel_mixed),
            samples: get(&ev.samples),
            sampled: get(&ev.sampled),
            sample_declined: get(&ev.sample_declined),
            sample_us: get(&ev.sample_us),
            samples_collected: get(&ev.samples_collected),
            sample_ends: get(&ev.sample_ends),
            sample_refreshed: get(&ev.sample_refreshed),
            sample_from_files: get(&ev.sample_from_files),
            sample_t_f_ns: get(&ev.sample_t_f_ns),
            sample_w_z_bytes: get(&ev.sample_w_z),
            sample_w_z_raw_bytes: get(&ev.sample_w_z_raw),
            coding_picks_block: get(&ev.coding_picks[0]),
            coding_picks_raw: get(&ev.coding_picks[1]),
            coding_repicks: get(&ev.coding_repicks),
            finish_refused: get(&ev.finish_refused),
            coding_unread: get(&ev.coding_unread),
            stride_no_room: get(&ev.stride_no_room),
            stride_converts: get(&ev.stride_converts),
            stride_converts_back: get(&ev.stride_converts_back),
            stride_convert_looks: get(&ev.stride_convert_looks),
            stride_convert_rent_us: get(&ev.stride_convert_rent_us),
            stride_convert_held: get(&ev.stride_convert_held),
            stride_convert_fill: get(&ev.stride_convert_fill),
            builds_raw_tails: get(&ev.builds_raw_tails),
            recode_failed: get(&ev.recode_failed),
            hot_raw: get(&ev.hot_raw),
            hot_back: get(&ev.hot_back),
            hot_looks: get(&ev.hot_looks),
            hot_asks: get(&ev.hot_asks),
            hot_dropped: get(&ev.hot_dropped),
            hot_back_asks: get(&ev.hot_back_asks),
            hot_back_waited: get(&ev.hot_back_waited),
            rewarms: get(&ev.rewarms),
            rewarm_ends: get(&ev.rewarm_ends),
            rewarms_unfit: get(&ev.rewarms_unfit),
            rewarm_files: get(&ev.rewarm_files),
            ask_joins: get(&ev.ask_joins),
            ask_join_polls: get(&ev.ask_join_polls),
            ask_join_reasks: get(&ev.ask_join_reasks),
            ask_join_ms: get(&ev.ask_join_ms),
            rewarm_trims: get(&ev.rewarm_trims),
            rewarm_trim_bytes: get(&ev.rewarm_trim_bytes),
            fill_looks: get(&ev.fill_looks),
            fills: get(&ev.fills),
            fill_ends: get(&ev.fill_ends),
            seg_advices: get(&ev.seg_advices),
            quiets: get(&ev.quiets),
            raw_rewarms: get(&ev.raw_rewarms),
            raw_rewarm_files: get(&ev.raw_rewarm_files),
            raw_rewarm_bytes: get(&ev.raw_rewarm_bytes),
            raw_rewarm_short: get(&ev.raw_rewarm_short),
            refills: get(&ev.refills),
            refill_left: get(&ev.refill_left),
            raw_settles: get(&ev.raw_settles),
            raw_settle_ms: get(&ev.raw_settle_ms),
            raw_maps: get(&ev.raw_maps),
            raw_map_ms: get(&ev.raw_map_ms),
            raw_dropped: get(&ev.raw_dropped),
            raw_dropped_at_install: get(&ev.raw_dropped_at_install),
            build_wall_us: get(&ev.build_wall_us),
            build_cpu_us: get(&ev.build_cpu_us),
            build_majflt: get(&ev.build_majflt),
            sel_samples: get(&ev.sel_samples),
            sel_builds: get(&ev.sel_builds),
            sel_installs: get(&ev.sel_installs),
            sel_cancelled: get(&ev.sel_cancelled),
            sel_suspended: get(&ev.sel_suspended),
            sel_exit_e1: get(&ev.sel_exits[0]),
            sel_exit_e2: get(&ev.sel_exits[1]),
            sel_exit_e3: get(&ev.sel_exits[2]),
            sel_retired: get(&ev.sel_retired),
            sel_excess_ns: get(&ev.sel_excess_ns),
            sel_c_build_ns: get(&ev.sel_c_build_ns),
            footprint_pages: get(&ev.footprint_pages),
            footprint_bytes: get(&ev.footprint_bytes),
            footprint_held: get(&ev.footprint_held),
            model_hash_bytes: get(&ev.model_hash),
            model_record_bytes: get(&ev.model_records),
            model_whole_bytes: get(&ev.model_whole),
            retired: get(&ev.retired),
            stride_builds: get(&ev.stride_builds),
            stride_declines: std::array::from_fn(|i| get(&ev.stride_declines[i])),
            stride_sparse_builds: get(&ev.stride_sparse_builds),
            ..ZCounts::default()
        };
        for seg in self.segs().iter().filter(|s| s.level > 0) {
            c.partitions += 1;
            if let Some(z) = seg.z.get() {
                c.form_files += 1;
                c.stride_files += u64::from(z.kind() == zfile::FileCoding::Stride);
                c.damaged += u64::from(z.damaged());
                c.pages += z.pages() as u64;
                c.verified_pages += z.verified_pages();
                c.bad_pages += z.bad_pages();
                c.resident_bytes += z.resident_bytes() as u64;
                c.file_bytes += z.file_bytes();
                c.group_bytes += z.group_bytes();
            } else {
                match seg.z_declined.load(AtomicOrdering::Relaxed) {
                    zfile::DECLINED_SMALL => c.small_partitions += 1,
                    zfile::DECLINED_HOT_RAW => c.hot_raw_now += 1,
                    _ => {}
                }
            }
        }
        c
    }

    /// Point reads of a partition this handle answered through the
    /// partition's ordered index, and the ones that left it for the hash
    /// because the record at the rank did not hold the key
    /// (`Options::point_via_ord`); both zero without the option. A
    /// handle's own count: the `Db` answers for the reads it made, a
    /// `Reader` for its own.
    #[doc(hidden)]
    pub fn ord_point_reads(&self) -> (u64, u64) {
        (self.ord_served.get(), self.ord_declined.get())
    }

    /// A test's: the length of the live table this handle reads as it was
    /// last carried, not carried here.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn shared_len_carried(&self) -> usize {
        let _e = self.entered();
        self.state().mem.entries.len()
    }

    /// What this handle has counted of its reads and writes, and the
    /// store's counts every handle shares (`ReaderStats`). It loads
    /// counters and takes nothing: a read of it is not an operation of the
    /// store's and moves none of them.
    pub fn stats(&self) -> ReaderStats {
        let sh = &self.shared;
        let ld = |a: &AtomicU64| a.load(AtomicOrdering::Relaxed);
        ReaderStats {
            shared_lean_ops: self.lean_ops.get(),
            shared_rmw_below: self.rmw_below.get(),
            shared_marked_out: self.marked_out.get(),
            shared_fall_asks: 0,
            cond_again: self.cond_again.get(),
            cache_bindings: ld(&sh.cache_bindings),
            cache_growths: ld(&sh.cache_growths),
            cache_cuts: ld(&sh.cache_cuts[0]),
            cache_cuts_returned: ld(&sh.cache_cuts[1]),
            cache_copies_grants: ld(&sh.cache_copies_grants),
            cache_copies_revokes: ld(&sh.cache_copies_revokes),
            forms_trims: ld(&sh.trims),
            forms_trim_looks: ld(&sh.trim_looks),
            forms_trim_us: ld(&sh.trim_ns) / 1000,
            merge_syncs: ld(&sh.merge_syncs),
            share_closed: ld(&sh.share_idle[0]),
            share_settled: ld(&sh.share_idle[1]),
        }
    }

    /// A test's: the live table's probes this handle's placed reads made
    /// (`Reader::read_placed`).
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn placed_live_probes(&self) -> u64 {
        self.placed_live_probes.get()
    }

    /// Point reads this handle answered by the read of a partition and
    /// the live table alone, and by the layered read of every source in
    /// its common shape; a read counted in neither took the general read. A
    /// handle's own count, as `ord_point_reads` is.
    #[doc(hidden)]
    pub fn point_lean_reads(&self) -> (u64, u64) {
        (self.lone_reads.get(), self.layer_reads.get())
    }

    /// A test's: the passes the store's upkeep thread has ended, read
    /// through a handle so that it can be read of a store the tests'
    /// crash has taken (`Db::crash`), whose `Db` is gone.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub fn upkeep_passes_ended(&self) -> u64 {
        self.shared.upkeep.passes.load(AtomicOrdering::Relaxed)
    }

    /// Of the layered reads `point_lean_reads` counts, the ones the read
    /// that places its sources first answered
    /// (`Reader::read_placed`); the rest
    /// were `read_layers`'. A handle's own count.
    #[doc(hidden)]
    pub fn point_placed_reads(&self) -> u64 {
        self.placed_reads.get()
    }

    /// Of the reads `point_lean_reads` counts, the ones the live table
    /// ended, by a tombstone in the key's chain or as the run of ordered
    /// ingest the key could be in alone, so that nothing below it was
    /// read: what share of a workload's gets a path that asked the live
    /// table first would answer there. A handle's own count.
    #[doc(hidden)]
    pub fn point_live_ended_reads(&self) -> u64 {
        self.live_ended.get()
    }

    /// `key`'s values in a partition read through the partition's ordered
    /// index (`Options::point_via_ord`), or `None` where the hash must
    /// answer.
    ///
    /// Only where the index holds whole keys (`OrdIndex::uniform`): with any
    /// other a head can tie another key's, and the tie is broken by reading
    /// records, which is the probe's cost over again. The heads place the key
    /// at a rank or nowhere, and nowhere is believed as every scan's seek
    /// believes the index. A rank is checked: its record is read for the
    /// values, and one that does not hold the key sends the read to the hash
    /// and is counted, since the index is checked against its segment at open
    /// by the key count and its row's checksum, and a rank it gave wrongly
    /// must not return another key's values. The record is read twice, for
    /// its key and then for its values, the second over lines the first left
    /// warm.
    ///
    /// Out of line on purpose. Its one call site invites the compiler to
    /// inline it, and inlined it grows `read_all`, which every point read
    /// runs, by more than a third, and the reads the option does not touch
    /// pay for the growth in instructions; out of line, the default path
    /// counts what it counted before the option existed.
    #[inline(never)]
    pub(super) fn part_via_ord<F: FnMut(&[u8])>(
        &self,
        seg: &Seg,
        key: &[u8],
        f: &mut F,
    ) -> Result<Option<u64>> {
        if !seg.ord.uniform() {
            return Ok(None);
        }
        let (rank, exact) = seg.ord.seek_exact(key, |r| seg.raw().key_at(r));
        let served = match exact {
            Some(false) => Some(0),
            Some(true) if seg.raw().key_at(rank) == Some(key) => Some(
                seg.raw()
                    .values_at(rank, &mut *f)
                    .map_err(|e| seg.said("segment read", e))?,
            ),
            _ => None,
        };
        let count = if served.is_some() {
            &self.ord_served
        } else {
            &self.ord_declined
        };
        count.set(count.get() + 1);
        Ok(served)
    }

    /// One of this handle's second-form counters up by one: a plain load
    /// and store on the line of the slot the handle owns, the writer's own
    /// handle through the slot its operations pin. A line only its owner
    /// writes is not counted with a locked add, and a shared word every
    /// reader thread bumped is what the threaded cells these counters are
    /// read beside would price. A handle with no slot counts nothing.
    #[inline]
    pub(super) fn zbump(&self, pick: impl Fn(&Slot) -> &AtomicU64) {
        self.zbump_by(pick, 1);
    }

    /// `zbump`, by `n`.
    #[inline]
    pub(super) fn zbump_by(&self, pick: impl Fn(&Slot) -> &AtomicU64, n: u64) {
        if let Some(s) = self.line() {
            let c = pick(s);
            c.store(c.load(AtomicOrdering::Relaxed) + n, AtomicOrdering::Relaxed);
        }
    }

    /// The memo's hits and misses since the last take, onto this handle's
    /// line: taken at each dispatch.
    #[inline]
    pub(super) fn zmemo_take(&self) {
        let (h, m, p) = self.zmemo.take_all();
        if h | m != 0 {
            self.zbump_by(|s| &s.zmemohits, h);
            self.zbump_by(|s| &s.zmemomisses, m);
        }
        if p.walk_parts | p.walk_part_bytes != 0 {
            self.zbump_by(|s| &s.zwparts, p.walk_parts);
            self.zbump_by(|s| &s.zwpartbytes, p.walk_part_bytes);
            self.zbump_by(|s| &s.zwpartof, p.walk_part_of);
        }
        if p.parts | p.admits | p.key_hits | p.owned != 0 {
            self.zbump_by(|s| &s.zparts, p.parts);
            self.zbump_by(|s| &s.zpartbytes, p.part_bytes);
            self.zbump_by(|s| &s.zpartof, p.part_of);
            self.zbump_by(|s| &s.zadmits, p.admits);
            self.zbump_by(|s| &s.zkeyhits, p.key_hits);
            self.zbump_by(|s| &s.zowned, p.owned);
        }
    }

    /// The handle's own slot, by the address it keeps (`SlotLine`); none
    /// for a handle with no slot.
    #[inline(always)]
    pub(super) fn line(&self) -> Option<&Slot> {
        // SAFETY: a slot of the table this handle's `Shared` holds, which
        // its `Arc` keeps; set once by the handle's literal
        // (`SlotLine::of`) and never moved.
        unsafe { self.line.get().as_ref() }
    }

    /// The handle's own slot where its operations hold one: `slot` or
    /// `pin_slot`, which name the same line.
    #[inline(always)]
    pub(super) fn own(&self) -> &Slot {
        // SAFETY: as `line`; called only where `slot` or `pin_slot` is set,
        // which the handle's literal resolved (`SlotLine::of`).
        unsafe { &*self.line.get() }
    }

    /// The handle, its memo's stride counts sent to its slot line
    /// (`zfile::ZMemo::tally_into`) where it has one: every handle's
    /// constructor ends in it.
    pub(super) fn tallied(self) -> Reader {
        if let Some(i) = self.slot.or(self.pin_slot) {
            debug_assert!(
                std::ptr::eq(self.line.get(), &self.shared.readers.slots[i]),
                "the handle's line is its slot's"
            );
            // SAFETY: the slot is in the reader table of the `Shared` this
            // handle holds an `Arc` of, and the memo is a field of the
            // handle, so the slot outlives the memo.
            unsafe { self.zmemo.tally_into(&self.shared.readers.slots[i].zstride) };
        }
        self
    }

    /// Whether the gate says the compact form: every dispatch to the form
    /// asks first, one relaxed load of a word on its own line, so an
    /// attached cell under the raw gate (the trial, or a form file attached
    /// before the controller wanted it) is served raw and counted nothing.
    #[inline]
    pub(super) fn z_on(&self) -> bool {
        self.shared.zgate.is_z()
    }

    /// Whether a block's build asks for its pieces' pages ahead
    /// (`Blob::willneed_ranks`): where the gate is away from the raw form,
    /// which is the store's own measure of being out of core. After a
    /// burst a block's updates sit in as many pieces as the burst's seals
    /// that touched its range, a page in each, and under 1.25 GiB at ten
    /// million keys the ten-percent lag pass read nine major faults a scan
    /// without the asks, each a device round trip taken alone; in core
    /// nothing is asked, since an `madvise` a piece a block would cost a
    /// build more than it builds.
    pub(super) fn pieces_willneed(&self) -> bool {
        !self.shared.zgate.is_raw()
    }

    /// Whether a scan asks for the raw partition records it is about to
    /// walk: the gate away from the raw form, and no form file serving the
    /// partition, whose pages are then the form file's and not these.
    /// Walked as it met them, a scan of a hundred keys over a drained store
    /// out of core took three to four faults in turn.
    pub(super) fn blocks_willneed(&self, seg: &Seg) -> bool {
        !self.shared.zgate.is_raw() && self.zc(seg).is_none()
    }

    /// The heads of ranks `lo..hi` of `seg` asked for ahead of a seek over
    /// them (`OrdIndex::willneed_heads`), counted on this handle's line.
    pub(super) fn ask_heads(&self, seg: &Seg, lo: usize, hi: usize) {
        self.zbump(|s| &s.zheadasks);
        if seg.ord.willneed_heads(lo, hi) > 0 {
            self.zbump(|s| &s.zheadsubmitted);
        }
    }

    /// The partition `key` falls in, of the first `np` segments: stepped to
    /// from `from`, the one the key before it in key order fell in, and
    /// found from the top for a key that sorts below it -- keys longer than
    /// the sixteen bytes a batch is sorted by, tied on them, may arrive out
    /// of order (`settle_each`). `np` where no partition holds it.
    pub(super) fn settle_partition(&self, np: usize, from: usize, key: &[u8]) -> usize {
        let segs = self.segs();
        let mut at = from;
        while at < np && segs[at].hi.as_ref().is_some_and(|h| h.as_slice() <= key) {
            at += 1;
        }
        if at < np && at > 0 && segs[at].below_lo(key) {
            at = segs[..np].partition_point(|s| s.hi.as_ref().is_some_and(|h| h.as_slice() <= key));
        }
        at
    }

    /// `key`'s values in a partition read from its form file
    /// (`Options::zpages`), or from the raw form, which `raw` reads, where
    /// the partition has no form file in service or a check of the form file
    /// failed on this read: counted either way, on this handle's line.
    ///
    /// The form file answers or it does not before a value is handed to `f`,
    /// so a read that falls back has emitted nothing and the raw read does
    /// not repeat a value.
    ///
    /// Out of line on purpose, as `part_via_ord` is: its one call site
    /// invites the compiler to inline it, and inlined it grows `read_all`,
    /// which every point read runs.
    #[inline(never)]
    pub(super) fn part_read_z<F: FnMut(&[u8])>(
        &self,
        seg: &Seg,
        key: &[u8],
        f: &mut F,
        raw: impl Fn(&Seg, &mut F) -> Result<u64>,
    ) -> Result<u64> {
        if !self.z_on() {
            return raw(seg, f);
        }
        let Some(z) = seg.z.get() else {
            self.zbump(|s| &s.zraw);
            seg.hot_read();
            return raw(seg, f);
        };
        let served = z
            .read_all(&self.zmemo, seg.blob.for_zfile(), key, f)
            .map_err(|e| seg.said("segment read", e))?;
        self.zmemo_take();
        match served {
            zfile::ZRead::Served { n, decoded } => {
                self.zbump(|s| &s.zreads);
                if decoded {
                    self.zbump(|s| &s.zdecodes);
                }
                Ok(n)
            }
            zfile::ZRead::Fallback => {
                self.zbump(|s| &s.zfallbacks);
                raw(seg, f)
            }
            zfile::ZRead::NoPage => {
                self.zbump(|s| &s.znopage);
                raw(seg, f)
            }
            zfile::ZRead::Out => {
                self.zbump(|s| &s.zraw);
                raw(seg, f)
            }
        }
    }

    /// `part_read_z` for a count.
    #[inline(never)]
    pub(super) fn part_count_z(&self, seg: &Seg, key: &[u8]) -> Result<u64> {
        let raw = || {
            seg.raw()
                .count(key)
                .map_err(|e| seg.said("segment count", e))
        };
        if !self.z_on() {
            return raw();
        }
        let Some(z) = seg.z.get() else {
            self.zbump(|s| &s.zraw);
            seg.hot_read();
            return raw();
        };
        // The block path's count, and a stride file's on its arm for a file
        // the block path does not serve (`zfile::ZFile::count_block`).
        let served = z.count_block(&self.zmemo, key);
        self.zmemo_take();
        match served {
            zfile::ZRead::Served { n, decoded } => {
                self.zbump(|s| &s.zcounts);
                if decoded {
                    self.zbump(|s| &s.zdecodes);
                }
                Ok(n)
            }
            zfile::ZRead::Fallback => {
                self.zbump(|s| &s.zfallbacks);
                raw()
            }
            zfile::ZRead::NoPage => {
                self.zbump(|s| &s.znopage);
                raw()
            }
            zfile::ZRead::Out => match z.count_out(key) {
                zfile::ZRead::Served { n, .. } => {
                    self.zbump(|s| &s.zcounts);
                    Ok(n)
                }
                _ => {
                    self.zbump(|s| &s.zraw);
                    raw()
                }
            },
        }
    }

    /// A scan's walk of `n` keys of a partition from `rank`, through its
    /// form file (`ZFile::scan_at`) where the cell holds one in service, and
    /// through the raw form for what the form file cannot serve: a cell with
    /// no form file, one out of service, or the rest of a walk a check
    /// stopped, each counted `raw_scans` on this handle's line (a stopped
    /// walk a fallback as well). A walk the form file stops has emitted every
    /// value of the records before the stop and none after, so the raw
    /// walk goes on from there and repeats nothing.
    pub(super) fn part_scan_z<F: FnMut(&[u8], &[u8])>(
        &self,
        seg: &Seg,
        rank: usize,
        n: usize,
        f: &mut F,
    ) -> Result<usize> {
        let raw = |rank: usize, n: usize, f: &mut F| self.raw_scan(seg, rank, n, f);
        if !self.z_on() {
            return raw(rank, n, f);
        }
        let Some(z) = seg.z.get() else {
            if self.z_on() {
                self.zbump(|s| &s.zscans);
            }
            seg.hot_scan(n);
            return raw(rank, n, f);
        };
        let r = z
            .scan_at(&self.zmemo, seg.blob.for_zfile(), rank, n, f)
            .map_err(|e| seg.said("segment scan", e))?;
        self.zmemo_take();
        self.zbump_by(|s| &s.zscangroups, r.decoded);
        self.zbump_by(|s| &s.zinplace, r.inplace);
        self.zbump_by(|s| &s.znopagescans, r.nopage);
        self.zbump_by(|s| &s.zprefetches, r.prefetches);
        self.zbump_by(|s| &s.zaheads, r.aheads);
        match r.end {
            zfile::ScanEnd::Served => {
                self.zbump(|s| &s.zscanz);
                Ok(r.seen)
            }
            zfile::ScanEnd::Fallback => {
                self.zbump(|s| &s.zfallbacks);
                self.zbump(|s| &s.zscans);
                Ok(r.seen + Reader::part_scan_rest(seg, rank + r.seen, n - r.seen, f)?)
            }
            zfile::ScanEnd::Out => {
                self.zbump(|s| &s.zscans);
                Ok(r.seen + Reader::part_scan_rest(seg, rank + r.seen, n - r.seen, f)?)
            }
        }
    }

    /// The rest of a walk a form file stopped, through the raw form
    /// (`part_scan_z`): out of line, and said to be. Written into the walk
    /// it follows, the raw walk and the walk by the piece behind it were
    /// two more takers of the scan's callback in the function that holds
    /// the walk through the form, and that walk kept a register less for
    /// it: two to four instructions an entry of a plain store's scan
    /// through its form, for a branch a scan of a form file in service
    /// does not take.
    #[cold]
    #[inline(never)]
    pub(super) fn part_scan_rest<F: FnMut(&[u8], &[u8])>(
        seg: &Seg,
        rank: usize,
        n: usize,
        f: &mut F,
    ) -> Result<usize> {
        seg.raw()
            .scan_either(rank, n, f)
            .map_err(|e| seg.said("segment scan", e))
    }

    /// A scan's seek of a partition: the rank of the first key at or after
    /// `key`, through the form file's fence and one group where the cell
    /// holds one in service (`ZFile::seek`, a group decoded counted on
    /// this handle's line), and through the ordered index over the raw
    /// form where it holds none or the form file cannot say.
    pub(super) fn part_seek_z(&self, seg: &Seg, key: &[u8]) -> usize {
        let raw = || seg.ord.seek(key, |r| seg.raw().key_at(r));
        if !self.z_on() {
            return raw();
        }
        let Some(z) = seg.z.get() else {
            return raw();
        };
        let r = z.seek(&self.zmemo, key);
        self.zmemo_take();
        match r {
            zfile::ZSeek::Served { rank, decoded, .. } => {
                if decoded {
                    self.zbump(|s| &s.zscangroups);
                }
                rank
            }
            zfile::ZSeek::Fallback => {
                self.zbump(|s| &s.zfallbacks);
                raw()
            }
            zfile::ZSeek::Out | zfile::ZSeek::NoPage => raw(),
        }
    }

    /// `BuildCtx::cut_at` for a scan: through the form file
    /// (`ZFile::cut_in`) where the cell holds one in service, over the
    /// ordered index's heads and the raw records otherwise.
    pub(super) fn part_cut_z(
        &self,
        seg: &Seg,
        rank: usize,
        end: usize,
        uk: &[u8],
    ) -> (usize, Ordering) {
        if !self.z_on() {
            return self.cut_raw(seg, rank, end, uk);
        }
        let Some(z) = seg.z.get() else {
            return self.cut_raw(seg, rank, end, uk);
        };
        let r = z.cut_in(&self.zmemo, rank, end, uk);
        self.zmemo_take();
        match r {
            zfile::ZSeek::Served { rank, at, decoded } => {
                if decoded {
                    self.zbump(|s| &s.zscangroups);
                }
                (rank, at)
            }
            zfile::ZSeek::Fallback => {
                self.zbump(|s| &s.zfallbacks);
                self.cut_raw(seg, rank, end, uk)
            }
            zfile::ZSeek::Out | zfile::ZSeek::NoPage => self.cut_raw(seg, rank, end, uk),
        }
    }

    /// A scan's emit of the partition record at `rank` (`emit_unsealed`):
    /// `Blob::values_at` through the form file where the cell holds one in
    /// service, counted as a walk's parts are -- a group decoded, a record
    /// no page holds read raw, a fallback -- and the raw form's otherwise.
    /// The form file answers or it does not before a value is handed to `f`.
    pub(super) fn part_values_z<F: FnMut(&[u8])>(
        &self,
        seg: &Seg,
        rank: usize,
        f: &mut F,
    ) -> Result<u64> {
        let raw = |f: &mut F| {
            seg.raw()
                .values_at(rank, &mut *f)
                .map_err(|e| seg.said("segment scan read", e))
        };
        if !self.z_on() {
            return raw(f);
        }
        let Some(z) = seg.z.get() else {
            return raw(f);
        };
        let served = z
            .values_at(&self.zmemo, seg.blob.for_zfile(), rank, f)
            .map_err(|e| seg.said("segment scan read", e))?;
        self.zmemo_take();
        match served {
            zfile::ZRead::Served { n, decoded } => {
                if decoded {
                    self.zbump(|s| &s.zscangroups);
                }
                Ok(n)
            }
            zfile::ZRead::Fallback => {
                self.zbump(|s| &s.zfallbacks);
                raw(f)
            }
            zfile::ZRead::NoPage => {
                self.zbump(|s| &s.znopagescans);
                raw(f)
            }
            zfile::ZRead::Out => raw(f),
        }
    }

    /// The form file a block-cache read of `seg` goes through: the cell's,
    /// in service, while the gate serves the form; none, and the read is the raw form's
    /// through the door. One relaxed load of the gate's word and a look at
    /// the cell, asked at each read as every dispatch asks. Either body: a
    /// stride file's reads by key and rank are its arms' (`ZFile::stride`),
    /// and its cursor stands at a rank (`zfile::ZCursor`, `Group::Stride`).
    #[inline]
    pub(super) fn zc<'a>(&self, seg: &'a Seg) -> Option<&'a zfile::ZFile> {
        if !self.z_on() {
            return None;
        }
        seg.z.get().filter(|z| !z.damaged())
    }

    /// `Blob::scan_at` for the block cache: the `n` records from `rank`
    /// handed to `f`, through the form file where `zc` says so
    /// (`part_scan_z`, each run between two cuts a walk of its own and
    /// counted as one) and through the door otherwise. A run that stops
    /// short of `n` is the raw form's own damage, named as the raw walk
    /// names it, so a caller asks for what the partition has.
    pub(super) fn cache_scan<F: FnMut(&[u8], &[u8])>(
        &self,
        seg: &Seg,
        rank: usize,
        n: usize,
        f: &mut F,
    ) -> Result<usize> {
        let got = if self.zc(seg).is_some() {
            self.part_scan_z(seg, rank, n, f)?
        } else {
            seg.hot_scan(n);
            self.raw_scan(seg, rank, n, f)?
        };
        if got < n {
            return Err(seg.stopped_short());
        }
        Ok(got)
    }

    /// A walk of `n` of the partition's raw records from `rank`, with its
    /// records asked for ahead of it where the store is past the cache
    /// (`Shared::raw_ahead`): the run's span at its start, at most
    /// `SCAN_RAW_AHEAD_CAP` bytes. On three threads at ten million keys
    /// under 1.25 GiB two thirds of an unasked walk's samples were on the
    /// load of a record's header.
    #[inline]
    pub(super) fn raw_scan<F: FnMut(&[u8], &[u8])>(
        &self,
        seg: &Seg,
        rank: usize,
        n: usize,
        f: &mut F,
    ) -> Result<usize> {
        let blob = seg.raw();
        // Through `scan_either`, which takes the walk by the piece where a
        // source lends by the piece refuses the walk over a section held
        // whole (`Blob::scan_whole`), in the branch a refused walk takes:
        // a store under a cipher's segments, and one read through its own
        // checks (`Bytes::piecewise`).
        let r = if n > 1 && self.shared.raw_ahead.load(AtomicOrdering::Relaxed) {
            blob.prefetch_ranks(rank, n, SCAN_RAW_AHEAD_CAP);
            blob.scan_either(rank, n, &mut *f)
        } else {
            blob.scan_either(rank, n, &mut *f)
        };
        r.map_err(|e| seg.said("segment scan", e))
    }

    /// `Blob::values_at` for the block cache: the values of the record at
    /// `rank`, through the form file where `zc` says so (`part_values_z`)
    /// and through the door otherwise.
    /// Never inlined, as `cursor_values` beside it is
    /// (`PartReader::values_at`).
    #[inline(never)]
    pub(super) fn cache_values<F: FnMut(&[u8])>(
        &self,
        seg: &Seg,
        rank: usize,
        f: &mut F,
    ) -> Result<u64> {
        if self.zc(seg).is_some() {
            self.part_values_z(seg, rank, f)
        } else {
            seg.raw()
                .values_at(rank, &mut *f)
                .map_err(|e| seg.said("block cache read", e))
        }
    }

    /// `BuildCtx::cut_at` for the block cache: the first rank in
    /// `rank..end` whose key is not below `key`, or `end`, with how that
    /// rank's key compares to `key`; through the form file's fence and one
    /// group where `zc` says so (`part_cut_z`), over the ordered index's
    /// heads and the raw records otherwise.
    pub(super) fn cache_cut(
        &self,
        seg: &Seg,
        rank: usize,
        end: usize,
        key: &[u8],
    ) -> (usize, Ordering) {
        if self.zc(seg).is_some() {
            self.part_cut_z(seg, rank, end, key)
        } else {
            self.cut_raw(seg, rank, end, key)
        }
    }

    /// `BuildCtx::cut_at` counted on this handle's line: the cuts asked of
    /// the raw form's heads, and those whose compare read a record.
    pub(super) fn cut_raw(
        &self,
        seg: &Seg,
        rank: usize,
        end: usize,
        key: &[u8],
    ) -> (usize, Ordering) {
        self.zbump(|s| &s.zcuts);
        let (cut, read) = BuildCtx::cut_at(seg, rank, end, key);
        if read {
            self.zbump(|s| &s.zcutrecs);
        }
        cut
    }

    /// `OrdIndex::seek_exact` for the block cache: the rank of the first
    /// key at or after `key`, the key count past every key, and whether
    /// the key there is `key`, `None` where its record does not read. Through the form file's fence and one group
    /// where `zc` says so (`ZFile::seek`, a group decoded counted on this
    /// handle's line, a check that failed a fallback to the heads), the
    /// heads and the raw records otherwise. The fence seek answers for the
    /// whole partition and takes no floor; `floor` is the heads' gallop
    /// hint, the rank the key before this one resolved to
    /// (`OrdIndex::seek_exact_from`).
    pub(super) fn cache_seek_exact(
        &self,
        seg: &Seg,
        key: &[u8],
        floor: usize,
    ) -> (usize, Option<bool>) {
        let keys = seg.blob.keys();
        if let Some(z) = self.zc(seg) {
            let r = z.seek(&self.zmemo, key);
            self.zmemo_take();
            match r {
                zfile::ZSeek::Served { rank, at, decoded } => {
                    if decoded {
                        self.zbump(|s| &s.zscangroups);
                    }
                    let rank = rank.min(keys);
                    return (rank, Some(rank < keys && at == Ordering::Equal));
                }
                zfile::ZSeek::Fallback => self.zbump(|s| &s.zfallbacks),
                zfile::ZSeek::Out | zfile::ZSeek::NoPage => {}
            }
        }
        let (rank, exact) = seg.ord.seek_exact_from(floor, key, |r| seg.raw().key_at(r));
        (rank, same_at(seg, key, rank, exact))
    }

    /// The rank of the first of `seg`'s keys not below `cursor`, and
    /// whether it is `cursor`. The seek asks for the partition's directory
    /// words of the stride window its answer lies in at the moment it asks
    /// for the stride's heads, and the record hint after it estimates its
    /// span from the index's mean record length: a scan's start was three
    /// fills one behind the other -- the stride's heads, the directory word
    /// the record hint had to read, the first record -- and the window is
    /// known before a head is read, so the directory's fill rides the
    /// heads' and the chain is two. Out of line: a build without the
    /// `cipher` feature inlined it into `scan_blocks`, and the count by
    /// function holds the scan to the shape it was counted in (`cost`, the
    /// `scan` probe).
    #[inline(never)]
    pub(super) fn scan_seek(&self, seg: &Seg, cursor: &[u8]) -> (usize, Option<bool>) {
        if self.zc(seg).is_some() {
            return self.cache_seek_exact(seg, cursor, 0);
        }
        let (rank, exact) = seg.ord.seek_exact_hint(
            cursor,
            |r| seg.raw().key_at(r),
            |lo, hi| {
                seg.raw().prefetch_dir(lo, hi - lo + 1);
                let fs = self.fs();
                fs.dir_prefetches.set(fs.dir_prefetches.get() + 1);
            },
        );
        (rank, same_at(seg, cursor, rank, exact))
    }

    /// The block a settle may file `key` under with its cut unresolved: the
    /// one the ordered index's samples name (`Options::settle_lazy_raw` for
    /// a raw partition's)
    /// or the form file's fence and the page's directory name
    /// (`ZFile::owner_span`), where they name one, and where the
    /// partition's table holds no form for it that a patch reads the cut
    /// of -- none, or a wide one, which files keys by slot. `None` asks for
    /// the exact resolve. A form is no reason for one either where the
    /// settle has resolved the writes it may (`FormsState::exact_left`): the
    /// settle drops it.
    pub(super) fn lazy_block(
        &self,
        at: usize,
        seg: &Seg,
        key: &[u8],
        hint: &mut usize,
    ) -> Option<usize> {
        // The block the ordered index's samples name, one a block, where
        // the option for the partition's kind asks for them.
        let sampled = |on: bool| {
            if on {
                seg.ord.floor_stride(key)
            } else {
                None
            }
        };
        let b = match self.zc(seg) {
            // A covered partition's from the samples first, and from the
            // form's span where a sample ties the key's head.
            Some(z) => match sampled(true) {
                Some(b) => b,
                None => {
                    let (lo, hi) = z.owner_span_from(key, hint)?;
                    if hi <= lo || lo / CACHE_BLOCK != (hi - 1) / CACHE_BLOCK {
                        return None;
                    }
                    lo / CACHE_BLOCK
                }
            },
            // A raw partition's from the samples alone
            // (`Options::settle_lazy_raw`), and for a caller's handle out of
            // core, whose settle has a bound: its scan settles every write of
            // the store since its last, wherever its own range lies, and the
            // exact resolve reads the record of each key whose head ties, an
            // update's always.
            None => {
                let bound = self.fs().exact_left.get() != u32::MAX;
                sampled(self.opts.settle_lazy_raw || bound)?
            }
        };
        let tables = self.fs().tables.borrow();
        let held = tables.get(at)?.borrow();
        match held.as_ref() {
            Some(t) => {
                let free = matches!(t.slots.get(b)?.as_deref(), None | Some(Cached::Wide(_)));
                if free {
                    return Some(b);
                }
                let left = self.fs().exact_left.get();
                if left != 0 && left != u32::MAX {
                    self.fs().exact_left.set(left - 1);
                }
                (left == 0).then_some(b)
            }
            None => Some(b),
        }
    }

    /// The deltas of block `b`'s sparse form resolved again against `seg`,
    /// the partition a merge rewrote over the same blocks: each delta's
    /// cut and whether the record there is its key, in key order, each
    /// seek from the rank before it (`Options::rebase_recuts_sparse`).
    /// False where a key resolves outside the block, which the same
    /// boundaries rule out and a form is dropped for all the same, or where
    /// a published one may not be copied (`copy_refused`); the
    /// form is this table's own afterwards, a published one copied first.
    pub(super) fn recut_sparse(
        &self,
        seg: &Seg,
        (p, b): (usize, usize),
        form: &mut std::sync::Arc<Cached>,
    ) -> bool {
        if std::sync::Arc::strong_count(form) > 1 && self.copy_refused(p, b, form) {
            return false;
        }
        let Cached::Sparse(sb) = std::sync::Arc::make_mut(form) else {
            return false;
        };
        // Refused over the records the rewrite replaced.
        sb.refused = None;
        let mut floor = b * CACHE_BLOCK;
        let keys = &sb.keys;
        for e in sb.ents.iter_mut() {
            let (at, len) = e.key;
            let key = &keys[at as usize..(at + len) as usize];
            let (rank, Some(same)) = self.cache_seek_exact(seg, key, floor) else {
                return false;
            };
            let owner = if same { rank } else { rank.saturating_sub(1) };
            if owner / CACHE_BLOCK != b || rank < floor {
                return false;
            }
            e.cut = rank as u32;
            e.same = same;
            floor = rank;
        }
        // The order `SparseBlock::find_at_cut` searches by: the cut, the
        // inserts below a record before the record's own update.
        debug_assert!(
            cfg!(supdb_guided)
                || sb
                    .ents
                    .windows(2)
                    .all(|w| (w[0].cut, w[0].same) < (w[1].cut, w[1].same)
                        || (w[0].cut == w[1].cut && !w[0].same && !w[1].same)),
            "a sparse form's deltas resolved again are out of their order"
        );
        self.shared
            .forms_recut
            .fetch_add(1, AtomicOrdering::Relaxed);
        self.shared
            .deltas_recut
            .fetch_add(sb.ents.len() as u64, AtomicOrdering::Relaxed);
        true
    }

    /// Every block `key` may stand in let go from the table of partition `at`,
    /// for a write no record that reads places: no form of them stands for the
    /// write, and none is made while the table does (`BlockTable::unplaced`).
    #[cold]
    #[inline(never)]
    pub(super) fn unplaced(&self, at: usize, seg: &Seg, key: &[u8]) {
        let tables = self.fs().tables.borrow();
        let mut held = tables[at].borrow_mut();
        let Some(table) = held.as_mut() else {
            return;
        };
        for b in blocks_past_lost(seg, key, &mut table.unplaced) {
            // An empty slot of complete tables says a clean block, to the
            // writer and to who reads its forms.
            if self.unlist(at, b, table) == 0 && self.opts.commit_forms() && self.slot.is_none() {
                table.marked[b] = true;
                self.publish_marker(at, b);
            }
        }
        self.fs().tables_complete.set(false);
    }

    /// `scan_seek`'s answer for a cursor it stopped short of at a record that
    /// does not read: the cursor's rank by the records that do, and `None`
    /// beside the first of those it may be where they do not say.
    #[cold]
    #[inline(never)]
    pub(super) fn start_past_lost(&self, seg: &Seg, cursor: &[u8]) -> (usize, Option<bool>) {
        match place_past_lost(seg, cursor) {
            Stands::At(rank, same) => (rank, Some(same)),
            Stands::Among(lost) => (lost.start, None),
        }
    }

    /// The block and the cut a key created since the snapshot is filed under in
    /// a table of `seg`, the blocks it may stand in added to `unplaced` where no
    /// record that reads places it. For a caller's handle out of core the block
    /// the index's samples name, the cut left to the build as its settle leaves
    /// it (`lazy_block`): a handle's first walk of a partition files every such
    /// key of it, a record read for each otherwise.
    pub(super) fn filed_owner(
        &self,
        seg: &Seg,
        key: &[u8],
        unplaced: &mut Vec<(u32, u32)>,
    ) -> (usize, u32) {
        let far = self.slot.is_some()
            && (self.fs().exact_left.get() != u32::MAX
                || out_of_core(&self.opts, self.shared.zgate.load()));
        if let Some(b) = far.then(|| seg.ord.floor_stride(key)).flatten() {
            self.fs().lazy_cuts.add(0, 1);
            return (b, LAZY_CUT);
        }
        let (b, cut) = self.cache_owner_of(seg, key, 0);
        if cut == LAZY_CUT {
            blocks_past_lost(seg, key, unplaced);
        }
        (b, cut)
    }

    /// The block whose key range holds `key`, and the key's cut as the
    /// forms carry it (`BuildCtx::cut_known`), by `cache_seek_exact`. Over
    /// the raw form whether the key at the rank is `key` comes from the
    /// heads where they can say, as it does at a scan's start: asked of
    /// the record, it was a cold line in the record region for every write
    /// a settle filed, and the record parse was the largest leaf of the
    /// settle's samples after the lag burst at three hundred thousand keys;
    /// and a batch resolved in key order hands each key the rank the key
    /// before it reached as `floor`, so the heads' seek gallops from one
    /// answer to the next over warm heads.
    pub(super) fn cache_owner_of(&self, seg: &Seg, key: &[u8], floor: usize) -> (usize, u32) {
        let (rank, same) = self.cache_seek_exact(seg, key, floor);
        owner_at(seg, key, rank, same)
    }

    /// `cache_owner_of` over the raw form's heads for a key whose stride
    /// was planned ahead (`OrdIndex::plan_seek`,
    /// `Options::settle_seek_ahead`): the seek's answer, from the one
    /// stride.
    pub(super) fn cache_owner_planned(
        &self,
        seg: &Seg,
        key: &[u8],
        plan: crate::ordindex::SeekPlan,
    ) -> (usize, u32) {
        let (rank, exact) = seg
            .ord
            .seek_exact_planned(plan, key, |r| seg.raw().key_at(r));
        owner_at(seg, key, rank, same_at(seg, key, rank, exact))
    }

    /// The keys that bound block `b` of `seg` for a splice (`BlockBounds`):
    /// the block's first record's key, or the lower fence for the first
    /// block, and the next block's first record's key, or the upper fence
    /// past the last.
    pub(super) fn block_bounds(&self, seg: &Seg, b: usize) -> Result<BlockBounds> {
        let lo = match b {
            0 => (!seg.lo.is_empty()).then(|| seg.lo.clone()),
            _ => self.block_key(seg, b)?,
        };
        let hi = self.block_key(seg, b + 1)?;
        Ok((lo, hi.or_else(|| seg.hi.clone())))
    }

    /// The key block `b` of `seg` begins at, or none past the last block. A
    /// rank the segment has whose key does not read is damage, and never the
    /// segment's end: a block bounded so would take the writes of every
    /// block after it.
    fn block_key(&self, seg: &Seg, b: usize) -> Result<Option<Vec<u8>>> {
        let rank = b * CACHE_BLOCK;
        if rank >= seg.blob.keys() {
            return Ok(None);
        }
        let mut k = Vec::new();
        match self.cache_key_at(seg, rank, &mut k) {
            true => Ok(Some(k)),
            false => Err(err("block cache: a rank did not resolve")),
        }
    }

    /// Whether a bounds walk places boundaries by their heads
    /// (`Options::bounds_by_heads`), and the store's counters for it.
    pub(super) fn bounds_by_heads(&self) -> (bool, &AskCounts) {
        (self.opts.bounds_by_heads, &self.shared.asks)
    }

    /// `Blob::key_at` for the block cache, the key copied into `out`:
    /// whether the rank holds one. Through the form file where `zc` says
    /// so (`ZFile::key_at_into`, counted as a walk's parts are) and through
    /// the door otherwise.
    pub(super) fn cache_key_at(&self, seg: &Seg, rank: usize, out: &mut Vec<u8>) -> bool {
        if let Some(z) = self.zc(seg) {
            let r = z.key_at_into(&self.zmemo, rank, out);
            self.zmemo_take();
            match r {
                zfile::ZRead::Served { n, decoded } => {
                    if decoded {
                        self.zbump(|s| &s.zscangroups);
                    }
                    return n > 0;
                }
                zfile::ZRead::Fallback => self.zbump(|s| &s.zfallbacks),
                zfile::ZRead::NoPage => self.zbump(|s| &s.znopagescans),
                zfile::ZRead::Out => {}
            }
        }
        match seg.raw().key_at(rank) {
            Some(k) => {
                out.clear();
                out.extend_from_slice(k);
                true
            }
            None => false,
        }
    }

    /// `scan_merged`'s walk of `seg` from `rank`: through the form file
    /// where the cell holds one in service, the raw form's otherwise.
    pub(super) fn pwalk_at<'a>(&'a self, seg: &'a Seg, rank: usize) -> PWalk<'a> {
        match seg.z.get().filter(|_| self.z_on()) {
            Some(z) if !z.damaged() => PWalk::Z(zfile::ZCursor::at(
                &self.zmemo,
                z,
                seg.blob.for_zfile(),
                rank,
            )),
            _ => PWalk::Raw {
                seg,
                rank,
                key: seg.raw().key_at(rank),
            },
        }
    }

    /// `pwalk_at` at the first key at or after `key`: the form file's seek
    /// (`ZCursor::seek`), one group opened for the seek and the walk after
    /// it, or the ordered index's where the form file cannot say, with a
    /// fallback counted where a check failed.
    pub(super) fn pwalk_seek<'a>(&'a self, seg: &'a Seg, key: &[u8]) -> PWalk<'a> {
        if let Some(z) = seg.z.get().filter(|_| self.z_on()) {
            match zfile::ZCursor::seek(&self.zmemo, z, seg.blob.for_zfile(), key) {
                Ok(c) => return PWalk::Z(c),
                Err(zfile::ZSeek::Fallback) => self.zbump(|s| &s.zfallbacks),
                Err(_) => {}
            }
        }
        let rank = seg.ord.seek(key, |r| seg.raw().key_at(r));
        PWalk::Raw {
            seg,
            rank,
            key: seg.raw().key_at(rank),
        }
    }

    /// A partition walk's counts, filed on this handle's line as
    /// `scan_merged` leaves the partition: a served walk with the groups
    /// it decoded and the runs no page holds it met, a fallen one as a
    /// fallback and a raw walk, a raw one as a raw walk -- counted, as
    /// `part_scan_z` counts one, only where the form is on for every
    /// partition.
    pub(super) fn pwalk_close(&self, w: Option<PWalk>) {
        match w {
            None => {}
            Some(PWalk::Raw { .. }) => {
                if self.z_on() {
                    self.zbump(|s| &s.zscans);
                }
            }
            Some(PWalk::Z(c)) => {
                self.zmemo_take();
                self.zbump_by(|s| &s.zscangroups, c.decoded);
                self.zbump_by(|s| &s.zinplace, c.inplace);
                self.zbump_by(|s| &s.znopagescans, c.nopage);
                self.zbump_by(|s| &s.zprefetches, c.prefetches);
                self.zbump_by(|s| &s.zviews, c.views);
                self.zbump_by(|s| &s.zaheads, c.aheads);
                self.zbump_by(|s| &s.zsteps, c.steps);
                if c.fell_back() {
                    self.zbump(|s| &s.zfallbacks);
                    self.zbump(|s| &s.zscans);
                } else {
                    self.zbump(|s| &s.zscanz);
                }
            }
        }
    }

    /// A frozen table's hash of `key`, under the table's own seed
    /// (`MemTable::hash_with`): the read's word where it was taken under
    /// that seed, and the key hashed again otherwise, since each table
    /// draws its own.
    ///
    /// The general reads took the live table's hash for the frozen ones,
    /// on the word that every table of a store has one shape. While a run
    /// of ordered ingest is open the live table is an ordered one, which
    /// has no index and folds no key (`MemTable::new_ordered`), so its
    /// hash of a sixteen-byte key was FNV's, and a frozen hashed table
    /// probed by it missed: a read and a count answered without whatever
    /// the frozen table held of the key, for as long as the run stood
    /// over it -- a value appended and committed, or a delete, which read
    /// as the values before it. Readers on threads found it at the
    /// differential fuzz's seventeenth concurrent seed, which the gate's
    /// range stops short of, a key of sixteen bytes among keys of other
    /// lengths (`tests/db.rs`,
    /// `a_frozen_tables_sixteen_byte_key_is_read_beside_an_open_run`).
    #[inline(always)]
    pub(super) fn frozen_hash(fr: &MemTable, key: &[u8], kw: Option<KeyWord>) -> u64 {
        match kw {
            Some(kw) => fr.hash_with(key, kw),
            // A read that took no word (`table_word`): the table's own.
            None => fr.hash(key),
        }
    }

    /// Whether the newest value `key` holds is `expect` (`None` for a key
    /// that holds none): what a conditional write asks.
    pub(super) fn holds_newest(&self, key: &[u8], expect: Option<&[u8]>) -> Result<bool> {
        let entered = self.entered();
        self.read_begin();
        let mut got = Vec::new();
        let n = self.newest_in::<false>(self.state(), key, &mut got);
        let n = entered.finish(n)?;
        Ok((n > 0).then_some(got.as_slice()) == expect)
    }

    /// The newest value `key` holds in `st`, into `out`, and one for it, or
    /// zero for a key that holds none. The sources are asked newest first,
    /// and the first that holds a value of the key or a tombstone over it
    /// answers, from that one value: what this costs does not follow what
    /// the key holds. With `BELOW` the live table is left out, its caller
    /// having found the key in it nowhere.
    #[inline(never)]
    pub(super) fn newest_in<const BELOW: bool>(
        &self,
        st: &State,
        key: &[u8],
        out: &mut Vec<u8>,
    ) -> Result<u64> {
        let mut found = |v: Option<&[u8]>| {
            out.clear();
            out.extend_from_slice(v.unwrap_or_default());
            Ok(u64::from(v.is_some()))
        };
        let (segs, mem) = (&st.segs, &*st.mem);
        let mem_empty = BELOW || mem.holds_none();
        let kw = Reader::table_word(st, mem_empty, key);
        let np = segs.partition_point(|s| s.level > 0);
        let at = st.part_of(key);
        if np == 0 {
            self.count_unshaped();
        }
        if !mem_empty {
            let hash = kw.map_or(0, |kw| mem.prefetch_hashed(mem.hash_with(key, kw)));
            let look = mem
                .get_with(hash, key, self.len_bound.get())
                .map(|e| mem.look(e));
            if let Some(l) = look {
                let newest = match &l.copy {
                    Some(c) => match c.0.values().next_back() {
                        None => c.1.then_some(None),
                        v => Some(v),
                    },
                    None => mem.chain_newest(l.e, self.wm()),
                };
                if let Some(v) = newest {
                    return found(v);
                }
            }
        }
        for fr in st.frozen.iter().rev() {
            let e = fr.get_with(Reader::frozen_hash(fr, key, kw), key, MemTable::ALL);
            if let Some(v) = e.and_then(|e| fr.chain_newest(e, SEE_ALL)) {
                return found(v);
            }
        }
        let raw = |seg: &Seg, w: SegWord, out: &mut Vec<u8>| {
            seg.raw()
                .newest_hashed(key, seg.bits(w), out)
                .map_err(|e| vault::context(std::io::Error::from(e), "segment read"))
        };
        let l0 = st.pieces_over(np, at);
        let mut words = PieceWords::unasked();
        words.ask_all(l0, key);
        for (j, seg) in l0.iter().rev().enumerate() {
            if let Some(w) = words.held(j, seg, key) {
                if let Some(is) = raw(seg, w, out)? {
                    return Ok(u64::from(is));
                }
            }
        }
        let mut word = None;
        let part = segs[..np]
            .get(at)
            .filter(|s| s.may_hold_lazy(key, &mut word));
        let Some(seg) = part else { return Ok(0) };
        // Through its form file where that serves it, whose block holds
        // the few values most keys have: the raw form's pages may be out.
        if self.opts.zpages != ZPages::Off && self.z_on() {
            let n = self.part_count_z(seg, key)?;
            if n <= u64::from(super::memtable::COUNT_WALKED) {
                return self.newest_z(seg, key, out).map(|n| n.min(1));
            }
        }
        let w = word.unwrap_or_else(|| seg.word(key));
        Ok(u64::from(raw(seg, w, out)? == Some(true)))
    }

    /// The last of the values of `key` that a read of its partition hands
    /// over, through the partition's form file, into `out`, and how many.
    fn newest_z(&self, seg: &Seg, key: &[u8], out: &mut Vec<u8>) -> Result<u64> {
        let mut last = |v: &[u8]| {
            out.clear();
            out.extend_from_slice(v);
        };
        self.part_read_z(seg, key, &mut last, |seg, f| {
            seg.raw()
                .read_all_fixed_hashed(key, seg.bits(seg.word(key)), f)
                .map_err(|e| vault::context(std::io::Error::from(e), "segment read"))
        })
    }

    /// The key's word under the live table's seed for a read over every
    /// source (`read_sources`, `count_in`), taken only where a table will
    /// ask for it. With the live table empty and no frozen table standing,
    /// the store as an open or a drain leaves it, no source of the read
    /// takes a table's word: a segment's word is under its own seed
    /// (`Seg::word`). Taken regardless, it was a call a read for nothing,
    /// and on the first read after an open three lines of code and three
    /// of data nothing had loaded: of that read's 877 instructions against
    /// 842 before seeds, with ten more lines missed, 24 and six were this
    /// call's.
    #[inline(always)]
    pub(super) fn table_word(st: &State, mem_empty: bool, key: &[u8]) -> Option<KeyWord> {
        (!mem_empty || !st.frozen.is_empty()).then(|| KeyWord::of(&st.mem.head.seed, key))
    }

    /// A point read's pass over a store with tombstones: the sources newest
    /// first -- the live table, the frozen tables newest first, the pieces
    /// newest first -- to the newest one holding a tombstone for `key`,
    /// whose place among the sources (as `read_all` numbers them) is where
    /// live values begin, zero where none does. A piece is asked only where
    /// it has tombstones at all. What the pass found of each source it
    /// probed comes back beside the cut, for the reads after it to take: a
    /// `put` is a delete and an append, so every store an update has
    /// reached has tombstones, and the value pass probed the live table,
    /// the frozen tables and each piece's filter a second time, 1,658
    /// instructions a read against 1,492 by callgrind.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn tomb_pass<'s>(
        &self,
        st: &'s State,
        l0: &[std::sync::Arc<Seg>],
        key: &[u8],
        kw: Option<KeyWord>,
        hash: u64,
        mem_empty: bool,
        words: &PieceWords,
    ) -> (usize, Probed<'s>) {
        let mem = &*st.mem;
        let mut probed = Probed::default();
        if !mem_empty {
            let got = mem
                .get_with(hash, key, self.len_bound.get())
                .map(|e| mem.look(e));
            let masked = got.as_ref().is_some_and(|l| mem.look_tomb(l, self.wm()));
            probed.mem = Some(got);
            if masked {
                return (1 + l0.len() + st.frozen.len(), probed);
            }
        }
        self.tomb_below::<false>(st, l0, key, kw, words, probed)
    }

    /// `tomb_pass` below the live table, for a read (`COUNT` false) and for
    /// a count, which reads no value and so walks no long chain of a frozen
    /// table for its tombstone.
    #[inline(always)]
    pub(super) fn tomb_below<'s, const COUNT: bool>(
        &self,
        st: &'s State,
        l0: &[std::sync::Arc<Seg>],
        key: &[u8],
        kw: Option<KeyWord>,
        words: &PieceWords,
        mut probed: Probed<'s>,
    ) -> (usize, Probed<'s>) {
        let fr_ix = 1 + l0.len();
        // The frozen tables newest first: the newest holding a tombstone is
        // the cut.
        for (i, fr) in st.frozen.iter().enumerate().rev() {
            let got = fr.get_with(Reader::frozen_hash(fr, key, kw), key, MemTable::ALL);
            if let Some(slot) = probed.frozen.get_mut(i) {
                *slot = Some(got);
            }
            let tomb = |e: Entry<'_>| {
                if COUNT {
                    fr.chain_counted(Reader::frozen_hash(fr, key, kw), key, e, SEE_ALL)
                        .1
                } else {
                    fr.has_tomb(e, SEE_ALL)
                }
            };
            if got.is_some_and(tomb) {
                return (fr_ix + i, probed);
            }
        }
        for (i, seg) in l0.iter().enumerate().rev() {
            if !seg.tombs {
                continue;
            }
            // A piece whose record for the key does not read cuts, and is
            // held: the value pass or the count begins at it, and answers the
            // damage.
            let tomb = match words.held(l0.len() - 1 - i, seg, key) {
                None => None,
                Some(w) => seg.raw().tomb_hashed(key, seg.bits(w)),
            };
            if i < 64 {
                if tomb.is_some() {
                    probed.held |= 1 << i;
                } else {
                    probed.absent |= 1 << i;
                }
            }
            if tomb == Some(true) {
                return (1 + i, probed);
            }
        }
        (0, probed)
    }

    /// Every value `key` holds, each handed to `f` in the order it was
    /// written. Returns the number of values handed: zero for a key that
    /// holds none, absent or deleted.
    ///
    /// Until it returns it keeps everything the store replaces meanwhile, and
    /// where the store closes meanwhile, what the close replaced stays until
    /// this handle is dropped. For an `f` that takes long, read through a handle
    /// that holds a snapshot (`snapshot`): a read under one keeps no more than
    /// the snapshot does.
    pub fn read_all<F: FnMut(&[u8])>(&self, key: &[u8], f: F) -> crate::Result<u64> {
        let _entered = self.entered();
        self.read_all_in::<F, false>(key, f)
            .map_err(crate::Error::from)
    }

    /// A read's answer where a piece of a key section of the store has
    /// failed its word (`Shared::store_checks`): the damage. A failed piece
    /// reads as bytes its section does not hold, so a read that met it
    /// answered from the sources around it; and the failure is the store's,
    /// kept by whoever met it, so every read of the store after it answers
    /// the damage too, whatever has become of the segment's reader since,
    /// until the store is opened again.
    #[cold]
    #[inline(never)]
    pub(super) fn lazy_end<T>(&self, r: Result<T>) -> Result<T> {
        let r = match self.shared.store_checks.damage() {
            Some(why) => Err(err(why)),
            None => r,
        };
        // Every segment's pieces verified and its reader returned to the
        // plain mapping: this handle's reads are a store's that verified
        // at its open from here on.
        if self.shared.attn_bits.load(AtomicOrdering::Acquire) & ATTN_LAZY == 0 {
            self.attn.set(self.attn.get() & !ATTN_LAZY);
            self.attn_open.set(self.attn_open.get() & !ATTN_LAZY);
        }
        r
    }

    /// Whether the page a cursor has just read is one to hand over: as a
    /// read's end asks (`stands`), since a cursor hands its pages over
    /// before its read ends.
    #[cold]
    #[inline(never)]
    pub(super) fn page_stands(&self) -> Result<()> {
        self.stands(Ok(()))
    }

    /// `read_all` for a store under a cipher, from the census's test at the
    /// read's start on: the start's slow half, the read, and the end's slow
    /// half with the answer in hand, which replaces it with the failure a
    /// file of the store met while it was read (`Reader::end_slow`); the
    /// rest of the end is the guard's, as a plain read's is.
    #[inline(never)]
    pub(super) fn read_all_paged<F: FnMut(&[u8])>(&self, key: &[u8], f: F) -> Result<u64> {
        self.begin_slow::<false>(false);
        let r = self.read_all_in::<F, true>(key, f);
        self.end_slow(r)
    }

    /// Every value for `key`, in append order: partitions first, then L0
    /// oldest to newest, then the frozen memtables oldest first, then the
    /// live one.
    ///
    /// A partition answers from its fence in two comparisons and no memory
    /// beyond the `Seg`; an L0 segment answers from a Bloom in one cache
    /// line. Neither can produce a false negative, so a skipped segment is a
    /// segment that provably holds nothing for this key.
    #[inline(always)]
    pub(super) fn read_all_in<F: FnMut(&[u8]), const PAGED: bool>(
        &self,
        key: &[u8],
        f: F,
    ) -> Result<u64> {
        // The census's test at the read's start (`zcensus_begin`), written
        // out so that a store under a cipher, whose bit is in the same two
        // bytes, takes a read of its own from here (`read_all_paged`). A
        // store in the clear reads on and returns through the guard:
        // carried to an end that could replace it, the answer was a value
        // merged from every path and tested again after the end to be
        // stored, four instructions a read (`Entered::finish`). The bit is
        // read by a load of its own: tested on the byte the census's test
        // loaded, the byte was kept in a register for it, an instruction a
        // read where the census's slow half runs, and the same question
        // asked by a call of its own laid the read out around it otherwise,
        // two a read of a store at rest.
        if !PAGED {
            self.advise(true);
            self.note_read(false);
            if self.looks_at_start() {
                // SAFETY: a read of a field of `self`, which is borrowed;
                // volatile only so that it is a load of its own (above).
                if unsafe { std::ptr::read_volatile(self.attn.as_ptr()) } & (ATTN_PAGED | ATTN_LAZY)
                    != 0
                {
                    return self.read_all_paged(key, f);
                }
                self.begin_slow::<false>(false);
            }
        }
        // The state once, and the memtable's hash and slot line only when
        // it has entries: a read over a store just flushed hashed the key
        // and fetched a line of an empty table, and took the state through
        // an accessor at every step, thirty nanoseconds on a read of two
        // hundred at three hundred thousand keys.
        let st = self.state();
        // A shared table of records first, through the record's address:
        // out of line, so that what it carries is not the plain read's.
        if st.mem.records {
            return self.read_shared_records(st, key, f);
        }
        self.read_below::<F, false>(st, key, false, None, f)
    }

    /// The read of `key` where the live table is a shared table of
    /// records, through the record's address: a shared table promises its
    /// readers no isolation, so its reads honour no mark, and a snapshot
    /// taken before its first write leaves it out whole
    /// (`Reader::live_left_out`). A key with no
    /// record there is read below with the live table known not to hold
    /// it, most of them by the index's marks alone (`Index::may_hold`), and
    /// one the table holds an append of alone is read below the same
    /// way, its value there given last.
    #[cold]
    #[inline(never)]
    pub(super) fn read_shared_records<F: FnMut(&[u8])>(
        &self,
        st: &State,
        key: &[u8],
        mut f: F,
    ) -> Result<u64> {
        if self.live_left_out() {
            return self.read_below::<F, true>(st, key, true, None, f);
        }
        let hash = st.mem.hash(key);
        if !st.mem.may_hold(hash) {
            self.marked_out.set(self.marked_out.get() + 1);
            // For the put that follows a read of its key, which lays the key
            // down here: the read's probe had brought the slot, and without
            // it the put of a read-modify-write waited for the line itself.
            st.mem.prefetch_hashed(hash);
            let pre = self.fell(st, key, hash);
            return self.read_below::<F, true>(st, key, true, pre, f);
        }
        let mut live_absent = false;
        let mut buf: LeanFrame = [std::mem::MaybeUninit::uninit(); LEAN_COPY];
        match self.read_live_lean(&st.mem, hash, key, &mut buf, &mut f) {
            LeanRead::Done(n) => return Ok(n),
            LeanRead::Above(len) => {
                let pre = self.fell(st, key, hash);
                let n = self.read_below::<_, true>(st, key, true, pre, &mut f)?;
                // SAFETY: the first `len` bytes of the frame, which the lean
                // read has written.
                f(unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const u8, len) });
                return Ok(n + 1);
            }
            LeanRead::Absent => live_absent = true,
            LeanRead::General => {}
        }
        let pre = self.fell(st, key, hash);
        self.read_below::<F, true>(st, key, live_absent, pre, f)
    }

    /// A point read's bookkeeping at its start: the advice, the note of a
    /// point read and the census's hook.
    #[inline(always)]
    pub(super) fn read_begin(&self) {
        self.advise(true);
        self.note_read(false);
        self.zcensus_begin(false);
    }

    /// What the read of `key` below a shared live table takes with it
    /// (`Fell`): the key's word, which is its hash in that table, and its
    /// partition with its word there. The partition's first slot is asked
    /// for where other sources are read before it. None where the read below
    /// has no partition to place it in or a form file may serve one.
    #[inline(always)]
    pub(super) fn fell(&self, st: &State, key: &[u8], hash: u64) -> Option<Fell> {
        if st.parts == 0 || (self.opts.zpages != ZPages::Off && self.z_on()) {
            return None;
        }
        let kw = KeyWord {
            h: hash,
            seed: st.mem.head.seed.words(),
        };
        let at = st.part_of(key);
        let part = st.segs[..st.parts].get(at).map(|seg| {
            let w = seg.word(key);
            if st.segs.len() > st.parts || !st.frozen.is_empty() {
                seg.prefetch_slot(w);
            }
            w
        });
        Some(Fell { kw, at, part })
    }

    /// The point read of `key` below the lean probe of a shared table:
    /// with `live_absent`, the live table is left out, the probe having
    /// found no record of the key there or the caller having taken what it
    /// holds, and `pre` is the key's word and partition where they were
    /// taken with that probe (`fell`).
    ///
    /// A read over a shared table (`SHARED`) takes what the table holds of
    /// its key once, whole and before it hands out any older value, and is
    /// of that moment: a write of the key made since, by another thread or
    /// by the read's own callback, is seen by none of it. `read_lone` and
    /// `read_placed` read the chain once themselves; the general read asks
    /// each source for a tombstone and then again for its values, so the
    /// chain is copied ahead of it. A count takes the chain's head once
    /// (`count_in`), and a scan copies each key's chain ahead of the older
    /// sources' values (`emit_unsealed`, `scan_merged`); the block cache
    /// stands down while a table is shared (`Reader::cache_on`).
    #[inline(always)]
    pub(super) fn read_below<F: FnMut(&[u8]), const SHARED: bool>(
        &self,
        st: &State,
        key: &[u8],
        live_absent: bool,
        pre: Option<Fell>,
        mut f: F,
    ) -> Result<u64> {
        if let Some(n) = self.read_lone(st, key, live_absent, pre, &mut f) {
            return n;
        }
        if let Some(n) = self.read_placed(st, key, live_absent, pre, &mut f) {
            return n;
        }
        if SHARED {
            return self.read_shared_sources(st, key, live_absent, f);
        }
        if let Some(n) = self.read_layers(st, key, &mut f) {
            return n;
        }
        self.read_sources::<F, false>(st, key, f)
    }

    /// `read_sources` over a shared live table: what the table holds of the
    /// key copied first, unless `live_absent` leaves the table out, and
    /// handed out last; the older sources in between, where no tombstone in
    /// the copy ends the key there.
    pub(super) fn read_shared_sources<F: FnMut(&[u8])>(
        &self,
        st: &State,
        key: &[u8],
        live_absent: bool,
        mut f: F,
    ) -> Result<u64> {
        let mut live = ChainCopy::default();
        let whole = !live_absent
            && st
                .mem
                .probe_entry(st.mem.hash(key), key)
                .filter(|&(i, _)| i < self.len_bound.get())
                .is_some_and(|(_, e)| st.mem.copy_chain(e, &mut live));
        let mut n = live.len() as u64;
        if !whole {
            n += self.read_sources::<_, true>(st, key, &mut f)?;
        }
        live.values().for_each(f);
        Ok(n)
    }

    /// The key's word in the partition `seg`, which the read placed for
    /// `key` (`State::part_of`), for the lookup to take: the partitions
    /// tile the key space, so the one placed holds the key in its range,
    /// and a partition carries no filter to ask.
    ///
    /// `had` is that word where the read took it already, with the ask
    /// for the partition's first slot (`Reader::fell`, `Reader::place_at`).
    #[inline(always)]
    pub(super) fn placed_word(
        &self,
        seg: &Seg,
        key: &[u8],
        had: Option<SegWord>,
    ) -> crate::flatindex::IndexHash {
        debug_assert!(!seg.below_lo(key) && seg.hi.as_ref().is_none_or(|h| key < h.as_slice()));
        debug_assert!(seg.bloom.is_none(), "a partition carries no filter: each of Seg's three constructors gives a level-1 (`par-`) segment `bloom: None`");
        seg.bits(match had {
            Some(w) => w,
            None => seg.word(key),
        })
    }

    /// The live table's read of `key` where it is a shared table of
    /// records, through the record's address (`MemTable::lean_read`), counted where it ends the read.
    #[inline(always)]
    pub(super) fn read_live_lean<F: FnMut(&[u8])>(
        &self,
        mem: &MemTable,
        hash: u64,
        key: &[u8],
        buf: &mut LeanFrame,
        f: &mut F,
    ) -> LeanRead {
        let r = mem.lean_read(hash, key, buf, f);
        if let LeanRead::Done(_) = r {
            self.lean_ops.set(self.lean_ops.get() + 1);
        }
        r
    }

    /// `read_layers` with its sources asked in the order of what each
    /// costs: `None`, with nothing handed to
    /// `f`, for every store and key that read leaves to the general one,
    /// and for a key a frozen table that was a run of ordered ingest may
    /// hold, which `read_layers` reads.
    ///
    /// The key's partition and the pieces over it come from the state
    /// (`State::parts`, `pieces_placed`), and the partition's first hash
    /// slot and the pieces' filter blocks are asked for before anything
    /// is read. Then the live table: a tombstone in the key's chain masks
    /// every older source, and the read ends with the chain's values
    /// after it. Then the frozen tables newest first, the same way, and
    /// the pieces newest first, each that may hold the key asked once for
    /// its record, to the newest tombstone; the partition where none
    /// masks it; and the values oldest first, the partition's, the
    /// pieces', the frozen tables' and the live one's, as `read_layers`
    /// hands them over. Nothing is handed to `f` before the last source
    /// is asked, so a `None` from any of them hands over nothing.
    #[inline(never)]
    pub(super) fn read_placed<F: FnMut(&[u8])>(
        &self,
        st: &State,
        key: &[u8],
        live_absent: bool,
        pre: Option<Fell>,
        f: &mut F,
    ) -> Option<Result<u64>> {
        if !self.opts.point_lone_on() {
            return None;
        }
        let (segs, mem) = (&st.segs, &*st.mem);
        let (np, nf) = (st.parts, st.frozen.len());
        if np == 0 || nf > FROZEN_CAP {
            return None;
        }
        if self.opts.zpages != ZPages::Off && self.z_on() {
            return None;
        }
        // A run of ordered ingest above the key is no source of it, and
        // over the key the one there is.
        let mut live_absent = live_absent;
        if mem.ordered {
            if !mem.under_run(key) {
                if let Some(read) = self.read_run(mem, key, f) {
                    return Some(read);
                }
            }
            live_absent = true;
        }
        // The key's word (`KeyWord`), which every source of its seed takes,
        // and the key's partition and the pieces over it with the asks for the lines
        // their probes will load first, before the live table's probe: both
        // taken already where the read asked for its partition ahead of the
        // live table (`pre`). The live table
        // asked first saved 78 instructions of a read it ends and cost the
        // others their asks' lead: timed by kind under the held log at
        // three hundred thousand keys, F's gets read 0.99x and 0.95x of
        // this order and the scrambled mixes' 1.04-1.16x slower.
        let kw = match pre {
            Some(fell) => fell.kw,
            None => KeyWord::of(&mem.head.seed, key),
        };
        let mut words = PieceWords::unasked();
        let (at, l0, part_word) = match pre {
            Some(fell) => Reader::place_at(st, key, fell.at, fell.part, false, &mut words),
            None => Reader::place(st, key, &mut words),
        };
        // The live table first: the values of the key's chain newest
        // first, the first `live_n` of `live`. They are slices of the
        // table's arenas.
        let mh = mem.hash_with(key, kw);
        // A table that rewrites in place is read through a copy of the
        // chain under its record's lock, and its values are slices of the
        // copy, which outlives them on this frame.
        let mut live_copy = ChainCopy::default();
        let mut live = [std::mem::MaybeUninit::<&[u8]>::uninit(); LIVE_SMALL];
        let mut live_n = 0;
        // The lean read's probe found no record of the key there: forty
        // instructions of such a read's nine hundred, its probe again.
        let found = if live_absent {
            None
        } else {
            self.placed_live_probes
                .set(self.placed_live_probes.get() + 1);
            mem.probe_entry(mh, key)
                .filter(|&(i, _)| i < self.len_bound.get())
        };
        if let Some((_, e)) = found {
            let (n, tomb) = if mem.rewrites_now() {
                let tomb = mem.copy_chain(e, &mut live_copy);
                if live_copy.len() > LIVE_SMALL {
                    return None;
                }
                // Newest first, as `live_small_hashed` gives them.
                for (j, v) in live_copy.values().rev().enumerate() {
                    live[j].write(v);
                }
                (live_copy.len(), tomb)
            } else {
                mem.live_small_hashed(e, self.wm(), &mut live)?
            };
            if tomb {
                // The tombstone masks every older source: the read is
                // the chain's values after it.
                for v in live[..n].iter().rev() {
                    // SAFETY: the first `n` are written.
                    f(unsafe { v.assume_init() });
                }
                self.layer_reads.set(self.layer_reads.get() + 1);
                self.placed_reads.set(self.placed_reads.get() + 1);
                self.live_ended.set(self.live_ended.get() + 1);
                return Some(Ok(n as u64));
            }
            live_n = n;
        }
        // The frozen tables newest first, where a seal is in flight: each
        // one's values as the live table's, the first `frozen_n[i]` of
        // `frozen[i]`, and `since` the oldest the pass reached, which is
        // the one a tombstone cut it at where one did.
        let mut frozen = [[std::mem::MaybeUninit::<&[u8]>::uninit(); LIVE_SMALL]; FROZEN_CAP];
        let mut frozen_n = [0usize; FROZEN_CAP];
        let mut since = nf;
        let mut cut = false;
        for i in (0..nf).rev() {
            let fr = &*st.frozen[i];
            since = i;
            if fr.ordered {
                // A run frozen above the key is no source of it.
                if fr.under_run(key) || fr.run_entry(key, MemTable::ALL).is_none() {
                    continue;
                }
                return None;
            }
            if let Some((_, e)) = fr.probe_entry(fr.hash_with(key, kw), key) {
                (frozen_n[i], cut) = fr.live_small_hashed(e, SEE_ALL, &mut frozen[i])?;
                if cut {
                    break;
                }
            }
        }
        // The pieces newest first, to the newest tombstone, where no
        // table cut the read: the records found, newest first, the first
        // `held` of `runs`.
        let mut runs = [std::mem::MaybeUninit::<(&[u8], usize)>::uninit(); LAYERS_PIECES];
        let mut held = 0;
        if !cut {
            for (j, seg) in l0.iter().rev().enumerate() {
                // The piece's word as the ask took it, for its filter and
                // its lookup (`PieceWords`).
                let Some(w) = words.held(j, seg, key) else {
                    continue;
                };
                if let Some(c) = seg.raw().find_fixed_hashed(key, seg.bits(w))? {
                    // More records above the newest tombstone than the
                    // frame keeps: the general read's.
                    if held == LAYERS_PIECES {
                        return None;
                    }
                    runs[held].write((c.run, c.records));
                    held += 1;
                    if c.tomb {
                        cut = true;
                        break;
                    }
                }
            }
        }
        // Oldest first from the tombstone on: the partition where nothing
        // masks it, the pieces, the frozen tables the pass reached and the
        // live one.
        let mut n = live_n as u64;
        if !cut {
            if let Some(seg) = segs[..np].get(at) {
                match seg
                    .raw()
                    .read_all_fixed_hashed(key, self.placed_word(seg, key, part_word), f)
                {
                    Ok(k) => n += k,
                    Err(e) => return Some(Err(st.part_read_failed(key, e))),
                }
            }
        }
        for r in runs[..held].iter().rev() {
            // SAFETY: the first `held` are written.
            let (run, records) = unsafe { r.assume_init() };
            n += crate::flatindex::each_fixed(run, records, f);
        }
        for (vals, &k) in frozen[since..nf].iter().zip(&frozen_n[since..nf]) {
            for v in vals[..k].iter().rev() {
                // SAFETY: the first `frozen_n[i]` of table `i` are written.
                f(unsafe { v.assume_init() });
            }
            n += k as u64;
        }
        for v in live[..live_n].iter().rev() {
            // SAFETY: the first `live_n` are written.
            f(unsafe { v.assume_init() });
        }
        self.layer_reads.set(self.layer_reads.get() + 1);
        self.placed_reads.set(self.placed_reads.get() + 1);
        Some(Ok(n))
    }

    /// A point read over a partition, the pieces over its range, the
    /// frozen tables and the live one, where each holds the key in its
    /// common shape: `None`, with nothing handed
    /// to `f`, for any other store or key, which `read_sources` reads.
    ///
    /// One pass, newest source first, to the newest tombstone: the live
    /// table's chain and each frozen table's read once onto this frame
    /// (`MemTable::live_offs_small`), each piece that may hold the key
    /// asked once for its record (`Blob::find_fixed_hashed`), which is
    /// kept. Then the values oldest first from that tombstone on, the
    /// partition's first where no tombstone masks it, as `read_sources`
    /// orders them and from the same sources: its pass for the tombstone
    /// asks the same tables and pieces, and what it finds live it reads
    /// again, or carries in a structure a read of one source builds too.
    #[inline(never)]
    pub(super) fn read_layers<F: FnMut(&[u8])>(
        &self,
        st: &State,
        key: &[u8],
        f: &mut F,
    ) -> Option<Result<u64>> {
        if !self.opts.point_lone_on() {
            return None;
        }
        let (segs, mem) = (&st.segs, &*st.mem);
        let nf = st.frozen.len();
        if mem.ordered || nf > FROZEN_CAP || mem.rewrites_now() {
            return None;
        }
        if self.opts.zpages != ZPages::Off && self.z_on() {
            return None;
        }
        // No partition yet is the general read's to count
        // (`count_unshaped`).
        let np = segs.partition_point(|s| s.level > 0);
        if np == 0 {
            return None;
        }
        let at = st.part_of(key);
        let l0 = st.pieces_over(np, at);
        if l0.len() > LAYERS_PIECES {
            return None;
        }
        let kw = KeyWord::of(&mem.head.seed, key);
        let mh = mem.hash_with(key, kw);
        // Each piece's word once, where its first lines are asked for.
        let mut words = PieceWords::unasked();
        words.ask(l0, key);
        debug_assert!(
            l0.len() <= PLACED_ASKS,
            "every piece of a layered read is asked"
        );
        // Newest first, to the newest tombstone: `cut` once one is found.
        // A source the pass does not reach, being older than the
        // tombstone, keeps a count of no values, so the values after the
        // pass are every source's in order with nothing to skip.
        let mut cut = false;
        let mut live_offs = [0usize; LIVE_SMALL];
        let mut live_n = 0;
        if !mem.is_empty() {
            if let Some(e) = mem.get_with(mh, key, self.len_bound.get()) {
                (live_n, cut) = mem.live_offs_small(e, self.wm(), &mut live_offs)?;
            }
        }
        let mut fr_offs = [[0usize; LIVE_SMALL]; FROZEN_CAP];
        let mut fr_n = [0usize; FROZEN_CAP];
        if !cut {
            for i in (0..nf).rev() {
                let fr = &st.frozen[i];
                if let Some(e) = fr.get_with(fr.hash_with(key, kw), key, MemTable::ALL) {
                    (fr_n[i], cut) = fr.live_offs_small(e, SEE_ALL, &mut fr_offs[i])?;
                    if cut {
                        break;
                    }
                }
            }
        }
        let mut runs: [(&[u8], usize); LAYERS_PIECES] = [(&[], 0); LAYERS_PIECES];
        if !cut {
            for i in (0..l0.len()).rev() {
                let seg = &l0[i];
                let Some(w) = words.held(l0.len() - 1 - i, seg, key) else {
                    continue;
                };
                if let Some(c) = seg.raw().find_fixed_hashed(key, seg.bits(w))? {
                    runs[i] = (c.run, c.records);
                    if c.tomb {
                        cut = true;
                        break;
                    }
                }
            }
        }
        // Oldest first from the tombstone on.
        let mut n = 0u64;
        if !cut {
            if let Some(seg) = segs[..np].get(at) {
                match seg
                    .raw()
                    .read_all_fixed_hashed(key, self.placed_word(seg, key, None), f)
                {
                    Ok(k) => n += k,
                    Err(e) => return Some(Err(st.part_read_failed(key, e))),
                }
            }
        }
        for &(run, records) in &runs[..l0.len()] {
            if records > 0 {
                n += crate::flatindex::each_fixed(run, records, f);
            }
        }
        for i in 0..nf {
            for &off in fr_offs[i][..fr_n[i]].iter().rev() {
                f(st.frozen[i].value_at(off));
            }
            n += fr_n[i] as u64;
        }
        for &off in live_offs[..live_n].iter().rev() {
            f(mem.value_at(off));
        }
        self.layer_reads.set(self.layer_reads.get() + 1);
        Some(Ok(n + live_n as u64))
    }

    /// The read of `key` over a live table `mem` that is a run of ordered
    /// ingest: `None` for a key below all the run holds, which the sources
    /// under it hold alone, and else the whole read, the run being the one
    /// source that may hold the key (`MemTable::run_entry`), with one value.
    #[inline(never)]
    pub(super) fn read_run<F: FnMut(&[u8])>(
        &self,
        mem: &MemTable,
        key: &[u8],
        f: &mut F,
    ) -> Option<Result<u64>> {
        let held = mem.run_entry(key, self.len_bound.get())?;
        let value = held.and_then(|e| mem.chain_newest(e, self.wm()).flatten());
        self.lone_reads.set(self.lone_reads.get() + 1);
        self.live_ended.set(self.live_ended.get() + 1);
        Some(Ok(value.map_or(0, |v| {
            f(v);
            1
        })))
    }

    /// A point read where the key's sources are the partition and the
    /// live table: `None`, with nothing handed to
    /// `f`, for every other store, which `read_sources` reads. With
    /// `live_absent`, the shared table's lean probe has found no record of
    /// the key in the live table, which is then left unread. `pre` is the key's word and
    /// partition where the read took them ahead of the live table's probe.
    #[inline(always)]
    pub(super) fn read_lone<F: FnMut(&[u8])>(
        &self,
        st: &State,
        key: &[u8],
        live_absent: bool,
        pre: Option<Fell>,
        f: &mut F,
    ) -> Option<Result<u64>> {
        if !self.opts.point_lone_on() {
            return None;
        }
        // Partitions sort first, so a last segment that is one says there
        // is no piece; no segment at all is the general read's to count
        // (`count_unshaped`).
        let segs = &st.segs;
        let mem = &*st.mem;
        if !segs.last().is_some_and(|s| s.level > 0) || !st.frozen.is_empty() {
            return None;
        }
        // A table that rewrites in place is read through a copy, which the
        // general read takes (`MemTable::live_values`), unless the lean
        // probe found nothing of the key there to copy.
        let mut absent = live_absent;
        if !absent && mem.rewrites_now() {
            return None;
        }
        // A partition a form file may serve is dispatched by the general
        // read.
        if self.opts.zpages != ZPages::Off && self.z_on() {
            return None;
        }
        // A run of ordered ingest above the key is no source of it, and
        // over the key the one there is.
        if mem.ordered {
            if !mem.under_run(key) {
                if let Some(read) = self.read_run(mem, key, f) {
                    return Some(read);
                }
            }
            absent = true;
        }
        // The key's word, which the live table and the partition both take.
        let kw = match pre {
            Some(fell) => fell.kw,
            None => KeyWord::of(&mem.head.seed, key),
        };
        // The live table over the partition: the key's chain there read
        // once, newest first to its newest tombstone, which masks the
        // partition; then the partition where none does, and the chain's
        // live values oldest first, as `read_sources` orders them.
        let mut offs = [0usize; LIVE_SMALL];
        let (n, tomb) = if absent || mem.is_empty() {
            (0, false)
        } else {
            match mem.get_with(mem.hash_with(key, kw), key, self.len_bound.get()) {
                Some(e) => mem.live_offs_small(e, self.wm(), &mut offs)?,
                None => (0, false),
            }
        };
        let mut below = 0;
        if !tomb {
            let (at, part_word) = match pre {
                Some(fell) => (fell.at, fell.part),
                None => (st.part_of(key), None),
            };
            if let Some(seg) = segs.get(at) {
                match seg
                    .raw()
                    .read_all_fixed_hashed(key, self.placed_word(seg, key, part_word), f)
                {
                    Ok(k) => below = k,
                    Err(e) => return Some(Err(st.part_read_failed(key, e))),
                }
            }
        }
        for &off in offs[..n].iter().rev() {
            f(mem.value_at(off));
        }
        self.lone_reads.set(self.lone_reads.get() + 1);
        if tomb {
            self.live_ended.set(self.live_ended.get() + 1);
        }
        Some(Ok(below + n as u64))
    }

    /// The placed read's partition for `key` and the pieces over it, with
    /// the asks for the lines their probes load first. Inlined at both of
    /// the read's places for it, since as a closure it was a call and fifty
    /// instructions of every read.
    ///
    /// With them, the words the asks were made with, for the probes to
    /// take: the key's in its partition, and its in each of the newest
    /// pieces (`PieceWords`).
    #[inline(always)]
    pub(super) fn place<'s>(
        st: &'s State,
        key: &[u8],
        words: &mut PieceWords,
    ) -> (usize, &'s [std::sync::Arc<Seg>], Option<SegWord>) {
        let at = st.part_of(key);
        Reader::place_at(st, key, at, None, true, words)
    }

    /// `place` for a key whose partition `at` the read has, its slot
    /// asked for already, with the word `part`, where `ask_slot` is false.
    #[inline(always)]
    pub(super) fn place_at<'s>(
        st: &'s State,
        key: &[u8],
        at: usize,
        part: Option<SegWord>,
        ask_slot: bool,
        words: &mut PieceWords,
    ) -> (usize, &'s [std::sync::Arc<Seg>], Option<SegWord>) {
        let (segs, np) = (&st.segs, st.parts);
        let l0 = st.pieces_placed(at);
        debug_assert!(
            std::ptr::eq(l0, st.pieces_over(np, at)),
            "the pieces a publish placed over a partition are the ones a search finds"
        );
        // The partition's slot first: it is the read's longest wait where
        // no tombstone masks the partition, and the tables' probes and the
        // pieces' filters are the lead for it. The newest pieces' filters,
        // which the walk asks first.
        let part = match segs[..np].get(at).filter(|_| ask_slot) {
            Some(seg) => {
                let w = seg.word(key);
                seg.prefetch_slot(w);
                Some(w)
            }
            None => part,
        };
        words.ask(l0, key);
        (at, l0, part)
    }

    /// A point read over every source that may hold the key: the
    /// partition, the pieces over its range, the frozen tables and the
    /// live one, from the newest tombstone on. Never inlined: beside the
    /// single-source read its frame, eight hundred bytes and six saved
    /// registers, was every read's. With `BELOW` the live table is left
    /// out, its caller having taken what it holds of the key.
    #[inline(never)]
    pub(super) fn read_sources<F: FnMut(&[u8]), const BELOW: bool>(
        &self,
        st: &State,
        key: &[u8],
        mut f: F,
    ) -> Result<u64> {
        let (segs, mem) = (&st.segs, &*st.mem);
        let mem_empty = BELOW || mem.holds_none();
        // The key's word once under the live table's seed (`KeyWord`),
        // and under its own by each other source, a fold of two multiplies
        // for the suite's keys: each source hashing the key itself by FNV, a byte at a time and a multiply a
        // byte, three times over a read that met a piece, was a fifth of
        // the scrambled D mix's thread at a hundred and three hundred
        // thousand keys, where the unscrambled D, with no piece, put a
        // twenty-fifth on it.
        let kw = Reader::table_word(st, mem_empty, key);
        let hash = match kw {
            Some(kw) if !mem_empty => mem.prefetch_hashed(mem.hash_with(key, kw)),
            _ => 0,
        };
        let np = segs.partition_point(|s| s.level > 0);
        let at = st.part_of(key);
        // The key's word in its partition where a step of the read took
        // it, for the steps after: each segment's word is taken once
        // (`SegWord`).
        let mut part_word = None;
        let part = segs[..np]
            .get(at)
            .filter(|s| s.may_hold_lazy(key, &mut part_word));
        let l0 = st.pieces_over(np, at);
        // The form's dispatch under either option that may serve the
        // partition, and only with the gate at the form (below).
        let part_z = self.opts.zpages != ZPages::Off && self.z_on();
        // The first lines the later sources' probes load, asked for before
        // the earlier ones are read: each piece's filter block, which the
        // partition's read is the lead for, and the partition's first hash
        // slot only where the tombstone pass reads the newer sources ahead
        // of it -- with no pass the lookup follows the ask at once, and the
        // ask was 44 instructions a read of the read pass for nothing.
        // Without them D read 0.90-0.95x and the scrambled D 0.95-0.97x at
        // three hundred thousand keys.
        let tombs = if BELOW {
            st.older_tombstones()
        } else {
            st.has_tombstones() || (!mem_empty && self.unbounded())
        };
        let mut words = PieceWords::unasked();
        words.ask_all(l0, key);
        if !part_z && tombs {
            if let Some(seg) = part {
                let w = part_word.unwrap_or_else(|| seg.word(key));
                seg.prefetch_slot(w);
                part_word = Some(w);
            }
        }
        if np == 0 {
            self.count_unshaped();
        }
        // Sources oldest to newest: the partition (0), the level-0 pieces
        // (1..), the frozen memtables oldest first, the live one. `start`
        // is the source live values begin at: 0 unless a newer source
        // holds a tombstone for this key. Only a store with tombstones in
        // it checks, and the check is what a delete costs a read -- a
        // second probe on the sources that hold the key.
        let fr_ix = 1 + l0.len();
        let mem_ix = fr_ix + st.frozen.len();
        // The newest-first pass tombstones require, and what it found of
        // each source it probed.
        let (start, probed) = if tombs {
            self.tomb_pass(st, l0, key, kw, hash, mem_empty, &words)
        } else {
            (0, Probed::default())
        };
        let mut n = 0u64;
        // The segment read lends the extents on the index's frame.
        let seg_read_w = |seg: &Seg, w: SegWord, f: &mut F| {
            seg.raw()
                .read_all_fixed_hashed(key, seg.bits(w), f)
                .map_err(|e| seg.said("segment read", e))
        };
        // The partition's, by the word a step above took where one did.
        let seg_read =
            |seg: &Seg, f: &mut F| seg_read_w(seg, part_word.unwrap_or_else(|| seg.word(key)), f);
        if start == 0 {
            if let Some(seg) = part {
                // The form's dispatch under either option that may serve
                // it, and only with the gate at the form: `Off` keeps the
                // raw path without the gate's load, and the raw gate takes
                // the path `Off` takes, since the dispatch's own gate check
                // was out of line and a store under `Auto` with the gate at
                // raw paid its call, its closure and its return on every
                // read, 23 instructions by callgrind, to be sent back to
                // the raw read. The dispatch asked for `Always` here for as
                // long as only `Always` was tested through it: a store
                // under `Auto` in COMPACT read every key raw.
                if part_z {
                    // The partition from its form file, or from the raw form
                    // and counted where it has none in service.
                    n += self.part_read_z(seg, key, &mut f, seg_read)?;
                } else {
                    // The partition through its ordered index where the
                    // option asks and the index can answer; everything
                    // else, and the pieces below, through the hash.
                    let via_ord = if self.opts.point_via_ord {
                        self.part_via_ord(seg, key, &mut f)?
                    } else {
                        None
                    };
                    n += match via_ord {
                        Some(k) => k,
                        None => seg_read(seg, &mut f)?,
                    };
                }
            }
        }
        for (i, seg) in l0.iter().enumerate() {
            if 1 + i < start {
                continue;
            }
            // What the tombstone pass found of the piece, or its fences
            // and its filter asked now: by the word its ask took.
            let j = l0.len() - 1 - i;
            let w = match probed.piece(i) {
                Some(false) => None,
                Some(true) => Some(words.of(j, seg, key)),
                None => words.held(j, seg, key),
            };
            let Some(w) = w else {
                continue;
            };
            n += seg_read_w(seg, w, &mut f)?;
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
                let (offs, _) = fr.live_chain(e, SEE_ALL);
                n += offs.len() as u64;
                for off in offs {
                    f(fr.value_at(off));
                }
            }
        }
        if mem_ix >= start && !mem_empty {
            let got = match probed.mem {
                Some(got) => got,
                None => mem
                    .get_with(hash, key, self.len_bound.get())
                    .map(|e| mem.look(e)),
            };
            if let Some(l) = got {
                let mut k = 0u64;
                mem.look_values(&l, self.wm(), &mut Vec::new(), |v| {
                    k += 1;
                    f(v)
                });
                n += k;
            }
        }
        Ok(n)
    }

    /// The sorted snapshot of every unsealed key, one entry a key: the
    /// frozen table's first, then the live one's first `live_len` entries.
    /// The count is the caller's, taken once, since
    /// the writer may be appending while this builds, and what the
    /// snapshot covers is what the log replay must not file again.
    /// Inline in each of its two callers, `snapshot_to` as before the
    /// second and the nested scan's, so the scans' path holds it as it
    /// did with one: out of line, it was a function of its own every
    /// scan that refreshes called, and `snapshot_to` around it moved.
    #[inline(always)]
    pub(super) fn build_snapshot(&self, live_len: usize) -> std::io::Result<Snapshot> {
        self.shared
            .snap_builds
            .fetch_add(1, AtomicOrdering::Relaxed);
        // The log's length before any chain is read: see `extend`.
        let log_at = self.log_end();
        let live = self.build_over(Some((self.mem(), live_len)), None, log_at)?;
        if self.frozen().is_empty() {
            return Ok(live);
        }
        let bases = self
            .frozen()
            .iter()
            .map(|fr| self.frozen_snapshot(fr))
            .collect::<std::io::Result<_>>()?;
        Ok(live.with_bases(bases))
    }

    /// The build itself, over the first `live_len` entries of a live
    /// table and every entry of a frozen one, either of them absent: a
    /// frozen table alone is its own snapshot (`frozen_snapshot`).
    pub(super) fn build_over(
        &self,
        live: Option<(&MemTable, usize)>,
        frozen: Option<&MemTable>,
        log_at: usize,
    ) -> std::io::Result<Snapshot> {
        let live_len = live.map_or(0, |(_, n)| n);
        let n = live_len + frozen.map_or(0, |f| f.len());
        // The arena's first block sized to what the build appends: the
        // keys.
        let bytes = live.map_or(0, |(m, _)| m.key_bytes()) + frozen.map_or(0, |f| f.key_bytes());
        let mut snap = Snapshot {
            live_len,
            log_at,
            arena: std::sync::Arc::new(SnapArena::with_capacity(
                bytes,
                true,
                live.map(|(m, _)| m).or(frozen).and_then(|m| m.block_pool()),
            )),
            runs: false,
            bases: Vec::new(),
            ents: Vec::with_capacity(n),
            side: Vec::new(),
            fresh: Vec::new(),
            filed: 0,
            bounds: Default::default(),
        };
        // The tables in the order the build takes them, the frozen one's
        // entries first, and the key bytes each will copy.
        let tables = [
            (frozen, frozen.map_or(0, |f| f.len())),
            (live.map(|(m, _)| m), live_len),
        ];
        let mut bytes = [0usize; 2];
        for (t, &(m, upto)) in tables.iter().enumerate() {
            if let Some(m) = m {
                bytes[t] = (0..upto).map(|i| m.entry(i).key_len() as usize).sum();
            }
        }
        self.shared
            .snap_lean_builds
            .fetch_add(1, AtomicOrdering::Relaxed);
        // One offset a key, in the arena's order, the frozen table's
        // keys and then the live one's, each table's back to back in
        // a reservation of its own as the radix build copies them; a
        // key's length is the next offset less its own.
        let mut offs: Vec<u32> = Vec::with_capacity(n + 1);
        let mut recs: Vec<(u64, u64, u32)> = Vec::with_capacity(n);
        let mut ends: Vec<(usize, u32)> = Vec::with_capacity(2);
        // Both tables' reservations made ahead of the copy, so a block the
        // arena is refused is answered before any key is copied and the
        // copy's loop asks nothing of it.
        let mut rooms: [Option<(u32, &mut [u8])>; 2] = [None, None];
        for (t, &(m, _)) in tables.iter().enumerate() {
            if m.is_some() {
                rooms[t] = Some(snap.arena.reserve_bytes(bytes[t])?);
            }
        }
        for (t, &(m, upto)) in tables.iter().enumerate() {
            let Some(m) = m else { continue };
            let (mut at, mut room) = rooms[t].take().expect("reserved above");
            for i in 0..upto {
                let e = m.entry(i);
                let k = m.key_at(e.key_off, e.key_len());
                let (a, b) = key_prefix(k);
                recs.push((a, b, offs.len() as u32));
                let (head, rest) = std::mem::take(&mut room).split_at_mut(k.len());
                head.copy_from_slice(k);
                room = rest;
                offs.push(at);
                at += k.len() as u32;
            }
            ends.push((offs.len(), at));
        }
        // A key's place: its offset, its length to the next offset or
        // to its table's end, and its slot in its table.
        let fr_n = tables[0].1;
        let key_of = |j: usize| -> SnapKey {
            let off = offs[j];
            let end = ends
                .iter()
                .find(|&&(upto, _)| j + 1 == upto)
                .map_or_else(|| offs[j + 1], |&(_, end)| end);
            let (mem, frozen) = if frozen.is_some() && j < fr_n {
                (u32::MAX, j as u32)
            } else {
                let i = if frozen.is_some() { j - fr_n } else { j };
                (i as u32, u32::MAX)
            };
            SnapKey {
                off,
                len: end - off,
                mem,
                frozen,
                lrun: NO_RUN,
                frun: NO_RUN,
            }
        };
        let mut rscratch2: Vec<(u64, u64, u32)> = Vec::new();
        radix_by_prefix(&mut recs, &mut rscratch2);
        drop(rscratch2);
        let arena = &snap.arena;
        let mut i = 0;
        while i < recs.len() {
            let mut j = i + 1;
            while j < recs.len() && (recs[j].0, recs[j].1) == (recs[i].0, recs[i].1) {
                j += 1;
            }
            if j - i > 1 {
                recs[i..j].sort_by(|x, y| {
                    let (kx, ky) = (key_of(x.2 as usize), key_of(y.2 as usize));
                    arena
                        .slice(kx.off, kx.len)
                        .cmp(arena.slice(ky.off, ky.len))
                        .then(x.2.cmp(&y.2))
                });
            }
            i = j;
        }
        let mut last: Option<(u64, u64, u32)> = None;
        for r in recs {
            let e = key_of(r.2 as usize);
            let same = last.is_some_and(|(a, b, len)| {
                (a, b, len) == (r.0, r.1, e.len)
                    && (len <= 16
                        || snap.ents.last().is_some_and(|l| {
                            snap.arena.slice(l.off, l.len) == snap.arena.slice(e.off, e.len)
                        }))
            });
            snap.push_folded(e, same);
            last = Some((r.0, r.1, e.len));
        }
        Ok(snap)
    }

    /// The keys from `from` on, in key order, at most `limit` of them, each
    /// key's values handed to `f` in append order, and how many keys were
    /// handed over. A key counts toward the limit only where it holds a
    /// value: a key a delete left no value of is no key of a scan's,
    /// wherever the delete and the values it took lie.
    ///
    /// A scan keeps what it reads, in memory and on disk, until it returns,
    /// the store's replacements of it beside it. One that is long by its
    /// limit (`Options::scan_readahead_bytes`), as a scan of no limit is,
    /// keeps no more than that however long `f` takes, as a snapshot does
    /// (`snapshot`), but for a part of the block cache that is bounded. A
    /// shorter one, and any under `Isolation::Dirty`, keeps everything the
    /// store replaces while it runs, and what a close meanwhile replaced until
    /// this handle is dropped; and one made inside another operation of
    /// this handle's keeps what that one does. A write `f` makes through this
    /// handle, or an isolation it sets, has a long one keep everything
    /// replaced from there on; a write through a second handle does not.
    ///
    /// `f` may call this handle: see the crate's "Calls from inside a
    /// callback".
    pub fn scan<F: FnMut(&[u8], &[u8])>(
        &self,
        from: &[u8],
        limit: usize,
        f: F,
    ) -> crate::Result<usize> {
        // The guard as the start answers it, and the walk made through it,
        // so that one register holds the handle across the walk: made of
        // the handle here, the scan kept one register more across its walk,
        // three instructions a scan, and walked through the handle beside
        // the answer, four a key of the work probe's (`scripts/cost.sh`,
        // read by instruction).
        let entered = self.enter();
        // In the library's own unit tests every callback through one
        // pointer, so that they compile the scan once and not a copy for
        // each closure of a test's.
        #[cfg(test)]
        let mut f = f;
        #[cfg(test)]
        let f: &mut dyn FnMut(&[u8], &[u8]) = &mut f;
        let r = entered.r.scan_in(from, limit, f);
        entered.finish(r).map_err(crate::Error::from)
    }

    /// `scan` over the keys from `from` on and below `to`: at most `limit`
    /// of them, in key order, each key's values handed to `f` in append
    /// order, and how many keys were handed over. A `to` at or below `from`
    /// holds no key.
    ///
    /// The whole call reads one state of the store, however long it is, but in
    /// a store that takes each write by itself ([`Atomicity::Write`]): there it
    /// reads each key as it was at a moment of its own within the call, the
    /// moments of two keys in either order, and under [`Isolation::Snapshot`]
    /// every key at one. It keeps what `scan` says, and is long once the keys
    /// it has walked make it so, the limit saying nothing of where a range
    /// ends (`Options::scan_readahead_bytes`).
    pub fn scan_range<F: FnMut(&[u8], &[u8])>(
        &self,
        from: &[u8],
        to: &[u8],
        limit: usize,
        f: F,
    ) -> crate::Result<usize> {
        if to <= from {
            return Ok(0);
        }
        let entered = self.enter();
        let r = entered.r.scan_below(from, |k| k < to, limit, f);
        entered.finish_apart(r).map_err(crate::Error::from)
    }

    /// `scan` over the keys that begin with `prefix`: at most `limit` of
    /// them, as `scan_range` answers. Every key begins with an empty prefix.
    pub fn scan_prefix<F: FnMut(&[u8], &[u8])>(
        &self,
        prefix: &[u8],
        limit: usize,
        f: F,
    ) -> crate::Result<usize> {
        let entered = self.enter();
        let r = entered
            .r
            .scan_below(prefix, |k| k.starts_with(prefix), limit, f);
        entered.finish_apart(r).map_err(crate::Error::from)
    }

    /// A scan that ends at the first key `within` refuses, over the one
    /// state this read entered. The scan's own walk knows no end but a
    /// count of keys, so this one is walked a page at a time, each page
    /// twice the last up to `SCAN_REST`: the keys walked past the end are
    /// fewer than twice the keys handed over and `RANGE_PAGE`.
    /// In a store under a cipher the outermost is walked with rests
    /// (`scan_below_rested`).
    #[inline(never)]
    pub(super) fn scan_below<F: FnMut(&[u8], &[u8])>(
        &self,
        from: &[u8],
        within: impl Fn(&[u8]) -> bool,
        limit: usize,
        mut f: F,
    ) -> Result<usize> {
        self.note_read(true);
        if self.zcensus_begin(true) {
            return self.scan_below_rested(from, &within, limit, &mut f);
        }
        let mut page = RANGE_PAGE;
        let mut seen = 0usize;
        let mut next: Vec<u8> = from.to_vec();
        let mut last: Vec<u8> = Vec::new();
        while seen < limit {
            let want = (limit - seen).min(page);
            let (mut ended, mut first, mut kept) = (false, true, 0usize);
            // The advice is judged by the walk so far and this page: the
            // page alone never reaches the span readahead is asked from,
            // and the limit says nothing of a range that ends sooner.
            let span = seen.saturating_add(want);
            let see = |k: &[u8], v: &[u8]| {
                if ended {
                    return;
                }
                if first || last.as_slice() != k {
                    if !within(k) {
                        ended = true;
                        return;
                    }
                    first = false;
                    kept += 1;
                    last.clear();
                    last.extend_from_slice(k);
                }
                f(k, v)
            };
            let n = self.scan_body::<_, false>(&next, want, span, see)?;
            seen += kept;
            if ended || n < want {
                break;
            }
            if first {
                return Err(page_of_no_values());
            }
            // The least key above the last: the last with a zero after it.
            next.clear();
            next.extend_from_slice(&last);
            next.push(0);
            page = (page * 2).min(SCAN_REST);
            self.range_long(limit.min(seen.saturating_add(page)), page);
        }
        Ok(seen)
    }

    /// The pin of a range's walk whose next page is of `page` keys, and will
    /// have taken it to `span`, given its end (`range_ends`) where that is long,
    /// as the page's own walk finds (`scan_walked`), which cannot ask beside a
    /// cursor the range's callback has made. Where nothing is sealed, with no
    /// mean of the keys' bytes to call it long by (`scan_wants_readahead`), it
    /// is once its pages have come to their most. Of `scan`, over such a store,
    /// one of no limit is from its start, which the limit of a range does not
    /// say.
    #[inline(always)]
    fn range_long(&self, span: usize, page: usize) {
        let long = self.scan_wants_readahead(span);
        if long.unwrap_or(page == SCAN_REST) {
            self.range_ends();
        }
    }

    /// `scan_below` as the outermost read of a store under a cipher: a
    /// rest between its pages, as `scan_rested` takes them, each a walk that
    /// passes no more bytes than a rest allows (`scan_walk`). A copy of its
    /// own, over calls through a pointer, so that the walk of a store in the
    /// clear counts no bytes.
    #[cold]
    #[inline(never)]
    fn scan_below_rested(
        &self,
        from: &[u8],
        within: &dyn Fn(&[u8]) -> bool,
        limit: usize,
        f: &mut dyn FnMut(&[u8], &[u8]),
    ) -> Result<usize> {
        #[cfg(not(feature = "cipher"))]
        {
            let _ = (from, within, limit, f);
            unreachable!("no scan rests in this build")
        }
        #[cfg(feature = "cipher")]
        {
            let slot = self.slot.or(self.pin_slot);
            let mut page = RANGE_PAGE;
            let mut seen = 0usize;
            let mut next: Option<Vec<u8>> = (limit > 0).then(|| from.to_vec());
            let mut last: Vec<u8> = Vec::new();
            while let Some(at) = next {
                let left = limit - seen;
                let want = left.min(page);
                let span = seen.saturating_add(want);
                let (mut ended, mut first, mut kept) = (false, true, 0usize);
                let (_, on) = self.scan_walk(&at, (want, left), span, |k, v| {
                    if ended {
                        return;
                    }
                    if first || last.as_slice() != k {
                        if !within(k) {
                            ended = true;
                            return;
                        }
                        first = false;
                        kept += 1;
                        last.clear();
                        last.extend_from_slice(k);
                    }
                    f(k, v)
                })?;
                seen += kept;
                next = on.filter(|k| !ended && within(&k[..k.len() - 1]));
                page = (page * 2).min(SCAN_REST);
                if next.is_some() {
                    if slot.is_some() {
                        self.read_rest();
                    }
                    self.range_long(limit.min(seen.saturating_add(page)), page);
                }
            }
            Ok(seen)
        }
    }

    /// `scan` as one page of a walk taken a page at a time: the keys it
    /// handed over, and where the next page starts -- the least key above
    /// the last one this page handed over -- or `None` where the page
    /// reached the end of the store short of its limit. A page that ends
    /// at the store's last key names a next page, which hands over nothing
    /// and names none. A page of no keys starts the next where it started.
    pub fn scan_page<F: FnMut(&[u8], &[u8])>(
        &self,
        from: &[u8],
        limit: usize,
        mut f: F,
    ) -> crate::Result<Page> {
        if limit == 0 {
            return Ok(Page {
                keys: 0,
                next: Some(from.to_vec()),
            });
        }
        let mut last: Vec<u8> = Vec::new();
        let mut handed = false;
        let keys = self.scan(from, limit, |k, v| {
            handed = true;
            if last.as_slice() != k {
                last.clear();
                last.extend_from_slice(k);
            }
            f(k, v)
        })?;
        if keys == limit && !handed {
            return Err(page_of_no_values().into());
        }
        let next = (keys == limit).then(|| {
            last.push(0);
            last
        });
        Ok(Page { keys, next })
    }

    /// `scan` as a cursor: the keys from `from` on, in key order, at most
    /// `limit` of them, each key's values in append order, one value at a
    /// time (`Cursor::next_value`). The cursor takes the store's state once, here,
    /// and holds it and the handle's pin until it is dropped or has answered
    /// that it has nothing left, so every value it hands over is of that one
    /// state, whatever is written or published meanwhile, in a store in
    /// the clear and under a cipher alike; a read made through this handle
    /// while the cursor stands reads that state too, as a read inside a
    /// scan's callback does. The cursor copies each value it hands over,
    /// where `scan` lends its callback each value in place: a caller who
    /// can take a scan's values in a callback takes them with no copy.
    ///
    /// In a store that takes each write by itself ([`Atomicity::Write`]) the
    /// live table of that state goes on taking writes while the cursor
    /// stands, and each key is handed over as it was at a moment of its own, as
    /// `scan_range` reads it; one made under [`Isolation::Snapshot`] is of one
    /// moment there too.
    ///
    /// A cursor left standing keeps in memory and on disk what it reads, as
    /// a snapshot does (`snapshot`), the store's replacements of it beside
    /// it. Made under [`Isolation::Dirty`], or inside another operation of
    /// this handle's and kept past it, it keeps everything the store replaces
    /// meanwhile, or, where that operation is a long scan, what the scan keeps
    /// (`scan`). A write made through this handle while it stands, or an
    /// isolation set, has it keep everything replaced from there on; a write
    /// through a second handle does not.
    ///
    /// One given to `std::mem::forget` keeps its state until the handle is
    /// dropped. Where the cursor was the store's own (`Db::cursor`), that is
    /// until the store closes, and under a cipher the store keeps in its
    /// cache what its last write read as well.
    pub fn cursor(&self, from: &[u8], limit: usize) -> Cursor<'_> {
        let entered = self.entered();
        self.note_read(true);
        self.read_begins::<true>(true);
        let view = self.view();
        self.cursor_made();
        self.cursor_ends();
        let stamped = self.zcensus_lapse();
        Cursor {
            r: self,
            view,
            entered: Some(entered),
            next: (limit > 0).then(|| from.to_vec()),
            left: limit,
            walked: 0,
            page: self.cursor_page(),
            bufs: CursorBufs::take(),
            at: 0,
            stamped,
        }
    }

    /// The keys a cursor's first page takes, by the most a key takes in any
    /// source: the segments' mean (`Db::mean_key_bytes_of`) and each
    /// table's.
    fn cursor_page(&self) -> usize {
        [self.mem()]
            .into_iter()
            .chain(self.frozen())
            .map(|m| page_of(m.key_bytes() + m.value_bytes(), m.len()))
            .fold(page_of(self.state().mean_key_bytes, 1), usize::min)
    }

    /// `Shared::await_owed_landing` for a look by this handle, unless the
    /// look is made inside a read of the handle's own -- its callback, or
    /// while a cursor of it stands. Such a look is of the state the read
    /// holds, which the landing does not change: a wait would keep the
    /// read's pin, and what the pin holds, for nothing.
    #[inline]
    pub(super) fn await_landing(&self) {
        if self.depth.get() == 0 {
            self.shared.await_owed_landing();
        }
    }

    /// `wait` run with nothing of the store's files lent to this handle's
    /// operation, as far as the store's cache of plaintext is to know
    /// (`Slot::page`): for a wait on another thread inside an operation
    /// that stays pinned through it -- the writer's for a seal's landing
    /// or the segment work's answer, the segment work's for a seal's or a
    /// merge's thread. An operation holds its pin for its length, and the
    /// cache gives nothing back that a pinned reader could hold; a flush
    /// or a settle is pinned for as long as the merges it waits for run,
    /// and with its pin read as a reader's the cache gave nothing back
    /// until it ended: a store of sixteen megabytes under a cache of two
    /// held all of itself through its load. Nothing read before the wait
    /// is read after it without being asked for again, which a wait for
    /// another thread's work is the one place it is safe to say of code
    /// that was not written to it. A plain store's wait is the wait.
    pub(super) fn unlent<R>(&self, wait: impl FnOnce() -> R) -> R {
        let slot = self.slot.or(self.pin_slot);
        match (&self.shared.pager, slot) {
            (Some(_), Some(_)) if self.lends() => {
                self.shared.readers.page_idle_at(self.own());
                let r = wait();
                self.shared.readers.page_back_at(self.own());
                r
            }
            _ => wait(),
        }
    }

    /// The writer's wait for the segment work inside an operation
    /// (`Db::land_seal`), made holding no state: its pin given up before
    /// `wait` and taken again after it, with the state it reads from then
    /// on the one current then, and under a cipher nothing lent held
    /// across it (`unlent`). A writer parked on its pin kept every state
    /// the landings retired meanwhile, and the segments only those states
    /// held, for as long as it waited for those same landings: under
    /// 332 MiB at thirty million keys, 35 states and 1,504 merged pieces
    /// in 25 s, 137 MB of the allocator's bytes, and the bound's kill.
    /// The caller holds nothing of the state across it but what it keeps
    /// alive itself, and reads the state again after. The segment work lets
    /// go of what it has replaced itself by a `wait` for nothing
    /// (`Maint::join_seal`, `Maint::join_compact`).
    pub(super) fn unpinned<R>(&self, wait: impl FnOnce() -> R) -> R {
        // The engine's own slot, inside an operation: what is given up.
        let slot = self.pin_slot.filter(|_| self.depth.get() > 0);
        self.unlent(|| {
            let Some(slot) = slot else {
                return wait();
            };
            let slot = &self.shared.readers.slots[slot];
            // Of what the slot holds the word given up above says all, in the
            // checked build's counts too.
            let idle = cfg!(debug_assertions) && self.shared.readers.page_is_idle_at(slot);
            if idle {
                pager::debug_pinned(true);
            }
            self.shared.readers.unpin_at(slot);
            // What waited for this pin alone, freed now: nothing sweeps
            // for a writer that is parked.
            if self.shared.retired.len() > 0 {
                self.sweep_retired_states();
            }
            let r = wait();
            self.shared.readers.pin_at(slot);
            if idle {
                pager::debug_pinned(false);
            }
            let p = self.shared.state.load(AtomicOrdering::Acquire);
            self.held.store(p, AtomicOrdering::Relaxed);
            r
        })
    }

    /// A point inside an operation of this handle where it holds nothing
    /// it was lent of the store's files, as `Slot::page` is to say it,
    /// and whether the store's cache is well past its budget
    /// (`pager::Pager::crowded`), for a walk that would rather stop than
    /// read on. Nothing, and false, for a plain store.
    pub(super) fn rest(&self) -> bool {
        let slot = self.slot.or(self.pin_slot);
        match (&self.shared.pager, slot) {
            (Some(p), Some(_)) if self.depth.get() > 0 && !self.page_snap.get() => {
                self.shared.readers.page_pin_at(self.own());
                p.crowded()
            }
            (Some(p), _) => p.crowded(),
            _ => false,
        }
    }

    /// A builder's rest between two blocks, in a store under a cipher: a
    /// point where the handle holds nothing it was lent of the store's
    /// files, said so (`Slot::page`), so that the cache may give back what
    /// the blocks before were read from; and, where the cache is well past
    /// its budget even so, a wait for it, holding nothing, that ends when
    /// the cache has come back, when the writer wants its upkeep from this
    /// thread, or after a breath (`pager::Pager::breathe`). True where the
    /// cache is crowded still, which is something else holding it and the
    /// builder's cue to stop: a form is work the store can do without.
    /// Nothing, and false, for a plain store.
    ///
    /// Only where no caller's callback is running -- on the upkeep
    /// thread's handle, on the builder ahead's, and on the writer's inside
    /// one of its own operations (`WriterOp`) -- and at a point of the
    /// walk where every local is a copy, a position or a table: a rest
    /// inside a read nested in a scan's callback would rest the scan that
    /// lent the callback its bytes.
    ///
    /// The builders gave up at the first crowded look, without resting,
    /// for as long as the cache had no other way to be given back under
    /// them: a pass reads every block it builds under the one pin it
    /// holds. A burst over every block of a store several times its cache
    /// then left every block to the scans after it, each built through
    /// the cache's misses on the scanning thread.
    pub(super) fn build_rest(&self) -> bool {
        self.build_rest_unless(|| {
            self.understudy
                && self.shared.upkeep.state.load(AtomicOrdering::Acquire) & LEND_WANT != 0
        })
    }

    /// `build_rest` whose wait ends as well where `leave` says so.
    pub(super) fn build_rest_unless(&self, leave: impl Fn() -> bool) -> bool {
        let Some(p) = self.shared.pager.as_ref() else {
            return false;
        };
        let slot = self.slot.or(self.pin_slot);
        let Some(_) = slot.filter(|_| !self.page_snap.get()) else {
            return p.crowded();
        };
        self.shared.readers.page_pin_at(self.own());
        if !p.crowded() {
            return false;
        }
        self.shared.readers.page_idle_at(self.own());
        p.breathe_unless(leave);
        self.shared.readers.page_back_at(self.own());
        p.crowded()
    }

    /// Whether a wait of this reader's, in a store under a cipher, has
    /// something to give up: not where no operation is pinned nor under a
    /// snapshot's pin, and not inside another wait, whose word the inner
    /// one's end would take back with the outer one still waiting.
    fn lends(&self) -> bool {
        self.depth.get() > 0
            && !self.page_snap.get()
            && !self.shared.readers.page_is_idle_at(self.own())
    }

    /// `unlent` as a guard, for a step that is all file operations and
    /// takes the handle's owner by `&mut`: a manifest written and synced,
    /// names unlinked. Each is a wait on the device, milliseconds, pinned
    /// throughout.
    pub(super) fn unlend(&self) -> Unlent {
        let slot = self.slot.or(self.pin_slot);
        match (&self.shared.pager, slot) {
            (Some(_), Some(slot)) if self.lends() => {
                self.shared.readers.page_idle_at(self.own());
                Unlent(Some((self.shared.clone(), slot)))
            }
            _ => Unlent(None),
        }
    }

    /// What a scan that finds the log or the state moved settles before it
    /// walks. A handle of the caller's has no commit to look at its grant of
    /// the records' place at, and looks here. Out of line, so that a scan's
    /// entry is what it was without the look (`cost`, the `scan` probe).
    #[inline(never)]
    fn settle_moved(&self) -> Result<()> {
        if self.counted {
            self.hold_budget_look();
        }
        let bound = self.slot.is_some() && out_of_core(&self.opts, self.shared.zgate.load());
        let most = if bound { HANDLE_EXACT_MOST } else { u32::MAX };
        self.fs().exact_left.set(most);
        self.settle_pending()
    }

    /// `scan_body` under `ReadAdvice::Prefetch`, which never changes mode:
    /// the segments are asked for the value bytes the scan will walk, before
    /// it walks them, and a scan longer than one window of the asks is walked
    /// a window at a time, so that what is asked for is what is walked next.
    /// Out of line, and `f` taken whole: a scan that lent it from its own
    /// frame kept it in memory for every other advice as well (`cost`, the
    /// `scan` probe). The walks are over a pointer to it, one type whatever
    /// the caller's.
    #[cold]
    #[inline(never)]
    fn scan_asked<F: FnMut(&[u8], &[u8]), const STOPS: bool>(
        &self,
        from: &[u8],
        limit: usize,
        span: usize,
        mut f: F,
    ) -> Result<usize> {
        let f: &mut dyn FnMut(&[u8], &[u8]) = &mut f;
        let window = page_of(self.state().mean_key_bytes, 1);
        // A walk that stops at its bytes says where itself, and is one walk:
        // its first window is asked for.
        if !STOPS && limit > window {
            return self.scan_windows(from, limit, window, f);
        }
        self.prefetch_walk(from, limit.min(window));
        self.scan_walked::<_, STOPS>(from, limit, span, true, f)
    }

    /// Ask the segments for the value bytes a scan of `limit` keys from
    /// `from` walks (`ReadAdvice::Prefetch`), and say how many were asked
    /// for. The scan ends by the key that is `limit` past `from` in the
    /// partitions, and by that key of each piece: the first of them ends
    /// the ask in every segment. Keys deleted in a newer source take the
    /// scan on past it, over bytes fetched as they are touched. A plan that
    /// cannot be built is dropped with its error, and leaves a scan that
    /// fetches as it goes and not one that fails.
    #[cold]
    #[inline(never)]
    pub(super) fn prefetch_walk(&self, from: &[u8], limit: usize) -> u64 {
        let segs = self.segs();
        let np = segs.partition_point(|s| s.level > 0);
        let mut end: Option<&[u8]> = None;
        let first = self.first_reaching(np, from);
        let mut left = limit;
        for seg in &segs[first..np] {
            let at = seg.raw().seek(from);
            let held = seg.blob.keys() - at;
            if held > left {
                end = seg.raw().key_at(at + left);
                break;
            }
            left -= held;
        }
        for seg in &segs[np..] {
            let at = seg.raw().seek(from).saturating_add(limit);
            end = [end, seg.raw().key_at(at)].into_iter().flatten().min();
        }
        let mut asked = 0;
        // The partitions the walk reaches, and every piece.
        let ahead = segs[first..np]
            .iter()
            .take_while(|s| end.is_none_or(|e| s.lo.as_slice() < e));
        for seg in ahead.chain(&segs[np..]) {
            #[cfg(debug_assertions)]
            self.fs().asked_segs.set(self.fs().asked_segs.get() + 1);
            let raw = seg.raw();
            // `end` is no key before `from` in a file as it was written. One
            // whose keys are out of their order, which a store under
            // `KeyCheck::Never` does not find, asks for nothing.
            let to = end.map_or(seg.blob.keys(), |e| raw.seek(e));
            let n = to.saturating_sub(raw.seek(from));
            if n > 0 {
                asked += raw.prefetch_scan(from, n).unwrap_or(0);
            }
        }
        #[cfg(debug_assertions)]
        {
            let fs = self.fs();
            fs.asked.set(fs.asked.get() + asked);
            fs.asks.set(fs.asks.get() + 1);
        }
        asked
    }

    /// A scan of more than a window of the asks, over the one state and at
    /// the one commit this read pinned, `window` keys at a time: each walk
    /// asks for its own values as it starts, at the first key after the last
    /// the walk before it gave; an error where a full one gave none. The
    /// walks are one scan to whoever counts them.
    fn scan_windows(
        &self,
        from: &[u8],
        limit: usize,
        window: usize,
        f: &mut dyn FnMut(&[u8], &[u8]),
    ) -> Result<usize> {
        let mut seen = 0usize;
        let mut next: Vec<u8> = from.to_vec();
        let mut last: Vec<u8> = Vec::new();
        let counts = || {
            let (tick, s) = (self.fs().scan_tick.get(), self.slot.map(|_| self.own()));
            (tick, s.map(|s| s.hit.load(AtomicOrdering::Relaxed)))
        };
        loop {
            let want = (limit - seen).min(window);
            let mut handed = false;
            let before = counts();
            // Each walk advised by the scan's whole span, as the scan in
            // one walk is.
            self.prefetch_walk(&next, want);
            let n = self.scan_walked::<_, false>(&next, want, limit, seen == 0, |k, v| {
                handed = true;
                if last.as_slice() != k {
                    last.clear();
                    last.extend_from_slice(k);
                }
                f(k, v)
            })?;
            // Counted by the block path, which every walk of it is.
            let after = counts();
            if seen > 0 && after.0 != before.0 {
                self.uncount_scan(after.1 != before.1);
            }
            seen += n;
            if n < want || seen >= limit {
                return Ok(seen);
            }
            if !handed {
                return Err(page_of_no_values());
            }
            // The least key above the last: the last with a zero after it.
            next.clear();
            next.extend_from_slice(&last);
            next.push(0);
        }
    }

    /// The keys a scan or a cursor under a cipher may walk from `at`, at most
    /// `most`, before it rests: as many as no more than `SCAN_REST_BYTES` of
    /// records lie under, by the segments' own directories (`walked_bytes`),
    /// one at the least. `None` where the walk is to be the one that counts
    /// what it passes (`scan_merged`): where no count of keys says so, since
    /// the store holds deleted keys a walk may pass any number of; and where
    /// asking costs more than it saves. A count searches every piece the
    /// walk is over, and takes the keys from each of them, so over many
    /// pieces it says yes to few keys after many tries: fewer keys are tried
    /// only while the pieces searched are no more than an eighth of them.
    /// The first count is made whatever stands, since what fits is walked by
    /// the forms, which hold a scan made again.
    #[cfg(feature = "cipher")]
    #[inline(never)]
    pub(super) fn rest_keys(&self, at: &[u8], most: usize) -> Option<usize> {
        let s = self.state();
        if s.segs_bare {
            return None;
        }
        let gone = std::iter::once(&s.mem)
            .chain(&s.frozen)
            .map(|t| t.deleted())
            .sum();
        let some = gone > 0 || s.segs[s.parts..].iter().any(|g| g.bare);
        let mut n = most.min(SCAN_REST);
        // The pieces searched so far.
        let mut searched = 0;
        loop {
            if self.walks_narrow(at, n, gone)
                || self.walked_bytes(at, n, gone, &mut searched).is_some()
            {
                return Some(n);
            }
            // Fewer keys to hand over make no fewer deleted ones to pass.
            if some && (n <= 64 || Reader::walk_over(s, s.part_of(at), n, gone).1 - n >= n) {
                return None;
            }
            if n <= 1 {
                return Some(1);
            }
            n /= 2;
            if searched > n / 8 {
                return None;
            }
        }
    }

    /// The pieces a walk of partition `q` reads, and the records it may pass
    /// in any one segment for `n` keys handed over: those and the deleted
    /// ones, `gone` in the tables and any record of a piece that holds one
    /// (`Seg::bare`).
    #[cfg(feature = "cipher")]
    fn walk_over(s: &State, q: usize, n: usize, gone: usize) -> (&[std::sync::Arc<Seg>], usize) {
        let over = match s.parts {
            0 => &s.segs[..],
            _ => s.pieces_placed(q),
        };
        let bare = over.iter().filter(|g| g.bare).map(|g| g.raw().keys());
        (over, n.saturating_add(gone).saturating_add(bare.sum()))
    }

    /// Whether `n` keys from `at` are few enough that records with every
    /// value in line, as wide as records can be, are twice `SCAN_REST_BYTES`
    /// at the most: answered from what the segments keep in memory, so that
    /// a short scan served from forms reads no key section for it.
    #[cfg(feature = "cipher")]
    fn walks_narrow(&self, at: &[u8], n: usize, gone: usize) -> bool {
        let s = self.state();
        let widest = (MAX_KEY_LEN + self.opts.inline_bytes) as u64;
        let mut q = s.part_of(at);
        // The keys of the partitions past the first, whose rank for `at` is
        // not asked.
        let mut have = 0;
        loop {
            let (over, records) = Reader::walk_over(s, q, n, gone);
            let part = s.segs[..s.parts].get(q);
            let sources = (over.len() + usize::from(part.is_some())) as u64;
            if (records as u64).saturating_mul(sources * widest) > 2 * SCAN_REST_BYTES
                || part.into_iter().chain(over).any(|g| Reader::apart(g.raw()))
            {
                return false;
            }
            q += 1;
            if q >= s.parts || have >= records {
                return true;
            }
            have += s.segs[q].raw().keys();
        }
    }

    /// The bytes of the records a walk of `n` keys from `at` may read, no
    /// fewer than it does: in each segment it reaches, the records from the
    /// first at or after `at` on, as many as it may pass there, and their
    /// values out of line. `None` past `SCAN_REST_BYTES`. The pieces it
    /// searches for that are added to `searched`.
    #[cfg(feature = "cipher")]
    fn walked_bytes(&self, at: &[u8], n: usize, gone: usize, searched: &mut usize) -> Option<u64> {
        let s = self.state();
        let mut q = s.part_of(at);
        let (mut from, mut left, mut bytes) = (at, n, 0u64);
        // A walk over more partitions than this is not counted: it is asked
        // of fewer keys, down to one, and where the store holds deleted keys
        // it is walked by what it passes (`rest_keys`).
        for _ in 0..64 {
            let (over, records) = Reader::walk_over(s, q, left, gone);
            let part = s.segs[..s.parts].get(q);
            let mut have = 0;
            for (i, g) in part.into_iter().chain(over).enumerate() {
                if !g.may_reach(from) {
                    continue;
                }
                let raw = g.raw();
                let rank = g.ord.seek(g.cursor_from(from), |r| raw.key_at(r));
                if i == 0 && part.is_some() {
                    have = raw.keys().saturating_sub(rank);
                } else {
                    *searched += 1;
                }
                bytes += self.records_bytes(raw, rank, records, left)?;
                if bytes > SCAN_REST_BYTES {
                    return None;
                }
            }
            // Of the partition's own records only a deleted one is passed
            // with nothing handed over.
            left = left.saturating_sub(have.saturating_sub(records - left));
            q += 1;
            if q >= s.parts || left == 0 {
                return Some(bytes);
            }
            from = s.segs[q].lo.as_slice();
        }
        None
    }

    /// Whether a segment holds values out of line, by its count of blocks.
    #[cfg(feature = "cipher")]
    fn apart(raw: &Blob<MmapBytes>) -> bool {
        raw.blocks() > 0
    }

    /// The bytes of `n` records of a segment from `rank` on, no fewer, with
    /// their values out of line: by the directory, and where the segment
    /// holds any by the first and the last of them (`Blob::apart_bytes`), so
    /// that what is read for it is no more than twice the `keys` the walk
    /// is to hand over, however many it may pass. `None` past
    /// `SCAN_REST_BYTES`, or where so few do not say.
    #[cfg(feature = "cipher")]
    fn records_bytes(
        &self,
        raw: &Blob<MmapBytes>,
        rank: usize,
        n: usize,
        keys: usize,
    ) -> Option<u64> {
        let end = rank.saturating_add(n).min(raw.keys());
        if rank >= end {
            return Some(0);
        }
        let (at, len) = raw.record_region_place()?;
        let to = match end < raw.keys() {
            true => raw.record_offset(end)?,
            false => at + len as u64,
        };
        let mut bytes = to.saturating_sub(raw.record_offset(rank)?);
        if Reader::apart(raw) {
            bytes += raw.apart_bytes(rank, end, keys, SCAN_REST_BYTES)?;
            debug_assert!(
                cfg!(supdb_guided)
                    || crate::bytes::misread()
                    || bytes > SCAN_REST_BYTES
                    || bytes >= Reader::records_bytes_each(raw, rank, end),
                "a segment's values lie out of key order"
            );
        }
        (bytes <= SCAN_REST_BYTES).then_some(bytes)
    }

    /// The bytes of the values out of line of the records `rank` to `end`,
    /// by every record's extents: what `records_bytes` is held to under
    /// debug assertions.
    #[cfg(feature = "cipher")]
    fn records_bytes_each(raw: &Blob<MmapBytes>, rank: usize, end: usize) -> u64 {
        (rank..end)
            .filter_map(|r| raw.exts_at(r))
            .flat_map(|(_, exts)| exts.iter().copied().collect::<Vec<_>>())
            .filter(|e| !e.is_inline())
            .map(|e| u64::from(e.len))
            .sum()
    }

    /// One walk of a scan under a cipher, from `at` over at most `most` keys
    /// of the `left` it has to go, and no more bytes than a rest allows
    /// (`rest_keys`): the keys it handed over, and where the next walk
    /// starts, the least key above the last this one passed, or `None` where
    /// it reached the store's end or the scan's limit; an error where it
    /// counted keys and handed none over. Every walk of a scan
    /// of `span` keys is advised by that and not by its own few.
    #[cfg(feature = "cipher")]
    pub(super) fn scan_walk<F: FnMut(&[u8], &[u8])>(
        &self,
        at: &[u8],
        (most, left): (usize, usize),
        span: usize,
        mut f: F,
    ) -> Result<(usize, Option<Vec<u8>>)> {
        self.fs_back();
        let fits = self.rest_keys(at, most);
        let want = fits.unwrap_or(most.min(SCAN_REST));
        let mut last: Vec<u8> = Vec::new();
        // Whether another walk may follow, which starts from the last key of
        // this one: a scan of one walk copies no key.
        let more = want < left;
        let mut handed = false;
        let see = |k: &[u8], v: &[u8]| {
            handed = true;
            if more && last.as_slice() != k {
                last.clear();
                last.extend_from_slice(k);
            }
            f(k, v)
        };
        self.fs().stopped.set(None);
        let n = match fits {
            None => self.scan_body::<_, true>(at, want, span, see),
            Some(_) => self.scan_body::<_, false>(at, want, span, see),
        }?;
        let mut next = self.fs().stopped.take();
        if next.is_none() && more && fits.is_some() && n == want {
            if !handed {
                return Err(page_of_no_values());
            }
            // The least key above the last: the last with a zero after it.
            last.push(0);
            next = Some(last);
        }
        Ok((n, next.filter(|_| n < left)))
    }

    /// `scan` as the outermost read of a store under a cipher: the same scan,
    /// over the one state and at the one commit this read pinned, a walk at
    /// a time (`scan_walk`) with a rest between (`Slot::page`).
    ///
    /// What a read is lent of the store's files it holds until it ends,
    /// and the cache gives nothing back that a read in progress could
    /// hold, so a scan of the whole store in one read would hold the
    /// store. Between two walks nothing lent is held: the scan's state is
    /// the handle's snapshot and tables, which are copies, and the key to
    /// go on from, which is copied.
    #[cfg(feature = "cipher")]
    #[cold]
    #[inline(never)]
    pub(super) fn scan_rested<F: FnMut(&[u8], &[u8])>(
        &self,
        from: &[u8],
        limit: usize,
        mut f: F,
    ) -> Result<usize> {
        let slot = self.slot.or(self.pin_slot);
        // A rest left standing when the scan ends is at or before the pin
        // of whatever this handle does next, and read as that pin
        // (`Readers::oldest_lent`).
        let mut seen = 0usize;
        let mut next: Option<Vec<u8>> = None;
        loop {
            let at = next.as_deref().unwrap_or(from);
            let left = limit - seen;
            let (n, on) = self.scan_walk(at, (left, left), limit, &mut f)?;
            seen += n;
            if on.is_none() {
                return Ok(seen);
            }
            next = on;
            if slot.is_some() {
                self.read_rest();
            }
        }
    }
    /// A build with no cipher makes no such scan (`zcensus_begin`).
    #[cfg(not(feature = "cipher"))]
    #[cold]
    pub(super) fn scan_rested<F: FnMut(&[u8], &[u8])>(
        &self,
        _: &[u8],
        _: usize,
        _: F,
    ) -> Result<usize> {
        unreachable!("no scan rests in this build")
    }

    #[inline(always)]
    pub(super) fn scan_in<F: FnMut(&[u8], &[u8])>(
        &self,
        from: &[u8],
        limit: usize,
        f: F,
    ) -> Result<usize> {
        self.note_read(true);
        // The outermost scan of a store under a cipher is walked with
        // rests where it is long; a scan inside another read is lent what
        // that read is, and a rest of its own would be the other's. How
        // long is long is asked in there.
        if self.zcensus_begin(true) {
            return self.scan_rested(from, limit, f);
        }
        self.scan_body::<F, false>(from, limit, limit, f)
    }

    /// A scan's walk, inside the operation `scan` entered: `limit` keys of
    /// a scan of `span`, by which the mappings are advised. Under `STOPS` it
    /// is the merge that stops at its bytes (`scan_merged`).
    #[inline(always)]
    pub(super) fn scan_body<F: FnMut(&[u8], &[u8]), const STOPS: bool>(
        &self,
        from: &[u8],
        limit: usize,
        span: usize,
        f: F,
    ) -> Result<usize> {
        if self.opts.read_advice == ReadAdvice::Prefetch {
            return self.scan_asked::<F, STOPS>(from, limit, span, f);
        }
        self.scan_walked::<F, STOPS>(from, limit, span, true, f)
    }

    /// `scan_body` past what `ReadAdvice::Prefetch` asks for. `first` is
    /// false for a walk that is the same scan going on (`scan_windows`): it
    /// is no scan to whoever counts them, and takes the path that stands,
    /// the forms being given up and taken back at a scan's start alone.
    #[inline(always)]
    fn scan_walked<F: FnMut(&[u8], &[u8]), const STOPS: bool>(
        &self,
        from: &[u8],
        limit: usize,
        span: usize,
        first: bool,
        mut f: F,
    ) -> Result<usize> {
        let long = match self.scan_wants_readahead(span) {
            Some(long) => long,
            // Asked of the span, which is the product's own: a walk of a
            // longer scan (`scan_rested`, `scan_below`, `Cursor::fill`) is
            // of one key at the least, so a limit of nought is a scan's
            // whole span. By its sign, so that one test finds as well the
            // scan of no limit over a store with nothing sealed, which has
            // no mean to call it long by and stands as long.
            None if span as isize <= 0 => {
                if span == 0 {
                    return Ok(0);
                }
                self.scan_ends();
                false
            }
            None => false,
        };
        debug_assert!(limit > 0, "a walk of no key in a scan of {span}");
        if self.opts.read_advice == ReadAdvice::Adaptive {
            if long | !self.shared.advised_far() {
                self.advise_scan(long, from);
            }
        } else if long {
            self.scan_ends();
        }
        let gen = self.state().gen;
        // The snapshot outlives writes on both paths. With the block
        // cache, the keys created since it was built are filed by block
        // and merged in when a block builds, until they outnumber the
        // snapshot; filed by block, what grows with their count is only
        // the walk a new table makes over them. On the merge paths they
        // are filed into the snapshot's side runs at each scan, until they
        // reach an eighth of it, since a scan merges those runs over its
        // whole length. Before this a write was a rebuild on those paths,
        // and at thirty million keys ycsb-E made 2,500 of them over two
        // million unsealed keys. The cache wants partitions to hang blocks
        // on: before the first partitioning it stands aside.
        // A partition an older release promoted with a record of no value
        // in it is walked by none of the paths that count its ranks
        // (`State::segs_bare`): the merges count the keys they hand over,
        // and `parts_scan` is false while one stands.
        let partitioned = self.state().parts_scan;
        let cache_on = self.cache_on();
        if !cache_on && self.opts.scan_block_cache {
            // A scan the shared form serves by a merge (`sharing`), toward
            // what leaving that form has to have cost first: the writer's
            // own rent (`Db::share_look`), and a close of the table no
            // handle writes, whoever scans (`leave_idle`, from the merge's
            // count below).
            self.share_scanned
                .set(self.share_scanned.get().saturating_add(limit as u64));
        }
        let forms_off = !STOPS
            && cache_on
            && partitioned
            && if first {
                self.forms_off_scan(from)
            } else {
                self.forms_off_now.get()
            };
        let use_cache = !STOPS && cache_on && partitioned && !forms_off;
        if !first {
            // Counted at its start.
        } else if forms_off {
            self.signal_scan();
            self.shared
                .forms_off_scans
                .fetch_add(1, AtomicOrdering::Relaxed);
        } else if !use_cache {
            self.count_unshaped();
            self.note_merged_scan();
        }
        if let (true, true, Some(_)) = (first, self.counted, self.slot) {
            let s = self.own();
            s.scans.fetch_add(1, AtomicOrdering::Relaxed);
            if use_cache {
                s.blockpath.fetch_add(1, AtomicOrdering::Relaxed);
            }
        }
        // Nothing written or published since the last scan: nothing to
        // settle, and the snapshot that stood then stands. Every scan paid
        // the checks below, four cell borrows and a snapshot's length,
        // seventy nanoseconds of a scan of a microsecond at 300k keys, on
        // a mix that writes once in twenty operations.
        let t = self.tick_start();
        let _ = self.fs();
        self.scan_tick(0, t);
        let t = self.tick_start();
        // A scan from inside a scan's callback: the scan it is inside
        // holds the handle's snapshot until its walk ends (`cache` below),
        // which is how this one knows, and walks by it and by the handle's
        // tables, which nothing from here may then move, the log's read
        // first. Asked by the borrow of the snapshot every scan takes, made
        // before the log's read and as one that may write, where it fails
        // for this one: by a test of its own, the question was five
        // instructions a scan (`scripts/cost.sh`, read by instruction).
        // The log's read can only drop the snapshot, and then answers that
        // it has moved as well, so whether there is one is asked here.
        let Ok(keys) = self.fs().scan_keys.try_borrow_mut() else {
            return self.scan_nested_of::<F, STOPS>(from, limit, f);
        };
        let none = keys.is_none();
        drop(keys);
        let moved = self.sync_log() || none;
        // On the merge paths the keys created since the snapshot are filed
        // into its side runs by the scan, from the list the log read
        // keeps, and the log may have been read by another of this
        // handle's operations since the last scan: a handle claimed
        // (`publish_for_handle`) reads it to settle the forms and, with no
        // partition to hang them on, refreshes nothing. So the scan asks
        // whether the list has grown past what its snapshot has filed,
        // never whether this call read the log: asked the second way, a
        // writer whose store had no partition yet walked a snapshot short
        // of every key created since a handle was claimed, in four seeds
        // of the differential fuzz with the cache on in every seed.
        let unfiled =
            !use_cache
                && self.fs().scan_keys.borrow().as_ref().is_some_and(|(g, s)| {
                    *g == gen && self.fs().snap_added.borrow().len() > s.filed
                });
        let moved = moved || unfiled;
        self.scan_tick(1, t);
        // Before the snapshot moves, and for the counting merge (`STOPS`)
        // too, which reads no table: the scan after it finds the log read
        // and settles nothing (`moved`), and the tables it walks would be
        // short of every write this one's look took from the log.
        if (use_cache || STOPS) && moved {
            let t = self.tick_start();
            self.settle_moved()?;
            self.scan_tick(2, t);
        }
        let t = self.tick_start();
        self.refresh_snapshot(gen, use_cache, moved);
        self.scan_tick(3, t);
        let cache = self.fs().scan_keys.borrow();
        // Empty only where the build was refused a block: its answer.
        let Some((_, unsealed)) = cache.as_ref() else {
            return Err(self.snapshot_refused());
        };
        let unsealed: &Snapshot = unsealed;
        // The block path finds the unsealed keys a block needs when it
        // builds the block, from the block's own bounds, and never from
        // this cursor. Seeking it anyway was a binary search over every
        // unsealed key on every scan, with its lower levels cold: on one
        // store of three million keys, half a microsecond of a far scan's
        // three, for a number nothing read.
        if use_cache {
            let seen = self.scan_blocks::<F, false>(from, limit, unsealed, &mut f)?;
            self.note_walked(seen);
            // A walk that stopped at a window cut short of its sources says
            // so in its count's top bit (`WALK_CUT`), which no count of keys
            // reaches: one test of the answer in hand, where a compare with
            // the limit and a read of the forms' state kept the limit and
            // the handle live across the walk, seven moves a scan
            // (`scripts/cost.sh`, read by instruction).
            if seen & WALK_CUT != 0 {
                return self.scan_blocks_resumed(limit, seen & !WALK_CUT, unsealed, &mut f);
            }
            return Ok(seen);
        }
        let mc = unsealed.cursor(from);

        if STOPS {
            return self.scan_merged::<F, true>(from, limit, mc, unsealed, f);
        }

        // With no level-0 piece the partitions tile the key space in order
        // and the unsealed keys are one sorted array, so the partitions can
        // be walked in bulk by `Blob::scan_at`, which resolves each key
        // once, with the unsealed keys laid over the walk where they fall.
        // A merge over the sources cost five or six index lookups an entry (a
        // key_at per cursor to find the minimum, another to emit, and a
        // third inside `values_at`) where this costs one, and after a
        // routed flush this is the shape the store is in. An earlier
        // version had this path, a refactor dropped it, and the scan axis
        // paid for it.
        if !self.state().segs_bare && !self.state().pieces_stand() {
            return self.scan_partitions(from, limit, mc, unsealed, f);
        }
        self.scan_merged::<F, false>(from, limit, mc, unsealed, f)
    }

    /// The handle has read the log past where it reads to now: it read
    /// under `Dirty`, to the log's end, and reads under a commit again,
    /// or it began an operation under a commit, read on from inside it
    /// after its caller moved its isolation (`moved`), and is back in
    /// the operation. Its snapshot, its tables and what it filed toward
    /// them hold writes it no longer reads, a staged one among them, and
    /// nothing in them says which: all of it is dropped and the log read
    /// again from its start, as far as the handle reads. A scan under
    /// `Latest` after one under `Dirty` answered the writer's staged
    /// values out of the forms the first had built.
    #[cold]
    #[inline(never)]
    pub(super) fn log_behind(&self) -> bool {
        self.fs().log_seen.set(0);
        self.fs().snap_entries.set(0);
        *self.fs().scan_keys.borrow_mut() = None;
        self.fs().snap_added.borrow_mut().clear();
        self.fs().snap_stale.borrow_mut().clear();
        self.drop_blocks_for(12);
        self.sync_log();
        true
    }

    /// A scan made from inside a scan's callback through the same handle
    /// (`scan_body`).
    ///
    /// The scan it is inside is in the middle of its walk: it holds the
    /// handle's snapshot of the unsealed keys and, where it walks by the
    /// block cache, the table of the partition it is in, and it goes on
    /// by both when the callback returns. So this scan reads the log no
    /// further, settles nothing, refreshes no snapshot and makes no table
    /// (each of those moved what the other held, and the first ended the
    /// process: "RefCell already borrowed"). It walks the merge of the
    /// sources, which holds nothing of the handle's across a callback,
    /// over an order of the unsealed keys of its own
    /// (`nested_snapshot`), with every value read where it lies under
    /// the handle's watermark. It answers what the scan would outside the
    /// callback, at the state and the commit the handle reads there; what
    /// it gives up is the block cache's forms, and the advice, which stays
    /// the outer scan's.
    ///
    /// Its callback is walked as a trait object, so that the walks below
    /// are compiled for it once, here, and a scan outside any callback
    /// keeps the one call of each that the compiler writes into it:
    /// called from here as well with the caller's own type,
    /// `scan_partitions` stood apart from every scan, thirty-five
    /// instructions a scan (`scripts/cost.sh`).
    #[inline(never)]
    pub(super) fn scan_nested(
        &self,
        from: &[u8],
        limit: usize,
        stops: bool,
        f: &mut dyn FnMut(&[u8], &[u8]),
    ) -> Result<usize> {
        let unsealed = self.nested_snapshot()?;
        let mc = unsealed.cursor(from);
        if cfg!(feature = "cipher") && stops {
            return self.scan_merged::<_, true>(from, limit, mc, &unsealed, f);
        }
        if !self.state().segs_bare && !self.state().pieces_stand() {
            return self.scan_partitions(from, limit, mc, &unsealed, f);
        }
        self.scan_merged::<_, false>(from, limit, mc, &unsealed, f)
    }

    /// `scan_nested` for a callback of the caller's type, which it takes
    /// by value, out of line and off the scan's path.
    #[cold]
    #[inline(never)]
    pub(super) fn scan_nested_of<F: FnMut(&[u8], &[u8]), const STOPS: bool>(
        &self,
        from: &[u8],
        limit: usize,
        mut f: F,
    ) -> Result<usize> {
        self.scan_nested(from, limit, STOPS, &mut f)
    }

    /// The unsealed keys in order for `scan_nested`: the frozen tables'
    /// and the live one's as far as this handle reads it, with no value
    /// copied, so that nothing in it is ever behind a write -- each key's
    /// values are read through its table under the handle's watermark.
    /// Kept for the state, the table and the length it was built over,
    /// and built again where any of the three has moved.
    pub(super) fn nested_snapshot(&self) -> Result<std::sync::Arc<Snapshot>> {
        let of: NestedOf = (
            self.state().gen,
            std::sync::Arc::as_ptr(self.mem()) as usize,
            self.mem_len(),
        );
        if let Some((at, snap)) = self.fs().nested_keys.borrow().as_ref() {
            if *at == of {
                return Ok(snap.clone());
            }
        }
        let snap = std::sync::Arc::new(self.build_snapshot(of.2)?);
        *self.fs().nested_keys.borrow_mut() = Some((of, snap.clone()));
        Ok(snap)
    }

    /// This handle's note, its log position and what it keeps over the
    /// state's sources moved to `st`, a state published since the one they
    /// are of: carried where they stand in it, dropped where they do not.
    #[inline(never)]
    pub(super) fn log_moved(&self, st: &State) {
        // The keys kept for scans inside a scan are the old state's,
        // whatever else is carried.
        *self.fs().nested_keys.borrow_mut() = None;
        if self.rebase_tables(st) {
            return;
        }
        // Asked of the note before the note moves to `st`.
        let stands = self.snapshot_stands(st);
        self.note_over(st);
        self.fs().log_gen.set(st.gen);
        // A new state counts its own scans from zero, so the count
        // this handle last maintained at belongs to the old one.
        self.fs().scans_seen.set(0);
        if !stands {
            self.fs().log_seen.set(0);
            self.fs().snap_entries.set(0);
            *self.fs().scan_keys.borrow_mut() = None;
            self.fs().snap_added.borrow_mut().clear();
            self.fs().snap_stale.borrow_mut().clear();
        }
        // A handle's tables stand with its snapshot, and the writes it
        // has read and not settled with them; the writer's, which the
        // state's forms are copies of, are `rebase_tables`'s to carry.
        if stands && self.slot.is_some() && self.fs().cache_used.get() {
            self.carry_tables(st);
        } else {
            self.drop_blocks_for(1);
        }
        if self.fs().tables.borrow().len() != st.segs.len() {
            *self.fs().tables.borrow_mut() = Db::tables_for(st.segs.len());
        }
    }

    /// The writes since this handle last looked, from the memtable's log: the
    /// keys created since the snapshot, for filing, and every write's key,
    /// for settling into the block it landed in when the cache is in use. A
    /// new generation -- a seal, a join, a merge, a fresh memtable -- makes
    /// this handle's tables and snapshot stale, so they are dropped and the
    /// log is read from its start.
    ///
    /// Whoever is answered that something moved settles what was read
    /// (`settle_pending`) before the snapshot moves and before it returns:
    /// the next reader of the log is answered that nothing did, and takes
    /// the tables for current.
    pub(super) fn sync_log(&self) -> bool {
        let st = self.state();
        let mut moved = false;
        if self.fs().log_gen.get() != st.gen {
            self.log_moved(st);
            moved = true;
        }
        let mem = &st.mem;
        let n = mem.log_end(self.log_bound.get(), || self.live_left_out());
        let seen = self.fs().log_seen.get();
        if seen == n {
            debug_assert!(
                moved || self.fs().pending.borrow().is_empty(),
                "writes read from the log and settled in no table"
            );
            return moved;
        }
        if seen > n {
            return self.log_behind();
        }
        let file = self.fs().cache_used.get();
        // A handle with no snapshot and no tables has nothing to file: the
        // snapshot it builds next covers every entry there is, and one it
        // adopts short lists the slots past it from their range at the
        // switch (`refresh_snapshot_to`), which is what this loop would
        // list. Read in full, the log's two thousand entries at ten
        // thousand keys were twenty microseconds of a handle's first scan.
        if !file && self.fs().scan_keys.borrow().is_none() && self.fs().ahead.borrow().is_none() {
            self.fs().log_seen.set(n);
            return true;
        }
        self.file_log(mem, seen..n, file);
        self.fs().log_seen.set(n);
        true
    }

    /// `sync_log`'s walk over the log's entries `run`: the slots created
    /// since the snapshot, the slots written since its runs were copied,
    /// and with `file` every write for the settle. Out of line, a loop over
    /// every entry of the log with the registers to itself.
    #[inline(never)]
    fn file_log(&self, mem: &MemTable, run: std::ops::Range<usize>, file: bool) {
        let covered = self.fs().snap_entries.get();
        let mut added = self.fs().snap_added.borrow_mut();
        let mut pending = self.fs().pending.borrow_mut();
        let ahead = self.fs().ahead.borrow();
        let mut since = ahead
            .as_ref()
            .filter(|a| !a.done.get())
            .map(|a| (a.from, a.since.borrow_mut()));
        // Every write logged past the snapshot's copy may have moved a
        // chain past its run: the slot is read from the chain from here.
        let run_at = self
            .fs()
            .scan_keys
            .borrow()
            .as_ref()
            .map_or(usize::MAX, |(_, s)| s.log_at);
        let mut stale = self.fs().snap_stale.borrow_mut();
        for i in run {
            let (id, new) = mem.log_at(i);
            if i >= run_at {
                stale.insert(id as u32);
            }
            // Created since the snapshot: a key the snapshot holds already
            // was created below its count, however late the log says so.
            let new = new && id >= covered;
            if new {
                added.push(id as u32);
            }
            if file {
                let e = mem.entry(id);
                // Consecutive writes of one key fold into one entry, by
                // the write's slot: the key's arena offset is not its
                // identity, since the empty key takes no bytes and the
                // key created after it starts at the same offset, and
                // folded by offset that key's creating write vanished
                // into the empty key's entry and was never filed.
                match pending.last_mut() {
                    Some(last) if last.3 == id as u32 => last.2 |= new,
                    _ => pending.push((e.key_off, e.key_len(), new, id as u32)),
                }
            }
            if let Some((from, since)) = since.as_mut() {
                if i >= *from {
                    since.file(mem, id as u32);
                }
            }
        }
    }

    /// Whether this handle's scan snapshot stands in `st`, a state
    /// published since the one its log position is of, and the snapshot
    /// made `st`'s where it
    /// does: the live table the one the note names, by identity and by
    /// `State::lives`, and the frozen tables the ones it names or what the
    /// landings since left of them. Landings retire the front of the list,
    /// so the snapshot's bases for the tables they sealed go and its live
    /// runs stand, as `rebase_tables` leaves them; a snapshot that does
    /// not hold a base a frozen table of the note is not carried across a
    /// landing. The log position, the keys created since the snapshot and
    /// the slots written since its runs were copied are the live table's,
    /// and stand with it. Offered to `st` for the handles after, since a
    /// publish starts a state with no snapshot, where this handle has filed
    /// nothing into it (`publish_snapshot`).
    pub(super) fn snapshot_stands(&self, st: &State) -> bool {
        let kept = {
            let over = self.fs().over.borrow();
            let Some(over) = over.as_ref() else {
                return false;
            };
            if over.lives != st.lives
                || !std::ptr::eq(over.mem.as_ptr(), std::sync::Arc::as_ptr(&st.mem))
            {
                return false;
            }
            let same = same_tables(&over.frozen, &st.frozen);
            let landed = st.frozen.len() < over.frozen.len()
                && same_tables(
                    &over.frozen[over.frozen.len() - st.frozen.len()..],
                    &st.frozen,
                );
            if !same && !landed {
                return false;
            }
            let mut cache = self.fs().scan_keys.borrow_mut();
            let Some((g, snap)) = cache.as_mut() else {
                return false;
            };
            // The snapshot is of the state the note is of.
            if *g != self.fs().log_gen.get() {
                return false;
            }
            if landed {
                if snap.bases.len() != over.frozen.len() {
                    return false;
                }
                let retired = over.frozen.len() - st.frozen.len();
                let bases = &snap.bases[retired..];
                // The state's, where another handle was here first: this one
                // without its landed bases, or a longer one, for which this
                // one goes and which the next scan takes. Copied by each, a
                // list of every unsealed key was held once a handle. One
                // past this handle's commit is none it may take
                // (`refresh_snapshot_to`).
                let there = self
                    .adopt_snapshot()
                    .filter(|s| s.live_len <= self.mem_len() && s.rank() >= snap.rank_over(bases));
                *snap = match there {
                    Some(s) if s.live_as(snap) => s,
                    Some(_) => return false,
                    None => std::sync::Arc::new(snap.with_bases(bases.to_vec())),
                };
            }
            *g = st.gen;
            snap.clone()
        };
        self.shared.snap_stood.fetch_add(1, AtomicOrdering::Relaxed);
        self.publish_snapshot(&kept);
        true
    }
}

/// Whether the key at `rank` of `seg`, the first not below `key` by a seek's
/// answer, is `key`: by the heads where they said (`exact`) and by the record
/// otherwise, `None` where that does not read.
#[inline(always)]
fn same_at(seg: &Seg, key: &[u8], rank: usize, exact: Option<bool>) -> Option<bool> {
    if rank >= seg.blob.keys() {
        return Some(false);
    }
    exact.or_else(|| seg.raw().key_at(rank).map(|k| k == key))
}

/// The block that owns `key` by the seek's answer, and its cut as the forms
/// carry it (`BuildCtx::cut_known`).
#[inline(always)]
fn owner_at(seg: &Seg, key: &[u8], rank: usize, same: Option<bool>) -> (usize, u32) {
    let Some(same) = same else {
        return owner_past_lost(seg, key);
    };
    let owner = if same { rank } else { rank.saturating_sub(1) };
    (owner / CACHE_BLOCK, ((rank as u32) << 1) | same as u32)
}

/// Where `key` stands among `seg`'s records, for a seek that stopped at one
/// that does not read.
#[cold]
#[inline(never)]
pub(super) fn place_past_lost(seg: &Seg, key: &[u8]) -> Stands {
    (seg.ord).place_past_lost(key, |r| seg.raw().key_at(r))
}

/// `owner_at` for a key whose seek stopped at a record that does not read. One
/// that no record which reads places is given the first lost record's block and
/// an unresolved cut: whoever files it lets go of every block it may stand in
/// (`Reader::unplaced`).
#[cold]
#[inline(never)]
fn owner_past_lost(seg: &Seg, key: &[u8]) -> (usize, u32) {
    match place_past_lost(seg, key) {
        Stands::At(rank, same) => owner_at(seg, key, rank, Some(same)),
        Stands::Among(lost) => (lost.start / CACHE_BLOCK, LAZY_CUT),
    }
}

/// The blocks `key` may stand in where no record that reads places it, none
/// where one does: a block holds its records and the keys past its last one, so
/// that the record before the lost ones counts. `held` keeps each once, with
/// the first record the key may be (`BlockTable::unplaced`).
#[cold]
#[inline(never)]
pub(super) fn blocks_past_lost(
    seg: &Seg,
    key: &[u8],
    held: &mut Vec<(u32, u32)>,
) -> std::ops::Range<usize> {
    let Stands::Among(lost) = place_past_lost(seg, key) else {
        return 0..0;
    };
    let blocks = lost.start.saturating_sub(1) / CACHE_BLOCK..lost.end.div_ceil(CACHE_BLOCK);
    for b in blocks.clone() {
        if held.iter().all(|&(h, _)| h as usize != b) {
            held.push((b as u32, lost.start as u32));
        }
    }
    blocks
}
