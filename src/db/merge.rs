//! Merging segments: the plan of a merge and the walk that writes its output.

use super::*;

/// A merge's refusal of a key section past its limit, with the merge's
/// shape in its words: whether it had fences, how many, and its inputs.
#[cold]
#[inline(never)]
pub(super) fn merge_refusal_named(
    e: std::io::Error,
    (fences, inputs): (Option<usize>, usize),
) -> std::io::Error {
    if !is_recs_refusal(&e) {
        return e;
    }
    let shape = match fences {
        None => "from every key, with no fences".to_string(),
        Some(n) => format!("of {n} fences"),
    };
    vault::reworded(&e, format!("{e} (a merge {shape}, over {inputs} inputs)"))
}

/// The system's code where `e` says there was no room for what was asked, on
/// the device, in a quota or in memory: a failure that may pass by itself.
/// A failed sync is kept whatever its code, and is none.
#[cold]
#[inline(never)]
pub(super) fn no_room(e: &std::io::Error) -> Option<i32> {
    crate::error::raw_code(e)
        .filter(|c| [libc::ENOSPC, libc::EDQUOT, libc::ENOMEM].contains(c))
        .filter(|_| !vault::is_sync_failure(e))
}

/// Whether `e` is a writer's refusal of a key section past its limit.
pub(super) fn is_recs_refusal(e: &std::io::Error) -> bool {
    e.to_string().contains(RECS_REFUSED)
}

/// What a failed merge wrote under the ids it took, `taken`, removed: its
/// temp names (`compact-`), the partitions it finished, or a gather's
/// pieces (`Maint::start_gathers`), and their ordered indexes, and their form
/// files. Each id was handed to that merge alone as it made the output
/// (`Emitter::take_id`), and a merge that failed is landed by nobody, so
/// nothing under them is live. Those the system would not remove are given
/// back, with its words.
pub(super) fn remove_merge_leavings(dir: &Path, taken: &[u64]) -> Vec<(PathBuf, std::io::Error)> {
    let leaving = |n: &String| {
        name_kind(n)
            .and_then(|(_, id)| id)
            .is_some_and(|id| taken.contains(&id))
    };
    vault::names(dir)
        .unwrap_or_default()
        .into_iter()
        .filter(leaving)
        .filter_map(|n| {
            let path = dir.join(n);
            vault::remove_file(&path).err().map(|e| (path, e))
        })
        .collect()
}

/// Everything a merge needs to know, gathered so the job takes one
/// argument instead of eight.
pub(super) struct MergePlan {
    pub(super) dir: PathBuf,
    pub(super) inputs: Vec<String>,
    /// The store's counter each output takes its id from as it is made
    /// (`Emitter::take_id`), and the ids taken.
    pub(super) ids: std::sync::Arc<Shared>,
    pub(super) taken: std::sync::Arc<std::sync::Mutex<Vec<u64>>>,
    /// Whether an output is ended ahead of a key whose record could take
    /// it past the limit (`Emitter::cut`): off under a test's
    /// `Options::merge_past_recs`; and a test's cut point short of it
    /// (`Db::set_merge_cut_bytes`).
    pub(super) cut_on: bool,
    pub(super) cut_at: Option<usize>,
    pub(super) end_seq: u64,
    pub(super) parts: usize,
    pub(super) fences: Option<Vec<Fence>>,
    pub(super) max_keys: usize,
    pub(super) opts: SegmentOptions,
    pub(super) background_io: BackgroundIo,
    pub(super) sync_every: usize,
    pub(super) inline_max: usize,
    /// Where the inputs' sources are counted (`Shared::merge_head_inputs`).
    pub(super) counts: Option<std::sync::Arc<Shared>>,
    /// The window the second pass asks ahead of its walk of each input
    /// (`Options::merge_read_ahead_cipher`); zero asks nothing.
    pub(super) read_ahead: usize,
    /// The window split by the inputs' shares and the directories asked
    /// (`Options::merge_ahead_shares`).
    pub(super) ahead_shares: bool,
    /// The builds at each output's finish (`Options::zpages_build_at_finish`).
    pub(super) zfinish: Option<std::sync::Arc<ZFinish>>,
    /// Whether a flush waits for the merge (`Maint::flush_waits`): its
    /// outputs' ordered indexes are then written behind it
    /// (`Options::ords_behind`), and at their landing where none does,
    /// since they would stand in memory for nobody.
    pub(super) waited: bool,
}

/// How many ranks of an input a merge's walk passes between two looks at
/// its ask ahead (`MergeAhead::at`): a few kilobytes of records, against a
/// window asked half a window ahead.
pub(super) const AHEAD_EVERY: usize = 64;

/// The merge's second pass asked ahead of itself (`Options::merge_read_ahead_cipher`):
/// for each input the file offset its asks have reached, moved a window at a
/// time as the walk's record offset comes within half a window of it
/// (`blob::ahead_span`), the window asked only where its first page is not
/// resident (`Blob::willneed_at`), so that in core a pass costs one
/// residency probe a window and no advice. The asks and their bytes go to
/// the store's counters at the drop.
pub(super) struct MergeAhead {
    /// Each input's two regions the walk reads in rank order, the records
    /// and the directory that places them, by their frontier of asked
    /// bytes, where the region ends and the window it is asked by.
    pub(super) recs: Vec<AheadRegion>,
    pub(super) dirs: Vec<AheadRegion>,
    /// Each input's ranks, for the place in its directory a rank stands at.
    pub(super) ranks: Vec<u64>,
    /// The window split by shares (`Options::merge_ahead_shares`): the
    /// whole window, each input's record bytes, whether the walk is in it
    /// (0 not yet, 1 in, 2 past), and the record bytes of the inputs it is
    /// in, which the shares are taken of.
    pub(super) window: u64,
    pub(super) shares: bool,
    pub(super) lens: Vec<u64>,
    pub(super) live: Vec<u8>,
    pub(super) live_total: u64,
    pub(super) asks: u64,
    pub(super) bytes: u64,
    pub(super) counts: Option<std::sync::Arc<Shared>>,
}

/// One region of one input a merge's walk reads in order
/// (`MergeAhead`): from where its asks have reached to its end, a window
/// at a time.
#[derive(Clone, Copy)]
pub(super) struct AheadRegion {
    pub(super) at: u64,
    pub(super) asked_to: u64,
    pub(super) end: u64,
    pub(super) window: u64,
}

impl MergeAhead {
    pub(super) fn new(
        blobs: &[&Blob<MmapBytes>],
        window: usize,
        shares: bool,
        counts: Option<std::sync::Arc<Shared>>,
    ) -> Option<MergeAhead> {
        if window == 0 {
            return None;
        }
        let place = |p: Option<(u64, usize)>| p.map_or((0, 0), |(at, len)| (at, len as u64));
        let recs: Vec<(u64, u64)> = blobs
            .iter()
            .map(|b| place(b.record_region_place()))
            .collect();
        // The shape before: one window for every input, and no directory.
        let dirs: Vec<(u64, u64)> = blobs
            .iter()
            .map(|b| {
                if shares {
                    place(b.record_dir_place())
                } else {
                    (0, 0)
                }
            })
            .collect();
        // A window in proportion to the input's share of the records the
        // walk reads: the walk takes the inputs in key order, so each moves
        // at its share of the merge's pace, and a window of the same bytes
        // for every input asked a piece of a twentieth of the merge whole at
        // its first rank, to be read over the merge's whole length; under a
        // bound its pages were reclaimed before the walk came to them. Never
        // under the piece the kernel reads whole at an ask.
        let total = recs.iter().map(|r| r.1).sum::<u64>().max(1);
        let floor = crate::bytes::WILLNEED_PIECE as u64;
        let share = |len: u64| {
            if !shares {
                return window as u64;
            }
            ((window as u128 * len as u128 / total as u128) as u64).max(floor)
        };
        let region = |(at, len): (u64, u64)| AheadRegion {
            at,
            asked_to: at,
            end: at.saturating_add(len),
            window: share(len),
        };
        Some(MergeAhead {
            recs: recs.iter().copied().map(region).collect(),
            dirs: dirs.iter().copied().map(region).collect(),
            ranks: blobs.iter().map(|b| b.keys() as u64).collect(),
            window: window as u64,
            shares,
            lens: recs.iter().map(|r| r.1).collect(),
            live: vec![0; blobs.len()],
            live_total: 0,
            asks: 0,
            bytes: 0,
            counts,
        })
    }

    /// The walk of input `i` stands at `rank`. Looked at every
    /// `AHEAD_EVERY` ranks: the walk visits every rank of every input in
    /// turn, the next window is asked half a window before the frontier,
    /// and a record's offset is a look into the input's directory, which
    /// under a cipher is an ask by the piece -- made at every step, it was
    /// a twenty-eighth of a merge's CPU there. The directory is read in
    /// rank order beside the records, its place for a rank its share of
    /// the directory's bytes.
    pub(super) fn at(&mut self, blobs: &[&Blob<MmapBytes>], i: usize, rank: usize) {
        if !rank.is_multiple_of(AHEAD_EVERY) {
            return;
        }
        if self.shares {
            self.share(i, rank);
        }
        let d = self.dirs[i];
        if d.end > d.at {
            let n = self.ranks[i].max(1);
            let off = d.at + ((d.end - d.at) as u128 * rank as u128 / n as u128) as u64;
            self.ask(blobs, i, false, off);
        }
        if let Some(off) = blobs[i].record_offset(rank) {
            self.ask(blobs, i, true, off);
        }
    }

    /// Input `i`'s windows as its share of the inputs the walk is in, at
    /// its look at `rank`: an input joins the share at its first look and
    /// leaves it at its last, so the window is split among the inputs
    /// whose keys the walk is reading and not every input of the merge.
    /// The walk takes its inputs a range at a time (`MergeJoins`): split
    /// over the 1,543 inputs of a flush's compaction over 23 ranges, each
    /// input's share was a 1,500th of the window, which the floor then
    /// made a piece each, and the pieces of every range at once.
    pub(super) fn share(&mut self, i: usize, rank: usize) {
        if self.live[i] == 0 {
            self.live[i] = 1;
            self.live_total += self.lens[i];
        }
        let floor = crate::bytes::WILLNEED_PIECE as u64;
        let total = self.live_total.max(1);
        let of = |len: u64| ((self.window as u128 * len as u128 / total as u128) as u64).max(floor);
        let (rw, dw) = (
            of(self.recs[i].end - self.recs[i].at),
            of(self.dirs[i].end - self.dirs[i].at),
        );
        self.recs[i].window = rw;
        self.dirs[i].window = dw;
        if self.live[i] == 1 && (rank + AHEAD_EVERY) as u64 >= self.ranks[i] {
            self.live[i] = 2;
            self.live_total -= self.lens[i];
        }
    }

    pub(super) fn ask(&mut self, blobs: &[&Blob<MmapBytes>], i: usize, recs: bool, off: u64) {
        let r = if recs {
            &mut self.recs[i]
        } else {
            &mut self.dirs[i]
        };
        let Some((from, to)) = crate::blob::ahead_span(r.asked_to, r.end, off, r.window) else {
            return;
        };
        r.asked_to = to;
        let n = blobs[i].willneed_at(from, (to - from) as usize);
        if n > 0 {
            self.asks += 1;
            self.bytes += n as u64;
        }
    }
}

impl Drop for MergeAhead {
    fn drop(&mut self) {
        if let Some(c) = &self.counts {
            c.merge_ahead_asks
                .fetch_add(self.asks, AtomicOrdering::Relaxed);
            c.merge_ahead_bytes
                .fetch_add(self.bytes, AtomicOrdering::Relaxed);
        }
    }
}

/// The partitioning merge, run on a background thread.
///
/// Every input's keys are walked cheaply, unioned and sorted, then split
/// into contiguous ranges; each range is written as one segment whose
/// fence is its own boundaries, so the result is disjoint and routes by
/// two comparisons. Values for a key are appended input by input in age
/// order, which is what keeps a multivalue key's append order intact
/// across a merge.
pub(super) fn compact_job(plan: MergePlan) -> Result<MergeOut> {
    // A merge reads its inputs on a thread of its own, with no slot of the
    // reader table: under a cipher it holds the store's cache for them
    // (`pager::Hold`), and rests where its walk holds nothing it will not
    // ask for again (`merge_ranks`, `merge_keys`).
    //
    // Which of the two a merge is, is asked here once, and the merge is
    // compiled for each (`MergeRest`): asked at each step of its walks,
    // it was a count and a test a key of every plain store's merge.
    //
    //
    // The merge's own description of the directory is held here, before
    // its first output is made, and the fsync that names the outputs made
    // through it once the walk has returned them (`vault::HeldDir`): held
    // in the walk's function, the description moved the code its loop
    // compiled to, 44 instructions a key of the plain store's merge with a
    // local and its drop there and 7 with it lent, none of it run
    // (`scripts/cost.sh BASE merge`).
    let mut dir_held = vault::hold_dir(&plan.dir)?;
    let counts = plan.counts.clone();
    let shape = (plan.fences.as_ref().map(Vec::len), plan.inputs.len());
    let out = match vault::hold(&plan.dir) {
        Some(held) => compact_run(plan, &held),
        None => compact_run(plan, NoRest),
    }
    .map_err(|e| merge_refusal_named(e, shape))?;
    merge_dir_sync(counts.as_deref(), &mut dir_held)?;
    Ok(out)
}

/// An output of a merge made durable, with the ordered index it has
/// (`sync_landing`). Out of line: laid into the merge's loop, the syncs
/// took registers the loop then paid for at every key (the merge probe,
/// +400,008 over 200,000 keys against 0476edb57; none with this).
#[inline(never)]
pub(super) fn merge_landing(seg: vault::File, ord: Option<OrdAhead>) -> Result<()> {
    sync_landing(vec![(seg, ord)], || ())
}

/// A merge's fsync of the directory that names its outputs, through its
/// own description, behind a test's hold (`merge_sync_hold`): one call out
/// of the walk's function, which pays nothing for either.
#[inline(never)]
pub(super) fn merge_dir_sync(counts: Option<&Shared>, dir_held: &mut vault::HeldDir) -> Result<()> {
    merge_sync_hold(counts);
    dir_held.sync()
}

/// The wait of a merge's thread while a test holds it at `bit` of
/// `Shared::merge_hold`. In a store that was crashed the hold stands
/// (`Life::held`).
pub(super) fn merge_held(held: &Shared, bit: u8) {
    let on = || held.merge_hold.load(AtomicOrdering::Acquire) & bit != 0;
    while on() {
        held.life.held_while(on);
        std::thread::park_timeout(MAINT_LAND_POLL);
    }
}

/// A test's hold before a merge reads anything (`Db::hold_merge_start`):
/// its inputs are named already.
pub(super) fn merge_start_hold(held: &Shared) {
    merge_held(held, MERGE_HOLD_START);
}

/// A test's hold before a merge's landing (`Db::hold_merge_landing`), its
/// outputs written and their directory fsynced.
pub(super) fn merge_landing_hold(held: &Shared) {
    if held.merge_hold.load(AtomicOrdering::Acquire) & MERGE_HOLD_LANDING == 0 {
        return;
    }
    held.merge_hold
        .fetch_or(MERGE_HOLD_WAITING, AtomicOrdering::AcqRel);
    merge_held(held, MERGE_HOLD_LANDING);
    held.merge_hold
        .fetch_and(!MERGE_HOLD_WAITING, AtomicOrdering::AcqRel);
}

/// What a merge's walk does at each of its steps about the cache its
/// inputs are read through (`merge_ranks`): nothing, for a plain store's,
/// whose inputs are the page cache's; a rest of its hold every
/// `MERGE_REST` steps, or sooner where a pass waits on it or its streams
/// have written their share (`Hold::wanted`), for a store's under a cipher
/// (`pager::Hold`). A
/// type and not a value, so the walk a plain store's merge runs has no
/// step counted and nothing asked.
pub(super) trait MergeRest: Copy {
    /// The walk's `steps`th step: whether it rested, after which whatever
    /// the walk was lent before is asked for again.
    fn step(self, steps: usize) -> bool;

    /// `wait` run with nothing the walk was lent held, for a step of the
    /// merge's that reads none of its inputs: an output's envelope
    /// written (`pager::Hold::idle`). The walk's next `step` says it
    /// rested. A plain store's is the wait.
    fn unheld<T>(self, wait: impl FnOnce() -> T) -> T;

    /// The input at `path`: a plain store's mapping; under a cipher, read
    /// beside the store's cache under the hold where the hold says so
    /// (`pager::Hold::beside`, `pager::Stream`), else the cache's view.
    fn open_input(self, path: &Path) -> Result<MmapBytes>;
}

/// A plain store's merge: no rest.
#[derive(Clone, Copy)]
pub(super) struct NoRest;

impl MergeRest for NoRest {
    #[inline(always)]
    fn step(self, _steps: usize) -> bool {
        false
    }

    #[inline(always)]
    fn unheld<T>(self, wait: impl FnOnce() -> T) -> T {
        wait()
    }

    #[inline(always)]
    fn open_input(self, path: &Path) -> Result<MmapBytes> {
        vault::map(path)
    }
}

impl MergeRest for &pager::Hold {
    #[inline(always)]
    fn step(self, steps: usize) -> bool {
        let idled = self.took_idle();
        if steps.is_multiple_of(MERGE_REST) || self.wanted() {
            self.rest();
            return true;
        }
        idled
    }

    fn open_input(self, path: &Path) -> Result<MmapBytes> {
        vault::stream(path, self)
    }

    fn unheld<T>(self, wait: impl FnOnce() -> T) -> T {
        self.idle(wait)
    }
}

/// Cut the ranks `[from, to)`, whose keys lie in the fence `(lo, hi)` and
/// are given as the fences that open at them (`Slicer::hold`), at
/// `bounds` -- ascending, each one of those -- and name each slice by the
/// bounds that cut it: `lo` up to the
/// first bound that cuts anything, bound to bound, the last bound up to
/// `hi`. A bound that cuts nothing off what is left -- one at or below the
/// first key left, as the fence of a key no fence parts from the
/// keys before it is -- makes no slice and names none, so the fences tile
/// `(lo, hi)` whatever was skipped.
pub(super) fn cut_by_bounds(
    keys: &KeyList,
    from: usize,
    to: usize,
    (lo, hi): (&[u8], &Option<Vec<u8>>),
    bounds: &[Vec<u8>],
) -> (Vec<(usize, usize)>, Vec<Fence>) {
    let mut slices = Vec::with_capacity(bounds.len() + 1);
    let mut given = Vec::with_capacity(bounds.len() + 1);
    let mut at = from;
    let mut slo = lo.to_vec();
    for b in bounds {
        let end = keys.partition_point(|k| k < b.as_slice()).clamp(from, to);
        if end > at {
            slices.push((at, end));
            given.push((std::mem::replace(&mut slo, b.clone()), Some(b.clone())));
            at = end;
        }
    }
    if to > at {
        slices.push((at, to));
        given.push((slo, hi.clone()));
    } else if let Some(last) = given.last_mut() {
        // Nothing left above the last bound that cut: the slice before it
        // closes at `hi`, so the fences stay a tiling.
        last.1 = hi.clone();
    }
    (slices, given)
}

/// Distinct keys of a merge, in order, in one allocation -- pass one of the
/// merge. The slicing addresses keys by rank exactly as the sorted vector
/// this replaced did, without a million allocations, a sort or a dedup.
pub(super) struct KeyList {
    pub(super) bytes: blocks::BigVec<u8>,
    pub(super) offs: blocks::BigVec<usize>,
}

impl KeyList {
    /// An empty list; `mapped` is where its buffers live once they are
    /// large.
    pub(super) fn new(mapped: blocks::Maps) -> KeyList {
        let mut offs = blocks::BigVec::new(blocks::Site::ListOffs, mapped);
        offs.push(0);
        KeyList {
            bytes: blocks::BigVec::new(blocks::Site::ListKeys, mapped),
            offs,
        }
    }

    #[inline(always)]
    pub(super) fn push(&mut self, k: &[u8]) {
        self.bytes.extend_from_slice(k);
        self.offs.push(self.bytes.len());
    }

    pub(super) fn len(&self) -> usize {
        self.offs.len() - 1
    }

    pub(super) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub(super) fn get(&self, i: usize) -> &[u8] {
        &self.bytes[self.offs[i]..self.offs[i + 1]]
    }

    /// The last key pushed again, as the next: for a list that is not
    /// empty.
    pub(super) fn push_last_again(&mut self) {
        let n = self.len();
        let last = self.get(n - 1).to_vec();
        self.push(&last);
    }

    /// First rank whose key fails `pred`, for a `pred` that is true on a
    /// prefix of the list.
    pub(super) fn partition_point(&self, pred: impl Fn(&[u8]) -> bool) -> usize {
        let (mut lo, mut hi) = (0usize, self.len());
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if pred(self.get(mid)) {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    }
}

/// What a merge's cuts come to (`Slicer::finish`): each output piece's
/// ranks, the fences each is named by, and the count of distinct keys.
pub(super) type MergeSlices = (Vec<(usize, usize)>, Vec<Fence>, usize);

/// A merge's slices -- the ranks each output piece takes and the fences
/// it is named by -- from its distinct keys pushed once in key order.
/// What the cuts read of a key is the fence that would open at it
/// (`fence_above` the key before it): a join is the fence of a key at an
/// even rank, and a key is below such a join exactly when its own fence
/// is, so each key is held as its fence, and under given fences only the
/// keys of the fence being walked are held, its slices taken as the walk
/// leaves it. For keys that part within sixteen bytes that is their first
/// sixteen, as it was when a fence was no longer; keys that agree further
/// are held one byte past what they share with the key before, which is
/// what lets a cut land between them. The merge kept
/// every key of its inputs whole for this, with an offset each, 24 bytes a
/// key: the drain after a shuffled load of five million keys merges the
/// store and held 120 MB for the cuts, the largest owner of a sync a bound
/// had to fit. With no fences the bounds are drawn from the count of all
/// the keys, so all are held, as before the first partitioning they are
/// few.
pub(super) struct Slicer<'a> {
    pub(super) fences: Option<&'a [Fence]>,
    pub(super) parts: usize,
    pub(super) max_keys: usize,
    /// The fence being walked, and the rank of its first key.
    pub(super) fi: usize,
    pub(super) from: usize,
    /// Its keys, each as the fence that opens at it; every key, with no
    /// fences. In order, and equal only along a run a bound drawn from it
    /// cuts ahead of (`hold_long`).
    pub(super) held: KeyList,
    /// The key pushed last, where it was longer than a word: what the
    /// next key's fence is taken above. A key of a word or less is its
    /// own fence and is not kept, and nothing is written for it, so the
    /// suite's keys take the path they took when a fence was a word
    /// (`push`): the key after such a one is held by its first sixteen
    /// bytes.
    pub(super) prev: Vec<u8>,
    /// The count of keys pushed as it stood once `prev` was: equal to
    /// `total` exactly while the key pushed last is the one `prev` holds.
    pub(super) prev_at: usize,
    /// Where the lists it makes get their buffers (`blocks::Maps`).
    pub(super) mapped: blocks::Maps,
    pub(super) total: usize,
    pub(super) slices: Vec<(usize, usize)>,
    pub(super) given: Vec<Fence>,
}

impl<'a> Slicer<'a> {
    pub(super) fn new(
        fences: Option<&'a [Fence]>,
        parts: usize,
        max_keys: usize,
        mapped: blocks::Maps,
    ) -> Slicer<'a> {
        Slicer {
            fences,
            parts,
            max_keys,
            fi: 0,
            from: 0,
            held: KeyList::new(mapped),
            prev: Vec::new(),
            prev_at: usize::MAX,
            mapped,
            total: 0,
            slices: Vec::new(),
            given: Vec::new(),
        }
    }

    /// The next distinct key, above every key pushed before it. A key of
    /// a word or less is held whole, by the steps that held its first
    /// sixteen bytes when a fence was no longer; a longer one goes round
    /// (`push_long`). A function of its own, as it was, with the list's
    /// push inside it, so that a count by function reads it against
    /// itself (`scripts/cost.sh`).
    #[inline(never)]
    pub(super) fn push(&mut self, k: &[u8]) {
        if k.len() > FENCE_MAX {
            return self.push_long(k);
        }
        self.push_as(k, false);
    }

    /// `push` for a key longer than a word: held as the fence that opens
    /// at it (`hold_long`), and kept for the next key's fence to be taken
    /// above.
    #[inline(never)]
    pub(super) fn push_long(&mut self, k: &[u8]) {
        self.push_as(k, true);
        self.prev.clear();
        self.prev.extend_from_slice(k);
        self.prev_at = self.total;
    }

    #[inline(always)]
    pub(super) fn push_as(&mut self, k: &[u8], long: bool) {
        match self.fences {
            Some(fs) => {
                // The fences are a sorted run of disjoint ranges: a key at
                // or past the walked fence's high end closes it, and one
                // below the next fence's low end is in no fence, a key no
                // slice takes, as a key outside every fence always was.
                while let Some((lo, hi)) = fs.get(self.fi) {
                    if hi.as_ref().is_some_and(|h| k >= h.as_slice()) {
                        self.close_fence();
                        continue;
                    }
                    // An open fence is the empty vector, and nothing is
                    // below it; see `Seg::below_lo` for why it is not
                    // compared.
                    if !lo.is_empty() && k < lo.as_slice() {
                        break;
                    }
                    if self.held.is_empty() {
                        self.from = self.total;
                    }
                    if long {
                        self.hold_long(k);
                    } else {
                        self.held.push(k);
                    }
                    break;
                }
            }
            None if long => self.hold_long(k),
            None => self.held.push(k),
        }
        self.total += 1;
    }

    /// `k`, longer than a word, held as the fence that opens at it above
    /// the key pushed before it where that key was longer than a word
    /// too, and otherwise by its first sixteen bytes, which are above a
    /// key of a word or less unless they are that key. Held equal to the
    /// key before it -- so where no fence parts the two, which is where
    /// it is that key, and it is held as that one was -- it is in that
    /// key's run, and a bound drawn from the run cuts ahead of the whole
    /// of it, at the fence its first key opens. The first of a walk has
    /// no key held before it; no fence parting it from the key before, it
    /// is held whole, which is at it and cuts nothing.
    pub(super) fn hold_long(&mut self, k: &[u8]) {
        let n = if self.prev_at == self.total {
            fence_len_above(&self.prev, k)
        } else {
            Some(FENCE_MAX)
        };
        match n {
            Some(n) => self.held.push(&k[..n]),
            None if self.held.is_empty() => self.held.push(k),
            None => self.held.push_last_again(),
        }
    }

    /// The walked fence's slices, from the keys it held, and the walk on
    /// to the next fence.
    pub(super) fn close_fence(&mut self) {
        let fs = self.fences.expect("closing a fence of given fences");
        let (lo, hi) = &fs[self.fi];
        self.fi += 1;
        let held = std::mem::replace(&mut self.held, KeyList::new(self.mapped));
        if held.is_empty() {
            // No input holds a key in the fence: the partition that names
            // it is an input all the same and goes with the landing, so an
            // empty partition is written for it, or the set that lands has
            // a hole where it was. The differential fuzz reached it with a
            // partition whose every key a merge had dropped, pulled into
            // the next merge by a wide piece with no key inside it. Every
            // key so far is below the fence, none being inside it.
            self.slices.push((self.total, self.total));
            self.given.push((lo.clone(), hi.clone()));
            return;
        }
        // Sub-fences tile the fence they came from: the first keeps its
        // low bound, the last its high bound, and the joins are single
        // shared values, each the fence that opens at the key at an even
        // rank (`hold`). A join is made only where it separates the keys
        // on either side of it: one drawn inside a run of keys no fence
        // parts is at or below the whole run and cuts ahead of it or
        // nothing, so the run stays in one piece rather than being named
        // by a fence its own keys are outside of.
        let len = held.len();
        let n = len.div_ceil(self.max_keys.max(1)).max(1);
        let per_sub = len.div_ceil(n);
        let mut sub: Vec<Vec<u8>> = Vec::new();
        for i in 1..n {
            let b = held.get((i * per_sub).min(len - 1)).to_vec();
            if sub.last().is_none_or(|p| p != &b) {
                sub.push(b);
            }
        }
        let (s, g) = cut_by_bounds(&held, 0, len, (lo, hi), &sub);
        let from = self.from;
        self.slices
            .extend(s.into_iter().map(|(a, b)| (from + a, from + b)));
        self.given.extend(g);
    }

    /// The slices, their fences and the count of keys pushed, or nothing
    /// when no key was and no fence was given: a given fence is an input's
    /// range, which the set that lands has to hold.
    pub(super) fn finish(mut self) -> Option<MergeSlices> {
        if self.total == 0 && self.fences.is_none() {
            return None;
        }
        match self.fences {
            Some(fs) => {
                while self.fi < fs.len() {
                    self.close_fence();
                }
            }
            None => {
                // The partition set must TILE the key space: every key
                // routes to exactly one partition, with no gap between one
                // partition's high fence and the next one's low fence.
                // Deriving each fence separately from its own chunk does
                // not do that -- `fence_hi(last of chunk i)` and
                // `fence_lo(first of chunk i+1)` are different values, and
                // a key landing between them is sealed into a range whose
                // fence then denies it on the read path. Silent value
                // loss, found at 1M keys by an experiment's own assertion
                // after the contract tests (whose stores are too small to
                // make a gap) passed clean.
                //
                // So a boundary is ONE value, shared by the partitions on
                // either side, and the keys are sliced BY the boundaries
                // rather than the boundaries derived from the slices. A
                // slice is named by the bounds that cut it and never by
                // its position among them: a bound is the fence of a key
                // as it was held, so a run of keys no fence parts
                // (one key, held again) gives a bound at or below the run's first
                // key, which may cut nothing and make no slice, and a
                // piece named by position carried the fence
                // of the slice before it and refused its own first key
                // ("compaction would write a key outside its fence",
                // `tests/fences.rs`).
                let len = self.held.len();
                let parts = self.parts.max(1).min(len);
                let per = len.div_ceil(parts);
                let mut bounds: Vec<Vec<u8>> = Vec::new();
                for i in 1..parts {
                    let b = self.held.get((i * per).min(len - 1)).to_vec();
                    if bounds.last().is_none_or(|p| p != &b) {
                        bounds.push(b);
                    }
                }
                let (s, g) = cut_by_bounds(&self.held, 0, len, (&[], &None), &bounds);
                self.slices.extend(s);
                self.given.extend(g);
            }
        }
        Some((self.slices, self.given, self.total))
    }
}

/// K-way walk of the inputs in rank order: `f` sees each distinct key once,
/// with `(input, rank)` for every input that holds it, oldest input first.
/// Inputs are ordered oldest to newest, so draining those cursors in the
/// order given returns a key's values in append order -- the order the probe
/// path got by asking each input in turn. Each input's key section is read
/// forwards, once, and nothing is hashed. Each input's key at its rank is
/// read once a rank and kept across the steps it does not advance in: read
/// again at every step, a merge of a partition and fourteen pieces read
/// fifteen keys an output key where two inputs advance.
///
/// `rest` is the merge's hold on a cache its inputs are read through
/// (`MergeRest`; `pager::Hold`, for a store under a cipher): every
/// `MERGE_REST` steps, and sooner where it is asked to (`MergeRest::step`),
/// the walk rests it, which lets the cache give back
/// what the steps before read, and asks again for the one thing it holds
/// across a step, each input's key.
pub(super) fn merge_ranks<R: MergeRest>(
    blobs: &[&Blob<MmapBytes>],
    rest: R,
    mut f: impl FnMut(&[u8], &[(usize, usize)]) -> Result<()>,
) -> Result<()> {
    let n: Vec<usize> = blobs.iter().map(|b| b.keys()).collect();
    let mut rank = vec![0usize; blobs.len()];
    let key = |i: usize, r: usize| -> Result<Option<&[u8]>> {
        if r >= n[i] {
            return Ok(None);
        }
        blobs[i]
            .key_at(r)
            .map(Some)
            .ok_or_else(|| UnreadInput::error(i, blobs[i].unread_record(r)))
    };
    let mut cur: Vec<Option<&[u8]>> = Vec::with_capacity(blobs.len());
    for i in 0..blobs.len() {
        cur.push(key(i, 0)?);
    }
    let mut joins = MergeJoins::new(cur.len(), |a, b| cur[a].cmp(&cur[b]), |i| cur[i].is_some());
    // The first keys of the inputs waiting to join, held as the walk's
    // own: what a rest lets the cache give back is the joined inputs'
    // keys, asked for again below, and a waiting input's key is read from
    // its input again when it joins.
    let first: Vec<Vec<u8>> = cur
        .iter()
        .map(|k| k.map_or(Vec::new(), <[u8]>::to_vec))
        .collect();
    let mut tied: Vec<(usize, usize)> = Vec::with_capacity(blobs.len());
    let mut steps = 0usize;
    loop {
        steps += 1;
        if rest.step(steps) {
            for &i in &joins.live {
                cur[i] = key(i, rank[i])?;
            }
        }
        let mut min: Option<&[u8]> = None;
        tied.clear();
        for &i in &joins.live {
            let Some(k) = cur[i] else {
                continue;
            };
            match min {
                None => {
                    min = Some(k);
                    tied.push((i, rank[i]));
                }
                Some(m) => match k.cmp(m) {
                    std::cmp::Ordering::Less => {
                        min = Some(k);
                        tied.clear();
                        tied.push((i, rank[i]));
                    }
                    std::cmp::Ordering::Equal => tied.push((i, rank[i])),
                    std::cmp::Ordering::Greater => {}
                },
            }
        }
        // The inputs whose first key the walk has reached join it.
        while let Some(w) = joins.next() {
            let ord = min.map_or(std::cmp::Ordering::Less, |m| first[w].as_slice().cmp(m));
            if ord == std::cmp::Ordering::Greater {
                break;
            }
            joins.join(w);
            cur[w] = key(w, 0)?;
            let k = cur[w].ok_or_else(|| err("segment key walk: a waiting input with no key"))?;
            if ord == std::cmp::Ordering::Less {
                min = Some(k);
                tied.clear();
            }
            // `w` has just joined, so no entry is its: the search finds
            // where it goes.
            let at = tied
                .binary_search_by_key(&w, |&(j, _)| j)
                .unwrap_or_else(|at| at);
            tied.insert(at, (w, 0));
            if joins.live.len() >= ordered_from() {
                return ordered_ranks(
                    Ordered::from(joins, |a, b| cur[a].cmp(&cur[b])),
                    Walk { rank, steps },
                    &first,
                    cur,
                    key,
                    rest,
                    f,
                );
            }
        }
        let Some(k) = min else {
            return Ok(());
        };
        f(k, &tied)?;
        for &(i, _) in &tied {
            rank[i] += 1;
            cur[i] = key(i, rank[i])?;
            if cur[i].is_none() {
                joins.leave(i);
            }
        }
    }
}

/// The inputs in a merge's walk at once (`MergeJoins::live`) from which it
/// keeps them in the order of their keys (`Ordered`) to its end, where a
/// walk of fewer compares them all at each key. Asked as an input joins,
/// and at no key. Where the clock has the ordered walk ahead and not where
/// its count of instructions first is (`the_two_walks_by_the_clock`).
pub(super) const ORDERED: usize = 16;

#[cfg(test)]
thread_local! {
    /// A test's: this thread's `ORDERED`, and the walks it handed over.
    pub(super) static ORDERED_HERE: std::cell::Cell<(usize, usize)> =
        const { std::cell::Cell::new((ORDERED, 0)) };
}

/// Whether a walk over `n` keeps them in order, noted for a test.
pub(super) fn walks_ordered(n: usize) -> bool {
    let ordered = n >= ordered_from();
    #[cfg(test)]
    ORDERED_HERE.set((
        ORDERED_HERE.get().0,
        ORDERED_HERE.get().1 + usize::from(ordered),
    ));
    ordered
}

/// `ORDERED`, or a test's own.
fn ordered_from() -> usize {
    #[cfg(test)]
    return ORDERED_HERE.get().0;
    #[cfg(not(test))]
    ORDERED
}

/// The inputs a walk of many has reached and that are not spent, by the key
/// each stands at and then by input order, the least last: the next key's
/// inputs are at the end, oldest first, and an input that goes on is put
/// back by a search of the others' keys.
struct Ordered {
    /// `MergeJoins::waiting`.
    waiting: Vec<usize>,
    live: Vec<usize>,
}

impl Ordered {
    /// The inputs of a walk that compared them all, each of the live put in
    /// its place.
    fn from(joins: MergeJoins, cmp: impl Fn(usize, usize) -> std::cmp::Ordering + Copy) -> Ordered {
        #[cfg(test)]
        ORDERED_HERE.set((ORDERED_HERE.get().0, ORDERED_HERE.get().1 + 1));
        let mut o = Ordered {
            live: Vec::with_capacity(joins.live.len() + joins.waiting.len()),
            waiting: joins.waiting,
        };
        joins.live.into_iter().for_each(|i| o.put(i, cmp));
        o
    }

    /// Input `i` among the live, by its key as `cmp` orders the inputs'.
    fn put(&mut self, i: usize, cmp: impl Fn(usize, usize) -> std::cmp::Ordering) {
        let before = |&j: &usize| cmp(j, i).then(j.cmp(&i)).is_gt();
        let at = self.live.partition_point(before);
        self.live.insert(at, i);
    }

    /// The input to join next, where the walk has reached its first key:
    /// where no live input stands at a lesser one, as `cmp` orders the first
    /// key of its first input against the key its second stands at.
    fn join(&mut self, cmp: impl Fn(usize, usize) -> std::cmp::Ordering) -> Option<usize> {
        let w = *self.waiting.last()?;
        if self.live.last().is_some_and(|&m| cmp(w, m).is_gt()) {
            return None;
        }
        self.waiting.pop()
    }

    /// The live input that stands at the least key, the oldest of them,
    /// taken out, where `at` says it stands at the key asked for.
    fn take(&mut self, at: impl Fn(usize) -> bool) -> Option<usize> {
        self.live.pop_if(|i| at(*i))
    }
}

/// Where a walk stands as it is handed on: each input's rank, and the steps
/// it has made.
struct Walk {
    rank: Vec<usize>,
    steps: usize,
}

/// `merge_ranks` from where `ORDERED` inputs are in the walk, between two
/// steps: what it holds handed on.
fn ordered_ranks<'a, R: MergeRest>(
    mut joins: Ordered,
    Walk {
        mut rank,
        mut steps,
    }: Walk,
    first: &[Vec<u8>],
    mut cur: Vec<Option<&'a [u8]>>,
    key: impl Fn(usize, usize) -> Result<Option<&'a [u8]>>,
    rest: R,
    mut f: impl FnMut(&[u8], &[(usize, usize)]) -> Result<()>,
) -> Result<()> {
    let mut tied: Vec<(usize, usize)> = Vec::with_capacity(first.len());
    loop {
        steps += 1;
        if rest.step(steps) {
            for &i in joins.live.iter().chain(tied.iter().map(|(i, _)| i)) {
                cur[i] = key(i, rank[i])?;
            }
        }
        // The inputs the step before took on go back here and not there:
        // each is compared with the others' keys, which `f` may have let go
        // of (`MergeRest::unheld`) and the rest above asks for again.
        for (i, _) in tied.drain(..) {
            if cur[i].is_some() {
                joins.put(i, |a, b| cur[a].cmp(&cur[b]));
            }
        }
        while let Some(w) = joins.join(|w, m| Some(first[w].as_slice()).cmp(&cur[m])) {
            cur[w] = key(w, 0)?;
            if cur[w].is_none() {
                return Err(err("segment key walk: a waiting input with no key"));
            }
            joins.put(w, |a, b| cur[a].cmp(&cur[b]));
        }
        let Some((m, k)) = joins.take(|_| true).and_then(|m| Some((m, cur[m]?))) else {
            return Ok(());
        };
        tied.push((m, rank[m]));
        while let Some(i) = joins.take(|i| cur[i] == Some(k)) {
            tied.push((i, rank[i]));
        }
        f(k, &tied)?;
        for &(i, _) in &tied {
            rank[i] += 1;
            cur[i] = key(i, rank[i])?;
        }
    }
}

/// `merge_keys` from where `ORDERED` inputs are in the walk, as
/// `ordered_ranks` is of `merge_ranks`.
fn ordered_keys<R: MergeRest>(
    mut joins: Ordered,
    Walk {
        mut rank,
        mut steps,
    }: Walk,
    mut bufs: Vec<Vec<u8>>,
    fill: impl Fn(usize, usize, &mut Vec<u8>) -> Result<bool>,
    rest: R,
    mut f: impl FnMut(&[u8], &[(usize, usize)]) -> Result<()>,
) -> Result<()> {
    let mut tied: Vec<(usize, usize)> = Vec::with_capacity(bufs.len());
    loop {
        steps += 1;
        let _ = rest.step(steps);
        while let Some(w) = joins.join(|w, m| bufs[w].cmp(&bufs[m])) {
            joins.put(w, |a, b| bufs[a].cmp(&bufs[b]));
        }
        let Some(m) = joins.take(|_| true) else {
            return Ok(());
        };
        tied.clear();
        tied.push((m, rank[m]));
        while let Some(i) = joins.take(|i| bufs[i] == bufs[m]) {
            tied.push((i, rank[i]));
        }
        f(&bufs[m], &tied)?;
        for &(i, _) in &tied {
            rank[i] += 1;
            if fill(i, rank[i], &mut bufs[i])? {
                joins.put(i, |a, b| bufs[a].cmp(&bufs[b]));
            }
        }
    }
}

/// The inputs a merge's walk compares at a step (`merge_ranks`,
/// `merge_keys`): those whose first key the walk has reached and that are
/// not spent, in input order, so a key's inputs are found oldest first as
/// a walk over every input finds them. An input waits until the walk
/// reaches its first key and leaves at its last, so a merge of many
/// ranges compares at each key the inputs that overlap it and not every
/// input of every range: a flush's compaction over 64 seals cut by 23
/// ranges read each key against 1,543 inputs at thirty million keys, and
/// under a bound each of those inputs' current pages was a read from the
/// device at every key -- 1.2 TB in twenty-five minutes with nothing
/// written.
pub(super) struct MergeJoins {
    /// The inputs that have not joined, the greatest first key last
    /// taken, ties by input order, so the next to join is at the end.
    pub(super) waiting: Vec<usize>,
    /// The inputs joined and not spent, in input order.
    pub(super) live: Vec<usize>,
}

impl MergeJoins {
    /// Every input that has a key, ordered by `first` (their first keys'
    /// order); an input without one is spent before it starts.
    pub(super) fn new(
        len: usize,
        first: impl Fn(usize, usize) -> std::cmp::Ordering,
        has: impl Fn(usize) -> bool,
    ) -> MergeJoins {
        let mut waiting: Vec<usize> = (0..len).filter(|&i| has(i)).collect();
        waiting.sort_by(|&a, &b| first(b, a).then(b.cmp(&a)));
        MergeJoins {
            waiting,
            live: Vec::with_capacity(len.min(64)),
        }
    }

    /// The input to join next, if any waits.
    pub(super) fn next(&self) -> Option<usize> {
        self.waiting.last().copied()
    }

    /// `next` joins.
    pub(super) fn join(&mut self, i: usize) {
        debug_assert_eq!(self.waiting.last(), Some(&i));
        self.waiting.pop();
        let at = self.live.binary_search(&i).unwrap_or_else(|at| at);
        self.live.insert(at, i);
    }

    /// Input `i` is spent.
    pub(super) fn leave(&mut self, i: usize) {
        if let Ok(at) = self.live.binary_search(&i) {
            self.live.remove(at);
        }
    }
}

/// `merge_ranks` for a merge's first pass, which wants the keys alone: an
/// input with an ordered index in `ords` reads each key off its heads
/// (`OrdIndex::whole_key_at`), eight bytes a key and no record touched,
/// and an input without reads the record as `merge_ranks` does. The keys
/// stand in a buffer an input each, compared by index, since a borrow of
/// one input's buffer cannot stand while another's is written; a buffer is
/// filled once a rank, at its input's advance, as `merge_ranks` keeps its
/// keys.
/// The buffers are the walk's own, so a rest (`merge_ranks`) has nothing
/// to ask for again.
pub(super) fn merge_keys<R: MergeRest>(
    blobs: &[&Blob<MmapBytes>],
    ords: &[Option<&crate::ordindex::OrdIndex>],
    rest: R,
    mut f: impl FnMut(&[u8], &[(usize, usize)]) -> Result<()>,
) -> Result<()> {
    let n: Vec<usize> = blobs.iter().map(|b| b.keys()).collect();
    let mut rank = vec![0usize; blobs.len()];
    let mut bufs: Vec<Vec<u8>> = vec![Vec::new(); blobs.len()];
    let mut have = vec![false; blobs.len()];
    let fill = |i: usize, r: usize, buf: &mut Vec<u8>| -> Result<bool> {
        if r >= n[i] {
            return Ok(false);
        }
        let by_heads = match &ords[i] {
            Some(o) => o.whole_key_at(r, buf).is_some(),
            None => false,
        };
        if !by_heads {
            let k = blobs[i]
                .key_at(r)
                .ok_or_else(|| UnreadInput::error(i, blobs[i].unread_record(r)))?;
            buf.clear();
            buf.extend_from_slice(k);
        }
        Ok(true)
    };
    for i in 0..blobs.len() {
        have[i] = fill(i, 0, &mut bufs[i])?;
    }
    let mut joins = MergeJoins::new(
        blobs.len(),
        |a, b| bufs[a].as_slice().cmp(bufs[b].as_slice()),
        |i| have[i],
    );
    let mut tied: Vec<(usize, usize)> = Vec::with_capacity(blobs.len());
    let mut steps = 0usize;
    loop {
        steps += 1;
        let _ = rest.step(steps);
        let mut min: Option<usize> = None;
        tied.clear();
        for &i in &joins.live {
            match min {
                None => {
                    min = Some(i);
                    tied.push((i, rank[i]));
                }
                Some(m) => match bufs[i].as_slice().cmp(bufs[m].as_slice()) {
                    std::cmp::Ordering::Less => {
                        min = Some(i);
                        tied.clear();
                        tied.push((i, rank[i]));
                    }
                    std::cmp::Ordering::Equal => tied.push((i, rank[i])),
                    std::cmp::Ordering::Greater => {}
                },
            }
        }
        // The inputs whose first key the walk has reached join it.
        while let Some(w) = joins.next() {
            let ord = min.map_or(std::cmp::Ordering::Less, |m| {
                bufs[w].as_slice().cmp(bufs[m].as_slice())
            });
            if ord == std::cmp::Ordering::Greater {
                break;
            }
            joins.join(w);
            // An input tied with the minimum holds the same key, so the
            // minimum's input stays the one its key is read from.
            if ord == std::cmp::Ordering::Less {
                min = Some(w);
                tied.clear();
            }
            // `w` has just joined, so no entry is its: the search finds
            // where it goes.
            let at = tied
                .binary_search_by_key(&w, |&(j, _)| j)
                .unwrap_or_else(|at| at);
            tied.insert(at, (w, 0));
            if joins.live.len() >= ordered_from() {
                return ordered_keys(
                    Ordered::from(joins, |a, b| bufs[a].cmp(&bufs[b])),
                    Walk { rank, steps },
                    bufs,
                    fill,
                    rest,
                    f,
                );
            }
        }
        let Some(m) = min else {
            return Ok(());
        };
        f(&bufs[m], &tied)?;
        for &(i, _) in &tied {
            rank[i] += 1;
            have[i] = fill(i, rank[i], &mut bufs[i])?;
            if !have[i] {
                joins.leave(i);
            }
        }
    }
}

/// `Reader::unlend`'s guard: the slot lent to again from where it drops.
pub(super) struct Unlent(pub(super) Option<(std::sync::Arc<Shared>, usize)>);

impl Drop for Unlent {
    fn drop(&mut self) {
        if let Some((shared, slot)) = &self.0 {
            shared.readers.page_back(*slot);
        }
    }
}

/// The keys of a scan between two rests, in a store under a cipher
/// (`Reader::scan_rested`), at the most: what a scan is lent of the store's
/// files it holds until its next rest, so wide records are walked fewer at
/// a time (`Reader::rest_keys`).
pub(super) const SCAN_REST: usize = 1024;

/// The bytes of records a scan passes between two rests, at the most
/// (`Reader::rest_keys`), but for one key's own.
pub(super) const SCAN_REST_BYTES: u64 = 4 << 20;

/// The keys of the first page of a scan with an end (`Reader::scan_below`).
pub(super) const RANGE_PAGE: usize = 16;

/// The steps of a merge's walk between two rests of its hold on the
/// store's cache (`merge_ranks`), at the most: what a step reads stays lent
/// until the next rest, and one the cache waits on, or one that has read
/// megabytes beside it, comes at the next step (`pager::Hold::wanted`).
pub(super) const MERGE_REST: usize = 256;

/// One output of a merge: the ranks it holds, the fence it must contain,
/// and its names on disk.
pub(super) struct Piece {
    pub(super) from: usize,
    pub(super) to: usize,
    pub(super) lo: Vec<u8>,
    pub(super) hi: Option<Vec<u8>>,
    /// Taken from the store's counter as the piece is opened
    /// (`Emitter::take_id`), and its name made at its finish, since a cut
    /// (`Emitter::cut`) moves its high fence while it is written.
    pub(super) id: Option<u64>,
    /// What the piece is to hold, as near as its merge can say before it
    /// writes it: its share of the inputs' bytes by its ranks, for a store
    /// under a cipher to give way ahead of (`vault::expect`). Nothing for
    /// a plain store.
    pub(super) bytes: u64,
}

/// A merge output's name: its id, the sequence its merge covers and its
/// fences.
pub(super) fn merge_output_name(id: u64, end_seq: u64, lo: &[u8], hi: Option<&[u8]>) -> String {
    format!(
        "par-{id:08}-{end_seq:016}-{}-{}.sup",
        fence_hex(lo),
        hi.map(fence_hex).unwrap_or_default()
    )
}

/// Where a merge's output ends ahead of `k` (`Emitter::cut`): the fence
/// that opens at `k` above `last`, the key written last (`fence_above`),
/// the slicer's rule, so the two outputs tile the fence the one had. An
/// error where no key is written yet, a record no output holds alone,
/// which the open refuses the options for (`check_options`), and where
/// `k` is not above `last`.
pub(super) fn cut_join(last: Option<&[u8]>, k: &[u8]) -> Result<Vec<u8>> {
    let Some(last) = last else {
        return Err(internal(&format!(
            "a merge's output has no room for the record of its first key, {}: \
             the record passes the key section's limit alone",
            hex(k)
        )));
    };
    fence_above(last, k).map(<[u8]>::to_vec).ok_or_else(|| {
        err(&format!(
            "a merge cut its output between keys out of order: {} then {}",
            hex(last),
            hex(k)
        ))
    })
}

#[cfg(test)]
mod cut_join_read {
    use super::*;

    /// The join is the fence that opens at the key above the last one
    /// written; an output with no key written, and keys out of order, are
    /// errors, which no store's merge reaches (`check_options`).
    #[test]
    fn a_cut_with_no_key_written_is_an_error() {
        assert_eq!(cut_join(Some(b"abc"), b"abd").unwrap(), b"abd".to_vec());
        assert_eq!(cut_join(Some(b"ab"), b"b").unwrap(), b"b".to_vec());
        let e = cut_join(None, b"k").unwrap_err().to_string();
        assert!(e.contains("no room for the record of its first key"), "{e}");
        let e = cut_join(Some(b"b"), b"a").unwrap_err().to_string();
        assert!(e.contains("out of order"), "{e}");
    }
}

/// A merge output's temp name, by its id.
pub(super) fn merge_output_tmp(dir: &Path, id: u64) -> PathBuf {
    dir.join(format!("compact-{id:08}.tmp"))
}

/// What a merge's inputs hold together, where the merge announces its
/// outputs (`Piece::bytes`): a store under a cipher, whose cache gives way
/// ahead of them, and a store kept in one file, whose data file gives each
/// the room it will fill, so that none is moved for outgrowing it. Nothing
/// asked of a store of files.
pub(super) fn announced_inputs(dir: &Path, inputs: &[String]) -> u64 {
    if !vault::announces(dir) {
        return 0;
    }
    inputs
        .iter()
        .filter_map(|n| vault::len(dir.join(n)).ok())
        .sum()
}

/// Pass two of a merge: keys arrive in rank order and go into the piece
/// their rank belongs to, with a writer opened at each piece's first rank
/// and finished and renamed at its last. The same
/// emitter serves both ways of finding keys, so the two arms compared
/// differ only in that.
pub(super) struct Emitter<'a, R: MergeRest> {
    /// The merge's rest, for the wait an output's envelope is
    /// (`MergeRest::unheld`).
    pub(super) rest: R,
    pub(super) dir: &'a Path,
    pub(super) opts: &'a SegmentOptions,
    pub(super) sync_every: usize,
    pub(super) inline_max: usize,
    pub(super) pieces: Vec<Piece>,
    pub(super) pi: usize,
    pub(super) r: usize,
    pub(super) w: Option<PieceWriter>,
    /// The sequence the merge covers, which its outputs' names carry.
    pub(super) end_seq: u64,
    /// The store's counter each output takes its id from as it is opened,
    /// and the ids taken, for a refusal's removal of what it wrote
    /// (`remove_merge_leavings`).
    pub(super) ids: &'a Shared,
    pub(super) taken: &'a std::sync::Mutex<Vec<u64>>,
    /// The outputs ended ahead of a key whose record could take them past
    /// the key section's limit (`Emitter::cut`), and whether they are: off
    /// under a test's `Options::merge_past_recs`, which reaches the
    /// writer's refusal behind both cuts, the plan's and this one.
    pub(super) cuts: u64,
    pub(super) cut_on: bool,
    /// A test's cut point short of the limit (`Db::set_merge_cut_bytes`),
    /// set on each output at its open.
    pub(super) cut_at: Option<usize>,
    /// Outputs a cut finished whose waits that rest the walk are owed to
    /// its next rest (`Emitter::finish_piece`).
    pub(super) unrested: Vec<String>,
    pub(super) out: Vec<String>,
    /// Keys written to the output in hand that no partition among the
    /// inputs held (`Emitter::fresh`), and the outputs finished with none:
    /// with a partition's fences and its key count, such an output holds
    /// that partition's keys and no others (`Options::identity_by_keys`).
    pub(super) fresh: u64,
    pub(super) kept_keys: Vec<String>,
    /// Each output's form file built as it is finished
    /// (`Options::zpages_build_at_finish`).
    pub(super) zfinish: Option<std::sync::Arc<ZFinish>>,
    /// Whether a call waits for the merge (`MergePlan::waited`).
    pub(super) waited: bool,
    /// The syncs the outputs' writers made behind them
    /// (`SegmentOptions::sync_ahead`).
    pub(super) syncs: u64,
    /// The outputs whose writers started a helper.
    pub(super) helpers: u64,
}

impl<R: MergeRest> Emitter<'_, R> {
    /// Validate that the visited rank belongs to the current piece and that
    /// `k`, if given, lies inside its fence; open the piece's writer at its
    /// first rank. Returns the piece's last rank.
    pub(super) fn enter(&mut self, k: Option<&[u8]>) -> Result<usize> {
        let p = self
            .pieces
            .get(self.pi)
            .ok_or_else(|| internal("merge visited a key past its last piece"))?;
        // The slices tile the ranks; a key that belongs to no piece is a
        // key that would have been dropped, silently, on the way to disk.
        if self.r < p.from || self.r >= p.to {
            let all: Vec<String> = self
                .pieces
                .iter()
                .map(|q| {
                    format!(
                        "[{}, {}) [{}, {})",
                        q.from,
                        q.to,
                        hex(&q.lo),
                        q.hi.as_deref().map(hex).unwrap_or_default()
                    )
                })
                .collect();
            return Err(internal(&format!(
                "merge slices leave a key unassigned: rank {} against piece {} of {}, ranks [{}, {}); the pieces: {}",
                self.r,
                self.pi,
                self.pieces.len(),
                p.from,
                p.to,
                all.join(" | ")
            )));
        }
        // Insurance against the class of bug that produced this line: a
        // merge told to write a fence must contain what it writes, or the
        // read path will deny it and no test will say so.
        if let Some(k) = k {
            if (!p.lo.is_empty() && k < p.lo.as_slice())
                || p.hi.as_ref().is_some_and(|h| k >= h.as_slice())
            {
                return Err(internal(&format!(
                    "compaction would write a key outside its fence: key {} at rank {} of piece {} of {}, ranks [{}, {}), fence [{}, {})",
                    hex(k),
                    self.r,
                    self.pi,
                    self.pieces.len(),
                    p.from,
                    p.to,
                    hex(&p.lo),
                    p.hi.as_deref().map(hex).unwrap_or_default()
                )));
            }
        }
        let (from, to, bytes) = (p.from, p.to, p.bytes);
        if self.r == from {
            let id = self.take_id();
            self.pieces[self.pi].id = Some(id);
            let tmp = merge_output_tmp(self.dir, id);
            let _ = vault::remove_file(&tmp);
            let mut w = PieceWriter::create(&tmp, self.opts, self.sync_every, self.inline_max)
                .map_err(|e| vault::context(e, "compact create"))?;
            if self.cut_on {
                let c = recs_cut_of(w.0.recs_cap, self.inline_max);
                w.0.recs_cut = self.cut_at.map_or(c, |a| c.min(a));
            }
            self.w = Some(w);
            if bytes > 0 {
                vault::expect(&tmp, bytes);
            }
        }
        Ok(to)
    }

    /// Advance past the visited rank; finish, rename and publish the piece
    /// at its last one.
    #[inline]
    pub(super) fn leave(&mut self, to: usize) -> Result<()> {
        self.r += 1;
        if self.r == to {
            return self.leave_piece();
        }
        Ok(())
    }

    /// `leave` at a piece's last rank: the piece finished, renamed and
    /// published. Out of line: written into `leave`, the step every key of
    /// a merge takes carried this body's frame, twenty-one instructions a
    /// key for an increment and a compare, and one more the day the body
    /// was given a second way to finish (`scripts/cost.sh`, the merge
    /// probe).
    #[cold]
    #[inline(never)]
    pub(super) fn leave_piece(&mut self) -> Result<()> {
        // What a cut left owed, at the walk's first rest after it.
        for name in std::mem::take(&mut self.unrested) {
            self.rest_output(&name)?;
        }
        self.finish_piece(true)
    }

    /// The output in hand finished, renamed and counted out; with `rest`,
    /// its envelope written and its form file built, waits that rest the
    /// walk (`MergeRest::unheld`). A cut finishes an output before the key
    /// it is ahead of is written, while the walk holds that key lent
    /// (`Emitter::cut`): there the two are owed to the walk's next rest
    /// (`unrested`), since a rest gives the cache leave to evict the bytes
    /// the key stands in, and under a cipher with a cache too small for its
    /// stores the key read as another's.
    pub(super) fn finish_piece(&mut self, rest: bool) -> Result<()> {
        let mut w = self
            .w
            .take()
            .ok_or_else(|| internal("merge piece not open"))?;
        // A merge's output, which its finish says in its first page
        // (`MERGE_NOTE_MAGIC`). Here and not where the writer is made:
        // in `enter`, every key's step, or in the merge's body, the note's
        // lines moved the code of the walk that runs every key, fifteen
        // instructions a key and twenty-eight (`merge` under
        // `scripts/cost.sh`). An output a fence with no rank leaves empty
        // says nothing: an open passes over a segment of no keys.
        w.set_merge_output(self.end_seq)?;
        // The count read after the finish: a merge's records are
        // inline in its key section, which the finish writes, and the
        // helper syncs behind those writes until the finish stops it.
        let flushes = w.helper_flushes();
        self.helpers += u64::from(w.helper_started());
        w.count_held_in(self.ids);
        let p = &self.pieces[self.pi];
        let id = p.id.ok_or_else(|| internal("merge piece not opened"))?;
        let tmp = merge_output_tmp(self.dir, id);
        // A test's (`Shared::twin_id`): the name an older release could
        // give two outputs of two merges, its temp name its own.
        #[cfg(test)]
        let id = self.ids.twin_id(id);
        let name = merge_output_name(id, self.end_seq, &p.lo, p.hi.as_deref());
        let (seg, ord) = w
            .finish_unsynced()
            .map_err(|e| vault::context(e, "compact finish"))?;
        self.syncs += flushes.load(AtomicOrdering::Relaxed);
        let home = self.ids.home(self.dir);
        let ord = home.merge_ord(self.waited, &name, &ord)?;
        merge_landing(seg, ord).map_err(|e| vault::context(e, "compact finish"))?;
        vault::rename(&tmp, self.dir.join(&name))?;
        self.out.push(name.clone());
        if std::mem::take(&mut self.fresh) == 0 {
            self.kept_keys.push(name.clone());
        }
        if rest {
            self.rest_output(&name)?;
        } else {
            self.unrested.push(name);
            debug_assert!(
                self.unrested.len() <= 1,
                "a merge owes the rests of {} outputs a cut finished",
                self.unrested.len()
            );
        }
        self.pi += 1;
        Ok(())
    }

    /// What cuts owed the walk's rest (`finish_piece`), paid.
    #[cold]
    #[inline(never)]
    pub(super) fn pay_owed(&mut self) -> Result<()> {
        for name in std::mem::take(&mut self.unrested) {
            self.rest_output(&name)?;
        }
        Ok(())
    }

    /// An output's waits that rest the walk: its envelope, and its form
    /// file.
    pub(super) fn rest_output(&mut self, name: &str) -> Result<()> {
        // Under a cipher the piece's envelope is written now, where a
        // plain merge's writer has just fsynced the piece, and not
        // with the merge's other outputs at its end: a piece with its
        // envelope is the cache's to hold or to let go
        // (`Vault::settled`), and a merge that kept every output in
        // memory until its last would hold what it rewrote, whole.
        // The write is a wait that reads none of the merge's inputs,
        // and says so: the walk asks for what it was lent again at
        // its next step (`MergeRest::unheld`).
        let dir = self.dir;
        self.rest.unheld(|| vault::persist_one(dir, name))?;
        // Its form file, from the pages just written, while the merge
        // goes on to the next output. The wait for a builder's slot is
        // a wait that reads none of the merge's inputs, as the write
        // above is: the builds it waits for read through the cache and
        // breathe at their rests until the evictor gives back, and the
        // evictor waits for every hold, so under the merge's hold the
        // three waited on each other and the cache filled to the bound.
        if let Some(z) = &self.zfinish {
            self.rest.unheld(|| z.build(name));
        }
        Ok(())
    }

    /// An output's id, taken from the store's counter as the output is
    /// made, so that no seal, run or other merge can be handed it: the
    /// ids a merge reserved ahead were its count of parts four times
    /// over, and the slices of a fence cut by its keys can outnumber them.
    #[cold]
    pub(super) fn take_id(&mut self) -> u64 {
        let id = self.ids.next_seg.fetch_add(1, AtomicOrdering::Relaxed);
        if let Ok(mut t) = self.taken.lock() {
            t.push(id);
        }
        id
    }

    /// The output in hand ended ahead of `k`, whose record could take its
    /// key section past the limit (`SegmentWriter::recs_full`), and the
    /// rest of its ranks given to a new output, joined at `cut_join`. The
    /// walk marked `k` fresh, if it is, before it asked for it (`fresh`):
    /// the finished output takes the count as it stands, and the new one,
    /// which `k` is written to, starts at one where that count was above
    /// zero, since `k` may be the key marked. It only ever loses a carry:
    /// an output that holds a key no partition held is never taken for a
    /// partition's keys (`kept_keys`).
    #[cold]
    #[inline(never)]
    pub(super) fn cut(&mut self, k: &[u8]) -> Result<()> {
        let last = self.w.as_ref().and_then(|w| w.last_key());
        // A test's cut point short of the limit asks where the output holds
        // no key yet, and its first key is taken: the open holds every
        // record under the limit itself (`check_options`).
        if last.is_none() && self.cut_at.is_some() {
            return Ok(());
        }
        let join = cut_join(last, k)?;
        let r = self.r;
        let p = &mut self.pieces[self.pi];
        let left = (p.to - r) as u128;
        let rest_bytes = (u128::from(p.bytes) * left / (p.to - p.from).max(1) as u128) as u64;
        let rest = Piece {
            from: r,
            to: p.to,
            lo: join.clone(),
            hi: p.hi.take(),
            id: None,
            bytes: rest_bytes,
        };
        p.to = r;
        p.hi = Some(join);
        p.bytes -= rest_bytes.min(p.bytes);
        self.pieces.insert(self.pi + 1, rest);
        self.cuts += 1;
        let carried = self.fresh > 0;
        self.finish_piece(false)?;
        self.fresh = u64::from(carried);
        Ok(())
    }

    pub(super) fn key(
        &mut self,
        k: &[u8],
        pull: impl FnOnce(&mut PieceWriter) -> Result<()>,
    ) -> Result<()> {
        // A partition merge writes the bottom level, so no output extent
        // carries the tombstone flag: there is nothing older left for it
        // to mask.
        self.key_with(k, false, pull)
    }

    pub(super) fn key_with(
        &mut self,
        k: &[u8],
        tombstone: bool,
        pull: impl FnOnce(&mut PieceWriter) -> Result<()>,
    ) -> Result<()> {
        // Asked before the key is begun: its values go into the output's
        // blocks as they are pulled, so a key is never moved once begun.
        // The cut is out of line and the key's own path stays here, so the
        // walk's closure compiles into the walk: a cold path that took the
        // pull was a function of its own, 43 instructions a key of the
        // merge probe (`scripts/cost.sh`).
        let cut = self.w.as_ref().is_some_and(|w| w.recs_full(k.len()));
        if cut {
            self.cut(k)?;
        }
        let to = self.enter(Some(k))?;
        let w = self
            .w
            .as_mut()
            .ok_or_else(|| internal("merge piece not open"))?;
        w.begin(k)?;
        pull(w)?;
        w.end_with(tombstone)?;
        if cut {
            // What the cut owed the walk's rest paid now, the key written,
            // where the walk holds nothing it will not ask for again, as at
            // `leave_piece`'s own rests: a piece cut many times in a row so
            // owes one output at a time, never the envelopes of all it
            // rewrote.
            self.pay_owed()?;
        }
        self.leave(to)
    }

    /// A rank whose key has nothing live. It still belongs to a piece, and
    /// the piece is still opened and finished around it, so the fence
    /// tiling survives even a partition whose every key was deleted.
    pub(super) fn skip(&mut self) -> Result<()> {
        let to = self.enter(None)?;
        self.leave(to)
    }

    /// The key about to be written is one no partition among the inputs
    /// held: the output it goes to holds a key its range's partition did
    /// not.
    pub(super) fn fresh(&mut self) {
        self.fresh += 1;
    }

    pub(super) fn finish(mut self, total: usize) -> Result<MergeOut> {
        if self.r != total || self.pi != self.pieces.len() {
            return Err(internal("merge ended with a piece still open"));
        }
        for name in std::mem::take(&mut self.unrested) {
            self.rest_output(&name)?;
        }
        Ok(MergeOut {
            names: self.out,
            kept_keys: self.kept_keys,
        })
    }
}

/// A merge's outputs, and those of them it wrote no key into but keys a
/// partition among its inputs held (`Emitter::fresh`), in the outputs'
/// order.
#[derive(Default)]
pub(super) struct MergeOut {
    pub(super) names: Vec<String>,
    pub(super) kept_keys: Vec<String>,
}

pub(super) fn compact_run<R: MergeRest>(plan: MergePlan, rest: R) -> Result<MergeOut> {
    let MergePlan {
        dir,
        inputs,
        ids,
        taken,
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
        counts,
        read_ahead,
        ahead_shares,
        zfinish,
        waited,
    } = plan;
    let mut steps = MergeSteps::new();
    if background_io == BackgroundIo::Low {
        low_io_priority();
    }
    let opened = merge_open_inputs(
        &dir,
        &inputs,
        &opts,
        read_ahead,
        counts.as_deref(),
        "compact",
        rest,
    )?;
    let blobs: Vec<&Blob<MmapBytes>> = opened.iter().collect();
    steps.step("open");

    // The inputs' ordered indexes, for the first pass's keys where a head
    // is a whole key: opened beside the records, the prefix learned off
    // each input's first key as `Seg::open` learns it. An input whose
    // heads cannot say, or whose index will not open, reads its keys off
    // the records. Both passes read off the records streamed a merge's
    // inputs through the page cache twice: 5.2 GB for a store of 1.3
    // rewritten whole at ten million keys under 1.25 GiB.
    let ords_opened: Vec<Option<crate::ordindex::OrdIndex>> = inputs
        .iter()
        .zip(&blobs)
        .map(|(name, b)| {
            let oname = Db::ord_name_for(name)?;
            let row = key_row_crc(b).ok()?;
            let mut ord = ids.home(&dir).open_ord(&oname, b.keys(), row).ok()?;
            ord.learn_prefix(b.key_at(0)?);
            let mut buf = Vec::new();
            ord.whole_key_at(0, &mut buf)?;
            Some(ord)
        })
        .collect();
    let ords: Vec<Option<&crate::ordindex::OrdIndex>> =
        ords_opened.iter().map(Option::as_ref).collect();
    if let Some(c) = &counts {
        let by_heads = ords.iter().filter(|o| o.is_some()).count() as u64;
        c.merge_head_inputs
            .fetch_add(by_heads, AtomicOrdering::Relaxed);
        c.merge_record_inputs
            .fetch_add(inputs.len() as u64 - by_heads, AtomicOrdering::Relaxed);
    }

    // Pass one: every distinct key once, in order, into the slicer, which
    // holds only what the slices are taken from (`Slicer`).
    let mut slicer = Slicer::new(fences.as_deref(), parts, max_keys, opts.maps());
    merge_keys(&blobs, &ords, rest, |k, _| {
        slicer.push(k);
        Ok(())
    })
    .map_err(|e| UnreadInput::named(e, "compact", &dir, &inputs))?;
    let Some((slices, given, total)) = slicer.finish() else {
        return Ok(MergeOut::default());
    };
    steps.step("keys");

    let mut pieces = Vec::with_capacity(slices.len());
    let mut empties: Vec<String> = Vec::new();
    let of_inputs = announced_inputs(&dir, &inputs);
    for (pi, &(from, to)) in slices.iter().enumerate() {
        let (lo, hi) = given[pi].clone();
        if from >= to {
            let id = ids.next_seg.fetch_add(1, AtomicOrdering::Relaxed);
            if let Ok(mut t) = taken.lock() {
                t.push(id);
            }
            let name = merge_output_name(id, end_seq, &lo, hi.as_deref());
            let tmp = merge_output_tmp(&dir, id);
            // A fence with no rank: pass two visits none of it, so its
            // empty partition is written here, as the emitter writes one
            // around a slice whose every key is dead.
            let _ = vault::remove_file(&tmp);
            let w = PieceWriter::create(&tmp, &opts, sync_every, inline_max)
                .map_err(|e| vault::context(e, "compact create"))?;
            let (seg, ord) = w
                .finish_unsynced()
                .map_err(|e| vault::context(e, "compact finish"))?;
            let ord = ids.home(&dir).merge_ord(waited, &name, &ord)?;
            merge_landing(seg, ord).map_err(|e| vault::context(e, "compact finish"))?;
            vault::rename(&tmp, dir.join(&name))?;
            empties.push(name);
            continue;
        }
        pieces.push(Piece {
            from,
            to,
            lo,
            hi,
            id: None,
            bytes: (u128::from(of_inputs) * (to - from) as u128 / total.max(1) as u128) as u64,
        });
    }

    // Pass two: values, in rank order, into one piece per slice.
    let mut em = Emitter {
        rest,
        dir: &dir,
        opts: &opts,
        sync_every,
        inline_max,
        pieces,
        pi: 0,
        r: 0,
        w: None,
        end_seq,
        ids: &ids,
        taken: &taken,
        cuts: 0,
        cut_on,
        cut_at,
        unrested: Vec::new(),
        out: Vec::new(),
        fresh: 0,
        kept_keys: Vec::new(),
        zfinish: zfinish.clone(),
        waited,
        syncs: 0,
        helpers: 0,
    };
    // Tombstones end here. Every merge writes the bottom level, so for each
    // key the inputs older than its newest flagged extent are dropped, the
    // flag itself is not carried, and a key with nothing live is left out
    // -- which is how a delete gets its bytes back.
    let mut ahead = MergeAhead::new(&blobs, read_ahead, ahead_shares, counts.clone());
    // The inputs that are partitions: a key none of them holds is one the
    // output's range did not have (`Emitter::fresh`).
    let from_partition: Vec<bool> = inputs.iter().map(|n| n.starts_with("par-")).collect();
    let mut blocks = vec![crate::flatindex::RunsApart::default(); blobs.len()];
    // The key's records, one an input that holds it: parsed once, for what
    // they say of the key and for their values.
    let mut records = Vec::with_capacity(blobs.len());
    merge_ranks(&blobs, rest, |k, tied| {
        records.clear();
        let mut start = 0usize;
        let mut live = 0u64;
        for (j, &(i, rank)) in tied.iter().enumerate() {
            if let Some(a) = ahead.as_mut() {
                a.at(&blobs, i, rank);
            }
            let Some((_, exts, tail)) = blobs[i].exts_at_full(rank) else {
                return Err(input_read_failed(
                    &dir,
                    &inputs[i],
                    blobs[i].unread_record(rank),
                ));
            };
            if !blocks[i].takes_all(&exts) {
                return Err(input_read_failed(&dir, &inputs[i], bytes_of_two()));
            }
            if exts.iter().any(|e| e.is_tombstone()) {
                start = j;
                live = 0;
            }
            live += exts.iter().map(|e| u64::from(e.records())).sum::<u64>();
            records.push((i, exts, tail));
        }
        if live == 0 {
            records.clear();
            return em.skip();
        }
        if !tied.iter().any(|&(i, _)| from_partition[i]) {
            em.fresh();
        }
        let put = em.key(k, |w| {
            for (i, exts, tail) in &records[start..] {
                blobs[*i]
                    .values_of(exts, tail, |v| w.value(v))
                    .map_err(|e| input_read_failed(&dir, &inputs[*i], e))?;
            }
            Ok(())
        });
        // None is held across a step, at which the walk may rest.
        records.clear();
        put
    })
    .map_err(|e| UnreadInput::named(e, "compact", &dir, &inputs))?;
    steps.step("values");
    if let Some(c) = &counts {
        c.merge_syncs.fetch_add(em.syncs, AtomicOrdering::Relaxed);
        c.merge_cap_cuts.fetch_add(em.cuts, AtomicOrdering::Relaxed);
        c.merge_helpers
            .fetch_add(em.helpers, AtomicOrdering::Relaxed);
    }
    let mut out = em.finish(total)?;
    out.names.extend(empties);
    // A merge's outputs under a cipher: their envelopes, on this thread,
    // where a plain merge's writer fsynced each.
    // A merge that read a file that did not read has written what it was
    // given, a key short of its values or a rank short of its key, and
    // its outputs replace its inputs: refused here, before they are named.
    vault::check(&dir)?;
    // Waited for holding nothing, as each output's is (`rest_output`): the
    // write takes its turn behind any other envelope's.
    rest.unheld(|| vault::persist(&dir, || Db::with_ords(&out.names)))?;
    // The directory's fsync that names the outputs is the caller's, after
    // this returns (`compact_job`), outside the step timed here.
    steps.step("finish");
    if steps.on {
        let bytes: u64 = inputs
            .iter()
            .filter_map(|n| vault::len(dir.join(n)).ok())
            .sum();
        steps.print("merge", total, bytes);
    }
    Ok(out)
}

/// A merge's input refused as damaged (`ErrorKind::InvalidData`), by the
/// merge's open of it or by a read of its records or of their values: its
/// name and the refusal's words, carried in the merge's error so that its
/// landing keeps the damage for the store (`Maint::join_merge`) and no merge
/// reads the input again.
#[derive(Debug)]
pub(super) struct InputDamage {
    pub(super) name: String,
    pub(super) why: String,
}

impl InputDamage {
    #[cold]
    pub(super) fn error(name: &str, why: String) -> std::io::Error {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            InputDamage {
                name: name.to_string(),
                why,
            },
        )
    }

    /// The damage `e` carries, if it is a merge input's.
    pub(super) fn of(e: &std::io::Error) -> Option<&InputDamage> {
        e.get_ref()?.downcast_ref::<InputDamage>()
    }
}

/// An input in which two keys name the same bytes of a block
/// (`RunsApart::takes_all`).
#[cold]
#[inline(never)]
pub(super) fn bytes_of_two() -> std::io::Error {
    let why = "supdb: two keys name the same bytes of a block";
    std::io::Error::new(std::io::ErrorKind::InvalidData, why)
}

/// An input's record that a merge's walk of the keys could not read: the
/// input's place among the walk's, which knows no names, and the reason.
#[derive(Debug)]
pub(super) struct UnreadInput(usize, std::io::Error);

impl UnreadInput {
    #[cold]
    #[inline(never)]
    fn error(i: usize, why: std::io::Error) -> std::io::Error {
        std::io::Error::new(why.kind(), UnreadInput(i, why))
    }

    /// `e`, or where it is one of these the failed read by `what` of the
    /// input it names (`input_failed`).
    #[cold]
    #[inline(never)]
    pub(super) fn named(
        e: std::io::Error,
        what: &str,
        dir: &Path,
        inputs: &[String],
    ) -> std::io::Error {
        match e.downcast::<UnreadInput>() {
            Ok(UnreadInput(i, why)) => input_failed(dir, what, &inputs[i], why),
            Err(e) => e,
        }
    }
}

impl std::fmt::Display for UnreadInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.1.fmt(f)
    }
}

impl std::error::Error for UnreadInput {}

/// A merge's read of a value out of the input `name` that failed: the
/// input's damage, kept as its open's refusal is, where a block did not
/// read as it was written, and otherwise the error, the input with it.
#[cold]
#[inline(never)]
pub(super) fn input_read_failed(dir: &Path, name: &str, e: std::io::Error) -> std::io::Error {
    input_failed(dir, "compact", name, e)
}

/// `input_read_failed`, for the work `what` names: a merge's read, or a
/// promotion's open of a segment under its new name. The words name it as the
/// store's messages do (`vault::shown`), and the damage by its own name.
/// Under a cipher a chunk that did not decrypt reads as bytes that are not
/// there, and the reader's complaint about them is no damage of the input's:
/// the cache's failure is the answer, as an open's is (`Seg::refused`).
pub(super) fn input_failed(
    dir: &Path,
    what: &str,
    name: &str,
    e: std::io::Error,
) -> std::io::Error {
    if let Err(failed) = vault::check(dir) {
        return failed;
    }
    let input = format!("{what} input {}", vault::shown(dir, name));
    if e.kind() == std::io::ErrorKind::InvalidData && !vault::is_sync_failure(&e) {
        InputDamage::error(name, format!("{input}: {e}"))
    } else {
        vault::context(e, &input)
    }
}

impl std::fmt::Display for InputDamage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.why)
    }
}

impl std::error::Error for InputDamage {}

/// A merge's inputs, each mapped by name for the merge's own walk and its
/// key section verified against its checksum row as it opens, which reads
/// the whole section. Each open's verification asks the kernel
/// `read_ahead` bytes ahead of its walk (`BlobOptions::read_ahead`), and
/// the asks are counted where `counts` is given: that verification is the
/// merge's one sequential read of its inputs, and out of core it faulted
/// one kernel readahead window a wait behind the readers. A merge that
/// skipped it, under the store's trust in what it had verified at its
/// open, took the same faults in its value pass and no less wall: the
/// section holds the records whose values are inline, so the value pass
/// after the verification ran from the cache.
pub(super) fn merge_open_inputs<R: MergeRest>(
    dir: &Path,
    inputs: &[String],
    opts: &SegmentOptions,
    read_ahead: usize,
    counts: Option<&Shared>,
    what: &str,
    rest: R,
) -> Result<Vec<Blob<MmapBytes>>> {
    let mut blobs = Vec::with_capacity(inputs.len());
    for name in inputs {
        let b = Blob::open_with(
            rest.open_input(&dir.join(name))?,
            crate::blob::BlobOptions {
                verify_checksums: opts.checksums,
                verify_index: true,
                read_ahead,
                ..Default::default()
            },
        )
        .map_err(|e| input_failed(dir, what, name, e.into()))?;
        if let Some(c) = counts {
            let (asks, bytes) = b.open_ahead();
            c.merge_ahead_asks.fetch_add(asks, AtomicOrdering::Relaxed);
            c.merge_ahead_bytes
                .fetch_add(bytes, AtomicOrdering::Relaxed);
        }
        blobs.push(b);
    }
    Ok(blobs)
}

impl Db {}

/// This thread's minor faults so far, from `/proc/thread-self/stat`; for
/// the `finishsteps` line alone.
// The door (tests/data/door.txt): a /proc read for a trace (G3: Memory).
#[allow(clippy::disallowed_methods)]
pub(super) fn thread_minflt() -> u64 {
    std::fs::read_to_string("/proc/thread-self/stat")
        .ok()
        .and_then(|s| {
            let rest = s.rsplit_once(')')?.1;
            rest.split_whitespace().nth(7)?.parse().ok()
        })
        .unwrap_or(0)
}

/// This thread's major faults so far, from `/proc/thread-self/stat`; for
/// the merge trace's `mergejob` line alone.
// The door (tests/data/door.txt): a /proc read for a trace (G3: Memory).
#[allow(clippy::disallowed_methods)]
pub(super) fn thread_majflt() -> u64 {
    std::fs::read_to_string("/proc/thread-self/stat")
        .ok()
        .and_then(|s| {
            let rest = s.rsplit_once(')')?.1;
            rest.split_whitespace().nth(9)?.parse().ok()
        })
        .unwrap_or(0)
}

/// The thread's wait for a core so far, nanoseconds, the second field of
/// `/proc/thread-self/schedstat`; for the merge trace's `mergejob` line
/// alone, where a merge's wall less its CPU and this wait is the time it
/// was blocked.
// The door (tests/data/door.txt): a /proc read for a trace (G3: Memory).
#[allow(clippy::disallowed_methods)]
pub(super) fn thread_runq() -> u64 {
    std::fs::read_to_string("/proc/thread-self/schedstat")
        .ok()
        .and_then(|s| s.split_whitespace().nth(1)?.parse().ok())
        .unwrap_or(0)
}

/// A merge job's own account under `SUPDB_MERGE_TRACE`: at each step the
/// wall since the job began, the thread's CPU and its major faults, so a
/// merge's time is read as its work or its waits on the device, and at its
/// end the thread's wait for a core, which tells a merge short of a core
/// from one blocked on something. Off, a branch a step.
pub(super) struct MergeSteps {
    pub(super) on: bool,
    pub(super) t0: std::time::Instant,
    pub(super) cpu0: u64,
    pub(super) flt0: u64,
    pub(super) runq0: u64,
    pub(super) out: String,
}

impl MergeSteps {
    pub(super) fn new() -> MergeSteps {
        let on = switch!("SUPDB_MERGE_TRACE");
        MergeSteps {
            on,
            t0: std::time::Instant::now(),
            cpu0: if on { thread_cpu_ns() } else { 0 },
            flt0: if on { thread_majflt() } else { 0 },
            runq0: if on { thread_runq() } else { 0 },
            out: String::new(),
        }
    }

    pub(super) fn step(&mut self, name: &str) {
        if !self.on {
            return;
        }
        use std::fmt::Write as _;
        let _ = write!(
            self.out,
            " {name} {:.1}/{:.1}/{}",
            self.t0.elapsed().as_secs_f64() * 1e3,
            thread_cpu_ns().saturating_sub(self.cpu0) as f64 / 1e6,
            thread_majflt().saturating_sub(self.flt0)
        );
    }

    pub(super) fn print(&self, what: &str, keys: usize, bytes_in: u64) {
        if self.on {
            eprintln!(
                "mergejob t={:.6} {what} keys {keys} mb_in {:.1} wall/cpu/majflt{} runq_ms {:.1}",
                mono_secs(),
                bytes_in as f64 / (1u64 << 20) as f64,
                self.out,
                thread_runq().saturating_sub(self.runq0) as f64 / 1e6
            );
        }
    }
}

/// The sleeps of every store's threads in this process, the segment work's
/// and the upkeep thread's (`idle_process_sleeps`).
pub(super) static IDLE_PROCESS_SLEEPS: AtomicU64 = AtomicU64::new(0);

/// How many times any store's threads fell asleep with no deadline in this
/// process: zero over a run whose every store was opened with
/// `Options::idle_sleep` off, which the instruction count holds its probes
/// to (scripts/cost.sh).
#[doc(hidden)]
pub fn idle_process_sleeps() -> u64 {
    IDLE_PROCESS_SLEEPS.load(AtomicOrdering::Relaxed)
}

/// `SUPDB_DRAIN_STEPS`, read once: the segment writer's finish prints
/// its own steps under it (`finishsteps`).
pub(super) fn finish_steps_on() -> bool {
    switch!("SUPDB_DRAIN_STEPS")
}

/// A flush's drain, stamped where its chain crosses a thread or waits
/// on the device, and printed as one `drainsteps` line on stderr at the
/// writer's return when `SUPDB_DRAIN_STEPS` is set: microseconds from
/// the flush's entry to the seal handed over, the seal thread's start,
/// its segments in place, its fsync done, the segment work's
/// readable landing begun and done, the seal thread joined, the manifest
/// published, the drain's decisions done, and the writer back. Off, a
/// branch per step; what it priced was where a ten-thousand-key drain's
/// time went between three threads.
pub(super) struct DrainSteps {
    pub(super) on: bool,
    pub(super) epoch: std::time::Instant,
    pub(super) at: [AtomicU64; DRAIN_STEP_NAMES.len()],
}

/// What a direct run's finish hands the rest of its close: whether the
/// run holds a tombstone, whether the close named it the store's first
/// partition before the finish, the
/// segment's file, the ordered index's bytes and the landing's facts
/// where the finish took them.
pub(super) type DirectFinished = (
    bool,
    bool,
    vault::File,
    crate::ordindex::IndexBytes,
    Option<(BlockedBloom, Tombs)>,
);

pub(super) const DRAIN_STEP_NAMES: [&str; 19] = [
    "flush",
    "handed",
    "jobstart",
    "finished",
    "ordwritten",
    "linked",
    "readable",
    "fsynced",
    "landstart",
    "landed",
    "joined",
    "published",
    "drained",
    "back",
    "presynced",
    "sorted",
    "snapped",
    "readers",
    "beside",
];

impl DrainSteps {
    pub(super) fn new() -> DrainSteps {
        DrainSteps {
            on: switch!("SUPDB_DRAIN_STEPS"),
            epoch: std::time::Instant::now(),
            at: Default::default(),
        }
    }

    pub(super) fn stamp(&self, i: usize) {
        if self.on {
            self.at[i].store(
                self.epoch.elapsed().as_nanos() as u64,
                AtomicOrdering::Relaxed,
            );
        }
    }

    /// The line, from the flush's entry; steps a drain did not reach
    /// (no seal to hand) print as a dash.
    pub(super) fn report(&self) {
        if !self.on {
            return;
        }
        let t0 = self.at[0].load(AtomicOrdering::Relaxed);
        let mut line = String::from("drainsteps us");
        for (i, name) in DRAIN_STEP_NAMES.iter().enumerate().skip(1) {
            let t = self.at[i].load(AtomicOrdering::Relaxed);
            if t >= t0 {
                line.push_str(&format!(" {name} {:.0}", (t - t0) as f64 / 1e3));
            } else {
                line.push_str(&format!(" {name} -"));
            }
        }
        eprintln!("{line}");
    }
}

/// `SealWaits` counted where the segment work runs, which may not be the
/// writer's thread, and the time of each landing and each merge's.
#[derive(Default)]
pub(super) struct SealCounts {
    /// Reads and scans over a store with pieces and no partition made
    /// through no handle of a caller's: the writer's own.
    pub(super) unshaped: AtomicU64,
    pub(super) join_wait_ns: AtomicU64,
    pub(super) drain_wait_ns: AtomicU64,
    pub(super) publish_ns: AtomicU64,
    pub(super) blocked_joins: AtomicU64,
    pub(super) joins: AtomicU64,
    pub(super) publishes: AtomicU64,
    pub(super) seal_ns: AtomicU64,
    pub(super) merge_ns: AtomicU64,
    pub(super) merges: AtomicU64,
    /// Merges of pieces with each other among them (`Maint::start_gathers`).
    pub(super) gathers: AtomicU64,
    pub(super) plans: AtomicU64,
    /// Looks of the idle plan that planned nothing again, the store being
    /// as the last one left it (`Maint::idle_settled`).
    pub(super) plans_kept: AtomicU64,
    pub(super) merges_beside: AtomicU64,
    /// Partition merges started past `merge_parallel`, in a write-only
    /// stretch (`Options::merge_parallel_quiet`).
    pub(super) merges_quiet: AtomicU64,
    pub(super) held_landings: AtomicU64,
    pub(super) readable_held: AtomicU64,
    pub(super) looks_held: AtomicU64,
    /// Retired files whose unlink failed, and those of them owed another
    /// try (`Maint::unlink_retired`).
    pub(super) unlinks_failed: AtomicU64,
    pub(super) unlinks_owed: AtomicU64,
    /// The seal thread's phases, summed over seals: the sort of the frozen
    /// table, the snapshot's build and publish, and the record loop.
    pub(super) seal_sort_ns: AtomicU64,
    pub(super) seal_snap_ns: AtomicU64,
    pub(super) seal_records_ns: AtomicU64,
    pub(super) seal_thread_ns: AtomicU64,
    /// Seals that sorted their table, finding no order on it.
    pub(super) seal_sorts: AtomicU64,
    /// Pieces a seal laid a batch of records at a time
    /// (`Options::seal_lays_runs`).
    pub(super) seal_laid: AtomicU64,
    /// Tables a `sync` handed to a seal without a freeze, by which side
    /// replaced them: the writer at its next write, or the landing. For
    /// a test that wants to know which order it reached.
    pub(super) tail_by_writer: AtomicU64,
    pub(super) tail_by_landing: AtomicU64,
    /// Pieces a range's landing promoted by link (`Maint::promote_ranges`),
    /// and of them the ones cut open-ended against fences a landing since
    /// closed, promoted on their keys; for a test that asserts the arm.
    pub(super) promoted: AtomicU64,
    pub(super) promoted_open: AtomicU64,
    /// Partitions that held no key and gave their range to a neighbour
    /// (`Maint::fold_ranges`).
    pub(super) ranges_given: AtomicU64,
    /// Seals a commit under the threshold started because no seal was
    /// writing (`Options::seal_idle`).
    pub(super) idle_seals: AtomicU64,
    /// Seals a commit under the threshold started because the live
    /// table's blocks reached the room's top (`Db::room_floor`).
    pub(super) room_seals: AtomicU64,
    /// Batches dropped out of the live table: a failed commit's and a
    /// rollback's (`Db::drop_staged`).
    pub(super) batches_dropped: AtomicU64,
    /// The hashed live tables made again without the batch dropped
    /// (`Db::drop_staged`).
    pub(super) tables_remade: AtomicU64,
    /// The batches dropped where they lay though the table was due to be
    /// made again, a reader keeping the one the last such drop replaced
    /// (`Db::remade_is_gone`).
    pub(super) remakes_put_off: AtomicU64,
    /// The times the greatest key was counted again from every segment and
    /// table (`Db::recount_max_key`).
    pub(super) max_key_counts: AtomicU64,
    /// Drains answered once their seal's segments were in place, with its
    /// landings, its fsync and its manifest left to the segment work's loop
    /// (`Options::drain_answers_readable`).
    pub(super) drains_early: AtomicU64,
    /// Seals published from copies of their segments in memory, their syncs
    /// owed (`Options::drain_lands_copied`), and those whose files took the
    /// copies' places.
    pub(super) landings_copied: AtomicU64,
    pub(super) copies_back: AtomicU64,
    /// Ordered indexes written behind their landings or their open
    /// (`Options::ords_behind`), and those never written, their segment
    /// merged away first.
    pub(super) ords_behind: AtomicU64,
    pub(super) ords_unwritten: AtomicU64,
    /// Those that met a test's hold (`Db::hold_ords_behind`).
    pub(super) ords_held: AtomicU64,
    /// Drains that paid the sync they owed beside their seal
    /// (`Options::drain_syncs_beside`).
    pub(super) drains_beside: AtomicU64,
    /// Drains that found a merge in flight and left their scheduling owed
    /// to its landing (`Maint::flush_owed`), and the landings that paid
    /// it.
    pub(super) drains_owed: AtomicU64,
    pub(super) flush_owed_paid: AtomicU64,
    /// Drains whose direct run closed on the writer up to its readable
    /// signal (`Options::close_readable_inline`).
    pub(super) closes_inline: AtomicU64,
    /// Seals named the store's first partition before their finish,
    /// which composed no Bloom.
    pub(super) blooms_left: AtomicU64,
    /// Empty live tables a landing made, for the table it retired where
    /// that one was still live.
    pub(super) landing_tables: AtomicU64,
    /// WAL rotations, at seals or by size; the bytes a rotation left
    /// unsynced in the file it closed, none under a policy that syncs
    /// every commit, which a test holds it to, and the file's tail under
    /// one that does not (`Db::rotate_wal`); and the closed files a later
    /// sync by policy synced.
    pub(super) wal_rotations: AtomicU64,
    pub(super) rotated_unsynced: AtomicU64,
    pub(super) loose_synced: AtomicU64,
    /// Directory barriers the writer made for the temp names of runs of
    /// ordered ingest: one a run at most, at the first sync that
    /// acknowledges a commit of it, and none where a rotation's barrier
    /// had carried the name already (`Db::dir_barrier`).
    pub(super) run_names: AtomicU64,
    /// Runs of ordered ingest that began in a file made ahead of them
    /// (`Options::run_spare`), and the files so made after the store's
    /// first, by the segment work.
    pub(super) run_spares: AtomicU64,
    pub(super) run_spares_made: AtomicU64,
    /// Merge outputs given the key sequence of the partition they rewrote
    /// (`Options::identity_by_keys`).
    pub(super) keyseqs_kept: AtomicU64,
    pub(super) wal_set_aside: AtomicU64,
    pub(super) stale_deletes: AtomicU64,
    pub(super) log_dry_walks: AtomicU64,
    pub(super) open_read_whole: AtomicU64,
    /// Time the writer spent in the seals its commits started: the wait
    /// for room, the freeze, and the seal's writer half.
    pub(super) freeze_ns: AtomicU64,
    /// Freezes by the tables frozen ahead of them, and of the waits for
    /// room the ones the frozen tables' bytes made where their count had
    /// room (`Options::frozen_bytes`), with their time.
    pub(super) frozen_ahead: [AtomicU64; FROZEN_CAP],
    pub(super) frozen_byte_waits: AtomicU64,
    pub(super) frozen_byte_wait_ns: AtomicU64,
}

impl SealCounts {
    pub(super) fn waits(&self) -> SealWaits {
        let get = |a: &AtomicU64| a.load(AtomicOrdering::Relaxed);
        SealWaits {
            join_wait_ns: get(&self.join_wait_ns),
            drain_wait_ns: get(&self.drain_wait_ns),
            publish_ns: get(&self.publish_ns),
            blocked_joins: get(&self.blocked_joins),
            joins: get(&self.joins),
            publishes: get(&self.publishes),
            held_landings: get(&self.held_landings),
            readable_held: get(&self.readable_held),
            looks_held: get(&self.looks_held),
            merges: get(&self.merges),
            gathers: get(&self.gathers),
            plans: get(&self.plans),
            merges_beside: get(&self.merges_beside),
            merges_quiet: get(&self.merges_quiet),
            seal_sort_ns: get(&self.seal_sort_ns),
            seal_snap_ns: get(&self.seal_snap_ns),
            seal_records_ns: get(&self.seal_records_ns),
            seal_thread_ns: get(&self.seal_thread_ns),
            seal_sorts: get(&self.seal_sorts),
            seal_laid: get(&self.seal_laid),
            idle_seals: get(&self.idle_seals),
            room_seals: get(&self.room_seals),
            batches_dropped: get(&self.batches_dropped),
            tables_remade: get(&self.tables_remade),
            remakes_put_off: get(&self.remakes_put_off),
            max_key_counts: get(&self.max_key_counts),
            drains_early: get(&self.drains_early),
            landings_copied: get(&self.landings_copied),
            copies_back: get(&self.copies_back),
            ords_behind: get(&self.ords_behind),
            ords_unwritten: get(&self.ords_unwritten),
            ords_owed: 0,
            ords_refused: 0,
            ords_held: get(&self.ords_held),
            drains_beside: get(&self.drains_beside),
            drains_owed: get(&self.drains_owed),
            flush_owed_paid: get(&self.flush_owed_paid),
            closes_inline: get(&self.closes_inline),
            blooms_left: get(&self.blooms_left),
            landing_tables: get(&self.landing_tables),
            wal_rotations: get(&self.wal_rotations),
            rotated_unsynced: get(&self.rotated_unsynced),
            loose_synced: get(&self.loose_synced),
            run_names: get(&self.run_names),
            run_spares: get(&self.run_spares),
            wal_set_aside: get(&self.wal_set_aside),
            stale_deletes: get(&self.stale_deletes),
            log_dry_walks: get(&self.log_dry_walks),
            open_read_whole: get(&self.open_read_whole),
            run_spares_made: get(&self.run_spares_made),
            keyseqs_kept: get(&self.keyseqs_kept),
            freeze_ns: get(&self.freeze_ns),
            frozen_ahead: std::array::from_fn(|i| get(&self.frozen_ahead[i])),
            frozen_byte_waits: get(&self.frozen_byte_waits),
            frozen_byte_wait_ns: get(&self.frozen_byte_wait_ns),
        }
    }

    pub(super) fn add(a: &AtomicU64, v: u64) {
        a.fetch_add(v, AtomicOrdering::Relaxed);
    }
}

/// The waits on another thread's work that its wakes end (`Wakers`), each
/// `(parks, woken)`: the turns its waiters parked, and the threads a
/// change of its condition unparked (`Db::wake_counts`). A wait whose
/// wakes fire parks about once an event, and once a floor (`MAINT_POLL`)
/// of a wait longer than that; one whose wakes were missed is unparked
/// by none and sleeps to its floor.
#[derive(Clone, Copy, Debug, Default)]
#[doc(hidden)]
pub struct WakeCounts {
    /// The wait for the front seal's next phase (`Maint::join_seal`,
    /// `Maint::drain_early`).
    pub seal: (u64, u64),
    /// The writer's wait for room in the frozen list (`Db::land_seal`,
    /// `Db::take_fresh_mem`).
    pub room: (u64, u64),
    /// The wait for merges to end before a planned one joins them.
    pub merge: (u64, u64),
    /// The waits for a landing a drain left owed, by what reports the
    /// store's segments (`Shared::await_owed_landing`).
    pub owed: (u64, u64),
    /// The waits for a build at a merge's finish to end.
    pub z_finish: (u64, u64),
    /// The second form's settle, whose parks are counted here and whose
    /// wakes come through any of the seal's, the merge's and
    /// that wait's or its own: the end of
    /// the form file builder's job.
    pub z_job: (u64, u64),
}

/// The store's threads at rest, counted (`Db::idle_counts`): an idle
/// store's segment work and upkeep thread sleep until something wakes
/// them, and these say how often they turned, how often they slept with
/// no deadline, and what woke them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)]
pub struct IdleWakes {
    /// Times the segment work's loop came out of a sleep (`Maint::awake`):
    /// a store at rest counts none.
    pub wakes: u64,
    /// Its sleeps with no deadline (`Maint::fall_asleep`), and those with only a
    /// deadline that is the clock's own work.
    pub sleeps: u64,
    /// Its sleeps with only a deadline that is the clock's own work.
    pub clock_sleeps: u64,
    /// The reads that woke it from one.
    pub read_wakes: u64,
    /// The retirements that woke it from one to sweep again (`Shared::owe`),
    /// and the quiet sweeps that found something retired waiting
    /// (`Shared::sweep_quiet`), its own and the upkeep thread's.
    pub owed: u64,
    /// The quiet sweeps that found something retired waiting
    /// (`Shared::sweep_quiet`).
    pub quiet_sweeps: u64,
    /// Its looks a test's hold stopped on the way to a sleep
    /// (`Db::hold_idle_sleep`).
    pub held: u64,
    /// Its looks again at the floor in place of a sleep, a read in flight
    /// holding what its quiet sweep left (`QuietEnd::Floor`): its own,
    /// where `quiet_sweeps` counts the upkeep thread's as well.
    pub floor_looks: u64,
    /// The jobs it found handed when it read its channel again past the
    /// idle flag, where it would otherwise have slept (`Maint::second_look_due`).
    pub late_jobs: u64,
    /// The looks at whether a trim may be due (`Maint::trim_ask`), and
    /// those that asked the trim thread.
    pub trim_asks: u64,
    /// The looks that asked the trim thread.
    pub trim_wants: u64,
    /// The upkeep thread's parks, its sleeps with no deadline, and the
    /// commits that woke it from one.
    pub upkeep_parks: u64,
    /// The upkeep thread's sleeps with no deadline.
    pub upkeep_sleeps: u64,
    /// The commits that woke the upkeep thread from a sleep with no
    /// deadline.
    pub upkeep_wakes: u64,
}

/// `Shared::idle_asleep`: on a line of its own, since readers load it on
/// paths that are already slow (`Reader::wake_idle_work`) and the segment
/// work writes it twice a sleep.
#[derive(Default)]
#[repr(align(128))]
pub(super) struct IdleFlag(pub(super) crate::sync::AtomicBool);

/// The counts behind `IdleWakes`.
#[derive(Default)]
#[repr(align(128))]
pub(super) struct IdleCounts {
    pub(super) wakes: AtomicU64,
    pub(super) sleeps: AtomicU64,
    pub(super) clock_sleeps: AtomicU64,
    pub(super) read_wakes: AtomicU64,
    pub(super) owed: AtomicU64,
    pub(super) quiet_sweeps: AtomicU64,
    pub(super) held: AtomicU64,
    pub(super) floor_looks: AtomicU64,
    pub(super) late_jobs: AtomicU64,
    pub(super) trim_asks: AtomicU64,
    pub(super) trim_wants: AtomicU64,
}

impl IdleCounts {
    pub(super) fn add(a: &AtomicU64) {
        a.fetch_add(1, AtomicOrdering::Relaxed);
    }

    #[cfg(feature = "testing")]
    pub(super) fn get(&self, lend: &Lend) -> IdleWakes {
        let g = |a: &AtomicU64| a.load(AtomicOrdering::Relaxed);
        IdleWakes {
            wakes: g(&self.wakes),
            sleeps: g(&self.sleeps),
            clock_sleeps: g(&self.clock_sleeps),
            read_wakes: g(&self.read_wakes),
            owed: g(&self.owed),
            quiet_sweeps: g(&self.quiet_sweeps),
            held: g(&self.held),
            floor_looks: g(&self.floor_looks),
            late_jobs: g(&self.late_jobs),
            trim_asks: g(&self.trim_asks),
            trim_wants: g(&self.trim_wants),
            upkeep_parks: g(&lend.parks),
            upkeep_sleeps: g(&lend.sleeps),
            upkeep_wakes: g(&lend.wakes),
        }
    }
}

impl Shared {
    /// The segment work's thread unparked, by a test's seam that leaves it
    /// a word its loop reads at its next turn: a thread asleep with no
    /// deadline (`Maint::fall_asleep`) would read it at no next turn.
    #[cfg(feature = "testing")]
    pub(super) fn wake_work(&self) {
        if let Some(t) = self.maint_thread.get() {
            t.unpark();
        }
    }
}

/// Where the commit thread's seal time goes. `phase_ns().1` is the sum of
/// everything `join_seal` does; this says how much of it was waiting for a
/// seal thread that had not finished when the next seal came due
/// (`join_wait_ns`, over `blocked_joins` such joins), how much was the
/// final drain a `flush` performs (`drain_wait_ns`), and how much was
/// publishing the manifest with its two barriers (`publish_ns`).
#[derive(Clone, Copy, Debug, Default)]
#[doc(hidden)]
pub struct SealWaits {
    /// Nanoseconds the writer waited for a seal that had not finished.
    pub join_wait_ns: u64,
    /// Nanoseconds of the last wait a `flush` makes for its seals.
    pub drain_wait_ns: u64,
    /// Nanoseconds spent publishing manifests, their barriers included.
    pub publish_ns: u64,
    /// The joins that waited for a seal that had not finished.
    pub blocked_joins: u64,
    /// Seal threads joined, those that had finished among them.
    pub joins: u64,
    /// Manifests written: every publish of the live set.
    pub publishes: u64,
    /// Looks at a finished merge that found a seal between
    /// its phases -- its segments published, their fsyncs not yet paid --
    /// and left the merge unlanded until the seal was durable, since the
    /// landing writes the manifest. One per look, so a merge held across
    /// several polls counts several.
    pub held_landings: u64,
    /// Polls a test's hold of the readable landing turned away with a
    /// seal's readable phase due (`Db::hold_readable_landing`): where a
    /// test learns that the phase is due, which the seal's segments being
    /// renamed into place does not say.
    pub readable_held: u64,
    /// Looks at the table of a store kept in one file that a test's hold
    /// stopped before they read anything (`Db::hold_one_look`): where a
    /// test learns that the segment work's turn stands past its read of
    /// what was handed it, so that a seal handed from then on is one the
    /// look runs ahead of.
    pub looks_held: u64,
    /// Partition merges landed, and the plans landings made: a seal's
    /// durable landing plans the merges the landed set makes due, and so
    /// does a merge's own under `Options::merge_chains`.
    pub merges: u64,
    /// Merges of pieces with each other among them (`Maint::start_gathers`).
    pub gathers: u64,
    /// Plans of merges that landings made.
    pub plans: u64,
    /// Partition merges started while another was in flight
    /// (`Options::merge_parallel`).
    pub merges_beside: u64,
    /// Partition merges started past `merge_parallel` in a write-only
    /// stretch (`Options::merge_parallel_quiet`).
    pub merges_quiet: u64,
    /// The seal thread's phases, summed over seals: sorting the frozen
    /// table, building and publishing its snapshot,
    /// writing the records, and the thread's whole run.
    pub seal_sort_ns: u64,
    /// Nanoseconds building and publishing the frozen table's snapshot.
    pub seal_snap_ns: u64,
    /// Nanoseconds writing the records.
    pub seal_records_ns: u64,
    /// Nanoseconds of the seal thread's whole run.
    pub seal_thread_ns: u64,
    /// Seals that sorted their table themselves; the rest took the order
    /// a freeze, a scan or the keeper had set on it.
    pub seal_sorts: u64,
    /// Pieces a seal laid a batch of records at a time
    /// (`Options::seal_lays_runs`); the rest a record at a time.
    pub seal_laid: u64,
    /// Seals started by a commit under the threshold because no seal was
    /// writing (`Options::seal_idle`).
    pub idle_seals: u64,
    /// Seals started by a commit under the threshold because the live
    /// table's blocks reached the room's top (`Options::room_top`).
    pub room_seals: u64,
    /// Batches dropped out of the live table, by a commit that failed
    /// and by `Db::rollback`.
    pub batches_dropped: u64,
    /// Those of them that made the live table again without the batch,
    /// where the others took it out where it lay.
    pub tables_remade: u64,
    /// The drops that would have made it again and did not, since a reader
    /// kept the table the last of them had replaced.
    pub remakes_put_off: u64,
    /// The times a dropped batch had the greatest key counted again from
    /// every segment and table: only one that had raised it.
    pub max_key_counts: u64,
    /// Drains answered once their seal's segments were in place, with the
    /// rest left to the segment work's loop
    /// (`Options::drain_answers_readable`).
    pub drains_early: u64,
    /// Seals published from copies of their segments in memory ahead of
    /// their syncs (`Options::drain_lands_copied`).
    pub landings_copied: u64,
    /// Those whose files took the copies' places once synced.
    pub copies_back: u64,
    /// Ordered indexes written behind their segments' landings, or behind
    /// the open that composed them (`Options::ords_behind`).
    pub ords_behind: u64,
    /// Those never written, their segment merged away first.
    pub ords_unwritten: u64,
    /// Those owed now.
    pub ords_owed: u64,
    /// Those written at the landing, there being no room to keep them, or
    /// let go, refused a step of their write.
    pub ords_refused: u64,
    /// Those that met a test's hold (`Db::hold_ords_behind`).
    pub ords_held: u64,
    /// Drains that paid the sync they owed beside their seal
    /// (`Options::drain_syncs_beside`).
    pub drains_beside: u64,
    /// Drains that did not partition and found a merge in flight, which
    /// they did not join, leaving what they schedule to its landing.
    pub drains_owed: u64,
    /// Landings that scheduled what such a drain left.
    pub flush_owed_paid: u64,
    /// Drains whose direct run closed on the writer up to its readable
    /// signal (`Options::close_readable_inline`).
    pub closes_inline: u64,
    /// Seals named the store's first partition before their finish,
    /// which composed no Bloom.
    pub blooms_left: u64,
    /// Empty live tables a landing made, for the table it retired.
    pub landing_tables: u64,
    /// See `SealCounts`: WAL rotations and the bytes they left unsynced,
    /// and the writer's time in the seals its commits started.
    pub wal_rotations: u64,
    /// Bytes the rotations left unsynced.
    pub rotated_unsynced: u64,
    /// Closed log files and runs a later sync covered.
    pub loose_synced: u64,
    /// Directory barriers made for the temp names of runs of ordered
    /// ingest (`SealCounts`).
    pub run_names: u64,
    /// Runs that began in a file made ahead of them, and the files the
    /// segment work made so (`Options::run_spare`).
    pub run_spares: u64,
    /// Files the segment work made ahead for runs.
    pub run_spares_made: u64,
    /// Merge outputs given the key sequence of the partition they rewrote
    /// (`Options::identity_by_keys`).
    pub keyseqs_kept: u64,
    /// Log files the open found with a first sector of zeroes over a commit
    /// frame that verifies behind it, kept under `wal-<id>.aside` before
    /// the replay cut them (`wal_set_aside`).
    pub wal_set_aside: u64,
    /// Deletes the open dropped from its replay as older than a run it took
    /// and of a key at or above the run's first: what a writer from before
    /// deletes raised the greatest key left (`Db::open`).
    pub stale_deletes: u64,
    /// Walks of the log the open made ahead of its replay, touching
    /// nothing, to hold the page headers to where the history ends before
    /// it took a run or removed a range's name (`Db::log_named_past_runs`):
    /// one where a run's file that holds something, or a range's name,
    /// stood beside headers naming past the slot, and none otherwise.
    pub log_dry_walks: u64,
    /// Bytes of segments the open read whole before it removed a file that
    /// may have held the same records, or wrote over an older version's slot
    /// that led to them another way: what a merge a crash cut short of its
    /// last step wrote, and nothing where no such file or slot stood.
    pub open_read_whole: u64,
    /// Nanoseconds the writer spent freezing tables.
    pub freeze_ns: u64,
    /// Freezes by the tables frozen ahead of them, none to
    /// `FROZEN_CAP - 1`, and the waits for room the frozen tables' bytes
    /// made where their count had room (`Options::frozen_bytes`), with
    /// their time.
    pub frozen_ahead: [u64; FROZEN_CAP],
    /// Waits for room the frozen tables' bytes made.
    pub frozen_byte_waits: u64,
    /// Nanoseconds of those waits.
    pub frozen_byte_wait_ns: u64,
}
