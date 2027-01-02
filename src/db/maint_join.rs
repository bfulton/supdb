//! The segment work's spare files, its merges joined and what it owes at a
//! close.

use super::*;

/// The partitions a merge from every key is cut into, of the `asked` its
/// bytes come to at the size a partition is asked to be: no more than one
/// for each thousand of its `keys`, the fewest a later merge leaves a
/// partition, or 4,096 where that is more. A partition is two mappings,
/// and a process has a limit of them.
fn first_parts(asked: usize, keys: usize) -> usize {
    asked.min((keys / 1000).max(4096))
}

/// The bytes a merge's output may take past a smaller
/// `Options::partition_bytes`: what the floor of a thousand keys an output
/// is held to (`Maint::start_compact`).
const PART_FLOOR: usize = 4 << 20;

/// A small partition's file is under this share of what a young store's
/// seal is of, the least a full table lands (`SEAL_CAP_FLOOR`), or of a
/// partition's target or a table's where that is less; and under a
/// `JOIN_PARTS`th of the store where that is more, up to the same share of
/// the target. So a load that fills its tables is rewritten by no join
/// while its store holds no more than `JOIN_PARTS` partitions past the full
/// ones.
const JOIN_SMALL: u64 = 8;

/// The partitions a store keeps, each two files and two mappings, past as
/// many as its bytes fill to their target: with more, what is under half a
/// target is small (`join_small`), whatever the load it came from.
const JOIN_PARTS: u64 = 4096;

/// A join's partitions hold together this many times what the largest of
/// them does, so each join leaves every byte it writes in a partition that
/// many times the size of the one it was in, and a byte is written once
/// for each such step from its first partition to a small one's bound.
const JOIN_FAN: u64 = 4;

/// The most partitions one join takes: a merge maps each of its inputs, and
/// the ordered index of each, a second time while it runs, and a process has
/// a limit of mappings. The rest are joined by the joins after it.
const JOIN_MOST: usize = 1024;
/// The most small partitions left side by side whatever their sizes: a run
/// of more is joined though no stretch of it holds `JOIN_FAN` times its
/// largest, so that the count has a bound no sizes escape.
const JOIN_RUN_MOST: usize = 16;

/// Ranges that lie side by side, in key order, as the one they make.
fn joined(fences: Vec<Fence>) -> Vec<Fence> {
    debug_assert!(fences.windows(2).all(|w| w[0].1.as_ref() == Some(&w[1].0)));
    match (fences.first(), fences.last()) {
        (Some(a), Some(b)) => vec![(a.0.clone(), b.1.clone())],
        _ => fences,
    }
}

/// The bytes a partition is small under, and whether the store holds more
/// partitions than it keeps: `parts` of them in `held` bytes, `keeps` of them
/// past as many as those fill at `target`, of which `most` is the share the
/// bound stays in while it does not. Over the count the bound follows it, up
/// to half a target: the output of a run that fills as much is joined no more.
fn join_small(held: u64, parts: usize, target: u64, most: u64, keeps: u64) -> (u64, bool) {
    let least = most.min(SEAL_CAP_FLOOR as u64) / JOIN_SMALL;
    let over = parts as u64 > keeps && parts as u64 - keeps > held / target;
    let top = if over { target / 2 } else { most / JOIN_SMALL };
    ((held / keeps).clamp(least, top), over)
}

/// The run of neighbours a join takes of `sizes`, the partitions' bytes in
/// key order, `None` for one that may not be joined: the longest whose sum
/// is `JOIN_FAN` times its largest, or `fills`, and no more than `cap`, up to
/// `JOIN_MOST` of them. Where there is none, the longest under both of a run
/// of more than `JOIN_RUN_MOST`.
fn join_run(sizes: &[Option<u64>], cap: u64, fills: u64) -> Option<std::ops::Range<usize>> {
    let mut best: Option<std::ops::Range<usize>> = None;
    let mut long: Option<std::ops::Range<usize>> = None;
    // Where the run of neighbours that `i` is in ends, and whether it is
    // a long one.
    let (mut end, mut many) = (0, false);
    for i in 0..sizes.len() {
        if i >= end {
            let n = sizes[i..].iter().take_while(|s| s.is_some()).count();
            (end, many) = (i + n, n > JOIN_RUN_MOST);
        }
        // Behind another of no bytes, one of none starts no run its neighbour
        // does not start longer: walked from each, a store of nothing else,
        // whose ranges no link would move, took its count squared.
        if i > 0 && sizes[i] == Some(0) && sizes[i - 1] == Some(0) {
            continue;
        }
        let (mut sum, mut most) = (0u64, 0u64);
        for (j, s) in sizes.iter().enumerate().skip(i) {
            let Some(s) = s else {
                break;
            };
            sum += s;
            most = most.max(*s);
            if sum > cap || j - i >= JOIN_MOST {
                break;
            }
            if many && j > i && j + 1 - i > long.as_ref().map_or(0, ExactSizeIterator::len) {
                long = Some(i..j + 1);
            }
            if j > i
                && (sum >= JOIN_FAN * most || sum >= fills)
                && j + 1 - i > best.as_ref().map_or(0, ExactSizeIterator::len)
            {
                best = Some(i..j + 1);
            }
        }
    }
    best.or(long)
}

/// What `join_run` picks a join from: each partition's file's bytes, `None`
/// for one that is not under `small`, that a piece lies over, or that has no
/// neighbour it may be joined with. None (0) for one of no key: what a
/// merge's cut goes by is the file, and not the keys and values in it, of
/// which a file of short ones is many times the bytes.
///
/// `held` answers a partition's bytes from memory, 0 for one of no key, and
/// `free` whether one that is small is kept out of no join. The pieces are
/// placed and the files asked only where two side by side pass both, which
/// over many partitions of a full size is never.
fn join_sizes<'a, R: Ranged>(
    parts: &[R],
    pieces: impl Iterator<Item = (&'a [u8], &'a Option<Vec<u8>>)>,
    small: u64,
    held: impl Fn(&R) -> u64,
    free: impl Fn(usize, &R) -> bool,
    file: impl Fn(&R) -> Option<u64>,
) -> Vec<Option<u64>> {
    let under = |bytes: u64| bytes == 0 || bytes < small;
    let mut may: Vec<bool> = parts
        .iter()
        .enumerate()
        .map(|(i, p)| under(held(p)) && free(i, p))
        .collect();
    if !may.windows(2).any(|w| w[0] && w[1]) {
        return Vec::new();
    }
    for (lo, hi) in pieces {
        may[fences_met(parts, lo, hi)].fill(false);
    }
    let size = |(i, p): (usize, &R)| {
        let near = |j: usize| may.get(j) == Some(&true);
        if !(may[i] && (near(i + 1) || (i > 0 && near(i - 1)))) {
            return None;
        }
        match held(p) {
            0 => Some(0),
            _ => file(p).map(|b| b.max(1)).filter(|&b| b < small),
        }
    };
    parts.iter().enumerate().map(size).collect()
}

/// The keys an output of `pb` bytes holds, of a merge's `keys` in `bytes`:
/// all of them where the bytes are no more, which the quotient rounds under
/// where they are as many.
fn output_keys(pb: usize, bytes: u64, keys: usize) -> usize {
    let per_key = (bytes as f64 / keys.max(1) as f64).max(1.0);
    let held = (pb as f64 / per_key) as usize;
    if bytes <= pb as u64 {
        held.max(keys)
    } else {
        held
    }
}

/// A partition as the folding of empty ranges reads it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Fold {
    /// It holds no key, and may be retired.
    Empty,
    /// It holds keys, and may take a neighbour's range.
    Takes,
    /// It stays as it is.
    Stays,
}

/// Which partitions take which ranges so that no empty one that may go
/// stands beside one that may take its range: each taker with the first
/// and the last partition of the ranges it then holds, in key order, and
/// the partitions that go.
///
/// A run of empty ones goes to the partition above it, whose lower fence
/// moves down: no promotion moves one up, so the name it takes is none it
/// had. Where that one stays it goes to the one below, and where both do
/// the run is made one.
fn fold_empty(parts: &[Fold]) -> (Vec<(usize, usize, usize)>, Vec<usize>) {
    let mut takes: Vec<(usize, usize, usize)> = Vec::new();
    let mut gone = Vec::new();
    let mut i = 0;
    while i < parts.len() {
        let end = i + parts[i..].iter().take_while(|p| **p == Fold::Empty).count();
        if end == i {
            i += 1;
            continue;
        }
        if parts.get(end) == Some(&Fold::Takes) {
            takes.push((end, i, end));
            gone.extend(i..end);
        } else if i > 0 && parts[i - 1] == Fold::Takes {
            match takes.last_mut() {
                // It took the run below it too.
                Some(t) if t.0 == i - 1 => t.2 = end - 1,
                _ => takes.push((i - 1, i - 1, end - 1)),
            }
            gone.extend(i..end);
        } else if end - i > 1 {
            takes.push((i, i, end - 1));
            gone.extend(i + 1..end);
        }
        i = end;
    }
    (takes, gone)
}

impl Maint {
    /// Steps towards no more partitions than the store's bytes call for,
    /// and whether one was taken. A promotion makes a partition of every
    /// piece above the last, however small, and a merge writes one for a
    /// range it left no key; so a partition that holds no key gives its
    /// range to a neighbour by a rename (`Maint::fold_ranges`), and the
    /// small ones are merged into one (`join_run`).
    ///
    /// A join is optional work. It is begun only where no seal or merge is
    /// in flight, over ranges no piece lies over, and never answers a
    /// failure but a sync's: what failed is kept out of the plans as any
    /// merge's inputs are (`merge_failed`). Without `last`, as beside a
    /// load, it leaves the last partition as it is: the pieces of ascending
    /// keys are cut at its lower fence, and promoted only while that
    /// stands. And it leaves fewer partitions than it took
    /// (`start_compact`), so the joins that landings start end.
    pub(super) fn join_ranges(&mut self, last: bool) -> Result<bool> {
        if !self.joins_now() {
            return Ok(false);
        }
        // Empty ones that no link can fold are merged below, as the small
        // ones are.
        let folded = self.fold_ranges(last)?;
        let out = self.names_kept_out();
        let segs = self.segs();
        let np = segs.partition_point(|s| s.level > 0);
        let pb = self.opts.partition_limit() as u64;
        let most = pb.min(self.opts.seal_bytes as u64);
        let held: u64 = segs[..np].iter().map(|p| p.data).sum();
        #[cfg(not(test))]
        let keeps = JOIN_PARTS;
        #[cfg(test)]
        let keeps = match self.shared.join_parts.load(AtomicOrdering::Relaxed) {
            0 => JOIN_PARTS,
            n => n,
        };
        let (small, over) = join_small(held, np, pb, most, keeps);
        let (parts, pieces) = segs.split_at(np);
        let pieces = pieces.iter().map(|s| (s.lo.as_slice(), &s.hi));
        let held = |p: &std::sync::Arc<Seg>| match p.blob.keys() {
            0 => 0,
            _ => p.data.max(1),
        };
        let free = |i: usize, _: &std::sync::Arc<Seg>| self.may_join(i, last, &out);
        let file = |p: &std::sync::Arc<Seg>| self.join_bytes(p).ok();
        let sizes = join_sizes(parts, pieces, small, held, free, file);
        // What one output holds: a partition's target, and the key section's
        // limit, or a test's below it, as a merge cuts at it, since a file
        // holds its records.
        let cut = match self.shared.merge_cut_bytes.load(AtomicOrdering::Relaxed) {
            0 => u64::MAX,
            c => c as u64,
        };
        let cap = pb.min(self.opts.segment.max_recs() as u64 / 4 * 3).min(cut);
        let fills = if over { pb / 2 } else { u64::MAX };
        if let Some(run) = join_run(&sizes, cap, fills) {
            let (names, fences): (Vec<String>, Vec<Fence>) = self.segs()[run]
                .iter()
                .map(|s| (s.name.clone(), (s.lo.clone(), s.hi.clone())))
                .unzip();
            match self.start_compact(Some(fences), true) {
                Err(e) if vault::is_sync_failure(&e) => return Err(e),
                Err(_) => self.not_yet_again(names, true),
                Ok(()) => {}
            }
            // A thread the system refused is asked for at a later landing.
            self.merge_unstarted = None;
        }
        Ok(folded || !self.compacting.is_empty())
    }

    /// Whether a join may begin: no seal or merge is in flight. Nothing makes
    /// a gap between the seals of a writer that outruns them, so none is begun
    /// until it pauses or falls behind them.
    fn joins_now(&self) -> bool {
        self.opts.join_partitions()
            && self.opts.compact()
            && self.opts.promote()
            && self.compacting.is_empty()
            && self.sealing.is_empty()
            && !self.seal_between_phases()
    }

    /// The ranges that hold no key given to neighbours where a settle landed
    /// the last merge that was due, and no small partition joined, which is
    /// a landing's to ask for. One that failed keeps its inputs from it for
    /// its while, as from a landing.
    pub(super) fn fold_emptied(&mut self) -> Result<()> {
        if self.joins_now() {
            self.fold_ranges(false)?;
        }
        Ok(())
    }

    /// Whether the partition at `i` may be given another range, or merged
    /// for its size, where no piece lies over it: no failed step keeps it
    /// out, and it is not the last where `last` leaves that one as it is.
    fn may_join(&self, i: usize, last: bool, out: &std::collections::HashSet<String>) -> bool {
        let segs = self.segs();
        (last || segs.get(i + 1).is_some_and(|s| s.level > 0)) && !out.contains(&segs[i].name)
    }

    /// Whether a piece lies over each partition, in key order: two searches
    /// a piece, where each partition asked every piece.
    fn under_pieces(&self) -> Vec<bool> {
        let segs = self.segs();
        let (parts, pieces) = segs.split_at(segs.partition_point(|s| s.level > 0));
        let mut under = vec![false; parts.len()];
        for s in pieces {
            under[fences_met(parts, &s.lo, &s.hi)].fill(true);
        }
        under
    }

    /// The ranges that hold no key given to neighbours (`fold_empty`), and
    /// whether any was. A link that fails is told to nobody.
    ///
    /// None while the directory holds a segment's file that no live segment
    /// is, of a later id than each that stays (`unnamed_above`): one replaced,
    /// or a failed merge's, whose unlink was refused. An open tells such a
    /// file, which goes, from the output of a merge whose slot is lost, which
    /// refuses the store, by the ids of the segments its slot names
    /// (`Db::unnamed_refusals`): it is below the highest, since a merge landed
    /// after it. This is the one step that takes a name out of the slot and
    /// puts none of a later id in, and the highest may be an output that holds
    /// no key. The fold's own sync of the directory stands between the unlinks
    /// before it and its slot.
    fn fold_ranges(&mut self, last: bool) -> Result<bool> {
        let out = self.names_kept_out();
        let segs = self.segs();
        let np = segs.partition_point(|s| s.level > 0);
        let empty = |i: usize| segs[..np].get(i).is_some_and(|p| p.blob.keys() == 0);
        if np < 2 || !(0..np).any(empty) {
            return Ok(false);
        }
        let under = self.under_pieces();
        let parts: Vec<Fold> = (0..np)
            .map(|i| {
                let beside = empty(i) || empty(i + 1) || (i > 0 && empty(i - 1));
                match empty(i) {
                    _ if !(beside && !under[i] && self.may_join(i, last, &out)) => Fold::Stays,
                    true => Fold::Empty,
                    false => Fold::Takes,
                }
            })
            .collect();
        let (takes, gone) = fold_empty(&parts);
        let stays = segs.iter().enumerate().filter(|(i, _)| !gone.contains(i));
        let highest = stays.filter_map(|(_, s)| Db::name_id(&s.name)).max();
        if gone.is_empty() || self.unnamed_above(highest) {
            return Ok(false);
        }
        let renames = takes
            .into_iter()
            .map(|(i, a, b)| (i, (segs[a].lo.clone(), segs[b].hi.clone())))
            .collect();
        let fold = segs[gone[0]].name.clone();
        let due = self.promotion_due.take();
        let made = self.promote(renames, &gone, (0, 0));
        self.promotion_due = due;
        // One that failed is no settle's to make again in its while.
        for f in self.failing.iter_mut().filter(|f| f.inputs.contains(&fold)) {
            f.join = true;
        }
        Ok(matches!(made?, Promotion::Made))
    }

    /// Whether the directory holds a segment's file of a later id than
    /// `highest` under a name no live segment has, or does not say what it
    /// holds. Asked of the directory and not of what the unlinks answered,
    /// whoever made the file and whoever was to remove it.
    fn unnamed_above(&self, highest: Option<u64>) -> bool {
        // A long name stands in a directory under a shorter one.
        let live: std::collections::HashSet<std::borrow::Cow<'_, str>> = self
            .segs()
            .iter()
            .flat_map(|s| [s.name.as_str().into(), vault::fitted(&s.name)])
            .collect();
        let _io = self.r.unlend();
        vault::names(&self.dir).map_or(true, |names| {
            names.iter().any(|n| {
                segment_id(n).is_some_and(|id| Some(id) > highest) && !live.contains(n.as_str())
            })
        })
    }

    /// What a segment brings to a join, where one is chosen and where it is
    /// begun: its file's bytes, and none where it holds no key, since nothing
    /// of it is written.
    fn join_bytes(&self, s: &Seg) -> Result<u64> {
        match s.blob.keys() {
            0 => Ok(0),
            _ => vault::len(self.dir.join(&s.name)),
        }
    }

    /// The next run's file made, where the writer has reserved its id and
    /// it is not made yet (`Options::run_spare`): the empty file under
    /// the run's temp name, its name behind no sync. Under the slot's
    /// lock, so the writer never makes the file this is making. A file
    /// that cannot be made is no spare, and is not tried again until the
    /// run that would have had it has begun. The id made, for
    /// `run_spare_named`.
    pub(super) fn run_spare_make(&mut self) -> Option<u64> {
        if !self.opts.run_spare {
            return None;
        }
        let mut slot = self.shared.run_spare();
        let RunSpare::Wanted(id) = *slot else {
            return None;
        };
        let tmp = Db::direct_tmp(&self.dir, id);
        let _ = vault::remove_file(&tmp);
        match vault::create(&tmp) {
            Ok(_) => {
                *slot = RunSpare::Made(id);
                Some(id)
            }
            Err(_) => {
                let _ = vault::remove_file(&tmp);
                *slot = RunSpare::Failed(id);
                None
            }
        }
    }

    /// The file `run_spare_make` made is behind a sync of the directory:
    /// ready for a run to begin in with no barrier of its own, unless the
    /// writer has taken it meanwhile, as a file it made itself.
    pub(super) fn run_spare_named(&mut self, made: Option<u64>) {
        let Some(id) = made else {
            return;
        };
        let mut slot = self.shared.run_spare();
        if *slot == RunSpare::Made(id) {
            *slot = RunSpare::Ready(id);
            SealCounts::add(&self.shared.seal_counts.run_spares_made, 1);
        }
    }

    /// The directory synced for a landing's names, and the next run's
    /// file with them (`Options::run_spare`): made just ahead of the sync
    /// and ready once it has returned, so the file's name costs no sync of
    /// its own. Made at the moment the writer took the last one it was a
    /// sync of the directory beside the run's first commits, which wait on
    /// the same journal, and gave back there two thirds of what the file
    /// saved the first.
    pub(super) fn sync_dir_and_spare(&mut self) -> Result<()> {
        let made = self.run_spare_make();
        self.dir_sync()?;
        self.run_spare_synced(made);
        Ok(())
    }

    /// The spare `made` ahead of a sync of the directory that has returned.
    pub(super) fn run_spare_synced(&mut self, made: Option<u64>) {
        // A test's hold between the sync and the slot's step
        // (`Db::hold_spare_named`): the window a run may begin in, taking
        // the file as one it made itself.
        while self.shared.spare_named_hold.load(AtomicOrdering::Acquire) {
            std::thread::park_timeout(std::time::Duration::from_millis(1));
        }
        self.run_spare_named(made);
    }

    /// A store opened has no landing to make its first spare at: made
    /// here, at the segment work's first turn, with a sync of the
    /// directory for it alone (`Options::run_spare`). A sync that fails
    /// leaves no spare and no file, and is kept as any failed sync of the
    /// store's files is (`keep_sync_failure`; `tests/everysync.rs` fails
    /// the sync itself, `tests/runlog.rs` one injected in its place).
    pub(super) fn run_spare_look(&mut self) {
        if !self.opts.run_spare
            || !self
                .shared
                .spare_run_first
                .swap(false, AtomicOrdering::AcqRel)
        {
            return;
        }
        let Some(id) = self.run_spare_make() else {
            return;
        };
        let synced = if self
            .shared
            .fail_spare_sync
            .swap(false, AtomicOrdering::AcqRel)
        {
            // A test's failure of the directory's sync
            // (`Db::fail_next_spare_sync`), left as a real one leaves it.
            self.dir_held().failed_here();
            let e = vault::sync_failed(std::io::Error::other(
                "the directory's sync failed (injected)",
            ));
            self.dir_failed_beside(&e);
            Err(e)
        } else {
            self.dir_sync()
        };
        let Err(e) = synced else {
            self.run_spare_named(Some(id));
            return;
        };
        // The failure kept, before anything else is done about it: this
        // description will not report it again, and the directory's other
        // names are behind no sync of its own that answered since. Kept
        // after the slot said the file was no spare, a commit that began
        // on that word answered `Ok` behind a failure not yet kept.
        self.keep_sync_failure(&e);
        let mut slot = self.shared.run_spare();
        if *slot == RunSpare::Made(id) {
            let _ = vault::remove_file(Db::direct_tmp(&self.dir, id));
            *slot = RunSpare::Failed(id);
        }
    }

    /// The spares the publishes left, unlinked: an inode freed is a
    /// discard round trip here, paid where nobody waits.
    pub(super) fn sweep_spares(&mut self) {
        for p in std::mem::take(&mut self.spares) {
            self.unlink_retired(p);
        }
    }

    /// Whether a refused merge stands (`merges_refused`), its sets read
    /// against the partitions live now: a set with an input no longer live
    /// is one whose inputs changed, and is dropped wherever the list is
    /// read, since a plan that finds nothing to merge never reaches it.
    pub(super) fn refusals_standing(&mut self) -> bool {
        if self.merges_refused.is_empty() {
            return false;
        }
        let live: std::collections::HashSet<String> =
            self.segs().iter().map(|s| s.name.clone()).collect();
        self.merges_refused
            .retain(|r| r.iter().all(|n| live.contains(n)));
        !self.merges_refused.is_empty()
    }

    /// Merge the L0 tail and every partition it overlaps into a new
    /// disjoint set. Inputs stay live until `join_compact` publishes the
    /// outputs, so a reader during the merge sees the old set and a crash
    /// during it leaves the old set.
    ///
    /// `fences: None` is the initial partitioning: everything live, split
    /// into partitions by size. `Some(ranges)` is the incremental merge: a
    /// partition and the pieces aligned to it, rewritten as one partition
    /// with the same fence. The second reads and writes O(range) where the
    /// first is O(store).
    ///
    /// `join` makes the ranges, which lie side by side, one range of the
    /// output, cut again only where it passes a partition's size.
    pub(super) fn start_compact(&mut self, fences: Option<Vec<Fence>>, join: bool) -> Result<()> {
        if !self.compacting.is_empty() {
            let joins =
                self.shared.merge_hold.load(AtomicOrdering::Acquire) & MERGE_HOLD_JOINS != 0;
            // The landing that joins a merge replaces the partitions it
            // rewrote, so the fences planned before it are resolved against
            // the partitions standing after it (`cover_inputs`).
            if joins {
                self.shared
                    .merge_hold
                    .fetch_or(MERGE_HOLD_JOINING, AtomicOrdering::AcqRel);
                // The join waits out a merge the test may hold at its
                // landing, and in a store the tests' crash has ended that
                // merge is parked for good: so is this wait (`Life::held`),
                // which blocked in the join had the crash wait for a
                // thread that could not end.
                // Woken at each merge's end (`Shared::merge_wakers`).
                let shared = self.shared.clone();
                let mut waiting = None;
                loop {
                    if let Some(w) = &waiting {
                        Waiting::arm(w);
                    }
                    if self
                        .compacting
                        .iter()
                        .all(|m| m.ended.load(AtomicOrdering::Acquire))
                    {
                        break;
                    }
                    self.shared.life.held();
                    match &waiting {
                        Some(w) => Waiting::park(w),
                        None => waiting = Some(shared.merge_wakers.enter()),
                    }
                }
                let joined = self.join_compact();
                self.shared
                    .merge_hold
                    .fetch_and(!MERGE_HOLD_JOINING, AtomicOrdering::AcqRel);
                joined?;
            } else {
                // A landing collected here came after the plan that called
                // read its due ranges: they may name a range it just
                // rewrote, and would merge it again ahead of the ranges
                // still waiting. That plan is given up and owed again
                // (`replan_owed`), not acted on.
                let flying = self.compacting.len();
                self.join_finished()?;
                if self.compacting.len() < flying {
                    self.replan_owed = true;
                    return Ok(());
                }
            }
            // Merges still running, as many as may run, or one at all for
            // the first partitioning. Deferring rather than blocking keeps
            // it off the commit path; the range it would have merged waits
            // for the next plan.
            let room = self.merges_room();
            if !self.compacting.is_empty() && (fences.is_none() || self.compacting.len() >= room) {
                return Ok(());
            }
        }
        let mut fences = fences.map(|fs| self.cover_inputs(fs));
        if join {
            fences = fences.map(joined);
        }
        let inputs: Vec<String> = match &fences {
            None => self.live_names(),
            Some(fs) => self
                .segs()
                .iter()
                .filter(|s| {
                    // Everything the output fences will cover: the
                    // partitions being rewritten, and any level-0 segment
                    // whose own range overlaps one of them.
                    !fences_met(fs, &s.lo, &s.hi).is_empty()
                })
                .map(|s| s.name.clone())
                .collect(),
        };
        if inputs.is_empty() {
            return Ok(());
        }
        // A merge over an input a merge's open refused answers that
        // refusal, kept, and reads nothing: a failure is kept, never tried
        // again. Out of line, behind the one test of a list that is empty
        // in every store with no damage.
        if !self.refused.is_empty() {
            self.refused_answer(&inputs)?;
        }
        if !self.failing.is_empty() {
            let failing = self.failing_inputs();
            if inputs.iter().any(|n| failing.contains(n)) {
                return Ok(());
            }
        }
        // A merge over inputs whose merge refused its output meets the
        // same refusal: it is not planned again until they change.
        if self.refusals_standing() {
            let mut asked = inputs.clone();
            asked.sort_unstable();
            if self.merges_refused.contains(&asked) {
                return Ok(());
            }
        }
        // Beside merges in flight, a merge over ranges they hold, or over
        // a piece one of them takes, waits: its partitions are their
        // inputs, which their landings retire, and a piece over both is
        // one output's key on either side. The fences are the resolved
        // ones, so a piece over a held range has grown them into it.
        if self
            .compacting
            .iter()
            .any(|m| m.holds(&inputs, fences.as_deref()))
        {
            return Ok(());
        }
        self.inputs_named_durable()?;
        if self.z_trace {
            // The merge's inputs by level and id, for the controller's trace:
            // a build ahead of a partition a merge then retires is a build
            // for nothing.
            let ids: Vec<String> = inputs
                .iter()
                .map(|n| {
                    format!(
                        "{}{}",
                        if n.starts_with("par-") { "p" } else { "l0:" },
                        Db::name_id(n).unwrap_or(0)
                    )
                })
                .collect();
            eprintln!(
                "zmerge t={:.1} inputs {} [{}] fences {}",
                self.z_epoch.elapsed().as_secs_f64(),
                inputs.len(),
                ids.join(" "),
                fences.as_ref().map_or(0, |f| f.len())
            );
        }
        let pb = self.opts.partition_limit();
        // The inputs' files together, read once for the count of parts and
        // the records cut, and a length that cannot be read answered here:
        // counted as no bytes, it left the cut off and the merge met the
        // writer's refusal.
        // A join's are counted as it was chosen by.
        let among = Among::of(&inputs);
        let bytes = if join {
            let mut taken = self.segs().iter().filter(|s| among.has(&s.name));
            taken.try_fold(0, |sum, s| {
                Ok::<_, std::io::Error>(sum + self.join_bytes(s)?)
            })?
        } else {
            inputs_bytes(&self.dir, &inputs, |p| vault::len(p))?
        };
        let parts = match &fences {
            Some(f) => f.len(),
            None => (bytes as usize).div_ceil(pb).max(1),
        };
        if self.merge_trace {
            let parts_in = inputs.iter().filter(|n| n.starts_with("par-")).count();
            eprintln!(
                "mergetrace start t={:.6} trigger {} chain {} partitions {} pieces {} mb {:.1} fences {} l0 {} inflight {}",
                mono_secs(),
                self.merge_why.0,
                self.merge_why.1,
                parts_in,
                inputs.len() - parts_in,
                bytes as f64 / (1u64 << 20) as f64,
                fences.as_ref().map_or(0, |f| f.len()),
                self.l0_len(),
                self.compacting.len()
            );
        }
        let began = std::time::Instant::now();
        let live_keys: usize = self
            .segs()
            .iter()
            .filter(|s| among.has(&s.name))
            .map(|s| s.blob.keys())
            .sum();
        let per_key = (bytes as f64 / live_keys.max(1) as f64).max(1.0);
        // And no output's records past the key section's limit
        // (`SegmentOptions::max_recs`): a quarter under it, by the inputs'
        // records over the fewest distinct keys the output can hold -- the
        // most keys of one input, or of its partitions together. An output
        // key's record is at most its
        // records in the inputs together, so that is no fewer bytes a key
        // than the output's records take; and it reads the records alone,
        // since a file's own overhead, its head, index and filter, is most
        // of a small partition's bytes, and counted, it cut the partitions
        // smaller at every merge. The same count the slicer cuts by.
        // The partitions among the inputs are disjoint, so their keys
        // together are distinct keys of the output too.
        // Nothing to cut where the inputs' files together, which hold
        // their records, are under the cut: every merge at the suite's
        // sizes, for which the walk over the segments below was 758
        // instructions a landing's merge (`cost`, land).
        let recs_cut = self.opts.segment.max_recs() / 4 * 3;
        let recs_keys = if self.opts.merge_past_recs() || bytes < recs_cut as u64 {
            usize::MAX
        } else {
            let (most_keys, part_keys, recs_bytes) = self
                .segs()
                .iter()
                .filter(|s| among.has(&s.name))
                .fold((0usize, 0usize, 0usize), |(k, p, r), s| {
                    let part = if s.level > 0 { s.blob.keys() } else { 0 };
                    (
                        k.max(s.blob.keys()),
                        p + part,
                        r + s.blob.record_region_bytes(),
                    )
                });
            let distinct = most_keys.max(part_keys).max(1);
            let per_out_key = (recs_bytes as f64 / distinct as f64).max(1.0);
            (recs_cut as f64 / per_out_key) as usize
        };
        // The floor keeps small partitions, whose files are mostly their
        // heads, indexes and filters, from being cut to slivers: a
        // thousand keys, but no more of them than take `PART_FLOOR`, or a
        // range of large values stood at a thousand of them whatever the
        // target, and the merge that writes an output holds its values in
        // memory until it finishes.
        let floor = ((PART_FLOOR as f64 / per_key) as usize).clamp(1, 1_000);
        let max_keys = output_keys(pb, bytes, live_keys)
            .max(floor)
            .min(recs_keys.max(1));
        // A join is of what one output holds, by the count the output is
        // cut at: cut back into as many as it took, it would be due again
        // at its own landing, and the merges of a store at rest never end.
        if join && live_keys > max_keys {
            return Ok(());
        }
        // A merge from every key is cut by its parts alone
        // (`Slicer::finish`), so the limit is held there by their count:
        // parts enough that none holds more keys than a range's slice may.
        // The inputs' keys together are no fewer than the output's. It is
        // the first partitioning's, and the one planned again where the
        // planner's look found no partition and its start then joined the
        // first (`start_compact`), whose inputs are that partition and the
        // pieces since: cut by its bytes alone, that one wrote every key
        // of them as one partition past the limit.
        let parts = match (&fences, recs_keys) {
            (None, usize::MAX) => first_parts(parts, live_keys),
            (None, cut) => first_parts(parts, live_keys).max(live_keys.div_ceil(cut.max(1))),
            _ => parts,
        };
        let end_seq = self.covered_seq;
        // Each output takes its id as it is made (`Emitter::take_id`): the
        // slices of a fence cut by its keys, and the outputs a cut at the
        // key section's limit adds, are not known here.
        // The ids are kept for the removal of what a merge that lands
        // nothing wrote under them (`merge_failed`).
        let cut_on = !self.opts.merge_past_recs();
        let taken = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let job_taken = taken.clone();
        let cut_at = match self.shared.merge_cut_bytes.load(AtomicOrdering::Relaxed) {
            0 => None,
            c => Some(c),
        };
        let dir = self.dir.clone();
        let opts = self.merge_opts();
        let background_io = self.opts.background_io;
        let sync_every = self.opts.seal_sync_every;
        let inline_max = self.opts.inline_bytes;
        let read_ahead = self.merge_window();
        let ahead_shares = self.opts.merge_ahead_shares;
        let zfinish = self.z_finish_plan_repicked();
        let waited = self.flush_waits;
        let job_inputs = inputs.clone();
        let kept_fences = fences.clone();
        let ended = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let end = MergeEnd {
            ended: ended.clone(),
            wake: self.wake.clone(),
            shared: self.shared.clone(),
        };
        let held = self.shared.clone();
        let thread: MergeThread = Box::new(move || {
            // Dropped after the job's return or through its unwind.
            let _end = end;
            // A test's hold before the merge reads anything
            // (`Db::hold_merge_start`): its inputs are named already. In
            // a store that was crashed the hold stands (`Life::held`).
            while held.merge_hold.load(AtomicOrdering::Acquire) & MERGE_HOLD_START != 0 {
                held.life.held_while(|| {
                    held.merge_hold.load(AtomicOrdering::Acquire) & MERGE_HOLD_START != 0
                });
                std::thread::park_timeout(MAINT_LAND_POLL);
            }
            let out = compact_job(MergePlan {
                dir,
                inputs: job_inputs,
                ids: held.clone(),
                taken: job_taken,
                cut_on,
                cut_at,
                end_seq,
                parts,
                fences,
                max_keys,
                opts,
                background_io,
                sync_every,
                inline_max,
                counts: Some(held.clone()),
                read_ahead,
                ahead_shares,
                zfinish,
                waited,
            });
            // A test's hold before the landing (`Db::hold_merge_landing`),
            // the merge's outputs written and their directory fsynced.
            if held.merge_hold.load(AtomicOrdering::Acquire) & MERGE_HOLD_LANDING != 0 {
                held.merge_hold
                    .fetch_or(MERGE_HOLD_WAITING, AtomicOrdering::AcqRel);
                while held.merge_hold.load(AtomicOrdering::Acquire) & MERGE_HOLD_LANDING != 0 {
                    held.life.held_while(|| {
                        held.merge_hold.load(AtomicOrdering::Acquire) & MERGE_HOLD_LANDING != 0
                    });
                    std::thread::park_timeout(MAINT_LAND_POLL);
                }
                held.merge_hold
                    .fetch_and(!MERGE_HOLD_WAITING, AtomicOrdering::AcqRel);
            }
            out
        });
        let handle = match Db::spawn_merge(&self.shared, thread) {
            Ok(h) => h,
            Err(e) => {
                self.merge_unstarted = Some(e);
                return Ok(());
            }
        };
        if !self.compacting.is_empty() {
            SealCounts::add(&self.shared.seal_counts.merges_beside, 1);
        }
        if self.compacting.len() >= self.opts.merge_parallel().max(1) {
            SealCounts::add(&self.shared.seal_counts.merges_quiet, 1);
        }
        self.idle_none = None;
        self.compacting.push(Merging {
            inputs,
            bytes,
            fences: kept_fences,
            handle,
            why: self.merge_why,
            join,
            unasked: self.unasked,
            began,
            taken,
            ended,
        });
        self.z_give_way();
        self.publish_in_merge();
        Ok(())
    }

    /// The merges in flight and their inputs' bytes, published for a
    /// reader of either (`Shared::in_merge`, `Shared::in_merge_bytes`).
    pub(super) fn publish_in_merge(&self) {
        let bytes = self.compacting.iter().map(|m| m.bytes).sum();
        self.shared
            .in_merge_bytes
            .store(bytes, AtomicOrdering::Release);
        self.shared
            .in_merge
            .store(self.compacting.len(), AtomicOrdering::Release);
    }

    /// Every merge in flight collected, oldest first, and the merges what
    /// a drain owed starts at the last landing (`pay_owed`) collected in
    /// turn.
    ///
    /// What each replaced is let go before the next is waited for, or begun:
    /// this operation's pin given up and taken again, as `collect` takes it past
    /// each seal it lands for the readers. Held from the start of a flush or a
    /// settle, it would keep the inputs of every merge, and the blocks of their
    /// files with them, until the call answered. The caller keeps nothing of the
    /// state across it, and the writer, which waits for the answer, is in no
    /// operation (`Db::settle_work`, `Db::flush_drain`).
    pub(super) fn join_compact(&mut self) -> Result<()> {
        loop {
            while !self.compacting.is_empty() {
                self.join_merge(0).inspect_err(|_| self.owed_lost())?;
                self.r.unpinned(|| ());
            }
            if !self.flush_owed {
                return Ok(());
            }
            self.pay_owed()?;
        }
    }

    /// A merge's failure kept where it is an input's refusal as damaged
    /// (`InputDamage`): the store's damage, and the input never merged
    /// again (`refused_answer`).
    #[cold]
    #[inline(never)]
    pub(super) fn keep_refused(&mut self, e: std::io::Error) -> std::io::Error {
        if let Some(d) = InputDamage::of(&e) {
            self.shared.store_checks.keep(d.why.clone());
            self.refused.push((d.name.clone(), d.why.clone()));
        }
        e
    }

    /// The refusal kept for an input among `inputs`, if one is.
    #[cold]
    #[inline(never)]
    pub(super) fn refused_answer(&self, inputs: &[String]) -> Result<()> {
        match self.refused.iter().find(|(n, _)| inputs.contains(n)) {
            Some((_, why)) => Err(err(why)),
            None => Ok(()),
        }
    }

    /// A merge that lands nothing, whatever of it failed before the set
    /// it made was published: what it wrote under the ids it took is
    /// nobody's and is removed, its temp name and the outputs it finished
    /// (`remove_merge_leavings`), and tried again where the system would
    /// not (`unlink_failed`) -- a form file a build started at an
    /// output's finish writes yet goes as the build is taken in
    /// (`z_take_finish_codings`) -- and its inputs are not planned again
    /// as they stand: never where its output was refused
    /// (`merges_refused`) or an input is damaged (`refused`), and after a
    /// while where the failure may pass (`failing`). A failed sync is
    /// kept, and stops the store's merges with the rest. The answer is the
    /// failure.
    #[cold]
    #[inline(never)]
    pub(super) fn merge_failed(
        &mut self,
        mut inputs: Vec<String>,
        taken: &std::sync::Mutex<Vec<u64>>,
        join: bool,
        e: std::io::Error,
    ) -> std::io::Error {
        let stand = {
            let _io = self.r.unlend();
            // Of a merge that panicked as well, which may have held it.
            let taken = taken.lock().unwrap_or_else(|e| e.into_inner());
            let stand = remove_merge_leavings(&self.dir, &taken);
            let unwritten = self.shared.ords.forget_ids(&taken);
            SealCounts::add(&self.shared.seal_counts.ords_unwritten, unwritten);
            stand
        };
        for (path, e) in stand {
            self.unlink_failed(path, &e);
        }
        if is_recs_refusal(&e) {
            inputs.sort_unstable();
            self.merges_refused.push(inputs);
        } else if InputDamage::of(&e).is_none() && !vault::is_sync_failure(&e) {
            self.not_yet_again(inputs, join);
        }
        self.keep_refused(e)
    }

    /// `inputs`, whose merge or promotion failed for what may pass, kept
    /// out of the plans for a while (`failing`).
    pub(super) fn not_yet_again(&mut self, inputs: Vec<String>, join: bool) {
        let mut span = MERGE_RETRY_FIRST;
        self.failing.retain(|f| {
            let met = f.inputs.iter().any(|n| inputs.contains(n));
            if met {
                span = span.max((f.span * 2).min(MERGE_RETRY_MOST));
            }
            !met
        });
        self.failing.push(FailedMerge {
            inputs,
            join,
            until: std::time::Instant::now() + span,
            span,
        });
    }

    /// A promotion of `inputs` that failed before its publish, put back:
    /// they are kept out of the plans as a failed merge's are, a damaged
    /// one for good (`refused`), whose refusal the plans answer, and the
    /// rest for a while (`failing`), the failure answered once
    /// (`promotion_due`), or where it wanted room counted and told to who
    /// waits, as a merge's is (`join_merge`): an error here ends the plan
    /// that meets it, with the ranges beside not merged. A failed sync is
    /// one.
    #[cold]
    #[inline(never)]
    pub(super) fn promotion_failed(
        &mut self,
        inputs: Vec<String>,
        e: std::io::Error,
    ) -> Result<()> {
        if vault::is_sync_failure(&e) {
            return Err(e);
        }
        if InputDamage::of(&e).is_some() {
            self.keep_refused(e);
            return Ok(());
        }
        self.not_yet_again(inputs, false);
        let no_room = no_room(&e);
        if let Some(code) = no_room {
            self.shared.put_off(code);
        }
        if no_room.is_none() || self.waited_for {
            self.promotion_due.get_or_insert(e);
        }
        Ok(())
    }

    /// The segments no merge and no promotion may take now: the damaged
    /// (`refused`) and those of a failure a while ago (`failing`).
    #[inline]
    pub(super) fn names_kept_out(&mut self) -> std::collections::HashSet<String> {
        if self.refused.is_empty() && self.failing.is_empty() {
            return Default::default();
        }
        let mut out = self.failing_inputs();
        out.extend(self.refused.iter().map(|(n, _)| n.clone()));
        out
    }

    /// Whether a merge of the whole store, as every merge is before the
    /// first partitioning, is refused for a damaged input: told as a
    /// range's is, at a seal's landing and not at the plans the reads make
    /// (`refused_due`).
    #[inline]
    pub(super) fn whole_refused(&mut self) -> bool {
        if self.refused.is_empty() {
            return false;
        }
        let refused = self.refused_answer(&self.live_names()).err();
        let some = refused.is_some();
        if some {
            self.refused_due = refused;
        }
        some
    }

    /// The inputs of the merges that failed and are not planned again yet
    /// (`failing`). A failed merge an input of which is gone is another
    /// merge now, and is dropped.
    #[cold]
    #[inline(never)]
    pub(super) fn failing_inputs(&mut self) -> std::collections::HashSet<String> {
        let live: std::collections::HashSet<String> = self.live_names().into_iter().collect();
        self.failing
            .retain(|f| f.inputs.iter().all(|n| live.contains(n)));
        let now = std::time::Instant::now();
        #[cfg(test)]
        let now = match self.shared.failing_stays.load(AtomicOrdering::Acquire) {
            true => self.failing.iter().map(|f| f.until).min().unwrap_or(now) - MERGE_RETRY_FIRST,
            false => now,
        };
        self.failing
            .iter()
            .filter(|f| f.until > now)
            .flat_map(|f| f.inputs.iter().cloned())
            .collect()
    }

    /// The merges and the promotions that failed for what may pass due
    /// again at once: a flush is asked for them, and answers what it meets
    /// itself.
    pub(super) fn retry_failing(&mut self) {
        self.promotion_due = None;
        self.end_the_wait();
    }

    /// The while a failed merge or promotion is kept out of the plans for
    /// ended now (`failing`), and a failure not yet answered left to be.
    pub(super) fn end_the_wait(&mut self) {
        let now = std::time::Instant::now();
        for f in &mut self.failing {
            f.until = now;
        }
    }

    /// The joins and folds that failed, by their inputs, and until when each
    /// is kept out: taken before `end_the_wait`, for `joins_wait_on`.
    pub(super) fn joins_waiting(&self) -> Vec<(Vec<String>, std::time::Instant)> {
        let joins = self.failing.iter().filter(|f| f.join);
        joins.map(|f| (f.inputs.clone(), f.until)).collect()
    }

    /// The joins and folds of `waits` that still stand kept out as they were:
    /// a settle ends every wait for the merges it owes, which may take the
    /// same inputs, and asks for none of these.
    pub(super) fn joins_wait_on(&mut self, waits: Vec<(Vec<String>, std::time::Instant)>) {
        for (inputs, until) in waits {
            for f in self.failing.iter_mut().filter(|f| f.join) {
                if f.inputs == inputs {
                    f.until = f.until.max(until);
                }
            }
        }
    }

    /// What a plan may merge of `due`, the ranges due at `threshold`
    /// (`merge_due`): `due` itself in a store no merge of which failed.
    #[inline]
    pub(super) fn past_kept_out(
        &mut self,
        due: Vec<Fence>,
        threshold: usize,
        every: bool,
    ) -> (Vec<Fence>, Option<std::io::Error>) {
        if self.refused.is_empty() && self.failing.is_empty() {
            return (due, None);
        }
        self.beside_kept_out(due, threshold, every)
    }

    /// `past_kept_out` where a merge failed: the ranges due beside those
    /// that hold a segment no merge may take now, a damaged input
    /// (`refused`) or one of a merge that failed a while ago (`failing`),
    /// and the kept refusal where one of `due` holds a damaged input. A
    /// range kept out keeps out every range a piece over it is over, as a
    /// merge takes them (`cover_inputs`), and the ranges beside are asked
    /// again and not only left in `due`, which names the ranges of one
    /// wide piece where there is any. Left in the plan, a range that holds
    /// a damaged input is the one with the most pieces, since it is never
    /// merged, and every plan took it and started nothing.
    #[cold]
    #[inline(never)]
    pub(super) fn beside_kept_out(
        &mut self,
        due: Vec<Fence>,
        threshold: usize,
        every: bool,
    ) -> (Vec<Fence>, Option<std::io::Error>) {
        let failing = self.failing_inputs();
        let mut out: Vec<Fence> = Vec::new();
        let mut why = None;
        for i in 0..self.segs().len() {
            let name = self.segs()[i].name.clone();
            let f = (self.segs()[i].lo.clone(), self.segs()[i].hi.clone());
            if let Some((_, w)) = self.refused.iter().find(|(n, _)| *n == name) {
                if why.is_none() && due.iter().any(|d| fences_overlap(&d.0, &d.1, &f.0, &f.1)) {
                    why = Some(err(w));
                }
                out.push(f);
            } else if failing.contains(&name) {
                out.push(f);
            }
        }
        if out.is_empty() {
            return (due, None);
        }
        out = self.cover_inputs(out);
        // Nor a range a merge in flight holds, as the plan leaves it out.
        // Each is a merge's own fences, disjoint and in key order.
        let merging = self.compacting.iter().filter_map(|m| m.fences.as_deref());
        let held: Vec<&[Fence]> = merging.chain([&out[..]]).collect();
        let parts: Vec<std::sync::Arc<Seg>> = self
            .segs()
            .iter()
            .filter(|s| s.level > 0)
            .filter(|p| held.iter().all(|h| fences_met(h, &p.lo, &p.hi).is_empty()))
            .cloned()
            .collect();
        (self.merge_due_in(&parts, threshold, every), why)
    }

    /// The merges in flight that have finished collected, oldest first,
    /// and the rest left running.
    pub(super) fn join_finished(&mut self) -> Result<()> {
        while let Some(i) = self.compacting.iter().position(|m| m.handle.is_finished()) {
            self.join_merge(i).inspect_err(|_| self.owed_lost())?;
        }
        self.pay_owed()
    }

    /// A landing failed: with nothing left in flight, what a drain owed
    /// goes with it (`flush_owed`), never left with no merge to pay it.
    #[cold]
    pub(super) fn owed_lost(&mut self) {
        if self.compacting.is_empty() {
            self.flush_owed = false;
        }
    }

    /// What a drain left owed while merges ran (`flush_owed`), scheduled
    /// once the last of them has landed.
    pub(super) fn pay_owed(&mut self) -> Result<()> {
        if !(self.flush_owed && self.compacting.is_empty()) {
            return Ok(());
        }
        self.flush_owed = false;
        SealCounts::add(&self.shared.seal_counts.flush_owed_paid, 1);
        self.flush_schedule()
    }

    /// Whether a merge in flight has finished and waits to be landed.
    pub(super) fn merge_finished(&self) -> bool {
        self.compacting.iter().any(|m| m.handle.is_finished())
    }

    /// Collect merge `i`: swap its outputs in, name them in the manifest --
    /// the atomic instant -- and only then delete the inputs. The merges
    /// still in flight hold none of its inputs, so the set it publishes
    /// keeps theirs live for their own landings.
    pub(super) fn join_merge(&mut self, i: usize) -> Result<()> {
        #[cfg(test)]
        self.shared.joins_begun.fetch_add(1, AtomicOrdering::AcqRel);
        let Merging {
            inputs,
            handle,
            began,
            why,
            taken,
            join,
            unasked,
            ..
        } = self.compacting.remove(i);
        self.idle_none = None;
        // A join, which is nobody's, says nothing of who asked.
        self.landed_unasked &= unasked || join;
        self.z_cancel_inputs(&inputs);
        // The plan this landing is owed, marked before the merge is
        // counted out: a writer that waits on the merges for the pieces
        // and finds none in flight reads the mark (`Db::pieces_past`), as
        // it does after a seal's landing (`publish_segs_with`). Answered
        // by the plan, or where the turn that landed it ends with none
        // made (`collect`, the loop's jobs).
        if let (true, Some(room)) = (self.wake.is_some(), &self.shared.table_pool.2) {
            room.plan_owed.store(true, AtomicOrdering::Release);
        }
        self.publish_in_merge();
        if self.compacting.is_empty() {
            self.flush_merge = false;
        }
        let t = std::time::Instant::now();
        let ran = self.r.unlent(|| thread_joined("joins a merge", handle));
        let panicked = ran.is_err();
        let ran = ran.unwrap_or_else(|_| Err(std::io::Error::other("compaction thread panicked")));
        let merged = match self.merged_set(ran, &inputs, began, why) {
            Ok(merged) => merged,
            Err(e) => {
                for seg in self.segs() {
                    seg.left.store(false, AtomicOrdering::Relaxed);
                }
                let no_room = no_room(&e);
                if let Some(code) = no_room {
                    self.shared.put_off(code);
                }
                let quiet = join || unasked || (no_room.is_some() && !self.waited_for);
                let e = self.merge_failed(inputs, &taken, join, e);
                // A merge nobody asked for answers nobody: a join
                // (`join_ranges`), one an open began (`unasked`), or one
                // no call waits for that wanted room (`waited_for`).
                if quiet && !vault::is_sync_failure(&e) && !panicked {
                    return Ok(());
                }
                return Err(e);
            }
        };
        debug_assert!(
            !join || merged.len() < self.segs().len(),
            "a join of {} partitions left as many",
            inputs.len()
        );
        // Before the publish wakes a writer that waits: what it owes is
        // taken from this merge too.
        if let Some(room) = &self.shared.table_pool.2 {
            let pieces = inputs.iter().filter(|n| !n.starts_with("par-")).count();
            if pieces > 0 {
                room.merged(pieces as u64, began.elapsed().as_nanos() as u64);
            }
        }
        self.publish_segs(merged);
        self.publish()?;
        self.shared
            .merge_put_off_for
            .store(0, AtomicOrdering::Relaxed);
        // The outputs' files built at their finish
        // (`Options::zpages_build_at_finish`) may cover the keys the attach
        // needs: the reading that refused it is dropped where they do.
        self.z_prebuilt_landed();
        self.retire_segs(&inputs);
        SealCounts::add(&self.shared.seal_counts.merges, 1);
        self.shared
            .seal_counts
            .merge_ns
            .fetch_add(t.elapsed().as_nanos() as u64, AtomicOrdering::Relaxed);
        Ok(())
    }

    /// The live set with the outputs of the merge that `ran` in its
    /// inputs' place, each opened, up to its publish.
    #[inline(always)]
    pub(super) fn merged_set(
        &mut self,
        ran: Result<MergeOut>,
        inputs: &[String],
        began: std::time::Instant,
        why: (usize, bool),
    ) -> Result<Vec<std::sync::Arc<Seg>>> {
        let MergeOut {
            names: outputs,
            kept_keys,
        } = ran?;
        if self.merge_trace {
            let bytes: u64 = outputs
                .iter()
                .filter_map(|n| vault::len(self.dir.join(n)).ok())
                .sum();
            eprintln!(
                "mergetrace land t={:.6} ran_ms {:.1} outputs {} mb {:.1} inflight {} trigger {} chain {}",
                mono_secs(),
                began.elapsed().as_secs_f64() * 1e3,
                outputs.len(),
                bytes as f64 / (1u64 << 20) as f64,
                self.compacting.len(),
                why.0,
                why.1
            );
        }
        let among = Among::of(inputs);
        let kept: Vec<std::sync::Arc<Seg>> = self
            .segs()
            .iter()
            .filter(|seg| {
                let leaves = among.has(&seg.name);
                // Not to one that stays, whose line the readers read.
                if leaves {
                    seg.left.store(true, AtomicOrdering::Relaxed);
                }
                !leaves
            })
            .cloned()
            .collect();
        let mut merged = Vec::with_capacity(outputs.len() + kept.len());
        let mut kept_seqs = 0u64;
        // Of the outputs, in their order (`MergeOut`).
        let mut kept_keys = kept_keys.iter().peekable();
        for name in &outputs {
            let keeps_keys = kept_keys.next_if(|n| *n == name).is_some();
            let random = self.opens_random();
            let mut out = Seg::open(
                self.shared.home(&self.dir),
                name,
                random,
                self.opts.read_advice != ReadAdvice::Normal,
                self.opts.segment.checksums,
                // Verified whole at its landing, whatever the store does at
                // its own open: a file no open of this store's has read, and
                // the landing is the segment work's, off every read's path.
                // Left to its reads under `AtFirstRead`, the hashing moved
                // into the passes that first read the outputs: the scan after
                // the load at 0.53x and the point reads a tenth slower, four
                // reps of four (`pair.sh supdb supdb-keyfirstread 3000000
                // --reps 4`, at `7f08d09`).
                KeyCheck::AtOpen,
                &self.shared.store_checks,
            )?;
            self.count_install(&out);
            // Of the partitions it was written from the output keeps no
            // form file and nothing decided of one (`Seg::take_over`): it is
            // another file, of other records, whose build is its own to
            // make, decline or fail. What it may keep is the identity of
            // the keys.
            // The key sequence of the partition this output rewrote, where
            // the merge wrote it no key that partition did not hold and it
            // holds as many: within one partition's fences every key a
            // partition held was that partition's, so the output's keys are
            // among its keys, and as many of them are all of them
            // (`Options::identity_by_keys`). The partition at the output's
            // fences is the one it rewrote, the partitions tiling the keys;
            // a piece cut at the same fences is not a partition.
            if self.opts.identity_by_keys && keeps_keys {
                let segs = self.segs();
                let parts = &segs[..segs.partition_point(|s| s.level > 0)];
                let rewrote = part_at(parts, &out.lo, &out.hi).map(|i| &parts[i]);
                if let Some(a) = rewrote.filter(|a| a.blob.keys() == out.blob.keys()) {
                    out.keyseq = a.keyseq;
                    kept_seqs += 1;
                }
            }
            merged.push(std::sync::Arc::new(out));
        }
        if kept_seqs > 0 {
            SealCounts::add(&self.shared.seal_counts.keyseqs_kept, kept_seqs);
        }
        // Partitions first (older, disjoint), then whatever L0 arrived
        // while the merge ran, oldest to newest.
        merged.extend(kept);
        self.rank_before_publish(&mut merged)?;
        Ok(merged)
    }
}

impl Db {
    /// `Shared::own_bytes` as the store closes, with the memos of the
    /// handles that went since the last look, which no cache's count has.
    pub(super) fn own_at_close(&self) -> usize {
        let trim = self.shared.trim.lock().unwrap_or_else(|e| e.into_inner());
        self.shared.own_bytes()
            + trim.memos_left()
            + self.shared.memos_freed.load(AtomicOrdering::Relaxed)
    }
}

/// Dropping a `Db` without `close` commits nothing more: what is staged
/// is lost, what is committed stays where its policy put it, and under
/// `SyncPolicy::Explicit` what the log holds goes to its file, unsynced.
/// The store's threads, the seal's and the segment work's among them, are
/// joined before the drop returns, so nothing of the store writes the
/// directory under whoever opens it next. The one that gives a cipher's
/// cache back writes nothing, and runs on where a handle outlives the
/// store, until the last goes (`Pager::leave`). A store left as a crash leaves
/// it is `Db::crash`'s.
impl Drop for Db {
    fn drop(&mut self) {
        if self.shared.forked.here() {
            return self.drop_in_child();
        }
        let _op = self.op();
        self.end_writes();
        // A test's holds on the seal thread, on the form's builder and its
        // sampler's and rewarm's threads, on the
        // upkeep thread, on a landing's swap or a look, and on the merges
        // are lifted: the close joins the threads they hold, and a test
        // that failed under a hold hung here in the builder's join before
        // the second was, and in the upkeep thread's before the third and
        // fourth were.
        self.shared.seal_hold.store(0, AtomicOrdering::Release);
        self.shared.merge_hold.store(0, AtomicOrdering::Release);
        self.shared.zbuild_hold.store(0, AtomicOrdering::Release);
        self.shared.zthread_hold.store(0, AtomicOrdering::Release);
        self.shared.upkeep_hold_at.store(0, AtomicOrdering::Release);
        self.shared.kept_hold.store(0, AtomicOrdering::Release);
        self.shared
            .spare_named_hold
            .store(false, AtomicOrdering::Release);
        // A panic either thread unwound with is raised once everything
        // below is joined and closed: raised here, it left the segment
        // work writing the directory of a store whose lock was given up.
        let upkeeps = self.stop_upkeep();
        self.stop_trimmer();
        self.trim_at_close.own = self.own_at_close();
        let ahead = self.fs().ahead.borrow_mut().take();
        let builders = ahead.and_then(|a| self.end_builder(a));
        // The segment work's stop joins every seal and merge in flight,
        // which run to their end, and this operation is pinned across it:
        // a wait, with nothing of the store's files lent to this thread
        // (`Reader::unlent`). Left as a reader's pin it kept the store's
        // cache under a cipher from giving anything back for as long as
        // the merges ran, while they read their inputs into it a breath
        // at a time (`pager::Hold::rest`): a store of five million keys
        // under a bound of 640 MiB, dropped with two merges running, sat
        // at its group's limit for seven seconds and was killed there.
        match &mut self.maint {
            MaintHome::Here(m) => {
                // What the stop reads of the store it reads inside an
                // operation of the segment work's own (`Maint::stop`).
                let _waits = self.r.unlend();
                m.stop()
            }
            MaintHome::Away(a) => {
                self.r
                    .shared
                    .maint_stop
                    .store(true, AtomicOrdering::Release);
                drop(a.tx.take());
                if let Some(t) = &a.thread {
                    t.unpark();
                }
                if let Some(h) = a.handle.take() {
                    let _ = self.r.unlent(|| thread_joined("joins the segment work", h));
                }
            }
        }
        // A store closed leaves no file made ahead for a run
        // (`Options::run_spare`): behind the join above, after which no
        // turn of the segment work can offer one.
        if self.shared.spare_run_off.load(AtomicOrdering::Acquire) {
            let was = std::mem::replace(&mut *self.shared.run_spare(), RunSpare::Off);
            if let RunSpare::Ready(id) | RunSpare::Made(id) = was {
                let _ = vault::remove_file(Db::direct_tmp(&self.dir, id));
            }
        }
        // Behind the segment work's last landing: what the log still
        // holds that a durable segment covers is dropped here, and the
        // rest goes to the file as the log itself drops
        // (`SyncPolicy::Explicit`), so a store flushed and closed writes
        // none of what its flush made durable.
        self.log_trim();
        // And what an open run's commits left for a whole piece goes to the
        // run's file (`Options::held_runs_whole`), behind a kept failure too.
        let _ = self.run_tail_out();
        // The guards of this store's names are its files' now: the next
        // open finds them beside their files and keeps them again.
        vault::forget_guards(&self.dir);
        if let Some(p) = upkeeps.or(builders) {
            // Not from a drop made by another panic, where a second aborts.
            if !std::thread::panicking() {
                std::panic::resume_unwind(p);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::first_parts;

    #[test]
    fn the_first_partitions_are_as_many_as_asked_up_to_one_a_thousand_keys() {
        assert_eq!(first_parts(1, 0), 1);
        assert_eq!(first_parts(4096, 10), 4096);
        assert_eq!(first_parts(4097, 4_096_999), 4096);
        assert_eq!(first_parts(9000, 5_000_000), 5000);
        assert_eq!(first_parts(4999, 5_000_000), 4999);
    }
}

#[cfg(test)]
mod join_runs {
    use super::*;

    /// The run is the longest that holds four times its largest under the
    /// cap, and never crosses a partition that may not be joined.
    #[test]
    fn a_join_takes_the_longest_run_of_like_sizes() {
        let run = |s: &[i64], cap| {
            let s: Vec<Option<u64>> = s.iter().map(|&n| u64::try_from(n).ok()).collect();
            join_run(&s, cap, u64::MAX)
        };
        assert_eq!(run(&[], 100), None);
        assert_eq!(run(&[1, 1, 1], 100), None);
        assert_eq!(run(&[1, 1, 1, 1], 100), Some(0..4));
        assert_eq!(run(&[1, 1, 1, 1], 3), None);
        assert_eq!(run(&[9, 1, 1, 1, 1, 9], 100), Some(1..5));
        assert_eq!(run(&[4, 4, 4, 1, 1, 2], 100), Some(0..6));
        assert_eq!(run(&[1, 1, -1, 1, 1], 100), None);
        assert_eq!(run(&[-1, 5, 5, 5, 5, 0], 100), Some(1..6));
        // Appended one at a time, joined whenever one may be: the count
        // stays a few for each step in size.
        let mut sizes: Vec<Option<u64>> = Vec::new();
        let (mut most, mut written) = (0, 0);
        for _ in 0..10_000 {
            sizes.push(Some(1));
            while let Some(r) = join_run(&sizes, u64::MAX, u64::MAX) {
                let sum: u64 = sizes[r.clone()].iter().flatten().sum();
                written += sum;
                sizes.splice(r, [Some(sum)]);
            }
            most = most.max(sizes.len());
        }
        assert!(most <= 24, "{most} partitions");
        assert!(written <= 7 * 10_000, "{written} written");
    }

    /// What a landing finds to join is what a plain look finds, every piece
    /// asked of every partition: over drawn stores, of partitions empty,
    /// under the bound, at it and over it, in memory and in their files, some
    /// kept out, under pieces cut at the partitions' fences and at others.
    #[test]
    fn what_may_be_joined_is_what_a_plain_look_finds() {
        const SMALL: u64 = 100;
        let mut x = 0x9e37_79b9_7f4a_7c15u64;
        let mut below = |n: u64| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x % n
        };
        let (mut met, mut none, mut at, mut wide) = (0, 0, 0, 0);
        for round in 0..20_000 {
            let n = below(9) as usize;
            // Partition `i` is from key 2i to 2i + 2, the ends open.
            let cut = |k: usize| vec![b'a' + k as u8];
            let range = |a: usize, b: usize| -> Fence {
                let lo = if a == 0 { Vec::new() } else { cut(a) };
                (lo, (b < 2 * n).then(|| cut(b)))
            };
            let parts: Vec<Fence> = (0..n).map(|i| range(2 * i, 2 * i + 2)).collect();
            let sizes = [0, 1, 50, SMALL - 1, SMALL, SMALL + 1];
            let mut drawn = || match below(8) {
                0 => None,
                d => sizes.get(d as usize - 1).copied().or(Some(1)),
            };
            let held: Vec<Option<u64>> = (0..n).map(|_| drawn()).collect();
            let file: Vec<Option<u64>> = (0..n).map(|_| drawn()).collect();
            let mut pieces: Vec<Fence> = Vec::new();
            for _ in 0..below(3) * u64::from(n > 0) {
                let a = below(2 * n as u64) as usize;
                let b = a + 1 + below((2 * n - a) as u64) as usize;
                wide += usize::from(b - a > 2);
                pieces.push(range(a, b));
            }
            let pick = |i: usize| {
                let (h, p) = (held[i]?, &parts[i]);
                let over = |s: &Fence| fences_overlap(&s.0, &s.1, &p.0, &p.1);
                if pieces.iter().any(over) || (h != 0 && h >= SMALL) {
                    return None;
                }
                match h {
                    0 => Some(0),
                    _ => file[i].filter(|&b| b < SMALL).map(|b| b.max(1)),
                }
            };
            let plain: Vec<Option<u64>> = (0..n).map(pick).collect();
            // One with no neighbour to join is as one that may not be.
            let paired = |s: &[Option<u64>]| -> Vec<Option<u64>> {
                let is = |i: usize| s.get(i).is_some_and(|b| b.is_some());
                let keep = |i: usize| s[i].filter(|_| is(i + 1) || (i > 0 && is(i - 1)));
                (0..s.len()).map(keep).collect()
            };
            let index = |p: &Fence| parts.iter().position(|q| q == p).unwrap();
            let over = pieces.iter().map(|s| (s.0.as_slice(), &s.1));
            let bytes = |p: &Fence| held[index(p)].unwrap_or(0);
            let free = |i: usize, _: &Fence| held[i].is_some();
            let mut got = join_sizes(&parts, over, SMALL, bytes, free, |p| file[index(p)]);
            if got.is_empty() {
                none += 1;
                got.resize(n, None);
            }
            let plain = paired(&plain);
            assert_eq!(
                paired(&got),
                plain,
                "round {round}: {held:?} in memory, {file:?} in files, under {pieces:?}"
            );
            met += usize::from(plain.iter().any(|s| s.is_some()));
            at += usize::from(held.contains(&Some(SMALL)));
        }
        let counts = [met, none, at, wide];
        assert!(counts.iter().all(|&c| c > 1_000), "premise: {counts:?}");
    }

    /// An output takes every key of inputs that are no more than its bytes,
    /// to the byte: a join chosen by `join_run` under that cap is begun.
    #[test]
    fn an_output_takes_every_key_of_inputs_of_its_bytes() {
        for keys in 1..20_000usize {
            for pb in [64 << 10, 1 << 20, 3_333_333] {
                for bytes in [pb - 1, pb] {
                    let held = output_keys(pb, bytes as u64, keys);
                    assert!(
                        held >= keys,
                        "{held} of {keys} keys in {bytes} bytes of {pb}"
                    );
                }
                assert!(output_keys(pb, 2 * pb as u64, keys) < keys.max(2));
            }
        }
    }

    /// A join takes no more partitions than its mappings may be, and the
    /// joins of a store of many tiny ones still leave few.
    #[test]
    fn a_join_takes_no_more_partitions_than_a_bound() {
        let mut sizes = vec![Some(4_500); 20_000];
        let mut joins = 0;
        while let Some(r) = join_run(&sizes, 64 << 20, u64::MAX) {
            assert!(r.len() <= 1_024, "{} partitions in one join", r.len());
            let sum: u64 = sizes[r.clone()].iter().flatten().sum();
            sizes.splice(r, [Some(sum)]);
            joins += 1;
        }
        assert!(sizes.len() <= 24, "{} partitions left", sizes.len());
        assert!(joins <= 40, "{joins} joins");
    }

    /// Ascending loads of one flush size and of several, by the rule alone:
    /// the partitions stay within what a store keeps past those its bytes
    /// fill, or half fill where no two sizes make a full one, and the joins
    /// the count asks for write a byte less than once.
    #[test]
    fn the_count_follows_the_bytes_whatever_a_flush_holds() {
        const KEEPS: u64 = 64;
        const TARGET: u64 = 64 << 10;
        const MOST: u64 = 32 << 10;
        let mixed = |n: u64| 256 + (n.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 40) % (24 << 10);
        let pairs = |n: u64| [30 << 10, 3 << 10][n as usize % 2];
        let loads: [&dyn Fn(u64) -> u64; 6] = [
            &|_| 4 << 10,
            &|_| 6 << 10,
            &|_| 16 << 10,
            &|_| 31 << 10,
            &pairs,
            &mixed,
        ];
        for (load, flush) in loads.iter().enumerate() {
            let (mut parts, mut held, mut written) = (Vec::new(), 0u64, 0u64);
            for n in 0.. {
                parts.push(flush(n));
                held += flush(n);
                loop {
                    let (small, over) = join_small(held, parts.len(), TARGET, MOST, KEEPS);
                    let last = parts.len() - 1;
                    let sizes: Vec<Option<u64>> = (parts.iter().enumerate())
                        .map(|(i, &b)| (i < last && b < small).then_some(b))
                        .collect();
                    let fills = if over { TARGET / 2 } else { u64::MAX };
                    let Some(run) = join_run(&sizes, TARGET, fills) else {
                        break;
                    };
                    let sum: u64 = parts[run.clone()].iter().sum();
                    written += sum;
                    parts.splice(run, [sum]);
                }
                if held > 8 * KEEPS * TARGET {
                    break;
                }
            }
            let filled = if load < 4 { 1 } else { 2 };
            let bound = KEEPS + filled * held / TARGET;
            let count = parts.len() as u64;
            assert!(
                count <= bound + 1,
                "load {load}: {count} partitions, {bound}"
            );
            assert!(count >= KEEPS, "load {load}: {count} partitions");
            assert!(written < held, "load {load}: {written} written of {held}");
        }
        // Under the count, tables an eighth full are joined by nothing.
        assert_eq!(
            join_small(64 * MOST, 64, TARGET, MOST, KEEPS),
            (MOST / 8, false)
        );
    }

    /// Sizes no stretch of which holds four times its largest are left at
    /// sixteen and joined at seventeen, as far as the cap lets one join go,
    /// and a partition that may not be joined ends the count.
    #[test]
    fn a_run_past_sixteen_is_joined_whatever_its_sizes() {
        // 1 3 1 9 1 3 1 27 ...: the power of three in `i`.
        let sizes = |n: u64| -> Vec<Option<u64>> {
            let three = |i: u64| 3u64.pow(i.trailing_zeros());
            (1..=n).map(|i| Some(three(i))).collect()
        };
        assert_eq!(join_run(&sizes(16), u64::MAX, u64::MAX), None);
        assert_eq!(join_run(&sizes(17), u64::MAX, u64::MAX), Some(0..17));
        assert_eq!(join_run(&sizes(17), 80, u64::MAX), Some(0..15));
        let mut parted = sizes(31);
        parted[15] = None;
        assert_eq!(join_run(&parted, u64::MAX, u64::MAX), None);
        let mut beside = sizes(20);
        beside.insert(0, None);
        beside.insert(0, Some(1));
        assert_eq!(join_run(&beside, u64::MAX, u64::MAX), Some(2..22));
    }

    /// The run is the one a walk from every start finds, and is found among
    /// two hundred thousand partitions of no key in a walk or two of them.
    #[test]
    fn a_run_among_empty_partitions_is_the_longest_and_found_in_a_walk() {
        let slow = |sizes: &[Option<u64>], cap: u64| {
            let (mut best, mut long) = (None, None);
            // The longest first, and of those the lowest.
            for n in (2..=sizes.len()).rev() {
                for i in 0..=sizes.len() - n {
                    let Some(w) = sizes[i..i + n]
                        .iter()
                        .copied()
                        .collect::<Option<Vec<u64>>>()
                    else {
                        continue;
                    };
                    let sum: u64 = w.iter().sum();
                    if sum > cap {
                        continue;
                    }
                    if sum >= JOIN_FAN * w.iter().max().unwrap() {
                        best = best.or(Some(i..i + n));
                    }
                    let left = sizes[..i].iter().rev().take_while(|s| s.is_some()).count();
                    let right = sizes[i..].iter().take_while(|s| s.is_some()).count();
                    if left + right > JOIN_RUN_MOST {
                        long = long.or(Some(i..i + n));
                    }
                }
            }
            best.or(long)
        };
        let (mut runs, mut longs) = (0, 0);
        for ahead in [0, 13] {
            for code in 0..4usize.pow(6) {
                let mut sizes: Vec<Option<u64>> =
                    (0..ahead).map(|i: u32| Some(3 << (2 * i))).collect();
                sizes.extend(
                    (0..6).map(|i| [None, Some(0), Some(1), Some(3)][code / 4usize.pow(i) % 4]),
                );
                for cap in [0, 4, u64::MAX] {
                    let run = join_run(&sizes, cap, u64::MAX);
                    assert_eq!(run, slow(&sizes, cap), "{sizes:?} under {cap}");
                    runs += usize::from(run.is_some());
                    longs += usize::from(run.is_some_and(|r| r.len() > JOIN_RUN_MOST));
                }
            }
        }
        assert!(runs > 1000 && longs > 100, "{runs} runs, {longs} long");
        const N: usize = 200_000;
        let mut sizes = vec![Some(0); N];
        sizes[N / 2] = Some(1);
        let t = std::time::Instant::now();
        assert_eq!(join_run(&sizes, 100, u64::MAX), Some(0..JOIN_MOST));
        assert!(t.elapsed().as_secs() < 5, "{:?}", t.elapsed());
    }

    /// Every row of up to eight partitions: what is left covers the ranges
    /// there were with no gap and no overlap, only empty partitions go, one
    /// that stays keeps its range, and no empty one that may go is left
    /// beside one that may take its range, or beside another such.
    #[test]
    fn empty_ranges_go_to_a_neighbour_and_the_rest_still_tile() {
        let mut folded = 0;
        for n in 1..=8usize {
            for code in 0..3usize.pow(n as u32) {
                let parts: Vec<Fold> = (0..n)
                    .map(|i| {
                        [Fold::Empty, Fold::Takes, Fold::Stays][code / 3usize.pow(i as u32) % 3]
                    })
                    .collect();
                let (takes, gone) = fold_empty(&parts);
                folded += usize::from(!gone.is_empty());
                assert_eq!(takes.is_empty(), gone.is_empty(), "{parts:?}");
                assert!(gone.windows(2).all(|w| w[0] < w[1]), "{parts:?}");
                assert!(gone.iter().all(|&g| parts[g] == Fold::Empty), "{parts:?}");
                let mut next = 0;
                let mut left = Vec::new();
                for i in (0..n).filter(|i| !gone.contains(i)) {
                    let mut of = takes.iter().filter(|t| t.0 == i);
                    let &(_, a, b) = of.next().unwrap_or(&(i, i, i));
                    assert!(of.next().is_none(), "{parts:?}: {i} takes twice");
                    assert!((a, b) == (i, i) || parts[i] != Fold::Stays, "{parts:?}");
                    assert_eq!(a, next, "{parts:?}: a gap or an overlap below {i}");
                    assert!(b >= i, "{parts:?}");
                    next = b + 1;
                    left.push(parts[i]);
                }
                assert_eq!(next, n, "{parts:?}");
                assert!(
                    !left
                        .windows(2)
                        .any(|w| w.contains(&Fold::Empty) && !w.contains(&Fold::Stays)),
                    "{parts:?} left {left:?}"
                );
            }
        }
        assert!(folded > 5_000, "{folded}");
    }

    /// A run of empty ranges goes up, and down only where the partition
    /// above it stays or there is none.
    #[test]
    fn empty_ranges_go_to_the_partition_above() {
        use Fold::{Empty as E, Stays as S, Takes as T};
        assert_eq!(fold_empty(&[T, E, E, T]), (vec![(3, 1, 3)], vec![1, 2]));
        assert_eq!(fold_empty(&[T, E, S, E]), (vec![(0, 0, 1)], vec![1]));
        assert_eq!(fold_empty(&[E, T, E]), (vec![(1, 0, 2)], vec![0, 2]));
        assert_eq!(fold_empty(&[S, E, E, S]), (vec![(1, 1, 2)], vec![2]));
        assert_eq!(fold_empty(&[E]), (vec![], vec![]));
    }
}
