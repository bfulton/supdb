//! Pieces merged with each other, while they are worth less than the
//! rewrite of the partition under them.
//!
//! A merge into a partition writes the partition again whatever the pieces
//! over it hold. The seal threshold grows with the store so that the trigger's
//! pieces hold a quarter of what their merge rewrites, and stops growing where
//! the table meets its limit or its share of a bound on memory: past it, four
//! pieces of a megabyte had a partition of forty-five written again. There, and
//! under any range the writes are few to, the pieces are merged into one first,
//! and the partition when they come to its quarter.

use super::*;

/// A merge into a partition brings at least one part in this many of the
/// partition's bytes, or of its keys (`thin`): what the seal threshold gives
/// a store whose table may grow (`Options::seal_bytes`).
pub(super) const FOLD_SHARE: u64 = 4;

/// A plan's due ranges (`Maint::thin_out`): those whose pieces are worth the
/// rewrite of their partition, in the keys' order, and the folds of others',
/// with the most pieces that stand over any range of each.
pub(super) struct Parted {
    pub(super) worth: Vec<Fence>,
    worth_most: usize,
    pub(super) folds: Vec<Fold>,
    folds_most: usize,
}

/// A fold takes no more than one part in this many of what a merge into
/// partitions may rewrite (`Options::merge_bytes_cap`), and one range at
/// least: it holds its ranges until it lands, and no merge may start over
/// them. One fold of every range due, a second's work, left the merges beside
/// it nothing to take, and three started at its landing, whose outputs were
/// in memory together: a pass of updates under 256 MiB was killed there.
const FOLD_PART: u64 = 8;

/// The pieces of one range that a fold merges into one.
pub(super) struct Fold {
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

/// How many pieces, their bytes given newest first, a fold takes: each older
/// one that is no more than a quarter larger than those newer than it together.
/// So the pieces left over a range about double in size from each to the next
/// older, and a byte is written again about once a doubling. The quarter is for
/// pieces of one size give or take: held to no larger, a newest piece a little
/// under the one before it was a run of its own, half the time, and up to
/// eighteen pieces stood over a range where eleven do.
pub(super) fn fold_run(newest_first: impl Iterator<Item = u64>) -> usize {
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

impl Maint {
    /// `due` parted: the ranges whose pieces are worth the rewrite of their
    /// partition, and folds of the others' pieces, of at least `trigger` each,
    /// the ranges with the most pieces first and up to the bytes a fold takes
    /// (`FOLD_PART`). A range with neither is left for a later plan. All of `due` is worth it where a piece is cut at no
    /// partition's fences, since only a merge into partitions cuts it.
    pub(super) fn thin_out(&self, due: Vec<Fence>, trigger: usize) -> Parted {
        let share = self.opts.fold_share();
        let st = self.state();
        let mut out = Parted {
            worth: Vec::new(),
            worth_most: 0,
            folds: Vec::new(),
            folds_most: 0,
        };
        if share == 0 || !st.l0_aligned {
            out.worth = due;
            return out;
        }
        let segs = &st.segs;
        let np = segs.partition_point(|s| s.level > 0);
        let recs_cut = self.opts.segment.max_recs() / 4 * 3;
        let mut folds: Vec<(usize, Fold)> = Vec::new();
        for fence in due {
            let at = part_at(&segs[..np], &fence.0, &fence.1);
            let over = at.map_or(&[][..], |at| st.pieces_over(np, at));
            let thin = at.is_some_and(|at| !segs[at].bare && thin(over, &segs[at], share));
            if !thin {
                out.worth_most = out.worth_most.max(over.len());
                out.worth.push(fence);
                continue;
            }
            let n = fold_run(over.iter().rev().map(|s| s.data));
            if n < trigger.max(2) {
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
            folds.push((
                over.len(),
                Fold {
                    fence,
                    inputs: taken.iter().map(|s| s.name.clone()).collect(),
                    end_seq: taken[n - 1].seq,
                    bytes: taken.iter().map(|s| s.data).sum(),
                },
            ));
        }
        // The keys' order, the plan's, where as many pieces stand.
        folds.sort_by_key(|f| std::cmp::Reverse(f.0));
        let cap = self.opts.merge_bytes_cap() / FOLD_PART;
        let capped = self.opts.merge_bytes_cap() > 0;
        let mut bytes = 0u64;
        for (over, f) in folds {
            bytes = bytes.saturating_add(f.bytes);
            if !out.folds.is_empty() && capped && bytes > cap {
                break;
            }
            out.folds_most = out.folds_most.max(over);
            out.folds.push(f);
        }
        out
    }

    /// A plan with folds in it started, and its merge into partitions with
    /// them where two may run: the one first whose range holds the most
    /// pieces, so that where one may run neither starves the other.
    pub(super) fn start_parted(&mut self, plan: Parted) -> Result<()> {
        let Parted { worth, folds, .. } = plan;
        let folds_first = plan.folds_most >= plan.worth_most;
        if folds_first {
            self.start_folds(folds)?;
            if worth.is_empty() || self.compacting.len() >= self.merges_room() {
                return Ok(());
            }
            let worth = self.cap_due(worth);
            return self.start_compact(Some(worth));
        }
        let worth = self.cap_due(worth);
        self.start_compact(Some(worth))?;
        self.start_folds(folds)
    }

    /// `folds` merged on a thread of its own, one output a range, collected
    /// and landed as any merge is (`join_merge`): its inputs go, its outputs
    /// stand among the pieces, and no partition is touched.
    pub(super) fn start_folds(&mut self, folds: Vec<Fold>) -> Result<()> {
        let inputs: Vec<String> = folds.iter().flat_map(|f| f.inputs.clone()).collect();
        let fences: Vec<Fence> = folds.iter().map(|f| f.fence.clone()).collect();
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
                "mergetrace fold t={:.6} ranges {} pieces {} mb {:.1} inflight {}",
                mono_secs(),
                folds.len(),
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
        let job = FoldJob {
            dir: self.dir.clone(),
            folds,
            ids: self.shared.clone(),
            taken: taken.clone(),
            opts: self.merge_opts(),
            background_io: self.opts.background_io,
            sync_every: self.opts.seal_sync_every,
            inline_max: self.opts.inline_bytes,
            ord_durable: self.opts.ord_durable,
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
        let handle = Db::spawn_merge(&self.shared, thread)?;
        SealCounts::add(&self.shared.seal_counts.folds, 1);
        self.compacting.push(Merging {
            inputs,
            bytes,
            fences: Some(fences),
            handle,
            why: self.merge_why,
            began: self.merge_trace.then(std::time::Instant::now),
            taken,
            ended,
        });
        self.publish_in_merge();
        Ok(())
    }
}

/// What a fold's thread needs to know.
struct FoldJob {
    dir: PathBuf,
    folds: Vec<Fold>,
    /// The store's counter each output takes its id from, and the ids taken.
    ids: std::sync::Arc<Shared>,
    taken: std::sync::Arc<std::sync::Mutex<Vec<u64>>>,
    opts: SegmentOptions,
    background_io: BackgroundIo,
    sync_every: usize,
    inline_max: usize,
    ord_durable: bool,
    read_ahead: usize,
}

impl FoldJob {
    /// The folds, and the directory's fsync that names their outputs, through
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

    /// Each fold's output written and named, in turn.
    fn names<R: MergeRest>(&self, rest: R) -> Result<Vec<String>> {
        let mut names = Vec::with_capacity(self.folds.len());
        for f in &self.folds {
            let name = self.one(f, rest)?;
            rest.unheld(|| vault::persist_one(&self.dir, &name))?;
            names.push(name);
        }
        // An input that did not read as it was written has made an output
        // short of it: refused before the outputs are named (`compact_run`).
        vault::check(&self.dir)?;
        vault::persist(&self.dir, || Db::with_ords(&names))?;
        Ok(names)
    }

    /// One range's pieces merged into one. A key takes the values of the
    /// pieces from its newest tombstone on, oldest first, and the tombstone
    /// too, which ends what the partition and older pieces hold of the key: a
    /// key with a tombstone alone stays, where a merge into a partition, with
    /// nothing under it, leaves it out.
    fn one<R: MergeRest>(&self, f: &Fold, rest: R) -> Result<String> {
        let opened = merge_open_inputs(
            &self.dir,
            &f.inputs,
            &self.opts,
            self.read_ahead,
            Some(&self.ids),
            "fold",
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
            .map_err(|e| vault::context(e, "fold create"))?;
        let announced = announced_inputs(&self.dir, &f.inputs);
        if announced > 0 {
            vault::expect(&tmp, announced);
        }
        merge_ranks(&blobs, rest, |k, tied| {
            let (mut start, mut dead) = (0usize, false);
            for (j, &(i, rank)) in tied.iter().enumerate() {
                let Some((_, exts)) = blobs[i].exts_at(rank) else {
                    return Err(err("segment key walk: a rank the index does not have"));
                };
                if exts.iter().any(|e| e.is_tombstone()) {
                    (start, dead) = (j, true);
                }
            }
            w.begin(k)?;
            for &(i, rank) in &tied[start..] {
                blobs[i]
                    .values_at(rank, |v| w.value(v))
                    .map_err(|e| input_failed("fold", &f.inputs[i], e.into()))?;
            }
            w.end_with(dead)
        })?;
        w.set_merge_output(f.end_seq)?;
        let (lo, hi) = &f.fence;
        let name = fenced_name(NAME_PCS, id, f.end_seq, lo, hi.as_deref());
        // The index ahead of the piece's sync, as a merge's in a store kept in
        // one file (`Emitter::finish_piece`), and as well placed in a store of
        // files.
        let (seg, ord) = w
            .finish_unsynced()
            .map_err(|e| vault::context(e, "fold finish"))?;
        write_ord(&self.dir, &name, &ord, self.ord_durable)?;
        seg.sync_all()
            .map_err(|e| vault::context(e, "fold finish"))?;
        vault::rename(&tmp, self.dir.join(&name))?;
        Ok(name)
    }
}
