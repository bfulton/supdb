//! Pieces merged with each other, while they are worth less than the
//! rewrite of the partition under them.
//!
//! A merge into a partition writes the partition again whatever the pieces
//! over it hold. The seal threshold grows with the store so that the trigger's
//! pieces hold a quarter of what their merge rewrites, and stops growing where
//! the table meets its limit or its share of a bound on memory: past it, four
//! pieces of a megabyte had a partition of forty-five written again. There the
//! pieces are merged into one first, and the partition when they come to its
//! quarter. Where the last tables sealed were each a share of the store they are
//! not, however little a range was given: the rewrites are paid for by what they
//! bring, and each piece left standing is one more under every scan.

use super::*;

/// A merge into a partition brings at least one part in this many of the
/// partition's bytes, or of its keys (`thin`): what the seal threshold gives
/// a store whose table may grow (`Options::seal_bytes`).
pub(super) const GATHER_SHARE: u64 = 4;

/// A plan's due ranges (`Maint::thin_out`): those whose pieces are worth the
/// rewrite of their partition, in the keys' order, and the gathers of others',
/// with the most pieces that stand over any range of each.
pub(super) struct Parted {
    pub(super) worth: Vec<Fence>,
    worth_most: usize,
    pub(super) gathers: Vec<Gather>,
    gathers_most: usize,
}

/// A gather takes no more than one part in this many of what a merge into
/// partitions may rewrite (`Options::merge_bytes_cap`), and one range at
/// least: it holds its ranges until it lands, and no merge may start over
/// them. One gather of every range due, a second's work, left the merges beside
/// it nothing to take, and three started at its landing, whose outputs were
/// in memory together: a pass of updates under 256 MiB was killed there.
const GATHER_PART: u64 = 8;

/// The pieces of one range that a gather merges into one.
pub(super) struct Gather {
    pub(super) fence: Fence,
    /// Oldest first, and none over the range between two of them.
    pub(super) inputs: Vec<String>,
    /// What the newest covers, which the output's name says too: it stands
    /// where the newest stood, under every piece sealed since.
    pub(super) end_seq: u64,
    pub(super) bytes: u64,
}

/// Whether `pieces`, all that lie over the partition `part`, bring less than
/// one part in `share` of its bytes and of its keys. Of the keys as well: a
/// delete is a key and no value, so a range deleted whole would never come to
/// a share of its bytes, and its room never be given back.
fn thin(pieces: &[std::sync::Arc<Seg>], part: &Seg, share: u64) -> bool {
    let (bytes, keys) = pieces.iter().fold((0u64, 0u64), |(b, k), s| {
        (b.saturating_add(s.data), k + s.blob.keys() as u64)
    });
    bytes.saturating_mul(share) < part.data && keys.saturating_mul(share) < part.blob.keys() as u64
}

/// How many pieces, their bytes given newest first, a gather takes: each older
/// one that is no more than a quarter larger than those newer than it together.
/// So the pieces left over a range about double in size from each to the next
/// older, and a byte is written again about once a doubling. The quarter is for
/// pieces of one size give or take: held to no larger, a newest piece a little
/// under the one before it was a run of its own, half the time, and up to
/// eighteen pieces stood over a range where eleven do.
pub(super) fn gather_run(newest_first: impl Iterator<Item = u64>) -> usize {
    let (mut n, mut bytes) = (0usize, 0u64);
    for b in newest_first {
        if n > 0 && b > bytes.saturating_add(bytes / 4) {
            break;
        }
        n += 1;
        bytes = bytes.saturating_add(b);
    }
    n
}

/// The tables whose written bytes the segment work keeps, the last sealed
/// (`Maint::sealed`): as many as the trigger's pieces are of, or these.
pub(super) const SEALS_KEPT: usize = 8;

/// Whether the last tables `sealed`, each by the bytes written into it, are
/// small for a store of `data`: `trigger` of them, spread even over it, bring
/// less than a merge is worth, and by a margin, since a threshold that grows
/// with the store brings just that (`Reader::threshold_for`). By what was
/// written and not by what a piece holds: a key written ten times is one of its
/// piece's, and the threshold counts the ten.
pub(super) fn seals_small(
    sealed: impl DoubleEndedIterator<Item = u64>,
    trigger: usize,
    share: u64,
    data: u64,
) -> bool {
    let (n, bytes) = sealed
        .rev()
        .take(trigger)
        .fold((0u64, 0u64), |(n, b), s| (n + 1, b.saturating_add(s)));
    let brought = (bytes / n.max(1)).saturating_mul(trigger as u64);
    n > 0 && brought.saturating_mul(share.saturating_add(1)) < data
}

impl Maint {
    /// `seals_small` of this store as it is, for a plan at `trigger`.
    fn sealed_small(&self, trigger: usize, share: u64) -> bool {
        let st = self.state();
        let data = st.data_bytes.saturating_mul(DATA_PER_FILE.1) / DATA_PER_FILE.0;
        if self.sealed.is_empty() {
            // None since the open: by the pieces the tables before it left,
            // each table's under one sequence.
            let mut left = std::collections::BTreeMap::new();
            for s in st.segs.iter().filter(|s| s.level == 0) {
                *left.entry(s.seq).or_insert(0u64) += s.data;
            }
            return seals_small(left.into_values(), trigger, share, data);
        }
        seals_small(self.sealed.iter().copied(), trigger, share, data)
    }

    /// A seal's landing counted: `written`, the bytes written into its table.
    pub(super) fn note_sealed(&mut self, written: u64) {
        if self.sealed.len() == SEALS_KEPT {
            self.sealed.pop_front();
        }
        self.sealed.push_back(written);
    }

    /// `due` parted: the ranges whose pieces are worth the rewrite of their
    /// partition, and gathers of the others' pieces, of at least `trigger` each,
    /// the ranges with the most pieces first and up to the bytes a gather takes
    /// (`GATHER_PART`). A range with neither is left for a later plan. All of
    /// `due` is worth it where the last tables sealed are not small for the
    /// store (`seals_small`), where a piece is cut at no partition's fences, since
    /// only a merge into partitions cuts it, and at a trigger of one, which
    /// asks for ranges no piece stands over.
    pub(super) fn thin_out(&self, due: Vec<Fence>, trigger: usize) -> Parted {
        let share = self.opts.gather_share();
        let st = self.state();
        let mut out = Parted {
            worth: Vec::new(),
            worth_most: 0,
            gathers: Vec::new(),
            gathers_most: 0,
        };
        if share == 0 || trigger < 2 || !st.l0_aligned || !self.sealed_small(trigger, share) {
            out.worth = due;
            return out;
        }
        let segs = &st.segs;
        let np = segs.partition_point(|s| s.level > 0);
        let recs_cut = self.opts.segment.max_recs() / 4 * 3;
        let mut gathers: Vec<(usize, Gather)> = Vec::new();
        for fence in due {
            let at = part_at(&segs[..np], &fence.0, &fence.1);
            let over = at.map_or(&[][..], |at| st.pieces_over(np, at));
            let thin = at.is_some_and(|at| {
                let dead = over.iter().map(|s| s.dels).sum();
                !segs[at].bare
                    && !dead_due(dead, segs[at].blob.keys())
                    && thin(over, &segs[at], share)
            });
            if !thin {
                out.worth_most = out.worth_most.max(over.len());
                out.worth.push(fence);
                continue;
            }
            let n = gather_run(over.iter().rev().map(|s| s.data));
            if n < trigger {
                continue;
            }
            let taken = &over[over.len() - n..];
            // One output holds them all, and no cut makes room in it as a
            // merge's into partitions does (`start_compact`).
            let recs: usize = taken.iter().map(|s| s.blob.record_region_bytes()).sum();
            if recs >= recs_cut {
                out.worth_most = out.worth_most.max(over.len());
                out.worth.push(fence);
                continue;
            }
            gathers.push((
                over.len(),
                Gather {
                    fence,
                    inputs: taken.iter().map(|s| s.name.clone()).collect(),
                    end_seq: taken[n - 1].seq,
                    bytes: taken.iter().map(|s| s.data).sum(),
                },
            ));
        }
        // The keys' order, the plan's, where as many pieces stand.
        gathers.sort_by_key(|f| std::cmp::Reverse(f.0));
        let cap = self.opts.merge_bytes_cap() / GATHER_PART;
        let capped = self.opts.merge_bytes_cap() > 0;
        let mut bytes = 0u64;
        for (over, f) in gathers {
            bytes = bytes.saturating_add(f.bytes);
            if !out.gathers.is_empty() && capped && bytes > cap {
                break;
            }
            out.gathers_most = out.gathers_most.max(over);
            out.gathers.push(f);
        }
        out
    }

    /// A plan with gathers in it started, and its merge into partitions with
    /// them where two may run: the one first whose range holds the most
    /// pieces, so that where one may run neither starves the other.
    pub(super) fn start_parted(&mut self, plan: Parted) -> Result<()> {
        let Parted { worth, gathers, .. } = plan;
        let gathers_first = plan.gathers_most >= plan.worth_most;
        if gathers_first {
            self.start_gathers(gathers)?;
            if worth.is_empty() || self.compacting.len() >= self.merges_room() {
                return Ok(());
            }
            let worth = self.cap_due(worth);
            return self.start_compact(Some(worth), false);
        }
        let worth = self.cap_due(worth);
        self.start_compact(Some(worth), false)?;
        self.start_gathers(gathers)
    }

    /// `gathers` merged on a thread of its own, one output a range, collected
    /// and landed as any merge is (`join_merge`): its inputs go, its outputs
    /// stand among the pieces, and no partition is touched.
    pub(super) fn start_gathers(&mut self, gathers: Vec<Gather>) -> Result<()> {
        let inputs: Vec<String> = gathers.iter().flat_map(|f| f.inputs.clone()).collect();
        let fences: Vec<Fence> = gathers.iter().map(|f| f.fence.clone()).collect();
        // A landing since the plan, the plan's own merge's start's, may have
        // taken what the plan named (`start_compact`).
        let live = |names: &[String]| {
            let among = Among::of(names);
            self.segs().iter().filter(|s| among.has(&s.name)).count() == names.len()
        };
        if inputs.is_empty()
            || !live(&inputs)
            || self.compacting.len() >= self.merges_room()
            || self
                .compacting
                .iter()
                .any(|m| m.holds(&inputs, Some(&fences)))
        {
            return Ok(());
        }
        self.inputs_named_durable()?;
        let bytes = inputs_bytes(&self.dir, &inputs, |p| vault::len(p))?;
        if self.merge_trace {
            eprintln!(
                "mergetrace gather t={:.6} ranges {} pieces {} mb {:.1} inflight {}",
                mono_secs(),
                gathers.len(),
                inputs.len(),
                bytes as f64 / (1u64 << 20) as f64,
                self.compacting.len()
            );
        }
        let taken = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let ended = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let end = MergeEnd {
            ended: ended.clone(),
            wake: self.wake.clone(),
            shared: self.shared.clone(),
        };
        let job = GatherJob {
            dir: self.dir.clone(),
            gathers,
            ids: self.shared.clone(),
            taken: taken.clone(),
            opts: self.merge_opts(),
            background_io: self.opts.background_io,
            sync_every: self.opts.seal_sync_every,
            inline_max: self.opts.inline_bytes,
            read_ahead: self.merge_window(),
        };
        let held = self.shared.clone();
        let thread: MergeThread = Box::new(move || {
            // Dropped after the job's return or through its unwind.
            let _end = end;
            merge_start_hold(&held);
            let out = job.run();
            merge_landing_hold(&held);
            out
        });
        let (why, unasked) = (self.merge_why, self.unasked);
        let began = std::time::Instant::now();
        let started = self.fly(thread, |handle| Merging {
            inputs,
            bytes,
            fences: Some(fences),
            handle,
            why,
            join: false,
            unasked,
            began,
            taken,
            ended,
        });
        if started {
            SealCounts::add(&self.shared.seal_counts.gathers, 1);
        }
        Ok(())
    }
}

/// What a gather's thread needs to know.
struct GatherJob {
    dir: PathBuf,
    gathers: Vec<Gather>,
    /// The store's counter each output takes its id from, and the ids taken.
    ids: std::sync::Arc<Shared>,
    taken: std::sync::Arc<std::sync::Mutex<Vec<u64>>>,
    opts: SegmentOptions,
    background_io: BackgroundIo,
    sync_every: usize,
    inline_max: usize,
    read_ahead: usize,
}

impl GatherJob {
    /// The gathers, and the directory's fsync that names their outputs, through
    /// a description of it held from before the first (`compact_job`).
    fn run(self) -> Result<MergeOut> {
        if self.background_io == BackgroundIo::Low {
            low_io_priority();
        }
        let mut dir_held = vault::hold_dir(&self.dir)?;
        let names = match vault::hold(&self.dir) {
            Some(held) => self.names(&held),
            None => self.names(NoRest),
        }?;
        merge_dir_sync(Some(&self.ids), &mut dir_held)?;
        Ok(MergeOut {
            names,
            kept_keys: Vec::new(),
        })
    }

    /// Each gather's output written and named, in turn.
    fn names<R: MergeRest>(&self, rest: R) -> Result<Vec<String>> {
        let mut names = Vec::with_capacity(self.gathers.len());
        for f in &self.gathers {
            let name = self.one(f, rest)?;
            rest.unheld(|| vault::persist_one(&self.dir, &name))?;
            names.push(name);
        }
        // An input that did not read as it was written has made an output
        // short of it: refused before the outputs are named (`compact_run`).
        vault::check(&self.dir)?;
        rest.unheld(|| vault::persist(&self.dir, || Db::with_ords(&names)))?;
        Ok(names)
    }

    /// One range's pieces merged into one. A key takes the values of the
    /// pieces from its newest tombstone on, oldest first, and the tombstone
    /// too, which ends what the partition and older pieces hold of the key: a
    /// key with a tombstone alone stays, where a merge into a partition, with
    /// nothing under it, leaves it out.
    fn one<R: MergeRest>(&self, f: &Gather, rest: R) -> Result<String> {
        let opened = merge_open_inputs(
            &self.dir,
            &f.inputs,
            &self.opts,
            self.read_ahead,
            Some(&self.ids),
            "gather",
            rest,
        )?;
        let blobs: Vec<&Blob<MmapBytes>> = opened.iter().collect();
        let id = self.ids.next_seg.fetch_add(1, AtomicOrdering::Relaxed);
        if let Ok(mut t) = self.taken.lock() {
            t.push(id);
        }
        let tmp = merge_output_tmp(&self.dir, id);
        let _ = vault::remove_file(&tmp);
        let mut w = PieceWriter::create(&tmp, &self.opts, self.sync_every, self.inline_max)
            .map_err(|e| vault::context(e, "gather create"))?;
        let announced = announced_inputs(&self.dir, &f.inputs);
        if announced > 0 {
            vault::expect(&tmp, announced);
        }
        let failed = |i: usize, e| input_failed(&self.dir, "gather", &f.inputs[i], e);
        let mut blocks = vec![crate::flatindex::RunsApart::default(); blobs.len()];
        // Each input's record of the key, parsed once (`compact_run`).
        let mut records = Vec::with_capacity(blobs.len());
        merge_ranks(&blobs, rest, |k, tied| {
            let (mut start, mut dead) = (0usize, false);
            for (j, &(i, rank)) in tied.iter().enumerate() {
                let Some((_, exts, tail)) = blobs[i].exts_at_full(rank) else {
                    return Err(failed(i, blobs[i].unread_record(rank)));
                };
                if !blocks[i].takes_all(&exts) {
                    return Err(failed(i, bytes_of_two()));
                }
                if exts.iter().any(|e| e.is_tombstone()) {
                    (start, dead) = (j, true);
                }
                records.push((i, exts, tail));
            }
            w.begin(k)?;
            for (i, exts, tail) in &records[start..] {
                blobs[*i]
                    .values_of(exts, tail, |v| w.value(v))
                    .map_err(|e| failed(*i, e))?;
            }
            // None is held across a step, at which the walk may rest.
            records.clear();
            w.end_with(dead)
        })
        .map_err(|e| UnreadInput::named(e, "gather", &self.dir, &f.inputs))?;
        w.set_merge_output(f.end_seq)?;
        let (lo, hi) = &f.fence;
        let name = fenced_name(NAME_PCS, id, f.end_seq, lo, hi.as_deref());
        w.count_held_in(&self.ids);
        let (seg, ord) = w
            .finish_unsynced()
            .map_err(|e| vault::context(e, "gather finish"))?;
        // No call waits for a gather (`MergePlan::waited`).
        let ord = self.ids.home(&self.dir).merge_ord(false, &name, &ord)?;
        merge_landing(seg, ord).map_err(|e| vault::context(e, "gather finish"))?;
        vault::rename(&tmp, self.dir.join(&name))?;
        Ok(name)
    }
}
