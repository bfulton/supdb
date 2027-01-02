//! The segment work's compact form: when it is built, installed and given back.

use super::*;

/// The room the page cache has for what the kernel is asked to read: an ask
/// past it pushes out what the asks before it brought in. No bound where
/// nothing says what the budget is.
struct AskRoom {
    budget: Option<u64>,
    /// What stands in the cache, and what has been asked beside it.
    standing: u64,
}

impl AskRoom {
    fn new(budget: Option<u64>) -> AskRoom {
        AskRoom {
            budget,
            standing: 0,
        }
    }

    /// Whether `bytes` more fit, taken where they do.
    fn takes(&mut self, bytes: u64) -> bool {
        let sum = self.standing.saturating_add(bytes);
        let fits = self.budget.is_none_or(|b| sum <= b);
        if fits {
            self.standing = sum;
        }
        fits
    }

    /// `takes`, and the first ask whatever its size.
    fn takes_one(&mut self, bytes: u64) -> bool {
        if self.standing == 0 {
            self.standing = bytes;
            return true;
        }
        self.takes(bytes)
    }
}

/// The steps the count of the files' pages is put off by after one that
/// began no fill, a second of the controller's (`Maint::fill_look`).
const FILL_WAIT: u32 = 10;

/// The segments a step of the controller gives an advice for a stretch of
/// commits with no read between, and takes it back from after
/// (`Maint::quiet_look`): a bound on what a step asks of the kernel,
/// whatever the store holds.
const QUIET_STEP: usize = 64;

/// The form file `s`'s point reads are answered from, where one serves it.
fn fill_form(s: &Seg, raw_gate: bool) -> Option<&zfile::ZFile> {
    s.z.get().filter(|_| s.level > 0 && !raw_gate)
}

impl Maint {
    /// The partitions' ordered-index heads moved between their mappings
    /// and anonymous memory (`Options::heads_owned`). Away from the raw
    /// gate the store reads as out of core, and there a mapping's pages
    /// leave the page cache between two seeks of them: over the lag
    /// sweep's full rewrite at three million keys under 1.25 GiB the
    /// upkeep thread's resolves took hundreds of major faults a burst on
    /// the indexes with every stride asked for ahead, and the scans after
    /// it up to two hundred and forty in a pass of three thousand, each a
    /// wait on a device the merges were writing to. So a partition the
    /// controller is leaving to the raw form has its heads copied into the
    /// process's own memory, eight bytes a key that every seek of it
    /// reads, and the mapping's pages are let go; a partition a form file
    /// serves gives its copy back, since no seek reads its heads, through
    /// the epoch a reader that loaded the copy's address is pinned under.
    ///
    /// Left to the raw form, and not merely read through it now. Under the
    /// form's gate that is a partition declined (`Seg::z_declined`: one the
    /// hot-raw policy released, a sliver under the floor), not one waiting
    /// for the attach of the file its merge built, which is every
    /// partition a merge lands; at the census it is every partition while
    /// the controller's model says the raw form fits (`heads_left_raw`),
    /// the census being the group's pressure, and none while the model
    /// says it does not, which is the stretch between a crossing and the
    /// install its reads' faults buy -- but for a store whose block cache
    /// holds the raw records' place,
    /// where the misfit is the cache's own bytes and no read is near to
    /// buy anything. The first version copied whatever
    /// the raw form was serving at the look: at ten million keys under the
    /// same bound it made ninety-two copies over a lag sweep and gave back
    /// ninety-two, and the ones at the crossing read the index files from
    /// the device beside the first scans, a pass of 502 ms against 404;
    /// the second waited for a step that had bought nothing, and the
    /// crossing still made eight to twenty. Where no controller runs and
    /// the gate is a test's, the store is left raw.
    ///
    /// A store back at the raw gate keeps the copies it has: giving them
    /// up would send its seeks to pages the copy let go. A copy is made
    /// only while scans are near (`scans_near`): the seeks that read heads
    /// are a scan's start and the resolves of a settle near reads, a point
    /// read goes by the hash slots, and a store nothing scans seeks none.
    /// A few partitions a look, every turn of the loop.
    pub(super) fn z_heads_look(&mut self) {
        // The copies given back at an earlier look, freed past the readers
        // that could hold them: before this look pins, and whatever the gate
        // reads now.
        if self.shared.retired_heads.len() > 0 {
            self.shared.retired_heads.sweep(&self.shared.readers);
        }
        if !self.opts.heads_owned {
            return;
        }
        let gate = self.shared.zgate.load();
        // Under the raw gate the heads are the page cache's, which holds
        // them while the store fits -- and does not once the store's
        // files whole have outgrown the cache's share of the budget,
        // whatever the model says of the pages a read touches
        // (`ZEvents::model_whole`).
        if gate == zselect::GATE_RAW && !self.z_past_fill {
            return;
        }
        let near = self.scans_near();
        // A grant of the records' place reads as the store left raw: the
        // model's misfit is then the grant's own bytes, and it stands only
        // far from the point reads whose faults would buy a form; the
        // model's word alone charged the block cache's copies and the
        // records they stand in for both.
        // And so does a cache that holds that place with no grant, its
        // own budget never having bound: the misfit is its bytes either
        // way (`z_misfit_is_the_caches`), and no point read is near to
        // buy anything.
        let beside = self.place_beside();
        let model_raw = !self.z_auto || self.z_leaves_raw;
        let census_raw = model_raw || beside;
        let _op = self.op();
        let mut made = 0usize;
        for seg in self.segs().iter().filter(|s| s.level > 0) {
            let served = seg.z.get().is_some_and(|z| !z.damaged());
            let covered = gate == zselect::GATE_Z && served;
            // Left raw, and whether by a grant of the records' place alone.
            let (left_raw, by_place) = if gate == zselect::GATE_Z {
                (
                    !served && seg.z_declined.load(AtomicOrdering::Relaxed) != 0,
                    false,
                )
            } else if gate == zselect::GATE_RAW {
                // Every partition is the raw form's here.
                (true, false)
            } else {
                (census_raw, !model_raw)
            };
            let owned = seg.ord.heads_owned();
            if covered && owned {
                if heads_retire(&self.shared, seg) {
                    self.shared.heads_events[1].fetch_add(1, AtomicOrdering::Relaxed);
                }
            } else if near
                && left_raw
                && !owned
                && made < HEADS_A_LOOK
                && seg.own_heads(&self.shared)
            {
                made += 1;
                self.shared.heads_events[0].fetch_add(1, AtomicOrdering::Relaxed);
                if by_place {
                    self.shared.heads_events[2].fetch_add(1, AtomicOrdering::Relaxed);
                }
                if gate == zselect::GATE_RAW {
                    self.shared.heads_events[3].fetch_add(1, AtomicOrdering::Relaxed);
                }
                // The mapping's pages are no seek's now: out of this
                // process's tables, and out of the cache where it lets
                // them go. An index in memory with no file keeps its own.
                seg.ord.advise_dontneed();
                if let Some(name) = Db::ord_name_for(&seg.name) {
                    if let Ok(f) = vault::open(self.dir.join(&name)) {
                        f.drop_all();
                    }
                }
            }
        }
    }

    /// Under `KeyCheck::AtFirstRead`, a turn of the segment work's: up to
    /// `budget` pieces no read has touched verified, on the segments in
    /// order (`Blob::verify_key_pieces`), the kernel asked for their span
    /// first where it is not resident; then every segment whose pieces are
    /// all verified read on the plain mapping and published so
    /// (`key_check_return`), the old state freed past every pin as any other
    /// (`publish_segs`), so that its reads take the code of a store that
    /// verified at its open. A segment with a piece that failed stays on its
    /// checks, which answer the damage. Once none is left, the store's
    /// handles drop `ATTN_LAZY` (`Reader::lazy_end`). Whether the turn
    /// verified or returned anything.
    #[cold]
    #[inline(never)]
    pub(super) fn key_check_step(&mut self, budget: std::time::Duration) -> bool {
        let until = std::time::Instant::now() + budget;
        let mut verified = 0u64;
        let (ready, left) = {
            let _op = self.op();
            let (mut ready, mut left) = (Vec::new(), false);
            for seg in self.segs().iter() {
                let Some(lazy) = seg.lazy.as_deref() else {
                    continue;
                };
                let Some(checks) = lazy.keys.as_ref() else {
                    continue;
                };
                if lazy.no_return.load(AtomicOrdering::Relaxed) {
                    left = true;
                    continue;
                }
                while !checks.all()
                    && checks.failed().is_none()
                    && std::time::Instant::now() < until
                {
                    let (n, asked, asks) =
                        seg.blob
                            .0
                            .verify_key_pieces(checks, KEY_CHECK_BATCH, KEY_CHECK_ASK);
                    let c = &self.shared.key_returns;
                    c[1].fetch_add(n as u64, AtomicOrdering::Relaxed);
                    c[2].fetch_add(u64::from(asks), AtomicOrdering::Relaxed);
                    c[3].fetch_add(asked, AtomicOrdering::Relaxed);
                    verified += n as u64;
                    if n == 0 {
                        break;
                    }
                }
                // A failed piece is never verified, so `all` is never true
                // of a segment with one.
                if checks.all() {
                    ready.push(seg.clone());
                } else {
                    left = true;
                }
            }
            (ready, left)
        };
        let returned = !ready.is_empty() && self.key_check_return(&ready);
        // The route stays while the store keeps a failed piece: every
        // read's end answers it (`Reader::lazy_end`), whatever became of
        // the segment that failed.
        if !left && ready.is_empty() && self.shared.store_checks.damage().is_none() {
            self.shared
                .attn_bits
                .fetch_and(!ATTN_LAZY, AtomicOrdering::AcqRel);
        }
        verified > 0 || returned
    }

    /// Whether a turn of `key_check_step` has something to do: a segment on
    /// its checks that is not on them for the open's life, or none left and
    /// the store's route through them still up. A segment stays on its
    /// checks for the open's life where a piece failed or its return was
    /// refused, and the route of a store with damage stays up: neither is
    /// work, and a store of nothing else sleeps.
    #[cold]
    #[inline(never)]
    pub(super) fn key_checks_owed(&self) -> bool {
        let _op = self.op();
        let mut on_checks = self
            .segs()
            .iter()
            .filter_map(|s| s.lazy.as_ref())
            .filter_map(|l| l.keys.as_ref().map(|checks| (l, checks)))
            .peekable();
        if on_checks.peek().is_none() {
            return self.shared.store_checks.damage().is_none();
        }
        on_checks.any(|(l, checks)| {
            checks.failed().is_none() && !l.no_return.load(AtomicOrdering::Relaxed)
        })
    }

    /// The segments `ready`, every piece of each verified, each replaced by
    /// itself read on the plain mapping (`Seg::returned`) and published in
    /// its place. A segment that cannot be returned keeps its checks for
    /// the open's life (`SegLazy::no_return`), and so does every one of a
    /// return whose rank before the publish fails: a failure is kept, and
    /// a return tried again at every turn asks each time for a rank that
    /// fails again. Each is found in the list as it stands now by its
    /// identity, never by the place it had when it was verified, and one no
    /// longer in it is left to whatever replaced it. A build in flight is
    /// the returned segment's from here on, so that what it finds of the
    /// partition is noted where the next look reads it.
    pub(super) fn key_check_return(&mut self, ready: &[std::sync::Arc<Seg>]) -> bool {
        self.key_check_return_as(ready, Seg::returned)
    }

    /// `key_check_return`, each segment made again by `again`: a segment on
    /// its checks has a mapped file under it, which `Seg::returned` always
    /// makes again, so one that cannot be is a test's to hand in.
    pub(super) fn key_check_return_as(
        &mut self,
        ready: &[std::sync::Arc<Seg>],
        again: impl Fn(&Seg) -> Option<Seg>,
    ) -> bool {
        // One operation from the list it reads to the publish: the loop's
        // turn comes here in none, and the writer publishes beside it.
        let _op = self.op();
        let mut segs = self.segs().to_vec();
        let mut returned = Vec::new();
        for r in ready {
            let Some(si) = segs.iter().position(|s| std::sync::Arc::ptr_eq(s, r)) else {
                continue;
            };
            // One whose directory does not ascend keeps its checks, by which
            // a walk refuses it a window at a time (`Blob::scan_pieces`).
            match again(r).filter(|seg| seg.blob.0.directory_ascends()) {
                Some(seg) => {
                    // Published here, so no snapshot taken before holds
                    // what is replaced in its own words (`Seg::born`).
                    seg.born
                        .store(self.shared.readers.birth(), AtomicOrdering::Relaxed);
                    segs[si] = std::sync::Arc::new(seg);
                    returned.push((r, segs[si].clone()));
                }
                None => {
                    if let Some(l) = r.lazy.as_deref() {
                        l.no_return.store(true, AtomicOrdering::Relaxed);
                    }
                }
            }
        }
        if returned.is_empty() {
            return false;
        }
        let ranked = !self
            .shared
            .fail_return_rank
            .swap(false, AtomicOrdering::AcqRel)
            && self.rank_before_publish(&mut segs).is_ok();
        if !ranked {
            for r in ready {
                if let Some(l) = r.lazy.as_deref() {
                    l.no_return.store(true, AtomicOrdering::Relaxed);
                }
            }
            return false;
        }
        // Counted before a reader can see it: whoever finds the segments
        // returned finds them counted.
        self.shared.key_returns[0].fetch_add(returned.len() as u64, AtomicOrdering::Relaxed);
        self.publish_segs(segs);
        for (old, new) in &returned {
            self.builds_follow(old, new);
            self.advice_follows(old, new, true);
            // The check read the raw file whole, where the form file
            // serving the partition had its pages dropped.
            if new.z.get().is_some() && z_drop_now(&self.opts, &self.shared) {
                new.drop_keys_again(&self.dir);
            }
        }
        true
    }

    /// A build or a warm in flight for `old` made one for `new`, which has
    /// replaced it over the same bytes: what the job finds of the partition
    /// -- a decline, a failure and its retry -- is noted on the segment the
    /// next look reads.
    pub(super) fn builds_follow(&mut self, old: &std::sync::Arc<Seg>, new: &std::sync::Arc<Seg>) {
        for b in [&mut self.zbuild, &mut self.zahead].into_iter().flatten() {
            if std::sync::Arc::ptr_eq(&b.seg, old) {
                b.seg = new.clone();
            }
        }
    }

    /// What `old` was left of the kernel's advice, by a long scan or a
    /// stretch of commits, handed to `new`, which has replaced it: over its
    /// mapping (`same_map`, a return's) or over its form file alone (a
    /// promotion's). The lists own no segment, so one that named `old` would
    /// put back nothing once `old` had gone, and what `new` shares with it
    /// would keep the kernel's advice under point reads. In one hold of the
    /// list's lock, past which a scan still walking a state of `old`'s lists
    /// `new` in its place (`SegLazy::heir`).
    pub(super) fn advice_follows(
        &mut self,
        old: &std::sync::Arc<Seg>,
        new: &std::sync::Arc<Seg>,
        same_map: bool,
    ) {
        let shared = self.shared.clone();
        let mut near = shared.near();
        if let Some(l) = old.lazy.as_deref().filter(|_| same_map) {
            let _ = l.heir.set(std::sync::Arc::downgrade(new));
        }
        if !old.near.swap(false, AtomicOrdering::Relaxed) {
            return;
        }
        let olds = |s: &std::sync::Weak<Seg>| std::ptr::eq(s.as_ptr(), &**old);
        // Listed by a scan of its own since the publish.
        if new.near.swap(true, AtomicOrdering::Relaxed) {
            near.retain(|s| !olds(s));
        } else if !same_map {
            new.blob.advise_normal();
            zfile::ZEvents::add(&shared.z.seg_advices, 1);
        }
        for s in near.iter_mut().chain(&mut self.quiet).filter(|s| olds(s)) {
            *s = std::sync::Arc::downgrade(new);
        }
    }

    /// The look at whether the page cache has room standing unused for the
    /// files the reads bring in, once a `CENSUS_INTERVAL` while something is
    /// read from the device. A merge's inputs take their pages with them
    /// when their files go, and leave its outputs largely out of the cache
    /// beside the room; advised for reads far apart, the reads then bring
    /// them back a page a fault, each a device round trip, where the
    /// kernel's own advice reads a window around each. So while there is
    /// room, and the cache can hold enough of the files that a page read
    /// around is likely to be there when it is wanted
    /// (`zselect::fill_begins`), the mappings keep the kernel's advice in a
    /// phase of point reads too (`ADVICE_FILL`); once the room is gone they
    /// are advised for reads far apart, and the form files, whose reads are
    /// points whatever the phase, with them. Under `ReadAdvice::Adaptive` alone.
    ///
    /// None is begun while a merge or a seal is in flight: what they write
    /// takes the room, and what they read is not the reads'. One begun
    /// before them stands until the room is gone.
    ///
    /// Taken at the controller's step, and only where the platform counts
    /// the page cache against a limit (`fill_bounded`, read with the
    /// model): elsewhere no room is known to stand unused, and the store
    /// makes no call for it: nor under a memory stated
    /// (`Options::memory_budget`), which counts what the store holds and no
    /// page cache, and so gives no slack. Whether something was read from the device is
    /// the whole process's count of faults, so a host whose own files fault
    /// keeps the look going, at one read of the group's files a step.
    #[inline]
    pub(super) fn fill_look(&mut self) {
        if self.fill_bounded {
            self.fill_look_due();
        } else if self.shared.advice.load(AtomicOrdering::Relaxed) & ADVICE_FILL != 0 {
            // No limit to read the room of any more: nothing would say
            // when it is gone.
            self.fill_over();
        }
    }

    /// `Reader::advise_fill`, and the same asked of the segments opened for
    /// a seal's landing and published by none yet (`SealJob::opened`), which
    /// the state's walk does not reach.
    fn fill_asked(&mut self, on: bool) {
        self.advise_fill(on);
        let opened = self.sealing.iter().filter_map(|s| s.opened.as_deref());
        for s in opened.flatten() {
            match on {
                true => s.blob.advise_normal(),
                false => s.blob.advise_random(),
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn fill_over(&mut self) {
        let _op = self.op();
        self.fill_asked(false);
        zfile::ZEvents::add(&self.shared.z.fill_ends, 1);
    }

    /// A stretch of commits with no read between (`z_loading`): the segments
    /// left the kernel's advice while it lasts, their form files with them.
    ///
    /// The kernel keeps no record of the use of a page mapped for reads far
    /// apart, so what the writer brings into a full page cache pushes out
    /// the pages the last reads wanted with those they did not, and the
    /// first reads after the stretch take them back from the device. Under
    /// its own advice it knows them apart, and nothing reads around a fault
    /// in a stretch with no read.
    ///
    /// `QUIET_STEP` segments a step at the most, by turns over the store,
    /// and as many put back a step once a read has come, the commits have
    /// stopped or there is no limit to read any more. Where the platform
    /// counts the page cache against a limit alone, as a fill's look is.
    #[inline]
    pub(super) fn quiet_look(&mut self) {
        let begins = self.z_loading && self.fill_bounded;
        if begins || !self.quiet.is_empty() {
            self.quiet_step(begins);
        }
    }

    #[cold]
    #[inline(never)]
    fn quiet_step(&mut self, begins: bool) {
        let _op = self.op();
        if !begins {
            let keep = self.quiet.len().saturating_sub(QUIET_STEP);
            for s in self.quiet.split_off(keep) {
                if let Some(s) = s.upgrade() {
                    self.quiet_ends(&s);
                }
            }
            return;
        }
        let n = self.segs().len();
        for i in 0..n.min(QUIET_STEP) {
            let s = self.segs()[(self.quiet_at + i) % n].clone();
            if self.quiet_begins(&s) {
                list_seg(&mut self.quiet, &s);
            }
        }
        self.quiet_at = (self.quiet_at + QUIET_STEP) % n.max(1);
    }

    #[cold]
    #[inline(never)]
    fn fill_look_due(&mut self) {
        // The count of the files' pages put off, after a look that counted
        // them and found nothing to begin: until the steps are over, or the
        // room alone has become enough beside what was held then. A merge
        // gives its inputs' pages up over several steps after its end, and
        // a look may fall in the middle of them.
        let waits = self.fill_wait > 0;
        self.fill_wait -= u32::from(waits);
        let inject = self.opts.inject().filter(|i| i.budget().is_some()).cloned();
        let faults = match &inject {
            Some(i) => i.faults(),
            None => zfile::process_major_faults(),
        };
        let Some(faults) = faults else { return };
        // Nothing read from the device since the last look.
        if std::mem::replace(&mut self.fill_faults, faults) == faults {
            return;
        }
        let filling = self.shared.advice.load(AtomicOrdering::Relaxed) & ADVICE_FILL != 0;
        if !filling && self.z_rewriting() {
            return;
        }
        // The room, and the most of the store the cache can be holding.
        let (room, most) = match &inject {
            Some(i) => (i.slack(), u64::MAX),
            None => {
                let b = self.shared.budget(&self.opts);
                (
                    b.and_then(|b| b.slack()),
                    b.and_then(|b| b.cache).unwrap_or(u64::MAX),
                )
            }
        };
        let Some(room) = room else { return };
        if !waits {
            zfile::ZEvents::add(&self.shared.z.fill_looks, 1);
        }
        let _op = self.op();
        if filling {
            if zselect::fill_ends(room) {
                self.fill_over();
            } else {
                // A form file attached since the fill began is advised for
                // reads far apart, as every attach advises its own.
                self.advise_forms(false);
            }
            return;
        }
        // The files the reads are answered from: a partition's form file
        // where one serves it, else the segment's own.
        let raw_gate = self.shared.zgate.is_raw();
        let total: u64 = self
            .segs()
            .iter()
            .map(|s| fill_form(s, raw_gate).map_or_else(|| s.file_bytes(), |z| z.file_bytes()))
            .sum();
        // The pages are counted only where the answer rests on them, not
        // where the cache holding all it could would not be enough, and
        // over a sample of bounded length (`zselect::fill_ranges`): the
        // kernel's count is a walk of the pages it is asked for.
        if zselect::fill_may_begin(total, most, room)
            && (!waits || zselect::fill_begins(total, self.fill_refused, room))
        {
            if waits {
                zfile::ZEvents::add(&self.shared.z.fill_looks, 1);
            }
            let held = self.fill_held(total, raw_gate);
            if zselect::fill_begins(total, held, room) {
                self.fill_asked(true);
                zfile::ZEvents::add(&self.shared.z.fills, 1);
            } else {
                self.fill_wait = FILL_WAIT;
                self.fill_refused = held;
            }
        }
    }

    /// The bytes the page cache holds of the files the reads are answered
    /// from, `total` of them laid end to end, by the share of a sample.
    fn fill_held(&self, total: u64, raw_gate: bool) -> u64 {
        let segs = self.segs();
        let lens = segs
            .iter()
            .map(|s| fill_form(s, raw_gate).map_or_else(|| s.file_bytes(), |z| z.file_bytes()));
        let (mut held, mut asked) = (0f64, 0u64);
        zselect::fill_pieces(zselect::fill_ranges(total), lens, |i, at, n| {
            let share = match fill_form(&segs[i], raw_gate) {
                Some(z) => z.resident_in(at, n as usize),
                None => segs[i].file_resident(at, n as usize),
            };
            held += share * n as f64;
            asked += n;
        });
        if asked == 0 {
            return 0;
        }
        (held / asked as f64 * total as f64) as u64
    }

    /// Whether a merge or a seal is in flight, as the selector takes it
    /// (`zselect::Input::rewriting`).
    fn z_rewriting(&self) -> bool {
        !self.compacting.is_empty() || !self.sealing.is_empty()
    }

    /// One turn of the second form's building (`Options::zpages` `Always`), on
    /// this thread's loop: a finished build collected and its form file
    /// installed, then the next build started, one at a time, on a thread of
    /// its own at the lowest best-effort I/O level. Inside a settle of the form
    /// (`MaintAsk::ZSettle`) every kind of build is due -- the first of a
    /// partition that has none, the retry of one that failed once its backoff
    /// has passed, the rebuild of a form file a check took out of service; the
    /// loop's own turns build only for partitions with none, and only under
    /// `Options::zpages_eager`.
    pub(super) fn z_step(&mut self) {
        self.z_heads_look();
        self.z_refill_look();
        if self.z_auto {
            self.z_tick();
            return;
        }
        if self.opts.zpages != ZPages::Always || !(self.z_settling || self.opts.zpages_eager) {
            return;
        }
        if self.zbuild.as_ref().is_some_and(|b| b.job.is_finished()) {
            let b = self.zbuild.take().expect("checked");
            let op = self.op();
            self.z_collect(b);
            drop(op);
        }
        if self.zbuild.is_some() {
            return;
        }
        if self.z_settling || self.opts.zpages_eager {
            let next = {
                let _op = self.op();
                self.z_next()
            };
            if let Some((seg, kind)) = next {
                self.z_start(seg, kind, false);
                return;
            }
        }
        self.z_convert_asked();
    }

    /// The form files no live segment claims swept (`Db::z_sweep`) at the
    /// end of a settle of the form, by the side that starts the builds: a
    /// build in flight is finished and collected first, and none starts
    /// before this returns, so no temp name it removes is a build's in
    /// flight.
    pub(super) fn z_sweep_settled(&mut self) -> Result<()> {
        for b in [self.zbuild.take(), self.zahead.take()]
            .into_iter()
            .flatten()
        {
            let op = self.op();
            self.z_collect(b);
            drop(op);
        }
        // A retired form file's dead name goes the one way a retired file
        // does, its failure counted and owed (`unlink_retired`): the sweep
        // below drops one.
        self.sweep_spares();
        let names: Vec<String> = {
            let _op = self.op();
            self.segs().iter().map(|s| s.name.clone()).collect()
        };
        let swept = Db::z_sweep(&self.dir, names.iter().map(String::as_str))?;
        zfile::ZEvents::add(&self.shared.z.swept, swept);
        Ok(())
    }

    /// The conversion's turn (`Options::zpages_stride_convert`), with the
    /// form installed: once a `CONVERT_PERIOD`, and no sooner than
    /// `CONVERT_DUTY` times the wall the last look's pricing took, a look,
    /// counted once it is done so that a test that waits for one reads the
    /// decision it made. A look is made whatever the builder is at, since a
    /// move's rent is what the reads would have saved and they do not wait
    /// for the builder: the first conversion out of a store of ten million
    /// keys under 1 GiB began six seconds into its reads, the builder at
    /// the load's last five builds and then the warms of 29 files, with no
    /// look made until it was through and no rent before the second look
    /// (`docs/measurements.md`, "The stride form"). The look prices and
    /// names the partition whose move is due, and the build is started
    /// here, outside what the look is timed by, where the builder is free
    /// and has nothing of the store's own due it. A move left due -- the
    /// builder busy, or the look having started another -- looks again at
    /// the first turn that could start it, without waiting out the period
    /// (`z_conv_waits`). At that store a look over 29 partitions took half
    /// a millisecond at the median and 2.4 at the most, the thread's CPU
    /// the same, and a start 0.07 (`SUPDB_ZPAGES_TRACE`, the `look` line).
    pub(super) fn z_convert_tick(&mut self) {
        let now = self.z_now();
        let may_start = self.zbuild.is_none() && {
            let _op = self.op();
            self.z_next().is_none()
        };
        let waited = self.z_conv_waits && may_start;
        if !waited
            && self
                .z_conv_last
                .is_some_and(|t| now.saturating_sub(t) < CONVERT_PERIOD)
        {
            return;
        }
        // By the wall, so not where a test moves the clock: its ticks come
        // when it moves it, and a look put off would wait for the next.
        let injected = self.opts.inject().is_some_and(|i| i.clock().is_some());
        if !injected
            && !waited
            && self
                .z_conv_done
                .is_some_and(|(at, took)| at.elapsed() < took * CONVERT_DUTY)
        {
            return;
        }
        let dt = self.z_conv_last.map(|t| now.saturating_sub(t));
        self.z_conv_last = Some(now);
        let (t0, c0) = (std::time::Instant::now(), thread_cpu_ns());
        let due = self.z_convert_look(now, dt);
        let wall = t0.elapsed();
        let cpu = std::time::Duration::from_nanos(thread_cpu_ns().saturating_sub(c0));
        self.z_conv_done = Some((std::time::Instant::now(), wall));
        let s0 = std::time::Instant::now();
        // The move most overdue started where the builder can take it; a
        // move left due, this one or another behind it, looks again at
        // the first turn that could start it.
        let started = may_start && due.is_some();
        self.z_conv_waits = match due {
            Some((seg, more)) if may_start => {
                self.z_convert(seg);
                more
            }
            Some(_) => true,
            None => false,
        };
        if self.z_trace {
            eprintln!(
                "zconvert t={:.1} look wall_ms {:.2} cpu_ms {:.2} start_ms {:.2} started {} may_start {} waits {}",
                now.as_secs_f64(),
                wall.as_secs_f64() * 1e3,
                cpu.as_secs_f64() * 1e3,
                s0.elapsed().as_secs_f64() * 1e3,
                started,
                may_start,
                self.z_conv_waits,
            );
        }
        zfile::ZEvents::add(&self.shared.z.stride_convert_looks, 1);
    }

    /// One look of the conversion between the block and the stride forms at
    /// `now`, `dt` after the last one (none at the first): each served
    /// partition's touches a second, the moves `zselect::conversions` says
    /// pay, each move's rent grown by what it would have saved over `dt` at
    /// the reads `dt` held,
    /// and the partition of the one whose rent has most outgrown its price,
    /// for the tick to start the build of, with whether another is due
    /// behind it (`Options::zpages_stride_convert`).
    pub(super) fn z_convert_look(
        &mut self,
        now: std::time::Duration,
        dt: Option<std::time::Duration>,
    ) -> Option<(std::sync::Arc<Seg>, bool)> {
        let inject = self.opts.inject().cloned();
        let budget = self.z_budget_grown();
        // A served partition: its segment, its form file's identity and
        // body, the file's bytes, the partition's records', its values',
        // its ordered index's, what the file has counted -- the decode
        // time, the decodes, the opens -- and whether the stride form may
        // be asked of it.
        struct Row {
            seg: std::sync::Arc<Seg>,
            id: u64,
            stride: bool,
            file: u64,
            records: u64,
            values: u64,
            heads: u64,
            ns: u64,
            decodes: u64,
            opens: u64,
            can: bool,
            /// A build left this partition's ask of the sparse form for a
            /// conversion (`zfile::StrideNo::Deferred`).
            deferred: bool,
        }
        // The partition a conversion in flight is moving, which is priced
        // in the form it is going to and offered nothing: the moves after
        // it are worth what they add to it.
        let moving: Option<String> = self
            .zbuild
            .as_ref()
            .filter(|b| b.convert)
            .map(|b| b.seg.name.clone());
        // What stands in the cache beside the forms: the level-0 pieces'
        // payload, and the raw form of a partition no form file serves.
        let (rows, other): (Vec<Row>, u64) = {
            let _op = self.op();
            let mut other = 0u64;
            let mut rows = Vec::new();
            let in_flight = self.in_flight_inputs();
            for s in self.segs().iter() {
                if s.level == 0 {
                    other = other.saturating_add(s.data);
                    continue;
                }
                match s.z.get().filter(|z| !z.damaged()) {
                    Some(z) => {
                        if in_flight.has(&s.name)
                            || self.z_finishing(&s.name)
                            || self.z_ahead_holds(&s.name)
                        {
                            other = other.saturating_add(z.file_bytes());
                            continue;
                        }
                        // A stride file counts its reads from the first
                        // look that asks: no attach is told to.
                        if z.is_stride() {
                            z.ask_stride_heat();
                        }
                        rows.push(Row {
                            seg: s.clone(),
                            id: z.id(),
                            stride: z.is_stride(),
                            file: z.file_bytes(),
                            records: s.foot().1,
                            values: self.z_stride_bytes(s),
                            heads: s.ord.file_bytes(),
                            ns: 16 * z.decode_ns16.load(AtomicOrdering::Relaxed),
                            decodes: 16 * z.decodes16.load(AtomicOrdering::Relaxed),
                            opens: 16 * z.opens16.load(AtomicOrdering::Relaxed),
                            can: zfile::StrideNo::askable(
                                s.z_stride_no.load(AtomicOrdering::Relaxed),
                            ),
                            deferred: s.z_stride_no.load(AtomicOrdering::Relaxed)
                                == zfile::StrideNo::Deferred.code(),
                        });
                    }
                    None => other = other.saturating_add(s.raw_bytes()),
                }
            }
            (rows, other)
        };
        // What a decode costs: the seam's price where a test set one, else
        // the least mean a period's timed decodes have come to over the
        // block files, else the prior. A decode's time holds the fault it
        // took on a page not yet in, so a mean over the files' lives reads
        // a store being read back as one whose decodes are dear, and the
        // moves it prices would be bought on the read-back.
        {
            let (ns, n) = rows
                .iter()
                .filter(|r| !r.stride)
                .filter_map(|r| {
                    let &(_, ns0, d0) = self.z_conv_seen.get(&r.id)?;
                    Some((r.ns.saturating_sub(ns0), r.decodes.saturating_sub(d0)))
                })
                .fold((0u64, 0u64), |(a, b), (ns, d)| (a + ns, b + d));
            if n >= CONVERT_DECODES {
                let mean = ns as f64 / n as f64 * 1e-9;
                self.z_conv_decode = Some(self.z_conv_decode.map_or(mean, |m| m.min(mean)));
            }
        }
        let per_decode = inject
            .as_ref()
            .and_then(|i| i.decode_cost())
            .map(|c| c.as_secs_f64())
            .or(self.z_conv_decode)
            .unwrap_or(RECODE_DECODE_NS * 1e-9);
        // A block file's bytes a byte of its records, from the block files
        // served, for what a stride file's partition would hold in the
        // block form.
        let block_ratio = {
            let (b, r) = rows
                .iter()
                .filter(|r| !r.stride)
                .fold((0u64, 0u64), |(b, rc), r| (b + r.file, rc + r.records));
            if r == 0 {
                0.6
            } else {
                b as f64 / r as f64
            }
        };
        // Each partition's touches a second: the file's count over the
        // period -- a block file's decodes and opens, a stride file's reads
        // as the groups they would have opened -- folded into what the
        // periods before left, by the partition's name across its moves,
        // decayed over `RECODE_TAU`; a form file first seen gives no rate.
        let keep = dt.map(|d| (-d.as_secs_f64() / RECODE_TAU.as_secs_f64()).exp());
        let mut seen = std::collections::HashMap::with_capacity(rows.len());
        let mut heats = std::collections::HashMap::with_capacity(rows.len());
        let mut parts = Vec::with_capacity(rows.len());
        // The period's touches a second and the touches the periods have
        // left, each summed over the partitions whose file gave a rate.
        let (mut rate_sum, mut heat_sum) = (0.0f64, 0.0f64);
        for r in &rows {
            let count = r.decodes + r.opens;
            let rate = match (self.z_conv_seen.get(&r.id), dt) {
                (Some(&(c0, _, _)), Some(d)) if !d.is_zero() => {
                    Some(count.saturating_sub(c0) as f64 / d.as_secs_f64())
                }
                _ => None,
            };
            let old = self.z_conv_heat.get(&r.seg.name).copied().unwrap_or(0.0);
            let heat = match (rate, keep) {
                (Some(x), Some(a)) => a * old + (1.0 - a) * x,
                (None, Some(a)) => a * old,
                _ => old,
            };
            if let Some(x) = rate {
                rate_sum += x;
                heat_sum += heat;
            }
            seen.insert(r.id, (count, r.ns, r.decodes));
            heats.insert(r.seg.name.clone(), heat);
            let block_bytes = if r.stride {
                (r.records as f64 * block_ratio) as u64
            } else {
                r.file
            }
            .saturating_add(r.heads);
            let in_flight = moving.as_deref() == Some(r.seg.name.as_str());
            parts.push(zselect::FormPart {
                stride: r.stride != in_flight,
                can_stride: r.can && !in_flight,
                block_bytes,
                stride_bytes: if r.stride { r.file } else { r.values },
                touches: heat,
            });
        }
        self.z_conv_seen = seen;
        self.z_conv_heat = heats;
        let rewriting = !self.compacting.is_empty() || !self.sealing.is_empty();
        let (Some(budget), Some(dt)) = (budget, dt) else {
            return None;
        };
        if rewriting {
            if self.z_trace {
                eprintln!("zconvert t={:.1} busy", now.as_secs_f64());
            }
            return None;
        }
        let costs = zselect::FormCosts {
            t_decode: per_decode,
            t_fault: self.z_fault_price(),
        };
        let (capacity, fill) = zselect::conversion_room(budget, other);
        let moves = zselect::conversions_priced(capacity, fill, &parts, costs);
        if self.z_trace {
            let held = |stride: bool| -> u64 {
                parts
                    .iter()
                    .filter(|p| p.stride == stride)
                    .map(|p| {
                        if stride {
                            p.stride_bytes
                        } else {
                            p.block_bytes
                        }
                    })
                    .sum()
            };
            eprintln!(
                "zconvert t={:.1} room capacity_kb {} fill_kb {} other_kb {} stride_kb {} block_kb {} parts {} moves {} t_decode_us {:.2} t_fault_us {:.1}",
                now.as_secs_f64(),
                capacity >> 10,
                fill >> 10,
                other >> 10,
                held(true) >> 10,
                held(false) >> 10,
                parts.len(),
                moves.iter().filter(|m| m.pays).count(),
                costs.t_decode * 1e6,
                costs.t_fault * 1e6,
            );
        }
        // What a build costs: its wall at the builds' measured rate a byte
        // of form written, with the displacement.
        let per_byte = {
            let ev = &self.shared.z;
            let (us, bytes) = (
                ev.build_wall_us.load(AtomicOrdering::Relaxed),
                ev.build_bytes.load(AtomicOrdering::Relaxed),
            );
            if bytes == 0 {
                CONVERT_BUILD_S_PER_BYTE
            } else {
                us as f64 * 1e-6 / bytes as f64
            }
        };
        // What a move would have saved over the period: its gain at the
        // period's own reads. The gains are priced over the touches the
        // periods have left, which say how the reads are shared out among
        // the partitions and are slow to say how many there are -- a tenth
        // of them a second after a pass begins, and a tenth still a
        // `RECODE_TAU` after it ends -- and a gain is as many times itself
        // as the reads are (`zselect::intensity`).
        let now_over_heat = zselect::intensity(rate_sum, heat_sum);
        if rate_sum > 0.0 {
            self.z_form_read = true;
        }
        // The rents the looks before left, of the partitions a form file
        // still serves: a merge's outputs have names of their own and pay
        // theirs from nothing. A move's rent is a balance: what
        // the move would have saved over the looks that priced it, less
        // what it would have lost over those where the partition was the
        // better as it is, and never under nothing -- the excess of a
        // cumulative sum, so that a move bought is one the reads have paid
        // for since it last stopped paying, and one priced a little either
        // way from look to look by the noise of two partitions read alike
        // comes to nothing. A look that does not price a move leaves its
        // rent where it stood: dropped with every look that did not offer
        // it, the rent of a move the pricing had put behind two others of
        // the same reads for one look was paid again from nothing, 0.6 s
        // of a store of ten million keys over its room.
        let mut rents: std::collections::HashMap<String, f64> = rows
            .iter()
            .filter_map(|r| Some((r.seg.name.clone(), *self.z_conv_rent.get(&r.seg.name)?)))
            .collect();
        // The forms' bytes as the partitions stand, a conversion in flight
        // counted in the form it is going to: what a move in at no rent is
        // held to, below. A look starts one move, and the look after it
        // counts that one here, so each is held to the forms as they are.
        let held: u64 = parts
            .iter()
            .map(|p| {
                if p.stride {
                    p.stride_bytes
                } else {
                    p.block_bytes
                }
            })
            .sum();
        self.shared
            .z
            .stride_convert_held
            .store(held, AtomicOrdering::Relaxed);
        self.shared
            .z
            .stride_convert_fill
            .store(fill, AtomicOrdering::Relaxed);
        // The move whose rent has most outgrown its price, with both, and
        // how many are due.
        let mut due: Option<(usize, f64, f64)> = None;
        let mut dues = 0usize;
        for m in &moves {
            let (i, to_stride) = match m.conv {
                zselect::Conversion::ToStride(i) => (i, true),
                zselect::Conversion::ToBlock(i) => (i, false),
            };
            let gain = m.gain;
            let name = &rows[i].seg.name;
            // The partition in flight is priced as moved, and a move of it
            // back is nothing to pay rent on until it has landed.
            if moving.as_deref() == Some(name.as_str()) {
                continue;
            }
            let rent = (rents.get(name).copied().unwrap_or(0.0)
                + gain * now_over_heat * dt.as_secs_f64())
            .max(0.0);
            rents.insert(name.clone(), rent);
            if !m.pays {
                continue;
            }
            let built = if to_stride {
                parts[i].stride_bytes
            } else {
                parts[i].block_bytes.saturating_sub(rows[i].heads)
            };
            // A move in that a build left for this look is that build's own
            // ask, made now that the store is read and its size is the
            // store's: it pays no rent, as the build would have paid none,
            // where the forms with it made still fit the fill whole -- the
            // room's question, which is one of sizes and which the model
            // answers with no fault. Past that the model may still say a move in pays, by
            // the touches: some partitions read and the rest left to fault.
            // That is a verdict on the reads, and the rent is what holds it
            // to them: at ten million random ids under 1 GiB the block form
            // stood over the fill, the first looks of the read pass priced
            // five and six partitions in on touches a second old and uneven
            // by the sample, at no rent, and every one was moved back
            // through the passes after, a build each way; under 1.25 GiB a
            // partition the hot-raw policy had sent back to its form a look
            // before was moved in inside E for a tenth of a millisecond a
            // second, and E read 0.8x in six pairs of six.
            let free = to_stride
                && rows[i].deferred
                && held
                    .saturating_add(parts[i].stride_bytes)
                    .saturating_sub(parts[i].block_bytes)
                    <= fill;
            let price = if free {
                0.0
            } else {
                inject
                    .as_ref()
                    .and_then(|i| i.convert_price())
                    .map(|c| c.as_secs_f64())
                    .unwrap_or_else(|| zselect::ski_rental_price(built as f64 * per_byte, None))
            };
            if self.z_trace {
                eprintln!(
                    "zconvert t={:.1} {} seg={} touches_s={:.0} gain_ms_s={:.3} now_x={:.2} rent_ms={:.1} price_ms={:.1} capacity_mb={} fill_mb={} other_mb={}",
                    now.as_secs_f64(),
                    if to_stride { "in" } else { "out" },
                    zfile::trace_name(name),
                    parts[i].touches,
                    gain * 1e3,
                    now_over_heat,
                    rent * 1e3,
                    price * 1e3,
                    capacity >> 20,
                    fill >> 20,
                    other >> 20,
                );
            }
            if rent >= price {
                dues += 1;
                if due.is_none_or(|(_, r, p)| rent * p > r * price) {
                    due = Some((i, rent, price));
                }
            }
        }
        // The rents as this look leaves them, summed: what a test holds a
        // period's rent by (`ZCounts::stride_convert_rent_us`).
        self.shared.z.stride_convert_rent_us.store(
            (rents.values().sum::<f64>() * 1e6) as u64,
            AtomicOrdering::Relaxed,
        );
        self.z_conv_rent = rents;
        let (i, _, _) = due?;
        let seg = rows[i].seg.clone();
        if self.z_trace {
            eprintln!(
                "zconvert t={:.1} due seg={} to {} of {dues} due",
                now.as_secs_f64(),
                zfile::trace_name(&seg.name),
                if rows[i].stride { "block" } else { "stride" },
            );
        }
        Some((seg, dues > 1))
    }

    /// A test's request for a conversion taken, with the builder free
    /// (`Db::zpages_convert_ask`): the partition named, among those a form
    /// file serves that no merge, finish or build ahead holds, moved to its
    /// other form where it may be -- always out of the stride form, and
    /// into it where the form has kept no reason against the partition, by
    /// a build that asks for it alone. A request stays until the builder is
    /// free, and one for a partition that may not move is dropped, as is
    /// one that finds no such partition, each counted
    /// (`ZCounts::convert_ask_unmoved`, `convert_ask_unserved`). Unlike
    /// the policy it asks beside a seal or a merge in flight, which is the
    /// point of it: the build is then cancelled at the landing that retires
    /// its partition, or collected against whatever stands.
    pub(super) fn z_convert_asked(&mut self) {
        if self.zbuild.is_some() || self.opts.zpages_stride == ZStride::Off {
            return;
        }
        let n = self.shared.z_convert_ask.swap(0, AtomicOrdering::AcqRel);
        if n == 0 {
            return;
        }
        let seg = {
            let _op = self.op();
            let in_flight = self.in_flight_inputs();
            let served: Vec<&std::sync::Arc<Seg>> = self
                .segs()
                .iter()
                .filter(|s| {
                    s.level > 0
                        && s.z.get().is_some_and(|z| !z.damaged())
                        && !in_flight.has(&s.name)
                        && !self.z_finishing(&s.name)
                        && !self.z_ahead_holds(&s.name)
                })
                .collect();
            if served.is_empty() {
                zfile::ZEvents::add(&self.shared.z.convert_ask_unserved, 1);
                return;
            }
            served[(n - 1) as usize % served.len()].clone()
        };
        let stride = seg.z.get().is_some_and(|z| z.is_stride());
        if stride || zfile::StrideNo::askable(seg.z_stride_no.load(AtomicOrdering::Relaxed)) {
            self.z_convert(seg);
        } else {
            zfile::ZEvents::add(&self.shared.z.convert_ask_unmoved, 1);
        }
    }

    /// `seg` moved to the form it is not served in
    /// (`Options::zpages_stride_convert`): built in it beside the reads
    /// (`ZKind::Convert`) and swapped into the partition's cell at the
    /// collect, the file it replaces retired through the epoch. Each way is
    /// a build: a file kept unserved for the way back would be an inode
    /// with no name once the build's rename took the name, and after an
    /// exchange the file under the name would be the kept one, which
    /// everything that reaches a form file by its path -- the rewarm, a
    /// settle's wait for the asked files, a reopen -- would then take for
    /// the served one.
    pub(super) fn z_convert(&mut self, seg: std::sync::Arc<Seg>) {
        if self.zbuild.is_none() && self.z_build_room() {
            // What the move had been paid is spent on it: the form the
            // partition lands in starts its own balance from nothing.
            self.z_conv_rent.remove(&seg.name);
            self.z_start(seg, ZKind::Convert, false);
        }
    }

    /// The drops due again (`Options::zpages_drop_again`). A partition
    /// whose raw pages were dropped since the last look is noted, its
    /// second drop due `REDROP_AFTER` from this look; and every noted
    /// partition past its time that a form file still serves has its
    /// ordered index's file advised once more (`Seg::redrop_ord_pages`)
    /// and owes nothing after. A partition the hot-raw policy has asked
    /// for, whose index's heads the ask brought in for the release, waits
    /// for a later look, as does a merge's input and a partition a build
    /// holds; one no form file serves any longer, or that has gone from
    /// the store, owes nothing.
    pub(super) fn z_redrop_look(&mut self) {
        if !self.opts.zpages_drop_again {
            return;
        }
        let now = self.z_now();
        let owe_all = self.shared.z_redrop_owe.swap(false, AtomicOrdering::AcqRel);
        let segs: Vec<std::sync::Arc<Seg>> = {
            let _op = self.op();
            self.segs()
                .iter()
                .filter(|s| s.level > 0)
                .cloned()
                .collect()
        };
        for s in &segs {
            let noted = s.z_drop_noted.swap(false, AtomicOrdering::AcqRel);
            if noted || (owe_all && s.z.get().is_some()) {
                self.z_redrop.retain(|(name, _, _)| *name != s.name);
                self.z_redrop
                    .push((s.name.clone(), now.saturating_add(REDROP_AFTER), 0));
            }
        }
        let mut left = Vec::with_capacity(self.z_redrop.len());
        let rows = std::mem::take(&mut self.z_redrop);
        let in_flight = self.in_flight_inputs();
        for (name, due, asked) in rows {
            let Some(seg) = segs.iter().find(|s| s.name == name) else {
                continue;
            };
            if seg.z.get().is_none() {
                continue;
            }
            let held = in_flight.has(&name)
                || self.z_finishing(&name)
                || self.z_ahead_holds(&name)
                || self.z_hot_fill_asks.iter().any(|(lo, _)| *lo == seg.lo)
                || self.z_hot_ask.as_ref().is_some_and(|(lo, _)| *lo == seg.lo);
            if now < due || held {
                left.push((name, due, asked));
                continue;
            }
            let (before, after, mut busy) = seg.redrop_ord_pages(&self.dir);
            if self.opts.inject().is_some_and(|i| i.take_redrop_busy()) {
                busy = busy.max(1);
            }
            let asked = asked + 1;
            let ev = &self.shared.z;
            zfile::ZEvents::add(&ev.raw_redrops, 1);
            zfile::ZEvents::add(&ev.raw_redrop_before, before);
            zfile::ZEvents::add(&ev.raw_redrop_after, after);
            zfile::ZEvents::add(&ev.raw_redrop_busy, busy);
            if busy > 0 {
                if asked < REDROP_ASKS {
                    zfile::ZEvents::add(&ev.raw_redrops_owed, 1);
                    let wait = REDROP_AFTER.saturating_mul(1 << asked);
                    left.push((name, now.saturating_add(wait), asked));
                } else {
                    zfile::ZEvents::add(&ev.raw_redrops_short, 1);
                }
            }
            if self.z_trace {
                eprintln!(
                    "zredrop t={:.1} {} ord_kb {} -> {} busy {} ask {}",
                    now.as_secs_f64(),
                    zfile::trace_name(&seg.name),
                    before >> 10,
                    after >> 10,
                    busy,
                    asked
                );
            }
        }
        self.z_redrop = left;
    }

    /// The hot-raw policy's turn (`Options::zpages_hot_raw`), with the form
    /// installed and nothing to build: once a `HOT_RAW_PERIOD`, a look
    /// (`z_hot_look`), counted once it is done and the asks it left in
    /// flight are said (`z_hot_asks_say`), so that a test that waits for one
    /// reads the decision it made.
    pub(super) fn z_hot_raw_tick(&mut self) {
        let now = self.z_now();
        if self
            .z_hot_last
            .is_some_and(|t| now.saturating_sub(t) < HOT_RAW_PERIOD)
        {
            return;
        }
        let dt = self.z_hot_last.map(|t| now.saturating_sub(t));
        self.z_hot_last = Some(now);
        self.z_hot_look(now, dt);
        self.z_hot_asks_say();
        zfile::ZEvents::add(&self.shared.z.hot_looks, 1);
    }

    /// The asks a look left in flight, said on the partitions they are of
    /// (`Seg::z_hot_asked`) for a test's wait (`Db::zpage_hot_asks_in`):
    /// every partition's word written from the lists the next look will
    /// read, after every look. Not a word stored at each ask and cleared
    /// at each end: a look ends an ask by a release, by a drop, and by
    /// forgetting it where its partition was merged or is held by a job,
    /// and a word left standing at any of those is a wait for pages nobody
    /// asked for -- the raw records of a partition whose form was
    /// installed over them since, which the install drops.
    pub(super) fn z_hot_asks_say(&self) {
        let _op = self.op();
        for seg in self.segs().iter().filter(|s| s.level > 0) {
            let of = |lo: &Vec<u8>| *lo == seg.lo;
            let word = if self.z_hot_ask.as_ref().is_some_and(|(lo, _)| of(lo))
                || self.z_hot_fill_asks.iter().any(|(lo, _)| of(lo))
            {
                HOT_ASKED_RAW
            } else if self.z_hot_back_ask.as_ref().is_some_and(|(lo, ..)| of(lo)) {
                HOT_ASKED_FILE
            } else {
                0
            };
            // A store only where the word moves: the line is the
            // segment's, which every read of the partition loads.
            if seg.z_hot_asked.load(AtomicOrdering::Relaxed) != word {
                seg.z_hot_asked.store(word, AtomicOrdering::Relaxed);
            }
        }
    }

    /// One look of the hot-raw policy at `now`, `dt` after the last one
    /// (none at the first). Each partition the policy may move -- served by
    /// a form file, or released to the raw form -- has its heat read: a
    /// served form file's decodes and opens a second over the period, a raw
    /// partition's counted reads, each priced at the store's mean decode,
    /// risen at once and decayed over `HOT_RAW_TAU`, and kept by the
    /// partition's lower fence. Then at most
    /// one move. A partition asked for at the look before is taken once its
    /// records are resident (`HOT_RAW_RESIDENT`), or once the wait is out
    /// and most of them are; its ask is dropped where they are not, or the
    /// room has gone. Else, past `zselect::FORM_FILL` of the budget -- the
    /// form files and the raw partitions together -- the coldest raw
    /// partition's file is attached again. Under it, the served partition
    /// the window read most a key, past `RECODE_FLOOR_NS`, over the median
    /// partition's reads a key by `HOT_RAW_SKEW` and over
    /// `HOT_RAW_MIN_SAMPLES`, is asked for where the files and the raw
    /// partitions with its own stay within `HOT_RAW_FILL` of the budget;
    /// where they would not, the coldest raw partition goes back if
    /// the hot one is `RECODE_SWAP` times hotter and would fit in its room,
    /// and takes the room at a later look. The refaults decide nothing: the
    /// write mixes raise them whatever the form does. Nothing without a
    /// budget, and no partition a merge holds as an input or a build holds.
    pub(super) fn z_hot_look(&mut self, now: std::time::Duration, dt: Option<std::time::Duration>) {
        let inject = self.opts.inject().cloned();
        // The budget, and the group's unused memory less the margin
        // (`zselect::Budget::slack`): both from the seam where a test set
        // the budget, else from the platform.
        let (budget, slack) = match inject.as_ref().and_then(|i| i.budget()) {
            Some(b) => (Some(b), inject.as_ref().and_then(|i| i.slack())),
            None => self
                .shared
                .budget(&self.opts)
                .map_or((None, None), |b| (Some(b.budget), b.slack())),
        };
        struct Part {
            seg: std::sync::Arc<Seg>,
            raw: bool,
            /// A stride file serves it: rated with the rest, and no
            /// candidate for a release, its reads being a raw partition's
            /// already in less room.
            stride: bool,
            /// The served form file's bytes, or the file on disk's for a
            /// raw partition, which the way back brings in.
            file_bytes: u64,
            raw_bytes: u64,
            keys: u64,
            heat: f64,
            /// Whether this look read a rate for it: a form file attached
            /// since the last look has no baseline, and a partition with
            /// no rate is no part of the shares the skew is read from; and
            /// the sampled events of its window, decodes and opens or raw
            /// reads, one in sixteen.
            rated: bool,
            delta: u64,
        }
        // A served form file: its attach's identity, its coding, its bytes
        // with the kept file's, its decode time, its decodes and its opens,
        // and whether it is a stride file.
        type Served = (u64, bool, u64, u64, u64, u64, bool);
        type Row = (std::sync::Arc<Seg>, Option<Served>, u64);
        let (rows, live): (Vec<Row>, std::collections::HashSet<Vec<u8>>) = {
            let _op = self.op();
            let live = self
                .segs()
                .iter()
                .filter(|s| s.level > 0)
                .map(|s| s.lo.clone())
                .collect();
            let in_flight = self.in_flight_inputs();
            let rows = self
                .segs()
                .iter()
                .filter(|s| {
                    s.level > 0
                        && !in_flight.has(&s.name)
                        && !self.z_finishing(&s.name)
                        && !self.z_ahead_holds(&s.name)
                        && !self.z_builder_holds(&s.name)
                })
                // A stride file is a served row like a block file's, its
                // reads counted as the groups a block file would have
                // opened from the first look that asks
                // (`ZFile::ask_stride_heat`): no attach is told to, and
                // counted at nothing it sat in the median a block file's
                // skew is read against, which is why the look stood down
                // beside the form (`z_hot_runs`).
                .filter_map(|s| match s.z.get() {
                    Some(z) if !z.damaged() => {
                        if z.is_stride() {
                            z.ask_stride_heat();
                        }
                        Some((
                            s.clone(),
                            Some((
                                z.id(),
                                z.coded(),
                                z.file_bytes(),
                                16 * z.decode_ns16.load(AtomicOrdering::Relaxed),
                                16 * z.decodes16.load(AtomicOrdering::Relaxed),
                                16 * z.opens16.load(AtomicOrdering::Relaxed),
                                z.is_stride(),
                            )),
                            0,
                        ))
                    }
                    Some(_) => None,
                    None if s.z_declined.load(AtomicOrdering::Relaxed)
                        == zfile::DECLINED_HOT_RAW =>
                    {
                        Some((
                            s.clone(),
                            None,
                            16 * s.hot_reads16.load(AtomicOrdering::Relaxed),
                        ))
                    }
                    None => None,
                })
                .collect();
            (rows, live)
        };
        // A decode priced through the seam: a form file's decode time is
        // then its decodes at that price.
        let priced = inject
            .as_ref()
            .and_then(|i| i.decode_cost())
            .map(|c| c.as_nanos().min(u64::MAX as u128) as u64);
        let rows: Vec<Row> = match priced {
            Some(c) => rows
                .into_iter()
                .map(|(s, served, reads)| {
                    let served = served.map(|(id, coded, b, _ns, decodes, opens, stride)| {
                        (
                            id,
                            coded,
                            b,
                            decodes.saturating_mul(c),
                            decodes,
                            opens,
                            stride,
                        )
                    });
                    (s, served, reads)
                })
                .collect(),
            None => rows,
        };
        // What a decode costs, from the block-coded files' counts: the price
        // every count is read at -- a served file's decodes and opens, a raw
        // partition's reads. The counts and not the time: a decode's time
        // holds the fault on a page of the form file not yet in, so under a
        // uniform read pass the partitions whose files were coldest read
        // hottest, and two were released for it.
        let (ns_all, decodes_all) = rows
            .iter()
            .filter_map(|r| r.1)
            .filter(|f| !f.1)
            .fold((0u64, 0u64), |(n, d), f| (n + f.3, d + f.4));
        let per_decode = if decodes_all == 0 {
            RECODE_DECODE_NS
        } else {
            ns_all as f64 / decodes_all as f64
        };
        let keep = dt.map(|d| (-d.as_secs_f64() / HOT_RAW_TAU.as_secs_f64()).exp());
        let mut seen = std::collections::HashMap::with_capacity(rows.len());
        let mut raw_seen = std::collections::HashMap::with_capacity(rows.len());
        let mut heats = std::collections::HashMap::with_capacity(rows.len());
        let mut parts = Vec::with_capacity(rows.len());
        for (seg, served, reads) in rows {
            // The window's sampled events, one in sixteen of the reads the
            // partition answered, and the rate they make.
            let delta = match (served, dt) {
                (Some((id, _, _, _, decodes, opens, _)), Some(d)) if !d.is_zero() => {
                    self.z_hot_seen.get(&id).map(|&(decodes0, opens0)| {
                        (decodes.saturating_sub(decodes0) + opens.saturating_sub(opens0)) / 16
                    })
                }
                (None, Some(d)) if !d.is_zero() => self
                    .z_hot_raw_seen
                    .get(&seg.lo)
                    .map(|&r0| reads.saturating_sub(r0) / 16),
                _ => None,
            };
            let rate = delta
                .zip(dt)
                .map(|(n, d)| 16.0 * n as f64 * per_decode / d.as_secs_f64());
            // The skew's count: under `Options::zpages_hot_raw_slack` the
            // sampled events of the last `HOT_RAW_WINDOW` looks summed, so
            // that a partition read thinly a look but steadily across them
            // is rated on enough of them; else the look's own.
            let window = if self.opts.zpages_hot_raw_slack {
                let q = self.z_hot_win.entry(seg.lo.clone()).or_default();
                q.push_back(delta.unwrap_or(0));
                while q.len() > HOT_RAW_WINDOW {
                    q.pop_front();
                }
                q.iter().sum::<u64>()
            } else {
                delta.unwrap_or(0)
            };
            let old = self.z_hot_heat.get(&seg.lo).copied().unwrap_or(0.0);
            // Risen at once and decayed over `RECODE_TAU`: a release costs
            // no build, so the heat a partition shows is acted on when it
            // shows, and a mix of a few seconds is not averaged away.
            let heat = match (rate, keep) {
                (Some(r), Some(a)) => (a * old).max(r),
                (None, Some(a)) => a * old,
                _ => old,
            };
            let file_bytes = match served {
                Some((id, _, b, _, decodes, opens, _)) => {
                    seen.insert(id, (decodes, opens));
                    b
                }
                None => {
                    raw_seen.insert(seg.lo.clone(), reads);
                    Db::name_id(&seg.name)
                        .zip(Db::name_end_seq(&seg.name))
                        .and_then(|(id, end)| {
                            vault::len(self.dir.join(zfile::zpg_name(id, end))).ok()
                        })
                        .unwrap_or(0)
                }
            };
            heats.insert(seg.lo.clone(), heat);
            parts.push(Part {
                raw: served.is_none(),
                stride: served.is_some_and(|f| f.6),
                file_bytes,
                raw_bytes: seg.raw_bytes(),
                keys: seg.blob.keys() as u64,
                heat,
                rated: delta.is_some(),
                delta: window,
                seg,
            });
        }
        // A partition a merge or a build holds keeps its heat, decayed, for
        // itself or for the output over its range.
        for (lo, old) in &self.z_hot_heat {
            if live.contains(lo) && !heats.contains_key(lo) {
                heats.insert(lo.clone(), keep.map_or(*old, |a| a * old));
            }
        }
        self.z_hot_seen = seen;
        self.z_hot_raw_seen.retain(|lo, _| live.contains(lo));
        self.z_hot_win.retain(|lo, _| live.contains(lo));
        self.z_hot_raw_seen.extend(raw_seen);
        self.z_hot_heat = heats;
        let (Some(budget), Some(_)) = (budget, dt) else {
            return;
        };
        let forms: u64 = parts.iter().filter(|p| !p.raw).map(|p| p.file_bytes).sum();
        let raws: u64 = parts.iter().filter(|p| p.raw).map(|p| p.raw_bytes).sum();
        let total = forms.saturating_add(raws);
        let fill = zselect::form_fill(budget);
        let line = (budget as f64 * HOT_RAW_FILL) as u64;
        // The room a release is asked into under
        // `Options::zpages_hot_raw_slack`: the unused memory less the growth
        // share, where the platform or the seam says what the group holds.
        let room = if self.opts.zpages_hot_raw_slack {
            let growth = f64::from(self.opts.zpages_hot_growth_pct) / 100.0;
            slack.map(|s| s.saturating_sub((budget as f64 * growth) as u64))
        } else {
            None
        };
        // The skew is read from the window: a partition's sampled events a
        // key against the median partition's, over the partitions rated this
        // look, raw ones among them.
        let per_key = |p: &Part| p.delta as f64 / p.keys.max(1) as f64;
        let median = {
            let mut v: Vec<f64> = parts.iter().filter(|p| p.rated).map(per_key).collect();
            v.sort_by(|a, b| a.total_cmp(b));
            v.get(v.len() / 2).copied().unwrap_or(0.0)
        };
        let rated = parts.iter().filter(|p| p.rated).count();
        let trace = |what: &str, p: Option<&Part>| {
            eprintln!(
                "zhot t={:.1} {what} seg={} heat_ms_s={:.2} delta={} per_key={:.5} median={:.5} rated={rated}/{} forms={forms} raw={raws} line={line} fill={fill} budget={budget} room={}",
                now.as_secs_f64(),
                p.map_or_else(|| "-".to_string(), |p| zfile::trace_name(&p.seg.name)),
                p.map_or(0.0, |p| p.heat / 1e6),
                p.map_or(0, |p| p.delta),
                p.map_or(0.0, per_key),
                median,
                parts.len(),
                room.map_or("-".to_string(), |r| r.to_string()),
            );
        };
        // The way back asked at a look before: taken once the form file's
        // pages are there or the wait has run out, since the room wants
        // it whether or not they came; the partition merged or retired
        // since, nothing to take.
        if let Some((lo, since, map)) = self.z_hot_back_ask.take() {
            let Some(q) = parts.iter().find(|q| q.raw && q.seg.lo == lo) else {
                return;
            };
            let resident = map_resident_share(&map);
            let waited = now.saturating_sub(since) >= HOT_RAW_ASK_WAIT;
            if resident < HOT_RAW_RESIDENT && !waited {
                if self.z_trace {
                    trace("back-asked", Some(q));
                }
                self.z_hot_back_ask = Some((lo, since, map));
                return;
            }
            drop(map);
            if resident < HOT_RAW_RESIDENT {
                zfile::ZEvents::add(&self.shared.z.hot_back_waited, 1);
            }
            if self.z_trace {
                trace("back-taken", Some(q));
            }
            let seg = q.seg.clone();
            self.z_hot_back(seg);
            return;
        }
        // The fill (`Options::zpages_hot_fill`): the room filled with raw
        // partitions hottest first, asked for together and released as
        // their pages come in, and given back where the room goes.
        if let (true, Some(room)) = (self.opts.zpages_hot_fill(), room) {
            // Whether the store is quiet: nothing committed since the last
            // look, and no merge in flight. A stretch of writes grows the
            // process and a merge rewrites partitions, so the room a fill
            // takes there is the room they need next, and every move it
            // makes is a device read inside the pass beside it.
            let writes = {
                let _op = self.op();
                (self.state().lives, self.mem().committed_len())
            };
            let wrote = self.z_hot_fill_writes.replace(writes) != Some(writes);
            let quiet = !wrote && self.compacting.is_empty();
            // A quiet look's room with the growth share in it
            // (`Options::zpages_hot_fill_quiet`): the share is kept for a
            // write mix's growth, and a stretch with no writes has none to
            // keep it for; the first look after writes come measures the
            // room past it again and gives back what the writes take.
            let room = if quiet && self.opts.zpages_hot_fill_quiet {
                slack.unwrap_or(room)
            } else {
                room
            };
            // The asks in flight: each released once its pages are in, or
            // its wait has run out with half of them in and the room still
            // there; the rest of the bytes still to come counted against
            // the room for the asks this look makes.
            let mut pending = 0u64;
            let mut released = 0usize;
            for (lo, since) in std::mem::take(&mut self.z_hot_fill_asks) {
                let Some(p) = parts.iter().find(|p| !p.raw && p.seg.lo == lo) else {
                    continue;
                };
                let resident = p.seg.records_resident();
                let waited = now.saturating_sub(since) >= HOT_RAW_ASK_WAIT;
                if resident < HOT_RAW_RESIDENT && !waited {
                    pending =
                        pending.saturating_add((p.raw_bytes as f64 * (1.0 - resident)) as u64);
                    self.z_hot_fill_asks.push((lo, since));
                    continue;
                }
                if room > 0 && resident >= 0.5 {
                    if self.z_trace {
                        trace("fill-release", Some(p));
                    }
                    let seg = p.seg.clone();
                    self.z_hot_release(seg);
                    released += 1;
                } else {
                    if self.z_trace {
                        trace("fill-dropped", Some(p));
                    }
                    zfile::ZEvents::add(&self.shared.z.hot_dropped, 1);
                }
            }
            // The feedback: the room gone sends the raw partition read least
            // over the window back, the way back freeing its raw bytes less
            // its file's. No hold after it: what a back frees is short of
            // what an ask needs, so the room it makes asks for nothing, and
            // a hot partition the reads turn to is still let in by the swap.
            let coldest = parts
                .iter()
                .filter(|p| p.raw)
                .min_by(|a, b| per_key(a).total_cmp(&per_key(b)));
            // While writes come, half the growth share is theirs to take
            // before a partition goes back: a burst's memtable and merges
            // are what the share is kept for, and a back is a device read
            // inside the burst.
            let growth =
                (budget as f64 * f64::from(self.opts.zpages_hot_growth_pct) / 100.0) as u64;
            let gone = if quiet {
                room == 0
            } else {
                slack.is_some_and(|s| s < growth / 2)
            };
            if gone {
                if self.z_trace {
                    trace(
                        if coldest.is_some() {
                            "fill-back"
                        } else {
                            "fill-pressed"
                        },
                        coldest,
                    );
                }
                if let Some(q) = coldest {
                    let seg = q.seg.clone();
                    self.z_hot_back_or_ask(seg, now);
                }
                return;
            }
            if released > 0 {
                return;
            }
            // The asks: the served partitions read past the floor, hottest
            // first, while the raw bytes of each not resident fit what the
            // room has left over the asks in flight, and the form files and
            // the raw partitions together stay within the budget. A quiet
            // look asks for any of them, short of the room by a partition's
            // raw bytes, so that the skewed reads that come next find room
            // without a swap; any look asks for a skewed one, into the
            // whole room.
            let mut total_after = total;
            let mut cands: Vec<&Part> = parts
                .iter()
                .filter(|p| {
                    !p.raw
                        && !p.stride
                        && p.rated
                        && p.heat >= RECODE_FLOOR_NS
                        && p.delta >= HOT_RAW_MIN_SAMPLES
                        && !self.z_hot_fill_asks.iter().any(|(lo, _)| *lo == p.seg.lo)
                })
                .collect();
            cands.sort_by(|a, b| per_key(b).total_cmp(&per_key(a)));
            let reserve = cands.iter().map(|p| p.raw_bytes).max().unwrap_or(0);
            let mut avail = room.saturating_sub(pending);
            let mut fill_avail = avail.saturating_sub(reserve);
            let mut asked = 0usize;
            for p in &cands {
                let skewed = per_key(p) >= HOT_RAW_SKEW * median;
                // Outside a quiet stretch, a skewed partition at a time, as
                // the policy without the fill asks: a batch of them asked
                // inside a write mix is its device reads all at once.
                if !quiet && (!skewed || asked > 0 || !self.z_hot_fill_asks.is_empty()) {
                    break;
                }
                let need = (p.raw_bytes as f64 * (1.0 - p.seg.records_resident())) as u64;
                let after = total_after
                    .saturating_sub(p.file_bytes)
                    .saturating_add(p.raw_bytes);
                if need > (if skewed { avail } else { fill_avail }) || after > budget {
                    break;
                }
                avail -= need;
                fill_avail = fill_avail.saturating_sub(need);
                total_after = after;
                if self.z_trace {
                    trace("fill-ask", Some(p));
                }
                Maint::z_hot_ask(&p.seg);
                self.z_hot_fill_asks.push((p.seg.lo.clone(), now));
                zfile::ZEvents::add(&self.shared.z.hot_asks, 1);
                asked += 1;
            }
            if asked > 0 || self.z_hot_back_ask.is_some() {
                return;
            }
            if self.z_trace {
                trace(
                    if cands.is_empty() {
                        "fill-cold"
                    } else {
                        "fill-full"
                    },
                    cands.first().copied(),
                );
            }
            // Nothing fits: a served partition skewed by `HOT_RAW_SKEW` over
            // the window, over the median and over the raw one read least,
            // takes that one's place where it reads no more than the
            // median -- the
            // sustained skew of the mixes, not one look's spread among
            // partitions read alike, which the decayed heat follows.
            if let Some(q) = coldest {
                let skewed = cands
                    .iter()
                    .any(|p| per_key(p) >= HOT_RAW_SKEW * median.max(per_key(q)));
                if skewed && per_key(q) <= median {
                    if self.z_trace {
                        trace("fill-swap", Some(q));
                    }
                    let seg = q.seg.clone();
                    self.z_hot_back_or_ask(seg, now);
                }
            }
            return;
        }
        // The partition asked for at a look before: taken once its pages
        // are there and the room still holds, else dropped.
        if let Some((lo, since)) = self.z_hot_ask.clone() {
            let Some(p) = parts.iter().find(|p| !p.raw && p.seg.lo == lo) else {
                // Merged, retired, or held by a job: no partition to take.
                self.z_hot_ask = None;
                return;
            };
            let resident = p.seg.records_resident();
            let waited = now.saturating_sub(since) >= HOT_RAW_ASK_WAIT;
            if resident < HOT_RAW_RESIDENT && !waited {
                if self.z_trace {
                    trace("asked", Some(p));
                }
                return;
            }
            self.z_hot_ask = None;
            let after = total
                .saturating_sub(p.file_bytes)
                .saturating_add(p.raw_bytes);
            if after <= fill && (resident >= HOT_RAW_RESIDENT || resident >= 0.5) {
                if self.z_trace {
                    trace("release", Some(p));
                }
                let seg = p.seg.clone();
                self.z_hot_release(seg);
            } else {
                if self.z_trace {
                    trace("dropped", Some(p));
                }
                self.z_hot_hold = Some(now.saturating_add(HOT_RAW_HOLD));
                zfile::ZEvents::add(&self.shared.z.hot_dropped, 1);
            }
            return;
        }
        let coldest_raw = parts
            .iter()
            .filter(|p| p.raw)
            .min_by(|a, b| a.heat.total_cmp(&b.heat));
        if total > fill {
            // Over the fill with nothing raw: the form files alone are past
            // it, which is the budget's to say and not this policy's.
            if self.z_trace {
                trace(
                    if coldest_raw.is_some() {
                        "back"
                    } else {
                        "over"
                    },
                    coldest_raw,
                );
            }
            if let Some(q) = coldest_raw {
                let seg = q.seg.clone();
                self.z_hot_back_or_ask(seg, now);
            }
            return;
        }
        if self.z_hot_hold.is_some_and(|t| now < t) {
            return;
        }
        // The candidate: the served partition the window read most, a key
        // of it against a key of the median partition.
        let Some(p) = parts
            .iter()
            .filter(|p| !p.raw && !p.stride && p.rated)
            .max_by(|a, b| per_key(a).total_cmp(&per_key(b)))
        else {
            return;
        };
        let after = total
            .saturating_sub(p.file_bytes)
            .saturating_add(p.raw_bytes);
        // The room: the raw bytes in the group's unused memory, under the
        // fill share the way back is taken at, or the model's line.
        let fits = match room {
            Some(r) => p.raw_bytes <= r && after <= fill,
            None => after <= line,
        };
        // Hot: past the floor, its window not thin, and over the median by
        // `HOT_RAW_SKEW`.
        let skewed = p.delta >= HOT_RAW_MIN_SAMPLES && per_key(p) >= HOT_RAW_SKEW * median;
        if p.heat < RECODE_FLOOR_NS || !skewed {
            if self.z_trace {
                trace("cold", Some(p));
            }
            return;
        }
        if fits {
            if self.z_trace {
                trace("ask", Some(p));
            }
            Maint::z_hot_ask(&p.seg);
            self.z_hot_ask = Some((p.seg.lo.clone(), now));
            zfile::ZEvents::add(&self.shared.z.hot_asks, 1);
            return;
        }
        // No room: made by the coldest raw partition where the hot one is
        // `RECODE_SWAP` times hotter and fits in it, taken at a later look.
        // Under the group's unused memory the way back gives the coldest's
        // raw bytes less its file's back to the room.
        let swap_fits = |q: &Part| {
            let after_swap = after
                .saturating_sub(q.raw_bytes)
                .saturating_add(q.file_bytes);
            match room {
                Some(r) => {
                    p.raw_bytes <= r.saturating_add(q.raw_bytes.saturating_sub(q.file_bytes))
                        && after_swap <= fill
                }
                None => after_swap <= line,
            }
        };
        match coldest_raw {
            Some(q) if q.heat * RECODE_SWAP < p.heat && swap_fits(q) => {
                if self.z_trace {
                    trace("swap", Some(q));
                }
                let seg = q.seg.clone();
                self.z_hot_back_or_ask(seg, now);
            }
            _ => {
                if self.z_trace {
                    trace("full", Some(p));
                }
            }
        }
    }

    /// `seg`'s raw pages asked of the kernel ahead of the reads the hot-raw
    /// policy sends raw: the index section from its hash slots through its
    /// records (`Blob::raw_read_span`), and the ordered index's heads.
    pub(super) fn z_hot_ask(seg: &Seg) {
        let raw = seg.blob.for_zfile();
        if let Some((off, len)) = raw.raw_read_span() {
            raw.willneed_span(off, len as usize);
        }
        seg.ord.willneed_heads_all();
    }

    /// `seg` released to the raw form under the hot-raw policy, its raw pages
    /// asked for at the look before: the partition declined under the policy
    /// (`zfile::DECLINED_HOT_RAW`), which the builder leaves alone and the
    /// reads count themselves under, and its form file taken out of its cell
    /// with its pages dropped, the file left on disk for the way back.
    pub(super) fn z_hot_release(&mut self, seg: std::sync::Arc<Seg>) {
        let shared = self.shared.clone();
        self.z_hot_raw_seen.insert(
            seg.lo.clone(),
            16 * seg.hot_reads16.load(AtomicOrdering::Relaxed),
        );
        seg.z_declined
            .store(zfile::DECLINED_HOT_RAW, AtomicOrdering::Relaxed);
        z_take_cell(&shared, &seg, true);
        zfile::ZEvents::add(&shared.z.hot_raw, 1);
    }

    /// Where the scans counted move after a stretch of `REWARM_QUIET` that
    /// saw none, out of core with the form
    /// installed, a rewarm is due; it is made once no merge is in flight,
    /// since a merge writing beside the scans pushes out what a rewarm
    /// brings in -- the full rewrite's pass refaulted 117,000 pages with a
    /// rewarm made at its start against 25,000 without. The rewarm asks
    /// for the form files under `HOT_RAW_RESIDENT` resident whole, on a
    /// thread of its own, each mapped by its path so the thread holds
    /// nothing a landing retires; one such thread at a time. Files the page
    /// cache cannot hold beside what stands in it are not asked for: each
    /// asked in pushes out one asked before it and the pages the scans were
    /// reading, and the scans then wait behind the whole of it. What stands
    /// is what of the store's segments and forms is resident, and the pages
    /// missing from the cold files are asked for while they fit beside it
    /// (`AskRoom`), a file at a time.
    pub(super) fn z_rewarm_look(&mut self, now: std::time::Duration) {
        let life = self.scan_life();
        if life == self.z_rewarm_life {
            self.z_rewarm_quiet.get_or_insert(now);
        } else {
            self.z_rewarm_life = life;
            if self
                .z_rewarm_quiet
                .take()
                .is_some_and(|t| now.saturating_sub(t) >= REWARM_QUIET)
            {
                self.z_rewarm_due = true;
            }
        }
        let merging = !self.compacting.is_empty();
        if !self.z_rewarm_due || self.z_rewarm.is_some() || merging {
            return;
        }
        self.z_rewarm_due = false;
        let line = HOT_RAW_RESIDENT;
        let forms = self.zsel.counts().installs > 0 && !self.shared.zgate.is_raw();
        if !forms {
            return;
        }
        let mut whole = (0.0f64, 0u64);
        // What stands in the cache beside the forms: the segments served
        // raw and the ordered indexes.
        let mut other = 0.0f64;
        let mut cold: Vec<(String, f64, u64)> = Vec::new();
        {
            let _op = self.op();
            for s in self.segs().iter() {
                other += s.ord.resident_share() * s.ord.file_bytes() as f64;
                let Some(z) = s.z.get().filter(|_| s.level > 0) else {
                    let (hash, records) = s.foot();
                    other += s.records_resident() * hash.saturating_add(records) as f64;
                    continue;
                };
                let resident = z.pages_resident();
                whole.0 += resident * z.file_bytes() as f64;
                whole.1 += z.file_bytes();
                if resident >= line {
                    continue;
                }
                if let Some((id, end)) = Db::name_id(&s.name).zip(Db::name_end_seq(&s.name)) {
                    cold.push((zfile::zpg_name(id, end), resident, z.file_bytes()));
                }
            }
        }
        if self.z_trace {
            let shares: Vec<String> = cold
                .iter()
                .map(|(_, r, b)| format!("{:.2}/{}", r, b >> 20))
                .collect();
            let slack = self.shared.budget(&self.opts).and_then(|b| b.slack());
            eprintln!(
                "zrewarm t={:.1} files {} line {line} of_all {:.3}/{} other_mb {:.1} life {life} room_mb {} resident {}",
                now.as_secs_f64(),
                cold.len(),
                whole.0 / whole.1.max(1) as f64,
                whole.1 >> 20,
                other / 1048576.0,
                slack.map_or("-".to_string(), |r| (r >> 20).to_string()),
                shares.join(","),
            );
        }
        let files = cold.len();
        let mut room = AskRoom::new(self.z_budget());
        room.standing = (whole.0 + other) as u64;
        cold.retain(|(_, resident, bytes)| room.takes(((1.0 - resident) * *bytes as f64) as u64));
        if cold.len() < files {
            zfile::ZEvents::add(&self.shared.z.rewarms_unfit, 1);
        }
        if cold.is_empty() {
            return;
        }
        let names: Vec<String> = cold.into_iter().map(|(name, _, _)| name).collect();
        let paths: Vec<PathBuf> = names.iter().map(|n| self.dir.join(n)).collect();
        zfile::ZEvents::add(&self.shared.z.rewarms, 1);
        zfile::ZEvents::add(&self.shared.z.rewarm_files, paths.len() as u64);
        self.z_ask_pending.get_or_insert(AskedInto::Budget);
        let (trims, shared, trace) = (
            self.opts.zpages_rewarm_trims,
            self.shared.clone(),
            self.z_trace,
        );
        // One of the store's threads a crash waits for (`Life`): it maps
        // the store's form files by their paths and asks for their pages,
        // which a test may cut once the crash returns.
        let builder = thread_named("supdb-zrewarm");
        self.z_rewarm = self
            .shared
            .life
            .thread(builder, move || {
                // A test's hold before the rewarm trims or asks; in a
                // store that was crashed it ends there, nothing asked,
                // and counted ended as one that asked is: the crash waits
                // for it, and reads no rewarm still asking after.
                if zbuild_hold_wait(&shared.zthread_hold, ZTHREAD_REWARM, Some(&shared.life)) {
                    zthread_leave(&shared);
                    zfile::ZEvents::add(&shared.z.rewarm_ends, 1);
                    return;
                }
                // The allocator's free pages back first, so the pages
                // asked for below have the room they held
                // (`Options::zpages_rewarm_trims`).
                if trims {
                    let before = heap::resident_beyond_use();
                    heap::trim();
                    let after = heap::resident_beyond_use();
                    let gave = match (before, after) {
                        (Some(b), Some(a)) => b.saturating_sub(a),
                        _ => 0,
                    };
                    zfile::ZEvents::add(&shared.z.rewarm_trims, 1);
                    zfile::ZEvents::add(&shared.z.rewarm_trim_bytes, gave as u64);
                    if trace {
                        eprintln!(
                            "zrewarm trim before_mb {:.1} after_mb {:.1}",
                            before.unwrap_or(0) as f64 / 1e6,
                            after.unwrap_or(0) as f64 / 1e6
                        );
                    }
                }
                for p in paths {
                    if shared.life.dead() {
                        break;
                    }
                    if let Ok(map) = vault::map(&p) {
                        let _ = crate::bytes::Bytes::advise_willneed(&map, 0, map_len(&map));
                    }
                }
                zfile::ZEvents::add(&shared.z.rewarm_ends, 1);
            })
            .ok();
        // A thread that never ran is ended at once: nothing is asking.
        if self.z_rewarm.is_none() {
            zfile::ZEvents::add(&self.shared.z.rewarm_ends, 1);
        }
    }

    /// The group's refaults since this was last asked; none where the
    /// platform has no counter, and nothing at the first ask.
    fn z_refault_delta(&mut self) -> Option<u64> {
        if let Some(rate) = self.opts.inject().and_then(|i| i.refault_rate()) {
            return Some((rate * zselect::CENSUS_INTERVAL.as_secs_f64()).round() as u64);
        }
        let r = self.shared.budget(&self.opts).and_then(|b| b.refaults)?;
        let last = self.z_census_refaults.replace(r).unwrap_or(r);
        Some(r.saturating_sub(last))
    }

    /// Whether the interval `census` read is one the page cache was filling
    /// in the room of forms given up (`Reader::give_up_blocks`): as many
    /// refaults as those forms held pages are the records' coming back, by
    /// the group's count, or the store's own faults where it has none. Over
    /// too once none has come for a model's period, the look for the raw
    /// files begun (`z_refill_look`) counting as one: records that never
    /// left have nothing to bring back. What bounds it is a count and no
    /// time: at a refault a period it lasts as many periods as pages were
    /// given, and forgives no more than one fault for each of them.
    pub(super) fn z_refilling(
        &mut self,
        census: &zselect::Census,
        now: std::time::Duration,
    ) -> bool {
        let given = self.shared.room_given.swap(0, AtomicOrdering::Relaxed);
        self.z_refill = self.z_refill.max(given.div_ceil(zselect::PAGE));
        if given > 0 {
            self.z_refill_cures = self.z_misfit_caches;
        }
        let filling = self.z_refill > 0;
        // In FITS the census takes no reading: the counter is read here
        // while a refill is on, from where it stands as one begins.
        let refaults = match census.refaults {
            None if filling && !self.z_census_on => {
                if given > 0 {
                    self.z_census_refaults = None;
                }
                self.z_refault_delta()
            }
            r => r,
        };
        let came = refaults.unwrap_or(census.reads.faults + census.scans.faults);
        if given > 0 || came > 0 {
            self.z_refill_came = None;
        }
        let last = *self.z_refill_came.get_or_insert(now);
        self.z_refill = if now.saturating_sub(last) > zselect::S1_PERIOD {
            0
        } else {
            self.z_refill.saturating_sub(came)
        };
        self.shared
            .z
            .refill_left
            .store(self.z_refill, AtomicOrdering::Relaxed);
        filling
    }

    /// Whether the faults of the census's reads are to be ended by the forms
    /// standing down and not by the compact form, which then waits to be
    /// bought. They are the block cache's where the misfit is its bytes
    /// (`z_misfit_is_the_caches`) and a commit has filed into its forms
    /// within the last second: a writer that commits is what has the turn
    /// to give them up at. What point reads that faulted waited is then
    /// owed beside the writer's waits (`Db::unscanned_look`). And the forms
    /// do stand down for it only where that outgrows what the scans pay
    /// back (`outgrown`). With scans that use what they cost, nothing would
    /// end the faults but the form.
    pub(super) fn z_faults_are_the_caches(&mut self, now: std::time::Duration) -> bool {
        let sh = self.shared.clone();
        let total = sh.z.read_waits.load(AtomicOrdering::Relaxed);
        let waited = total.saturating_sub(std::mem::replace(&mut self.z_waited, total));
        let walked = sh.blocks_walked.load(AtomicOrdering::Relaxed);
        let paid = walked
            .saturating_sub(std::mem::replace(&mut self.z_walked, walked))
            .saturating_mul(FORM_BUILD_NS);
        let filed = sh
            .upkeep
            .passes
            .load(AtomicOrdering::Relaxed)
            .wrapping_add(sh.upkeep.hold_ns.load(AtomicOrdering::Relaxed));
        if filed != self.z_kept.0 {
            self.z_kept = (filed, now);
        }
        let caches =
            self.z_misfit_caches && now.saturating_sub(self.z_kept.1) <= zselect::S1_PERIOD;
        let owed = if caches { waited } else { 0 };
        sh.fault_ns.fetch_add(owed, AtomicOrdering::Relaxed);
        outgrown(self.z_lately.step(now, owed, paid)) && caches
    }

    /// The raw form's files asked for whole once the memory of forms given
    /// up is back with the system (`trim_loop`), on the rewarm's thread and
    /// within the group's room (`raw_rewarm_ask`): the forms had pushed the
    /// records out, and left to the reads they come back a random fault
    /// each. One such thread at a time, a rewarm's included.
    pub(super) fn z_refill_look(&mut self) {
        // Collected here under every policy: a finished thread left standing
        // keeps an idle store's loop awake (`idle_now`).
        if let Some(h) = self.z_rewarm.take_if(|h| h.is_finished()) {
            let _ = h.join();
        }
        if self.z_rewarm.is_some() || !self.shared.refill_due.load(AtomicOrdering::Acquire) {
            return;
        }
        self.shared.refill_due.store(false, AtomicOrdering::Relaxed);
        self.z_refill_came = None;
        zfile::ZEvents::add(&self.shared.z.refills, 1);
        // The most the process held was with the forms: what is built from
        // here on is planned against what it holds without them.
        self.z_anon_peak
            .set(zselect::WindowMax::new(zselect::RETAIN_FLOOR));
        let Some(room) = self.raw_rewarm_room() else {
            return;
        };
        let files = self.raw_rewarm_files();
        let (shared, trace) = (self.shared.clone(), self.z_trace);
        let builder = thread_named("supdb-zrewarm");
        self.z_rewarm = self
            .shared
            .life
            .thread(builder, move || {
                if !shared.life.dead() {
                    raw_rewarm_ask(&shared, files, room, trace, None);
                }
            })
            .ok();
    }

    /// Whether the page cache can hold `bytes` of the store's files at once,
    /// by the budget the model prices against (`z_budget`); so taken where
    /// nothing says what the budget is.
    pub(super) fn z_cache_holds(&self, bytes: u64) -> bool {
        self.z_budget().is_none_or(|budget| bytes <= budget)
    }

    /// Whether the block cache holds the raw records' place, by a grant or
    /// with none (`z_heads_look`). A point read come near ends every grant
    /// here at once: a handle gives its own back at its next scan
    /// (`Reader::hold_budget_look`), and one that reads only points from
    /// then on makes none.
    pub(super) fn place_beside(&self) -> bool {
        self.shared.points_far.load(AtomicOrdering::Acquire)
            && (self.z_misfit_caches || self.shared.copies_stand.load(AtomicOrdering::Acquire) != 0)
    }

    /// Whether the misfit the model reads under `budget` is the block
    /// cache's own bytes: the raw
    /// populations within the budget once what the writer's cache holds
    /// is given back to it. The model's budget is the limit less the
    /// process's anonymous memory, the cache's copies are in that memory,
    /// and a copy stands in for its block's records for every scan, so a
    /// store only scanned is charged for both; with the cache's bytes
    /// given back the model is asked the question the heads' look has,
    /// whether anything is to be bought. A grant of the records' place is
    /// the case where the cache's own budget bound first
    /// (`Shared::copies_stand`); a process with less beside the cache has
    /// room for the copies without one, and the same misfit. Asked where
    /// the model is read, once a second, with the populations it read.
    pub(super) fn z_misfit_is_the_caches(&self, budget: u64) -> bool {
        let cache = self.shared.own().writers.load(AtomicOrdering::Relaxed) as u64;
        let z = &self.shared.z;
        let hash = z.model_hash.load(AtomicOrdering::Relaxed);
        let records = z.model_records.load(AtomicOrdering::Relaxed);
        zselect::model_raw(budget.saturating_add(cache), hash, records)
            < self.zsel.theta_sus(zselect::Class::Read)
    }

    /// The room a rewarm's asks for the raw form's files may take: the group's unused memory less the
    /// margin, the seam's where a test set the budget, else the platform's;
    /// `None` where neither says.
    pub(super) fn raw_rewarm_room(&self) -> Option<u64> {
        let inject = self.opts.inject();
        match inject.and_then(|i| i.budget()) {
            Some(_) => inject.and_then(|i| i.slack()),
            None => self.shared.budget(&self.opts).and_then(|b| b.slack()),
        }
    }

    /// The raw form's files a settle's rewarm asks for, in the order it
    /// asks: the ordered indexes, which every scan's start seeks, then the
    /// partitions the raw form serves -- every one under the raw gate, else
    /// those no form file serves -- then the level-0 pieces.
    pub(super) fn raw_rewarm_files(&self) -> Vec<PathBuf> {
        let raw_gate = self.shared.zgate.is_raw();
        let _op = self.op();
        // A partition with its form file's build in flight is the build's:
        // the build reads its records once and drops them behind it
        // (`Options::zpages_drop_behind`), and asked back before the build
        // was collected they stood whole beside the form file it then
        // attached -- a settle that came while the loop built the partition
        // a drain had just landed asked every page of the records back, in
        // a test of the drop three runs in forty once a durable flush was
        // answered ahead of its seal's durable landing, and none before.
        let building: Vec<&str> = [self.zbuild.as_ref(), self.zahead.as_ref()]
            .into_iter()
            .flatten()
            .filter(|b| matches!(b.job, ZJob::Build(_)))
            .map(|b| b.seg.name.as_str())
            .collect();
        let (mut files, mut parts, mut pieces) = (Vec::new(), Vec::new(), Vec::new());
        for s in self.segs().iter() {
            if s.level > 0 && !raw_gate && s.z.get().is_some() {
                continue;
            }
            if let Some(n) = Db::ord_name_for(&s.name) {
                files.push(self.dir.join(n));
            }
            if s.level > 0 && building.contains(&s.name.as_str()) {
                continue;
            }
            if s.level > 0 {
                parts.push(self.dir.join(&s.name));
            } else {
                pieces.push(self.dir.join(&s.name));
            }
        }
        files.extend(parts);
        files.extend(pieces);
        files
    }

    /// A settle's ask for the raw form's files
    /// and its wait for them: with every seal and merge landed the store is
    /// at rest, and a rest is when the files the writes pushed out can come
    /// back into the room the writes left -- the scans that follow a
    /// settle find them where a rewarm made as they come is a read the
    /// first of them waits behind: at three million keys under 1 GiB the
    /// lag sweep's clean store, whose pass is a tenth of a second, read 135
    /// to 160 MB from the device inside it with the asks made at its start,
    /// and ran no faster for the faults it saved. The files are asked as a
    /// rewarm asks them, within the group's room, on this thread, and waited
    /// for as the form files are (`z_join_asks`): a look every
    /// `ASK_JOIN_POLL` until every file asked is `HOT_RAW_RESIDENT`
    /// resident, `ASK_JOIN_STALLS` looks with no page more than the most
    /// any look found, or `ASK_JOIN_CAP`: against the look before, a page
    /// cache that gives pages up as others come reads as progress for as
    /// long as it does. Counted (`ZCounts::raw_settles`, `raw_settle_ms`).
    pub(super) fn z_raw_settle(&mut self) {
        let Some(room) = self.raw_rewarm_room() else {
            return;
        };
        let files = self.raw_rewarm_files();
        if files.is_empty() {
            return;
        }
        let late = self.opts.inject().and_then(|i| i.late_ask());
        let maps = raw_rewarm_ask(&self.shared, files, room, self.z_trace, late);
        if maps.is_empty() {
            return;
        }
        let t = std::time::Instant::now();
        let total: u64 = maps.iter().map(|m| map_len(m) as u64).sum();
        // What the asked files hold, and whether each is back as the map
        // after the wait takes one (`raw_map`): the wait ended once the
        // asked bytes together were nine tenths resident, and a file still
        // coming in then -- one partition of seven, or the ordered indexes
        // a hosted runner read in last -- was left unmapped, resident a
        // moment later and a fault at each first touch.
        let inject = self.opts.inject().cloned();
        let look = |maps: &[MmapBytes]| -> (u64, bool) {
            if let Some(held) = inject.as_ref().and_then(|i| i.take_raw_swing()) {
                return (held, false);
            }
            let (mut held, mut back) = (0u64, true);
            for m in maps {
                let share = map_resident_share(m);
                held += (share * map_len(m) as f64) as u64;
                back &= share >= HOT_RAW_RESIDENT;
            }
            (held, back)
        };
        let stall = self.ask_stall();
        let ((mut best, mut back), mut stalls) = (look(&maps), 0u32);
        while !back && t.elapsed() < ASK_JOIN_CAP && stalls < stall {
            self.r
                .unlent(|| slept("waits for a raw form's pages", ASK_JOIN_POLL));
            let (now, all) = look(&maps);
            stalls = if now > best { 0 } else { stalls + 1 };
            (best, back) = (best.max(now), all);
        }
        let ms = t.elapsed().as_millis() as u64;
        zfile::ZEvents::add(&self.shared.z.raw_settles, 1);
        zfile::ZEvents::add(&self.shared.z.raw_settle_ms, ms);
        if self.z_trace {
            eprintln!(
                "zrawsettle asked {} most_mb {:.1} of {:.1} ms {ms}",
                maps.len(),
                best as f64 / 1e6,
                total as f64 / 1e6
            );
        }
        drop(maps);
        self.raw_map();
    }

    /// The looks in a row with no page more that end a settle's wait for
    /// the files it asked for: `ASK_JOIN_STALLS`, or none under a test's
    /// seam (`ZInject::outlast_stalls`).
    fn ask_stall(&self) -> u32 {
        match self.opts.inject() {
            Some(i) if i.outlasts_stalls() => u32::MAX,
            _ => ASK_JOIN_STALLS,
        }
    }

    /// What a settle's ask brought back, mapped: the record region and the
    /// ordered index of every segment, through the mappings the readers
    /// read them by, each only where `HOT_RAW_RESIDENT` of it is resident
    /// -- a region the ask left out for want of room, or one a form file
    /// serves in its place, is not read in here, and one the ask brought
    /// back is read by a tenth at most. The hash slots are left: no scan
    /// touches them. Each is asked of its source
    /// (`Bytes::resident_share`, `Bytes::populate_read`), so a file read
    /// through the store's cache has mapped what its reads fault on: the
    /// kernel's pages of the ciphertext its cache does not hold decrypted.
    pub(super) fn raw_map(&self) {
        use crate::bytes::Bytes;
        let t = std::time::Instant::now();
        let _op = self.op();
        let mut n = 0u64;
        for s in self.segs().iter() {
            let mut any = false;
            let raw = s.blob.for_zfile();
            if let Some((off, len)) = raw.record_region_place() {
                let src = raw.source();
                any |= Bytes::resident_share(src, off, len).unwrap_or(0.0) >= HOT_RAW_RESIDENT
                    && Bytes::populate_read(src, off, len);
            }
            any |= s.ord.resident_share() >= HOT_RAW_RESIDENT && s.ord.populate_read();
            n += u64::from(any);
        }
        let ms = t.elapsed().as_millis() as u64;
        zfile::ZEvents::add(&self.shared.z.raw_maps, n);
        zfile::ZEvents::add(&self.shared.z.raw_map_ms, ms);
        if self.z_trace {
            eprintln!("zrawmap segments {n} ms {ms}");
        }
    }

    /// The kernel's read of the form files the store asked for, waited
    /// out: the live partitions' form files on disk, whichever the ask was
    /// for, since a merge landed after it leaves partitions no ask named,
    /// whose files a load has written back and dropped. Not those of the
    /// partitions the hot-raw policy serves raw
    /// (`zfile::DECLINED_HOT_RAW`), whose room their raw pages have. Each is
    /// mapped by its path so the wait holds
    /// nothing a landing retires, looked at every `ASK_JOIN_POLL` until
    /// `HOT_RAW_RESIDENT` of their pages are resident. An ask is advice,
    /// and the kernel drops what it has no page for without a word: the
    /// crossing's ask at ten million keys under 1.25 GiB left 361 and 593
    /// of its 746 MiB resident in two sweeps of three and brought nothing
    /// more in the second after, the group at its limit while the merge
    /// that had just landed still held the cache. So where
    /// `ASK_JOIN_REASK_AT` looks in a row find no page more, the files
    /// still short are asked for again, the records of a partition its
    /// form serves dropped first for the room (`zfile::swap_ahead`), up to
    /// `ASK_JOIN_REASKS` times; and the wait ends at `ASK_JOIN_STALLS`
    /// looks with no page more after the last of them -- a device that has
    /// stopped, or a page cache giving the pages up as fast as they come
    /// -- or at `ASK_JOIN_CAP`. Files the page cache cannot hold together
    /// beside what else of the store stands in it, by the room the ask was
    /// made into (`AskedInto`), are not asked for again, since what the
    /// kernel left short it had no page for: the ordered indexes, and the raw records no ask drops. Once an
    /// ask: a settle after it finds nothing pending.
    pub(super) fn z_join_asks(&mut self) {
        let Some(into) = self.z_ask_pending.take() else {
            return;
        };
        struct Asked {
            seg: PathBuf,
            records: Option<(u64, u64)>,
            drop_records: bool,
            form: PathBuf,
            map: MmapBytes,
        }
        impl Asked {
            /// Whether asking for the file drops the records it stands for.
            fn drops(&self) -> bool {
                self.drop_records && self.records.is_some()
            }
            /// Whether the file is in already, and not asked for.
            fn is_in(&self) -> bool {
                map_resident_share(&self.map) >= HOT_RAW_RESIDENT
            }
        }
        // Before any install a partition past the line has its records
        // dropped for its form file, as the crossing left it; after one,
        // only a partition its form serves: one served raw on purpose
        // (`Options::zpages_hot_raw`) keeps its records.
        let installed = self.zsel.counts().installs > 0;
        let mut beside = 0.0f64;
        let asked: Vec<Asked> = {
            let _op = self.op();
            let asked: Vec<Asked> = (self.segs())
                .iter()
                .filter(|s| {
                    s.level > 0
                        && s.z_declined.load(AtomicOrdering::Relaxed) != zfile::DECLINED_HOT_RAW
                })
                .filter_map(|s| {
                    let (id, end) = (Db::name_id(&s.name)?, Db::name_end_seq(&s.name)?);
                    let form = self.dir.join(zfile::zpg_name(id, end));
                    let map = vault::map(&form).ok()?;
                    Some(Asked {
                        seg: self.dir.join(&s.name),
                        records: s.records_by_descriptor(),
                        drop_records: s.z.get().is_some() || !installed,
                        form,
                        map,
                    })
                })
                .collect();
            let dropped: std::collections::HashSet<&Path> = asked
                .iter()
                .filter(|a| a.drops() && !a.is_in())
                .map(|a| a.seg.as_path())
                .collect();
            for s in self.segs().iter() {
                beside += s.ord.resident_share() * s.ord.file_bytes() as f64;
                if !dropped.contains(self.dir.join(&s.name).as_path()) {
                    let (hash, records) = s.foot();
                    beside += s.records_resident() * hash.saturating_add(records) as f64;
                }
            }
            asked
        };
        let size: u64 = asked.iter().map(|a| map_len(&a.map) as u64).sum();
        if size == 0 {
            return;
        }
        let inject = self.opts.inject().cloned();
        let resident = || -> u64 {
            if inject.as_ref().is_some_and(|i| i.take_asked_hold()) {
                return 0;
            }
            asked
                .iter()
                .map(|a| (map_resident_share(&a.map) * map_len(&a.map) as f64) as u64)
                .sum()
        };
        let ask_again = || {
            for a in &asked {
                if a.is_in() {
                    continue;
                }
                match (a.drop_records, a.records, vault::open(&a.seg)) {
                    (true, Some((at, len)), Ok(f)) => {
                        zfile::swap_ahead(&f, at, len, &a.form);
                    }
                    _ => {
                        let _ = crate::bytes::Bytes::advise_willneed(&a.map, 0, map_len(&a.map));
                    }
                }
            }
        };
        let room = match into {
            AskedInto::Budget => self.z_budget(),
            AskedInto::ColdRoom => self.z_cold_room(),
        };
        let all = size.saturating_add(beside as u64);
        let reask_most = if room.is_none_or(|room| all <= room) {
            ASK_JOIN_REASKS
        } else {
            0
        };
        let stall = self.ask_stall();
        let t0 = std::time::Instant::now();
        let first = resident();
        let (mut polls, mut now, mut best) = (1u64, first, first);
        let (mut stalls, mut reasks) = (0u32, 0u32);
        while (now as f64) < size as f64 * HOT_RAW_RESIDENT && t0.elapsed() < ASK_JOIN_CAP {
            if now > best {
                best = now;
                stalls = 0;
            } else {
                stalls += 1;
                if stalls == ASK_JOIN_REASK_AT && reasks < reask_most {
                    ask_again();
                    reasks += 1;
                    stalls = 0;
                } else if stalls >= stall {
                    break;
                }
            }
            self.r
                .unlent(|| slept("waits for the pages it asked for", ASK_JOIN_POLL));
            now = resident();
            polls += 1;
        }
        let ms = t0.elapsed().as_millis() as u64;
        let ev = &self.shared.z;
        zfile::ZEvents::add(&ev.ask_joins, 1);
        zfile::ZEvents::add(&ev.ask_join_polls, polls);
        zfile::ZEvents::add(&ev.ask_join_reasks, u64::from(reasks));
        zfile::ZEvents::add(&ev.ask_join_ms, ms);
        if self.z_trace {
            eprintln!(
                "zjoin t={:.1} waited_ms {ms} looks {polls} reasks {reasks} resident_mb {:.1} -> {:.1} of {:.1}",
                self.z_epoch.elapsed().as_secs_f64(),
                first as f64 / 1048576.0,
                now as f64 / 1048576.0,
                size as f64 / 1048576.0
            );
        }
    }

    /// The way back for `seg`: its form file on disk mapped and its pages
    /// asked of the kernel, and the back taken at a later look
    /// (`z_hot_look`); where the file does not map, the back now.
    pub(super) fn z_hot_back_or_ask(&mut self, seg: std::sync::Arc<Seg>, now: std::time::Duration) {
        if let (Some(id), Some(end)) = (Db::name_id(&seg.name), Db::name_end_seq(&seg.name)) {
            let path = self.dir.join(zfile::zpg_name(id, end));
            if let Ok(map) = vault::map(&path) {
                let _ = crate::bytes::Bytes::advise_willneed(&map, 0, map_len(&map));
                zfile::ZEvents::add(&self.shared.z.hot_back_asks, 1);
                self.z_hot_back_ask = Some((seg.lo.clone(), now, map));
                return;
            }
        }
        self.z_hot_back(seg);
    }

    /// `seg`'s form file attached again from disk, the way back from a
    /// release: the decline cleared first, then the one the release took out
    /// where a snapshot has kept it (`z_take_back`), or the attach as a buy
    /// makes it (`z_attach_on_disk`), either of which drops the raw pages
    /// where the options say. A file that does not
    /// attach is counted by the attach, and the partition is the builder's
    /// as any without a file is.
    pub(super) fn z_hot_back(&mut self, seg: std::sync::Arc<Seg>) {
        let (Some(id), Some(end)) = (Db::name_id(&seg.name), Db::name_end_seq(&seg.name)) else {
            return;
        };
        seg.z_declined.store(0, AtomicOrdering::Relaxed);
        self.z_hot_raw_seen.remove(&seg.lo);
        if z_take_back(&self.shared, &seg) {
            zfile::ZEvents::add(&self.shared.z.attached, 1);
            zfile::ZEvents::add(&self.shared.z.hot_back, 1);
            if z_drop_now(&self.opts, &self.shared) {
                seg.drop_raw_pages(&self.dir, &self.shared.z);
            }
            return;
        }
        if self.z_attach_on_disk(&seg, id, end, false, false) {
            zfile::ZEvents::add(&self.shared.z.hot_back, 1);
        }
    }

    /// Whether the hot-raw policy is this store's: on, under the controller,
    /// and standing down, but under `Options::zpages_hot_raw_beside_stride`,
    /// beside the stride form (`Options::zpages_hot_raw`).
    pub(super) fn z_hot_runs(&self) -> bool {
        self.opts.zpages_hot_raw()
            && self.opts.zpages == ZPages::Auto
            && (self.opts.zpages_stride == ZStride::Off || self.opts.zpages_hot_raw_beside_stride)
    }

    /// The controller's clock: the injected one where a test has moved it,
    /// else the monotonic clock since this segment work began.
    pub(super) fn z_now(&self) -> std::time::Duration {
        self.opts
            .inject()
            .and_then(|i| i.clock())
            .unwrap_or_else(|| self.z_epoch.elapsed())
    }

    /// The controller's tick (`ZPages::Auto`): once a census interval the
    /// selector steps on what the platform and the store say, with the
    /// model on the first step of each second, and its decision is
    /// published -- the gate word, the phase and the counts. This piece
    /// feeds the model alone: the census, the sampler and the builds under
    /// the controller follow, so the rung moves between FITS and SUSPECT
    /// and nothing is built.
    pub(super) fn z_tick(&mut self) {
        let now = self.z_now();
        if self
            .z_last_step
            .is_some_and(|t| now.saturating_sub(t) < zselect::CENSUS_INTERVAL)
        {
            // Between two steps, the rewarm's look where it is taken at every
            // turn (`Options::zpages_rewarm_every_turn`): the scans that end
            // a quiet stretch have their cold form files asked for now, not
            // at the next step.
            if self.opts.zpages_rewarm_every_turn {
                self.z_rewarm_look(now);
            }
            // Between two steps, the builder's turn where a job of its has
            // ended (`Options::zpages_drive_at_job_end`): the job's thread
            // woke this one, and the job is taken in and the next started
            // now, under the last decision's levels.
            if self.opts.zpages_drive_at_job_end && self.z_job_ended() {
                if let Some(last) = self.z_last_d {
                    zfile::ZEvents::add(&self.shared.z.job_end_drives, 1);
                    self.z_drive(&last.levels());
                }
            }
            return;
        }
        self.z_last_step = Some(now);
        self.z_rewarm_look(now);
        self.z_land_look(now);
        self.z_redrop_look();
        let model = if self
            .z_last_s1
            .is_none_or(|t| now.saturating_sub(t) >= zselect::S1_PERIOD)
        {
            self.z_last_s1 = Some(now);
            self.z_model(now)
        } else {
            None
        };
        self.fill_look();
        let census = self.z_census(now);
        self.z_ops_life = self
            .z_ops_life
            .saturating_add(census.reads.ops)
            .saturating_add(census.scans.ops);
        self.z_sample_collect();
        let (generation, build, footprint) = {
            let _op = self.op();
            let mark = self.mem().log_mark();
            let read = self.shared.commits_read.load(AtomicOrdering::Relaxed);
            self.z_loading = std::mem::replace(&mut self.z_log_mark, mark) != mark
                && std::mem::replace(&mut self.z_commits_read, read) == read
                && self.shared.write_quiet.load(AtomicOrdering::Relaxed)
                && !self.shared.snapshot_held();
            (
                self.z_generation(),
                self.z_report_take(self.zsel.reads_coverage()),
                self.z_footprint(),
            )
        };
        self.quiet_look();
        // The partitions changed since the last step (a landing, a
        // promotion, a form attached or retired): the coding's pick taken
        // again against them as they now stand (`Maint::z_repick`). A
        // merge's plan takes it against the partitions before the merge,
        // and the records the merge folds in from its pieces count only
        // once its outputs are partitions: a store doubled by a merge's
        // pieces had every output built raw-tailed at its finish, and no
        // build's plan came after the landing to take the pick back.
        // Asked only where there is a raw-tail pick to take back: the
        // repick takes the finish builds' records in first, which nothing
        // else at a tick does.
        if generation != self.z_handed_gen && self.z_coding_pick == Some(zselect::Coding::RawTails)
        {
            self.z_repick();
        }
        // A reading the selector would drop at this generation -- one just
        // collected at another, or the one it holds -- or one that refused
        // the attach for want of files a landing has since put on disk, is
        // replaced by the attach's reading where the files on disk cover
        // the keys (`z_sample_refresh`); elsewhere the selector samples.
        if self.zsel.phase() == zselect::Phase::Suspect {
            let stale = self
                .z_sample_ready
                .as_ref()
                .is_some_and(|s| s.generation != generation);
            let gone = self.z_sample_ready.is_none()
                && (self.zsel.sampler_attach().is_none()
                    || generation != self.z_handed_gen
                    || self.z_refresh_due);
            if stale || gone {
                self.z_sample_refresh(generation);
            }
        }
        self.z_refresh_due = false;
        self.z_handed_gen = generation;
        let input = zselect::Input {
            now,
            model,
            sampler: self.z_sample_ready.take(),
            generation,
            census,
            build,
            footprint,
            rewriting: self.z_rewriting(),
            displaced: self.z_faults_are_the_caches(now),
            refilling: self.z_refilling(&census, now),
            cures: self.z_refill_cures,
        };
        let d = self.zsel.step(&input);
        // The buy before the crossing: the crossing made now, ahead of the
        // attaches this step's drive makes, since a partition with its form
        // attached is none the crossing swaps.
        if !self.z_crossed && matches!(d.event, Some(zselect::Event::BuildStart)) {
            self.z_crossed = true;
            self.z_cross();
            self.z_ask_pending = Some(AskedInto::ColdRoom);
            zfile::ZEvents::add(&self.shared.z.buy_crosses, 1);
        }
        // Whether the controller is leaving the store raw at the census
        // (`z_heads_look`): a step that had the model's reading and asked
        // for neither a sample nor a build says so, a step that asks for
        // either or leaves SUSPECT says not, and a step between the
        // model's readings says nothing new. The steps between a
        // crossing's first and its buy are of the last kind or ask.
        self.z_leaves_raw =
            heads_left_raw(self.z_leaves_raw, &d, model.as_ref().map(|m| m.phi_raw));
        // And whose the misfit is, where the model was read
        // (`Db::z_misfit_is_the_caches`).
        if let Some(m) = model.as_ref() {
            self.z_misfit_caches = self.z_misfit_is_the_caches(m.budget);
        }
        self.z_apply(&d, model.as_ref(), &input);
        self.z_last_d = Some(d);
        self.z_drive(&d);
        zfile::ZEvents::add(&self.shared.z.tick_ends, 1);
    }

    /// Whether a job of the builder's has ended and waits to be taken in.
    pub(super) fn z_job_ended(&self) -> bool {
        [&self.zbuild, &self.zahead]
            .into_iter()
            .flatten()
            .any(|b| b.job.is_finished())
    }

    /// E2's bound (design 4.7): the raw footprint, bytes, of the compact
    /// pages the handles have touched, from their counts -- an upper bound
    /// on the union, up to the threads' count loose over one hot set. A
    /// page's keys hash to as many hash pages, bounded by the hash file,
    /// and its records lie over the record pages a page's share of the
    /// region spans, and one more; the quantities are the store's, never
    /// a cell's. None while no handle has touched a page. Read under the
    /// caller's pin.
    pub(super) fn z_footprint(&self) -> Option<u64> {
        let shared = self.shared.clone();
        let pages = shared.readers.footprint(shared.zgate.stretch());
        if pages == 0 {
            return None;
        }
        let (mut hash, mut records, mut nkeys, mut n_pages) = (0u64, 0u64, 0u64, 0u64);
        let mut blocks = 0u64;
        // A partition the hot-raw policy holds raw is raw footprint whole,
        // and so is one a stride file serves: its reads touch no page the
        // handles count (`zfile::ZFile::stride`), and its value pages hold
        // the values alone, so its keys over them are no share of a touched
        // block page's -- in the division below they would thin every page's
        // records and leave its raw footprint out of the bound.
        let mut held = 0u64;
        for s in self.segs().iter().filter(|s| s.level > 0) {
            let Some(z) = s.z.get() else {
                if s.z_declined.load(AtomicOrdering::Relaxed) == zfile::DECLINED_HOT_RAW {
                    let (h, r) = s.foot();
                    held = held.saturating_add(h).saturating_add(r);
                }
                continue;
            };
            if z.is_stride() {
                let (h, r) = s.foot();
                held = held.saturating_add(h).saturating_add(r);
                continue;
            }
            let (h, r) = s.foot();
            hash = hash.saturating_add(h);
            records = records.saturating_add(r);
            nkeys = nkeys.saturating_add(s.blob.keys() as u64);
            n_pages = n_pages.saturating_add(z.pages() as u64);
            blocks += 1;
        }
        if n_pages == 0 {
            return None;
        }
        let page = zselect::PAGE;
        let keys_per_page = nkeys.div_ceil(n_pages).max(1);
        let record_pages = records.div_ceil(n_pages).div_ceil(page) + 1;
        let hash_part = hash.min(pages.saturating_mul(keys_per_page).saturating_mul(page));
        // No more record pages than the partitions have, one more each for
        // its records not beginning on a page, however many handles touched
        // the same ones.
        let record_part = pages
            .saturating_mul(record_pages)
            .saturating_mul(page)
            .min(records.saturating_add(blocks.saturating_mul(page)));
        let bound = hash_part.saturating_add(record_part).saturating_add(held);
        self.shared
            .z
            .footprint_pages
            .store(pages, AtomicOrdering::Relaxed);
        self.shared
            .z
            .footprint_bytes
            .store(bound, AtomicOrdering::Relaxed);
        self.shared
            .z
            .footprint_held
            .store(held, AtomicOrdering::Relaxed);
        Some(bound)
    }

    /// The identity of what a sampler's reading is a reading of: a digest
    /// of the live partitions by name, each with whether it has a cell and
    /// its decline. A partition made, rewritten or retired changes it, and
    /// so does a form file attached or retired; a piece a seal adds does
    /// not. Read under the caller's pin.
    pub(super) fn z_generation(&self) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        let mut mix = |b: &[u8]| {
            for &x in b {
                h ^= u64::from(x);
                h = h.wrapping_mul(0x0100_0000_01b3);
            }
        };
        for s in self.segs().iter().filter(|s| s.level > 0) {
            mix(s.name.as_bytes());
            mix(&[
                u8::from(s.z.get().is_some()),
                s.z_declined.load(AtomicOrdering::Relaxed),
            ]);
        }
        h
    }

    /// The builder's report for this tick: the builds collected since the
    /// last, by fate, and the coverage -- the footprint bytes of the
    /// partitions with a cell over those of the partitions not declined,
    /// and, where resident records count (`Options::zpages_cover_resident`),
    /// of the partitions resident or built ahead in flight. Before the
    /// install every read goes raw, the records the crossing swapped out
    /// included; after it a partition built ahead in flight reads raw until
    /// its file lands and no other does, so the install waits for none: at
    /// ten million keys under 1.25 GiB the drain's last two builds ahead
    /// were a ninth of the footprint and held the install 0.6 s.
    /// Read under the caller's pin.
    pub(super) fn z_report_take(&mut self, stand_ins: bool) -> zselect::Build {
        let mut b = std::mem::take(&mut self.z_report);
        let (mut attached, mut coverable) = (0u64, 0u64);
        // The partitions with no form file attached, each of which may
        // stand in for one: kept only where the step reads the coverage.
        let stand_ins = stand_ins && self.opts.zpages_cover_resident();
        let mut open: Vec<(usize, u64)> = Vec::new();
        for (i, s) in self.segs().iter().enumerate() {
            if s.level == 0 || s.z_declined.load(AtomicOrdering::Relaxed) != 0 {
                continue;
            }
            let (h, r) = s.foot();
            let bytes = h.saturating_add(r);
            coverable = coverable.saturating_add(bytes);
            if s.z.get().is_some() {
                attached = attached.saturating_add(bytes);
            } else if stand_ins {
                open.push((i, bytes));
            }
        }
        // Whether a partition stands in is asked once the sums say the
        // answer counts: beside form files attached for half the footprint
        // (`stands_in`), in a step that reads the coverage. Asked of every
        // partition at every step, as it was, the look at what is resident
        // (`z_covers_resident`) walked the records of a store whose form
        // files had gone, all of them ten times a second for an answer
        // nothing read.
        let mut stand_in = 0u64;
        if stands_in(attached, coverable) {
            for (i, bytes) in open {
                let s = &self.segs()[i];
                if self.z_building_ahead(&s.name) || self.z_covers_resident(s) {
                    stand_in = stand_in.saturating_add(bytes);
                }
            }
        }
        let covered = attached.saturating_add(stand_in);
        b.coverage = if coverable == 0 {
            0.0
        } else {
            covered as f64 / coverable as f64
        };
        b
    }

    /// A sample job started: the live partitions sampled on a thread of its
    /// own, each through its live mapping, the segments held by their `Arc`s
    /// for the job's length.
    pub(super) fn z_sample_start(&mut self) {
        let segs: Vec<std::sync::Arc<Seg>> = {
            let _op = self.op();
            self.segs()
                .iter()
                .filter(|s| s.level > 0)
                .cloned()
                .collect()
        };
        let generation = {
            let _op = self.op();
            self.z_generation()
        };
        let floor = self.opts.zpages_min_bytes();
        let group_bytes = zpages::ZGROUP_BYTES;
        let coding = self.opts.z_coding();
        let raw_tails = self.opts.zpages_raw_tails;
        // Where the selector chooses the coding, the raw-tail record coding
        // is sized beside the options' (`zselect::choose_coding`).
        let second = (!raw_tails).then_some(zfile::FillShape {
            group_bytes,
            coding: zpages::ZCODING_RECORD,
            raw_tails: true,
            parse: true,
            parse_chains: ZPARSE_CHAINS,
            own_decode: true,
        });
        let wake = self.wake.clone();
        // Counted started before the thread exists, and ended by the thread
        // before its wake, as a build is (`ZCounts::sample_ends`).
        zfile::ZEvents::add(&self.shared.z.samples, 1);
        let dir = self.dir.clone();
        let shared = self.shared.clone();
        let builder = thread_named("supdb-zsample");
        let spawned = self.shared.life.thread(builder, move || {
            // A test's hold before the sample reads anything; in a
            // store that was crashed the sample ends there, unmade,
            // and its thread says so as one that ran does: a count of
            // samples still running reads none in a dead store.
            if zbuild_hold_wait(&shared.zthread_hold, ZTHREAD_SAMPLE, Some(&shared.life)) {
                zthread_leave(&shared);
                zfile::ZEvents::add(&shared.z.sample_ends, 1);
                return Vec::new();
            }
            // Under a cipher the records a sample fills its pages from
            // are read through the store's cache, by a thread with no
            // slot of the reader table: under a hold, rested between
            // partitions, where nothing a sample was lent is read
            // again.
            let hold = vault::hold(&dir);
            let out: Vec<_> = segs
                .into_iter()
                .map(|s| {
                    if let Some(h) = &hold {
                        h.rest();
                    }
                    let ids = Db::name_id(&s.name).zip(Db::name_end_seq(&s.name));
                    let take = |shape: zfile::FillShape| match ids {
                        Some((id, end)) => zfile::sample(s.blob.for_zfile(), id, end, floor, shape),
                        None => Err(internal("z sample: a partition without an id")),
                    };
                    let r = take(zfile::FillShape {
                        group_bytes,
                        coding,
                        raw_tails,
                        parse: true,
                        parse_chains: ZPARSE_CHAINS,
                        own_decode: true,
                    });
                    let r2 = second.map(take);
                    (s, r, r2)
                })
                .collect();
            zfile::ZEvents::add(&shared.z.sample_ends, 1);
            if let Some(t) = wake {
                t.unpark();
            }
            out
        });
        match spawned {
            Ok(handle) => {
                self.z_sampling = Some(ZSampling {
                    handle,
                    generation,
                    started: std::time::Instant::now(),
                });
            }
            // A job that never ran is ended and taken in at once: nothing
            // is in flight.
            Err(_) => {
                zfile::ZEvents::add(&self.shared.z.sample_ends, 1);
                zfile::ZEvents::add(&self.shared.z.samples_collected, 1);
            }
        }
    }

    /// A finished sample job taken in: each partition's decline recorded
    /// on its segment as the builder would record it, and the rest summed
    /// into the selector's reading -- the form's bytes and resident part
    /// for the model, the fills' CPU over the keys as the build's CPU and
    /// its price, the decodes' CPU a page as the cost of a read and of a
    /// scan through the form, the touches' wait a fault as the price of a
    /// fault where any faulted, and the attach's price in place of the
    /// build's where every partition's form file is on disk already.
    pub(super) fn z_sample_collect(&mut self) {
        if !self
            .z_sampling
            .as_ref()
            .is_some_and(|s| s.handle.is_finished())
        {
            return;
        }
        let job = self.z_sampling.take().expect("checked");
        let shared = self.shared.clone();
        let ev = &shared.z;
        zfile::ZEvents::add(&ev.samples_collected, 1);
        zfile::ZEvents::add(
            &ev.sample_us,
            job.started.elapsed().as_micros().min(u64::MAX as u128) as u64,
        );
        let Ok(results) = job.handle.join() else {
            return;
        };
        let (mut block, mut raw) = (ZSums::default(), ZSums::default());
        let mut sampled: Vec<std::sync::Arc<Seg>> = Vec::new();
        for (seg, r, r2) in results {
            zfile::ZEvents::add(&ev.sampled, 1);
            let s = match r {
                Ok(s) => s,
                Err(_) => continue,
            };
            if let Some(d) = s.declined {
                if seg.z_declined.load(AtomicOrdering::Relaxed) == 0 {
                    ev.declined(d);
                    seg.z_declined.store(d.code(), AtomicOrdering::Relaxed);
                }
                zfile::ZEvents::add(&ev.sample_declined, 1);
                continue;
            }
            block.add(&s);
            if let Some(Ok(s2)) = r2 {
                if s2.declined.is_none() {
                    raw.add(&s2);
                }
            }
            sampled.push(seg);
        }
        // The coding, where the selector chooses it: the raw tails where the
        // model predicts that form faults nothing against the fill share of
        // the budget, the block coding otherwise (`zselect::choose_coding`,
        // `zselect::FORM_FILL`); the reading fed
        // to the selector is the chosen form's. A reading that sized the raw
        // tails for fewer partitions than the block coding chooses nothing.
        let pick = (raw.counted > 0 && raw.counted == block.counted).then(|| {
            let budget = self.z_budget().unwrap_or(0);
            let c = zselect::choose_coding(
                budget,
                zselect::FormSize {
                    w_z: raw.w_z,
                    resident: raw.resident,
                },
            );
            let c = if c == zselect::Coding::RawTails && !self.z_pick_raw_ok() {
                zfile::ZEvents::add(&ev.coding_unread, 1);
                zselect::Coding::Block
            } else {
                c
            };
            (c, budget)
        });
        if let Some((c, budget)) = pick {
            let idx = usize::from(c == zselect::Coding::RawTails);
            zfile::ZEvents::add(&ev.coding_picks[idx], 1);
            self.z_coding_pick = Some(c);
            self.z_pick_size = Some((raw.recs_len, raw.w_z, raw.resident, budget));
        }
        // The files on disk, asked once the pick is made: one its attach gives
        // back is a build to price (`z_gives_back`).
        self.z_take_finish_codings();
        let mut on_disk = 0usize;
        // The keys of the sampled partitions with no form file on disk,
        // which the build is priced over where some have one; and of those,
        // where resident records count (`Options::zpages_cover_resident`),
        // the keys of the partitions neither resident nor built ahead in
        // flight. A build ahead past the line drops its records behind it as
        // it reads them, so a partition resident when its build started is
        // not by the reading's end, and its file is a fraction of a second
        // away: counted as uncovered, the reading at ten million keys under
        // 1.25 GiB priced two such builds, refused the attach, and was never
        // taken again once their files had landed, since the partitions had
        // not changed, so the store read the whole of C and B raw.
        let mut missing_keys = 0u64;
        let mut on_disk_keys = 0u64;
        let mut missing: Vec<(&std::sync::Arc<Seg>, u64)> = Vec::new();
        for seg in &sampled {
            let on = !self.z_gives_back(seg) && Db::z_on_disk(&self.dir, &seg.name);
            on_disk += usize::from(on);
            let keys = seg.blob.keys() as u64;
            if !on {
                missing_keys = missing_keys.saturating_add(keys);
                missing.push((seg, keys));
            } else {
                on_disk_keys = on_disk_keys.saturating_add(keys);
            }
        }
        // The stand-ins count beside a form mostly on disk, as the install
        // counts them beside one mostly attached (`stands_in`).
        let uncovered_keys = self.z_uncovered_keys(on_disk_keys, missing_keys, &missing);
        let pick = pick.map(|(c, _)| c);
        ev.sample_w_z_raw.store(raw.w_z, AtomicOrdering::Relaxed);
        let sums = if pick == Some(zselect::Coding::RawTails) {
            raw
        } else {
            block
        };
        let fill_per_record = if sums.records > 0 {
            sums.fill_ns as f64 * 1e-9 / sums.records as f64
        } else {
            0.0
        };
        self.z_reading(
            "zsample",
            &sums,
            fill_per_record,
            on_disk,
            missing_keys,
            uncovered_keys,
            job.generation,
            raw.w_z,
        );
    }

    /// The selector's reading from a sample's sums (`z_sample_collect`) or
    /// from the form files on disk (`z_reading_from_files`), one
    /// arithmetic for both: the form's bytes and resident part for the
    /// model, the fill's price a record over the keys as the build's CPU
    /// and its price, the decodes' CPU a group as the cost of a read and of
    /// a scan through the form, the touches' wait a fault as the price of a
    /// fault where any faulted, and the attach's price in place of the
    /// build's where every partition's form file is on disk already. The
    /// model is recomputed at the next tick with the form's size this
    /// reading gives: it was recomputed at its period (`zselect::S1_PERIOD`)
    /// alone, and the buy on the prediction needs the model's compact
    /// prediction, which has no value until the model has the form's
    /// size, so a reading landed a step after the period's reading stood
    /// unbought for the rest of the second -- 0.5 s of C's divided window
    /// at ten million keys under 1.25 GiB, the reading at hand and nothing
    /// to decide it.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn z_reading(
        &mut self,
        kind: &str,
        sums: &ZSums,
        fill_per_record: f64,
        on_disk: usize,
        missing_keys: u64,
        uncovered_keys: u64,
        generation: u64,
        w_z_raw: u64,
    ) {
        let shared = self.shared.clone();
        let ev = &shared.z;
        let ZSums {
            counted,
            w_z,
            resident,
            nkeys,
            recs_len,
            pages,
            fill_ns: _,
            records,
            decode_ns,
            zgroups,
            wait_ns,
            faults,
        } = *sums;
        let declined = counted == 0;
        let build_cpu = fill_per_record * nkeys as f64;
        // The decode of one group, which is what a point read pays, as
        // timed over every group of the sampled pages, or as the seam
        // prices it: the thresholds below are a function of it, and a
        // timed decode is the build profile's.
        let injected = self
            .opts
            .inject()
            .and_then(|i| i.decode_cost())
            .map(|d| d.as_secs_f64());
        let decode_per_page = match injected {
            Some(d) => d,
            None if zgroups > 0 => decode_ns as f64 * 1e-9 / zgroups as f64,
            None => 0.0,
        };
        // A fault's price, where the timed decodes took one: their wait over
        // their faults, or the seam's price, as the census takes it, since
        // the wait is the device's and the load's at that moment -- a test
        // under a gate's load read a stalled fault there, the line to enter
        // fell under the model's saving, and a store two percent past its
        // budget was bought on the prediction where it is to wait for reads.
        let seam_fault = self
            .opts
            .inject()
            .and_then(|i| i.fault_cost())
            .map(|d| d.as_secs_f64());
        let t_f = (faults > 0).then(|| seam_fault.unwrap_or(wait_ns as f64 * 1e-9 / faults as f64));
        ev.sample_t_f_ns
            .store(t_f.map_or(0, |t| (t * 1e9) as u64), AtomicOrdering::Relaxed);
        let priced_t_f = t_f.unwrap_or(zselect::PRIOR_T_F);
        // The attach reads the trailer, the resident part and sixteen
        // sampled pages of each file, each a page the device may fault.
        let attach = (resident as f64 / zselect::PAGE as f64 + 17.0 * counted as f64) * priced_t_f;
        let c_build = self.z_price(
            declined,
            on_disk,
            counted,
            attach,
            fill_per_record,
            nkeys,
            missing_keys,
            uncovered_keys,
        );
        let pages_per_key = if nkeys > 0 {
            pages as f64 / nkeys as f64
        } else {
            0.0
        };
        // A scan decodes the groups it crosses: its length over the
        // records a group holds, and the group it starts in.
        let groups_per_key = if records > 0 {
            zgroups as f64 / records as f64
        } else {
            0.0
        };
        let groups_per_scan = self.z_scan_len * groups_per_key + 1.0;
        let costs = zselect::Costs {
            t_f,
            t_hit: None,
            t_hit_scan: None,
            t_z: Some(zselect::PRIOR_T_HIT + 1.25 * decode_per_page),
            t_z_scan: Some(zselect::PRIOR_T_HIT_SCAN + groups_per_scan * 1.25 * decode_per_page),
        };
        self.z_sample_size = (!declined).then_some((w_z, resident, pages_per_key));
        if !declined {
            self.z_last_s1 = None;
        }
        ev.sample_w_z.store(w_z, AtomicOrdering::Relaxed);
        // What a refresh prices from: a reading that declined priced
        // nothing, and the next generation is sampled as before.
        if !declined {
            self.z_sample_last = Some(ZReading {
                costs,
                fill_per_record,
                attach_per_file: attach / counted as f64,
            });
        }
        self.z_sample_ready = Some(zselect::Sampler {
            costs,
            c_build,
            declined,
            generation,
            attach: !declined
                && on_disk > 0
                && uncovered_keys as f64 <= (1.0 - zselect::COVERED_ENOUGH) * nkeys as f64,
        });
        if self.z_trace {
            eprintln!(
                "{kind} t={:.2} partitions {counted} declined {declined} on_disk {on_disk} keys {nkeys} records {recs_len} w_z {w_z} resident {resident} build_cpu {build_cpu:.4} c_build {c_build:.4} t_f {t_f:?} decode_per_page {decode_per_page:.3e} coding {:?} w_z_raw {w_z_raw}",
                self.z_epoch.elapsed().as_secs_f64(),
                self.z_coding_pick,
            );
        }
    }

    /// The reading at the crossing from the form files on disk, in place of
    /// a fill sample: where the files on disk, with the partitions that
    /// stand in for theirs, cover the keys the install needs
    /// (`ZCover::covers`), each
    /// file's length, pages and resident part are read from its trailer
    /// (`zfile::file_facts`), a few pages of the first few files are
    /// decoded and walked for the cost of a decode
    /// (`zfile::time_file_decodes`), the fill's price a record is the
    /// builds' recorded CPU over the bytes they decoded times the mean
    /// record, and a partition with no file is priced at the ratio of
    /// those with one, since the file it will have is of the same
    /// records. Nothing runs on another thread: the reading stands in this
    /// tick, and the next step buys on it. `false` where the files do not
    /// cover, or one of them is not what its name says, and the fill
    /// sample runs as before. The fill sample ran for every reading once:
    /// every partition filled from thirty-two ranks three times in each of
    /// two codings, 0.4 s at ten million keys under 1.25 GiB beside C's
    /// first reads, for a form whose bytes were on disk to be read, and the
    /// install came 1.1 s after the crossing, two thirds of a divided C.
    pub(super) fn z_reading_from_files(&mut self) -> bool {
        self.z_repick();
        let c = self.z_files_cover();
        if c.counted == 0 || c.on_disk == 0 || !c.covers() {
            return false;
        }
        let (segs, generation) = {
            let _op = self.op();
            let in_flight = self.in_flight_inputs();
            let segs: Vec<std::sync::Arc<Seg>> = self
                .segs()
                .iter()
                .filter(|s| s.level > 0 && !in_flight.has(&s.name))
                .filter(|s| {
                    let why = s.z_declined.load(AtomicOrdering::Relaxed);
                    why == 0 || why == zfile::DECLINED_REFUSED
                })
                .cloned()
                .collect();
            (segs, self.z_generation())
        };
        let advise = Db::z_advise(&self.opts);
        let stride = self.opts.z_stride_attach();
        let mut sums = ZSums::default();
        let (mut on_disk, mut on_recs, mut missing_recs, mut timed) = (0usize, 0u64, 0u64, 0usize);
        let mut on_block = 0usize;
        let mut found: Vec<String> = Vec::new();
        for seg in &segs {
            let blob = seg.blob.for_zfile();
            let Some(facts) = blob.z_source_facts() else {
                continue;
            };
            sums.counted += 1;
            sums.nkeys = sums.nkeys.saturating_add(facts.nkeys);
            sums.recs_len = sums.recs_len.saturating_add(facts.recs_len);
            let on = Db::name_id(&seg.name)
                .zip(Db::name_end_seq(&seg.name))
                .filter(|_| !self.z_gives_back(seg))
                .and_then(|(id, end)| {
                    let path = self.dir.join(zfile::zpg_name(id, end));
                    zfile::file_facts(&path, blob, id, end, advise, &stride)
                        .map(|f| (path, id, end, f))
                });
            let Some((path, id, end, f)) = on else {
                missing_recs = missing_recs.saturating_add(facts.recs_len);
                continue;
            };
            on_disk += 1;
            found.push(zfile::zpg_name(id, end));
            on_recs = on_recs.saturating_add(facts.recs_len);
            sums.w_z = sums.w_z.saturating_add(f.bytes).saturating_add(f.heap);
            sums.resident = sums.resident.saturating_add(f.resident);
            sums.pages = sums.pages.saturating_add(f.pages);
            // A stride file holds no group to time: a read of it decodes
            // nothing, and the decode the reading prices is the block
            // files' alone.
            if f.stride {
                continue;
            }
            on_block += 1;
            if timed < READING_TIMED_FILES {
                if let Some(d) = zfile::time_file_decodes(
                    &path,
                    blob,
                    id,
                    end,
                    READING_TIMED_PAGES,
                    true,
                    advise,
                ) {
                    sums.decode_ns = sums.decode_ns.saturating_add(d.decode_ns);
                    sums.zgroups = sums.zgroups.saturating_add(d.zgroups);
                    sums.records = sums.records.saturating_add(d.records);
                    sums.wait_ns = sums.wait_ns.saturating_add(d.wait_ns);
                    sums.faults = sums.faults.saturating_add(d.faults);
                    timed += 1;
                }
            }
        }
        // A decode timed where block files are on disk, and none needed
        // where every file is a stride file, whose reads are priced at no
        // decode: asked of every store, the reading would never stand for one
        // whose every partition is a stride file, and the fill sample would
        // run in its place over files already on disk.
        if on_disk == 0 || on_recs == 0 || (on_block > 0 && sums.zgroups == 0) {
            return false;
        }
        // The partitions without a file, at the ratio of those with one.
        let scale =
            |x: u64| -> u64 { (x as f64 * missing_recs as f64 / on_recs as f64).round() as u64 };
        sums.w_z = sums.w_z.saturating_add(scale(sums.w_z));
        sums.resident = sums.resident.saturating_add(scale(sums.resident));
        sums.pages = sums.pages.saturating_add(scale(sums.pages));
        // The fill's price a record: the builds' CPU over the bytes they
        // decoded, times the mean record; the last reading's where no build
        // has run, and the prior where nothing has.
        let built_bytes = self
            .shared
            .z
            .build_group_bytes
            .load(AtomicOrdering::Relaxed);
        let built_cpu_us = self.shared.z.build_cpu_us.load(AtomicOrdering::Relaxed);
        let mean_record = sums.recs_len as f64 / sums.nkeys.max(1) as f64;
        let fill_per_record = if built_bytes > 0 && built_cpu_us > 0 {
            built_cpu_us as f64 * 1e-6 / built_bytes as f64 * mean_record
        } else {
            self.z_sample_last
                .as_ref()
                .map_or(READING_PRIOR_FILL_PER_RECORD, |l| l.fill_per_record)
        };
        // The coding, where the selector chooses it (`zselect::choose_coding`),
        // from the raw-tail form's size as the records' bytes: that form keeps
        // the records' tails verbatim and codes their heads, so the fill
        // sample's figure for it at ten million keys was 0.977 of the records,
        // and the records are the conservative side of the fit the pick is
        // made against (`zselect::FORM_FILL`).
        let raw_w_z = sums.recs_len;
        let budget = self.z_budget().unwrap_or(0);
        let pick = zselect::choose_coding(
            budget,
            zselect::FormSize {
                w_z: raw_w_z,
                resident: sums.resident,
            },
        );
        let pick = if pick == zselect::Coding::RawTails && !self.z_pick_raw_ok() {
            zfile::ZEvents::add(&self.shared.z.coding_unread, 1);
            zselect::Coding::Block
        } else {
            pick
        };
        let idx = usize::from(pick == zselect::Coding::RawTails);
        // The files against the pick just made: one in the coding it refuses
        // is given back at its attach (`z_file_refused`) and is priced as a
        // build. Where those left do not cover, the form is not the one the
        // files were read for: the sample sizes it, and picks for itself.
        let before = self.z_coding_pick.replace(pick);
        let (c, on_disk) = if before == Some(pick) {
            (c, on_disk)
        } else {
            let left = found.iter().filter(|n| !self.z_file_refused(n)).count();
            (self.z_files_cover(), left)
        };
        if !c.covers() {
            self.z_coding_pick = before;
            return false;
        }
        zfile::ZEvents::add(&self.shared.z.coding_picks[idx], 1);
        self.z_pick_size = Some((sums.recs_len, raw_w_z, sums.resident, budget));
        self.shared
            .z
            .sample_w_z_raw
            .store(raw_w_z, AtomicOrdering::Relaxed);
        zfile::ZEvents::add(&self.shared.z.sample_from_files, 1);
        self.z_reading(
            "zreading",
            &sums,
            fill_per_record,
            on_disk,
            c.missing_keys,
            c.uncovered_keys,
            generation,
            raw_w_z,
        );
        true
    }

    /// The price of the purchase a reading offers, as the ski rental prices
    /// it. Every file on disk: the attach. Some: the attach of those and
    /// the build of the rest, over the keys of the partitions without one
    /// -- a build ahead at landing leaves the partitions the load pushed
    /// out of the page cache to this build, and priced as the whole build
    /// the files on disk bought the controller nothing. Where resident
    /// records count as covering a partition and the builds ahead are due
    /// (`Options::zpages_cover_resident`), over the keys left uncovered:
    /// the builds ahead build every partition whose records are resident
    /// whether the controller buys or not, and pass over the rest as cold
    /// by the same line, and a build in flight is paid already, so the buy
    /// causes the others alone -- priced over all three of the drain's
    /// partitions in flight, the buy at ten million keys under 1.25 GiB
    /// came 1.4 s into C for the rent to reach a second's price.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn z_price(
        &self,
        declined: bool,
        on_disk: usize,
        counted: usize,
        attach: f64,
        fill_per_record: f64,
        nkeys: u64,
        missing_keys: u64,
        uncovered_keys: u64,
    ) -> f64 {
        let priced_keys = if self.z_land_due {
            uncovered_keys
        } else {
            missing_keys
        };
        if !declined && on_disk == counted {
            attach
        } else if !declined && on_disk > 0 {
            attach * on_disk as f64 / counted as f64
                + zselect::ski_rental_price(fill_per_record * priced_keys as f64, None)
        } else {
            zselect::ski_rental_price(fill_per_record * nkeys as f64, None)
        }
    }

    /// The live partitions against the form files on disk, by the sample's
    /// rule (`z_sample_collect`): counted unless declined (a refused coding
    /// aside) or a merge's input; on disk, or attached; else missing, and
    /// uncovered unless a build is in flight for it -- ahead where resident
    /// records count, or at its merge's output finish -- or its resident
    /// records stand in. The stand-ins count beside a form mostly on disk
    /// (`stands_in`).
    pub(super) fn z_files_cover(&self) -> ZCover {
        let mut c = ZCover::default();
        let _op = self.op();
        let mut missing: Vec<(&std::sync::Arc<Seg>, u64)> = Vec::new();
        let in_flight = self.in_flight_inputs();
        for seg in self.segs().iter().filter(|s| s.level > 0) {
            if in_flight.has(&seg.name) {
                continue;
            }
            let why = seg.z_declined.load(AtomicOrdering::Relaxed);
            if why != 0 && why != zfile::DECLINED_REFUSED {
                continue;
            }
            c.counted += 1;
            let keys = seg.blob.keys() as u64;
            c.nkeys = c.nkeys.saturating_add(keys);
            // A file its attach gives back covers nothing
            // (`Maint::z_gives_back`).
            let on = seg.z.get().is_some()
                || Db::name_id(&seg.name)
                    .zip(Db::name_end_seq(&seg.name))
                    .is_some_and(|(id, end)| {
                        let name = zfile::zpg_name(id, end);
                        !self.z_gives_back(seg) && vault::clear_file(self.dir.join(&name))
                    });
            if on {
                c.on_disk += 1;
                c.on_disk_keys = c.on_disk_keys.saturating_add(keys);
            } else {
                c.missing_keys = c.missing_keys.saturating_add(keys);
                missing.push((seg, keys));
            }
        }
        c.uncovered_keys = self.z_uncovered_keys(c.on_disk_keys, c.missing_keys, &missing);
        c
    }

    /// Of the keys of the partitions with no form file on disk, `missing`,
    /// the ones nothing covers: every one where the files on disk are
    /// under half the keys, since the stand-ins count only beside a form
    /// mostly on disk (`stands_in`), and otherwise those of the partitions
    /// neither built in flight nor resident. The looks at what is
    /// resident are taken only in the second case, where their answer
    /// counts.
    pub(super) fn z_uncovered_keys(
        &self,
        on_disk_keys: u64,
        missing_keys: u64,
        missing: &[(&std::sync::Arc<Seg>, u64)],
    ) -> u64 {
        if !stands_in(on_disk_keys, on_disk_keys.saturating_add(missing_keys)) {
            return missing_keys;
        }
        let mut uncovered = 0u64;
        for (seg, keys) in missing {
            let in_flight = self.z_finishing(&seg.name)
                || (self.opts.zpages_cover_resident() && self.z_building_ahead(&seg.name));
            if !in_flight && !self.z_covers_resident(seg) {
                uncovered = uncovered.saturating_add(*keys);
            }
        }
        uncovered
    }

    /// The attach's reading, where the form files on disk cover the keys the
    /// install needs and the selector holds no reading for the partitions as
    /// they stand: the sampler's last reading refreshed against a count of
    /// the files, cheaply, and handed at `generation`, where form files land
    /// under the store's own writing (`Options::zpages_build_at_finish`). A
    /// reading is of the partitions at
    /// a generation and the selector drops one taken at another, so under a
    /// chain of merges, a landing every half second and a sample longer than
    /// that, no reading reached a step: forty-one samples ran through one
    /// pass of fifteen seconds, each over every partition's pages on the
    /// thread the landings go through, and the attach the files on disk
    /// offered was never bought. Where the files do not cover the keys
    /// nothing is handed and the selector samples as before: a reading
    /// refreshed from one that had declined, over no partition, priced a
    /// build at nothing and refused the attach, stood at the generation, and
    /// kept every sample away for the store's life.
    pub(super) fn z_sample_refresh(&mut self, generation: u64) {
        if !self.opts.zpages_build_at_finish() {
            return;
        }
        let Some(last) = self.z_sample_last else {
            return;
        };
        self.z_repick();
        let c = self.z_files_cover();
        if c.counted == 0 || !c.covers() {
            return;
        }
        let c_build = self.z_price(
            false,
            c.on_disk,
            c.counted,
            last.attach_per_file * c.counted as f64,
            last.fill_per_record,
            c.nkeys,
            c.missing_keys,
            c.uncovered_keys,
        );
        self.z_sample_ready = Some(zselect::Sampler {
            costs: last.costs,
            c_build,
            declined: false,
            generation,
            attach: true,
        });
        zfile::ZEvents::add(&self.shared.z.sample_refreshed, 1);
        if self.z_trace {
            eprintln!(
                "zrefresh t={:.1} partitions {} on_disk {} uncovered {} of {} c_build {c_build:.4}",
                self.z_epoch.elapsed().as_secs_f64(),
                c.counted,
                c.on_disk,
                c.uncovered_keys,
                c.nkeys
            );
        }
    }

    /// What the decision asks of the segment work, after it is published:
    /// the form files retired where the retention ended; a finished job
    /// collected; the next build or attach started where builds are
    /// wanted, every dormant form file attached in one turn and one build
    /// at a time as `Always` does, or a build in flight cancelled where
    /// they are not; a sample job started where a reading is wanted.
    pub(super) fn z_drive(&mut self, d: &zselect::Decision) {
        self.z_want_build = d.build;
        if d.retire {
            self.z_retired = true;
            let segs: Vec<std::sync::Arc<Seg>> = {
                let _op = self.op();
                self.segs()
                    .iter()
                    .filter(|s| {
                        s.level > 0
                            && (s.z.get().is_some()
                                || s.z_declined.load(AtomicOrdering::Relaxed)
                                    == zfile::DECLINED_HOT_RAW)
                    })
                    .cloned()
                    .collect()
            };
            for seg in segs {
                // A partition the hot-raw policy holds raw has its file on
                // disk retired as a served one's is, and its decline
                // cleared: the retention ended for every partition.
                let dead =
                    if seg.z_declined.load(AtomicOrdering::Relaxed) == zfile::DECLINED_HOT_RAW {
                        seg.z_declined.store(0, AtomicOrdering::Relaxed);
                        z_dead_rename(&self.shared, &self.dir, &seg)
                    } else {
                        z_retire_cell(&self.shared, &self.dir, &seg)
                    };
                if let Some(dead) = dead {
                    self.spares.push(dead);
                }
                zfile::ZEvents::add(&self.shared.z.retired, 1);
            }
            self.z_hot_ask = None;
            self.z_hot_fill_asks.clear();
            self.z_hot_back_ask = None;
            self.z_hot_raw_seen.clear();
        }
        if self.zbuild.as_ref().is_some_and(|b| b.job.is_finished()) {
            let b = self.zbuild.take().expect("checked");
            let op = self.op();
            self.z_collect(b);
            drop(op);
        }
        if self.zahead.as_ref().is_some_and(|b| b.job.is_finished()) {
            let b = self.zahead.take().expect("checked");
            let op = self.op();
            self.z_collect(b);
            drop(op);
        }
        // The conversion's look (`Options::zpages_stride_convert`), with
        // the form installed, whatever the builder is at: it starts a
        // build only with the builder free and nothing of the store's own
        // due it.
        let converts = self.opts.zpages_stride_convert
            && self.opts.zpages_stride != ZStride::Off
            && d.build
            && self.zsel.phase() == zselect::Phase::Compact
            && !self.z_settling;
        if converts {
            self.z_convert_tick();
        }
        if d.build {
            // Every form file on disk attached first, so that no attach
            // waits for a warm.
            if self.zbuild.is_none() {
                for seg in self.z_unattached_on_disk() {
                    // A file that does not check out starts its build, and
                    // the turn goes on after it as below.
                    if self.zbuild.is_some() {
                        break;
                    }
                    self.z_start(seg, ZKind::Build, false);
                }
            }
            // Where resident records count (`Options::zpages_cover_resident`),
            // the files on disk are attached while a build ahead holds the
            // builder's slot as well, the attach alone: the install counts
            // the partition in flight as covered, and with its slot taken the
            // attach of every other file waited for the build -- 0.6 s into C
            // at ten million keys under 1.25 GiB, the drain's last two builds
            // ahead in both slots. A file that does not check out is left for
            // the turn that builds, once the slot is free.
            if self.opts.zpages_cover_resident() && self.zbuild.as_ref().is_some_and(|b| b.dormant)
            {
                for seg in self.z_unattached_on_disk() {
                    let (Some(id), Some(end)) =
                        (Db::name_id(&seg.name), Db::name_end_seq(&seg.name))
                    else {
                        continue;
                    };
                    let refused =
                        seg.z_declined.load(AtomicOrdering::Relaxed) == zfile::DECLINED_REFUSED;
                    self.z_attach_on_disk(&seg, id, end, false, refused);
                }
            }
            // A turn attaches what is on disk and starts one job; a
            // partition without a form file on disk ends the turn with a
            // build thread, and the next turn goes on after it.
            let mut turns = {
                let _op = self.op();
                self.segs().len()
            };
            while self.zbuild.is_none() && turns > 0 && self.z_build_room() {
                turns -= 1;
                let next = {
                    let _op = self.op();
                    self.z_next()
                };
                let Some((seg, kind)) = next else { break };
                self.z_start(seg, kind, false);
            }
        } else if let Some(b) = &self.zbuild {
            if matches!(b.job, ZJob::Build(_)) && !b.dormant {
                b.cancel.store(true, AtomicOrdering::Release);
            }
        }
        // The builds at a merge's output finish that landed since the last
        // tick (`Options::zpages_build_at_finish`): where their files cover
        // the keys the attach needs, the reading that refused it is dropped.
        let finished = self.shared.z.finish_builds.load(AtomicOrdering::Relaxed);
        if finished != self.z_finish_seen {
            self.z_finish_seen = finished;
            self.z_prebuilt_landed();
        }
        // Once the form is installed, the hot-raw policy's turn
        // (`Options::zpages_hot_raw`) at every tick, since a release builds nothing and a build in flight for
        // another partition is no reason to wait -- the mixes at the bounded
        // rung run beside the builds of the files the load's drain left, and
        // a policy that waited for the builder never looked through them.
        if d.build && self.zsel.phase() == zselect::Phase::Compact && !self.z_settling {
            if converts {
                // A test's request, taken with the builder free and
                // nothing due it: the policy's own look is above.
                let idle = self.zbuild.is_none() && {
                    let _op = self.op();
                    self.z_next().is_none()
                };
                if idle {
                    self.z_convert_asked();
                }
            }
            // The hot-raw policy's turn, beside the conversion's where
            // the option has it run beside the stride form: a release
            // builds nothing.
            if self.z_hot_runs() {
                self.z_hot_raw_tick();
            }
        }
        // The sample after the next build ahead, which leaves it waiting
        // for the last one.
        if !d.build {
            self.z_prebuild_step();
        }
        self.z_sample_due(d);
    }

    /// A build at a merge's output finish ended
    /// (`Options::zpages_build_at_finish`): where the selector holds a
    /// reading that refused the attach for want of files on disk, the next
    /// tick refreshes it against the files as they are (`z_sample_refresh`),
    /// so that the attach can follow files that landed under one generation,
    /// which nothing else would ask for.
    pub(super) fn z_prebuilt_landed(&mut self) {
        if self.opts.zpages_build_at_finish() && self.zsel.sampler_attach() == Some(false) {
            self.z_refresh_due = true;
        }
    }

    /// The partitions with a form file on disk and none attached, neither a
    /// merge's input nor built ahead in either slot, nor declined but for a
    /// refused coding: what a buy attaches before it builds.
    pub(super) fn z_unattached_on_disk(&self) -> Vec<std::sync::Arc<Seg>> {
        let _op = self.op();
        let in_flight = self.in_flight_inputs();
        self.segs()
            .iter()
            .filter(|s| s.level > 0)
            .filter(|s| !in_flight.has(&s.name))
            .filter(|s| !self.z_building_ahead(&s.name))
            .filter(|s| s.z.get().is_none())
            .filter(|s| {
                let why = s.z_declined.load(AtomicOrdering::Relaxed);
                why == 0 || why == zfile::DECLINED_REFUSED
            })
            .filter(|s| Db::z_on_disk(&self.dir, &s.name))
            .cloned()
            .collect()
    }

    /// The sample started where the decision asks for one and none is in
    /// flight or waiting, with no build ahead in flight -- none over a
    /// partition its resident records do not cover, where they count
    /// (`Options::zpages_cover_resident`) -- and, where the controller
    /// suspects at the crossing, no seal in flight.
    pub(super) fn z_sample_due(&mut self, d: &zselect::Decision) {
        if d.sample
            && self.z_sampling.is_none()
            && self.z_sample_ready.is_none()
            && !self.z_sample_held()
        {
            if self.z_reading_from_files() {
                return;
            }
            self.z_sample_start();
        }
    }

    /// Whether the sample waits. For a build ahead in flight
    /// (`z_prebuild_pending`), so that the reading prices the attach of a
    /// file written and not a build half done; where resident records
    /// count as covering a partition, not at all, since the reading counts
    /// a partition whose build ahead is in flight as covered too
    /// (`Maint::z_sample_collect`): at ten million keys under 1.25 GiB the
    /// two builders took the drain's last five partitions one after the
    /// other, and a sample waiting for both slots to be empty at once came
    /// 1.3 s after the drain, its partitions resident all the while. And,
    /// where the controller suspects at the crossing
    /// (`Options::zpages_suspect_at_crossing`), for a seal in flight: the
    /// crossing falls inside a load as often as at its end, a reading
    /// taken while a seal is in flight is of a store the landing is about
    /// to change, and the selector drops it at the landing while the
    /// coding it picked steers the builds ahead after it -- a store a
    /// partition short of its drain picked the raw tails, which fit it,
    /// the drain's sample picked the block coding, and the three files
    /// built ahead between them were built again.
    pub(super) fn z_sample_held(&self) -> bool {
        if self.opts.zpages_suspect_at_crossing() && !self.sealing.is_empty() {
            return true;
        }
        self.z_prebuild_pending() && !self.opts.zpages_cover_resident()
    }

    /// Whether a build ahead is in flight for `name`'s form file, in either
    /// slot, or a build at its merge's output finish. Every check of a
    /// build in flight is of the form file and not of the segment's name
    /// (`zfile::same_zpg`), since a promotion re-opens a partition under a
    /// new name with the file's fields kept.
    pub(super) fn z_building_ahead(&self, name: &str) -> bool {
        self.z_ahead_holds(name)
            || self
                .zbuild
                .as_ref()
                .is_some_and(|b| b.dormant && zfile::same_zpg(&b.seg.name, name))
            || self.z_finishing(name)
    }

    /// Whether `name`'s form file is being built at its merge's output
    /// finish (`Options::zpages_build_at_finish`), from the build's slot
    /// taken to its thread's end, under whatever name a promotion has given
    /// the output since.
    pub(super) fn z_finishing(&self, name: &str) -> bool {
        self.shared
            .z_finish_names
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|n| zfile::same_zpg(n, name))
    }

    /// Whether the job in the builder's slot is a build of `name`'s form
    /// file, ahead or not.
    pub(super) fn z_builder_holds(&self, name: &str) -> bool {
        self.zbuild
            .as_ref()
            .is_some_and(|b| zfile::same_zpg(&b.seg.name, name))
    }

    /// Whether `seg`'s raw records count as covering it for want of a form
    /// file (`Options::zpages_cover_resident`): resident by the test's seam
    /// where it is set, else by `mincore`.
    pub(super) fn z_covers_resident(&self, seg: &Seg) -> bool {
        if !self.opts.zpages_cover_resident() {
            return false;
        }
        zfile::ZEvents::add(&self.shared.z.cover_looks, 1);
        let share = self
            .opts
            .inject()
            .and_then(|i| i.records_resident())
            .unwrap_or_else(|| seg.records_resident());
        share >= LAND_RESIDENT
    }

    /// Whether the second build ahead holds `name`'s form file
    /// (`Maint::zahead`).
    pub(super) fn z_ahead_holds(&self, name: &str) -> bool {
        self.zahead
            .as_ref()
            .is_some_and(|b| zfile::same_zpg(&b.seg.name, name))
    }

    /// [`Maint::z_finish_plan`] after the coding's pick is taken again
    /// against the partitions as they stand (`Maint::z_repick`), since the
    /// plan carries the pick to every output the merge builds.
    pub(super) fn z_finish_plan_repicked(&mut self) -> Option<std::sync::Arc<ZFinish>> {
        self.z_repick();
        self.z_finish_plan()
    }

    /// The codings of the form files built at a merge's output finish,
    /// taken into the record the builds ahead keep (`z_ahead_coding`), and
    /// the record held to the names of the live partitions and of the
    /// outputs of the merges in flight once it outgrows the live ones by a
    /// factor, since a file whose partition a merge retired never
    /// reaches the attach that takes its entry out. A file no segment has
    /// by now, live or of a merge in flight, is removed: its output was
    /// retired, or its merge failed, while the file was being built, and
    /// the removal of either found no file yet.
    pub(super) fn z_take_finish_codings(&mut self) {
        let coded = std::mem::take(
            &mut *self
                .shared
                .z_finish_coded
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
        );
        for (name, coded, stride) in coded {
            if !self.z_claimed(&name) {
                self.z_file_removed(&name);
                continue;
            }
            match stride {
                Some(code) => self.z_finish_stride.insert(name.clone(), code),
                None => self.z_finish_stride.remove(&name),
            };
            match coded {
                Some(raw) => self.z_ahead_coding.insert(name, raw),
                None => self.z_ahead_coding.remove(&name),
            };
        }
        let live = {
            let _op = self.op();
            self.segs().iter().filter(|s| s.level > 0).count()
        };
        let shared = self.shared.clone();
        let mut seals = shared
            .z_left_seals
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if self
            .z_ahead_coding
            .len()
            .max(seals.len())
            .max(self.z_finish_stride.len())
            > 4 * live.max(8)
        {
            let names: std::collections::HashSet<String> = {
                let _op = self.op();
                self.segs()
                    .iter()
                    .filter(|s| s.level > 0)
                    .filter_map(|s| zfile::zpg_name_for(&s.name))
                    .collect()
            };
            // And what a merge in flight may hand over, as `z_claimed` has
            // it: the coding of a file whose partition is not live yet.
            let mut taken = std::collections::HashSet::<u64>::new();
            for m in &self.compacting {
                taken.extend(m.taken.lock().unwrap_or_else(|e| e.into_inner()).iter());
            }
            let claimed = |n: &String| {
                names.contains(n) || zfile::zpg_id(n).is_some_and(|id| taken.contains(&id))
            };
            self.z_ahead_coding.retain(|n, _| claimed(n));
            self.z_finish_stride.retain(|n, _| claimed(n));
            seals.retain(|n, _| claimed(n));
        }
    }

    /// Whether the form file named `name` is a live segment's or one a
    /// merge in flight may hand over: its id is the live segment's, or one
    /// a merge took.
    pub(super) fn z_claimed(&self, name: &str) -> bool {
        let _op = self.op();
        let live = self
            .segs()
            .iter()
            .any(|s| zfile::zpg_name_for(&s.name).as_deref() == Some(name));
        live || self.compacting.iter().any(|m| {
            let taken = m.taken.lock().unwrap_or_else(|e| e.into_inner());
            zfile::zpg_id(name).is_some_and(|id| taken.contains(&id))
        })
    }

    /// Whether the form file named `name` is on record in the coding the
    /// selector's pick refuses: a file built
    /// ahead or at a merge's output finish before the pick, or before the
    /// pick was taken back (`Maint::z_repick`). Such a file covers nothing:
    /// the attach gives it back and builds the partition again
    /// (`Maint::z_attach_on_disk`), so the files' cover leaves it out.
    pub(super) fn z_file_refused(&self, name: &str) -> bool {
        let want = self.z_coding_pick.map(|c| c == zselect::Coding::RawTails);
        matches!((want, self.z_ahead_coding.get(name)), (Some(w), Some(&b)) if b != w)
    }

    /// Whether the form file under `seg`'s name, if there is one, serves no
    /// attach, and the partition is built again: its last attach refused it
    /// (`zfile::DECLINED_REFUSED`), or the pick refuses its coding.
    pub(super) fn z_gives_back(&self, seg: &Seg) -> bool {
        seg.z.get().is_none()
            && (seg.z_declined.load(AtomicOrdering::Relaxed) == zfile::DECLINED_REFUSED
                || zfile::zpg_name_for(&seg.name).is_some_and(|n| self.z_file_refused(&n)))
    }

    /// Whether a reading may pick the raw tails: a reader has come -- a scan
    /// in the store's life, or a read or scan the census counted. A pick is
    /// a statement about the form the reads will use, made against the
    /// partitions as they stand, and before any reader they stand partway
    /// through the store's first writing: the lag sweep's store at ten
    /// million keys under 1.25 GiB entered SUSPECT halfway through its load
    /// in one rep of two in some sittings, picked the raw tails over the
    /// fourteen to seventeen partitions it then had, built every output
    /// raw-tailed until the pick was taken back near the load's end
    /// (`Maint::z_repick`), and rebuilt all twenty-four through the lag
    /// sweep's first passes. A reading with no reader yet picks the block
    /// coding, which fits wherever the raw tails would; the first reading
    /// after a reader picks again, and the files of the refused coding are
    /// given back at their attach. Counted (`ZCounts::coding_unread`).
    pub(super) fn z_pick_raw_ok(&self) -> bool {
        self.z_ops_life > 0 || self.scan_life() > 0
    }

    /// The raw-tail pick taken back where the partitions' records have grown
    /// past the fill share of the budget since it was made
    /// (`zselect::choose_coding` over the pick's own reading of the raw-tail
    /// form grown with the records' bytes, under the budget it was made
    /// against: what moved is the store, and the budget's movement is the
    /// fill share's to absorb). A pick
    /// holds for every build after it, and a reading can come while the
    /// store is still being loaded: the lag sweep's store at ten million keys
    /// under 1.25 GiB entered SUSPECT four seconds into its load, on the
    /// refaults its own merges made, and its reading over fourteen
    /// partitions and 4.8 million keys put the raw tails at 601 MB under a
    /// fill share of 940; the store doubled, every output's form file was
    /// built raw-tailed at its finish, 1.14 GB of them asked for at the
    /// crossing, and the install served a form the size of the raw records
    /// through the whole sweep, its passes two to three times the other
    /// reps' (`docs/measurements.md`, "The coding is the selector's"). Only
    /// the raw tails are taken back: a form that faults loses more than a
    /// form that decodes, and a block pick the store has shrunk under is the
    /// next reading's to change. Counted (`ZCounts::coding_repicks`), with
    /// the files on record in the coding it refuses
    /// (`ZCounts::finish_refused`).
    pub(super) fn z_repick(&mut self) {
        self.z_take_finish_codings();
        if self.z_coding_pick != Some(zselect::Coding::RawTails) {
            return;
        }
        let Some((at_recs, at_w_z, at_resident, budget)) = self.z_pick_size else {
            return;
        };
        let recs: u64 = {
            let _op = self.op();
            self.segs()
                .iter()
                .filter(|s| s.level > 0)
                .map(|s| s.foot().1)
                .sum()
        };
        if at_recs == 0 || recs <= at_recs {
            return;
        }
        // The reading's sizes grown with the records, against the budget the
        // pick was made under: what moved is the store, and the budget's own
        // movement is the fill share's to absorb.
        let grow = |x: u64| (x as f64 * recs as f64 / at_recs as f64) as u64;
        let pick = zselect::choose_coding(
            budget,
            zselect::FormSize {
                w_z: grow(at_w_z),
                resident: grow(at_resident),
            },
        );
        if pick == zselect::Coding::RawTails {
            return;
        }
        self.z_coding_pick = Some(pick);
        let ev = &self.shared.z;
        zfile::ZEvents::add(&ev.coding_picks[0], 1);
        zfile::ZEvents::add(&ev.coding_repicks, 1);
        let refused = {
            let _op = self.op();
            self.segs()
                .iter()
                .filter(|s| s.level > 0)
                .filter_map(|s| zfile::zpg_name_for(&s.name))
                .filter(|n| self.z_ahead_coding.get(n) == Some(&true))
                .count() as u64
        };
        zfile::ZEvents::add(&ev.finish_refused, refused);
        if self.z_trace {
            eprintln!(
                "zrepick t={:.1} records {recs} fill {} budget {budget} refused {refused}",
                self.z_epoch.elapsed().as_secs_f64(),
                zselect::form_fill(budget),
            );
        }
    }

    /// The budget a choice between the forms is made against: the seam's
    /// where a test set one, else the platform's, held under
    /// `Options::zpages_stride_convert` at the most anonymous memory the
    /// process has lately been read holding (`zselect::Budget::held_at`,
    /// `z_anon_peak`). A form
    /// built or kept on the budget read after a load, with the memtables
    /// empty, is one the write mixes' memory takes the room from: at ten
    /// million keys under 1 GiB the process held 60 MiB at the read passes
    /// and 150-190 through the mixes, and the stride files the load's
    /// builds had been given room for took 0.3 faults a scan after them.
    pub(super) fn z_budget_grown(&self) -> Option<u64> {
        if let Some(b) = self.opts.inject().and_then(|i| i.budget()) {
            return Some(b);
        }
        let b = self.shared.budget(&self.opts)?;
        let peak = self.z_anon_note(b.anon);
        Some(if self.opts.zpages_stride_convert {
            b.held_at(peak)
        } else {
            b.budget
        })
    }

    /// `anon`, the process's anonymous memory as just read, noted: the most
    /// of the window with it (`z_anon_peak`).
    pub(super) fn z_anon_note(&self, anon: u64) -> u64 {
        let mut w = self.z_anon_peak.get();
        w.note(self.z_now(), anon);
        self.z_anon_peak.set(w);
        w.get()
    }

    /// Whether a build the controller makes now takes a run with gaps in the
    /// sparse form, and whether it leaves one for a conversion to ask
    /// (`zfile::BuildPlan::stride_sparse`, `stride_sparse_later`,
    /// `Options::zpages_stride_sparse`): taken once a reader has come, and
    /// left before. A build asks for the stride form where the store in it
    /// fits the room as the room is (`z_stride_fits`), and before any
    /// reader the store stands partway through its first writing: every
    /// build of a load of ten million random ids under 1 GiB found the
    /// store so far to fit, forty-four partitions were built in the sparse
    /// form, larger than the block form by a fifth, and the store the load
    /// left did not fit in either -- twenty-four conversions back to the
    /// block form through the read and scan passes, the reads at a third to
    /// two thirds of the rate of the engine that had built the block form
    /// to begin with. A whole run's ask is made at the build all the same,
    /// as it was. The reader is the one a pick of the raw tails waits for
    /// (`z_pick_raw_ok`), or a read a form file has served
    /// (`z_form_read`): the first counts what the census counted and the
    /// scans, and a store whose form was bought by attach on the model's
    /// word alone is read through its form files with no census read ever
    /// counted.
    pub(super) fn z_sparse_now(&self) -> (bool, bool) {
        let on = self.opts.zpages_stride_sparse;
        let read =
            !self.opts.zpages_stride_sparse_waits || self.z_pick_raw_ok() || self.z_form_read;
        (on && read, on && !read)
    }

    /// What partition `s` comes to in the stride form, bytes: its values
    /// alone (`Seg::stride_bytes`), and with them its keys' numbers, a word
    /// a key, where its form is the sparse one (`z_number_bytes`). What the
    /// room and the conversion price a partition by before it has a stride
    /// file, whose own bytes are its price after.
    pub(super) fn z_stride_bytes(&self, s: &Seg) -> u64 {
        s.stride_bytes().saturating_add(self.z_number_bytes(s))
    }

    /// The bytes of its keys' numbers partition `s`'s stride form holds, a
    /// sparse form's and none in a form whose keys are a whole run: the
    /// file's own account where a stride file serves the partition, and
    /// elsewhere the store's -- a store that takes the sparse form and has
    /// built one is taken to be of keys with gaps, every partition of it,
    /// since a store's keys are of one kind far more often than not and a
    /// partition priced eight bytes a key short is one the room is given
    /// to that does not fit it (`Options::zpages_stride_sparse`,
    /// `ZEvents::stride_sparse_builds`). Before a store's first stride
    /// build nothing says, and its partitions are priced as whole runs.
    pub(super) fn z_number_bytes(&self, s: &Seg) -> u64 {
        if let Some(body) = s.z.get().and_then(|z| z.stride()) {
            return body.number_bytes();
        }
        // A sparse file built, or a build that left a run with gaps for a
        // conversion: either says what the store's keys are.
        let ev = &self.shared.z;
        let sparse = self.opts.zpages_stride_sparse
            && ev.stride_sparse_builds.load(AtomicOrdering::Relaxed)
                + ev.stride_declines[usize::from(zfile::StrideNo::Deferred.code() - 1)]
                    .load(AtomicOrdering::Relaxed)
                > 0;
        if sparse {
            8 * s.ord.len() as u64
        } else {
            0
        }
    }

    /// What a fault costs, seconds: a test's, the census's with the fault's
    /// own CPU, or the prior.
    fn z_fault_price(&self) -> f64 {
        let set = self.opts.inject().and_then(|i| i.fault_cost());
        set.map(|c| c.as_secs_f64())
            .or_else(|| {
                let ns = self.shared.z.census_costs[0].load(AtomicOrdering::Relaxed);
                (ns > 0).then_some(ns as f64 * 1e-9 + zselect::FAULT_CPU)
            })
            .unwrap_or(zselect::PRIOR_T_F)
    }

    /// What `zselect::stride_fits` weighs: a decode as the conversion has
    /// timed it, and before it has timed one, a read through the block form
    /// over one that hits as the selector prices it. A fault nobody has
    /// timed is the prior's: on a device several times as slow, the store
    /// kept a tenth past its room pays that many times the decodes it saves
    /// until the census has a price.
    pub(super) fn z_stride_price(&self) -> zselect::FormCosts {
        let set = self.opts.inject().and_then(|i| i.decode_cost());
        zselect::FormCosts {
            t_decode: (set.map(|c| c.as_secs_f64()))
                .or(self.z_conv_decode)
                .unwrap_or(zselect::PRIOR_T_Z - zselect::PRIOR_T_HIT),
            t_fault: self.z_fault_price(),
        }
    }

    /// Whether the store in the stride form fits the room as it is now
    /// (`Options::zpages_stride_room`, `zselect::stride_fits`): every
    /// partition's values alone, a sparse form's keys' numbers with them
    /// (`z_stride_bytes`), and every level-0 piece's payload, against the
    /// budget a test injects or the platform reads. With no budget to read
    /// it fits.
    pub(super) fn z_stride_fits(&self) -> bool {
        let Some(budget) = self.z_budget_grown() else {
            return true;
        };
        let (stride, pieces) = {
            let _op = self.op();
            self.segs().iter().fold((0u64, 0u64), |(st, pc), s| {
                if s.level > 0 {
                    (st.saturating_add(self.z_stride_bytes(s)), pc)
                } else {
                    (st, pc.saturating_add(s.data))
                }
            })
        };
        let fits = zselect::stride_fits(budget, stride, pieces, self.z_stride_price());
        if self.z_trace {
            eprintln!(
                "zstrideroom t={:.1} fits {fits} budget_mb {} stride_mb {} pieces_mb {}",
                self.z_now().as_secs_f64(),
                budget >> 20,
                stride >> 20,
                pieces >> 20
            );
        }
        fits
    }

    /// Whether the block form is no smaller than the stride form of the same
    /// partitions, as it is over values that do not compress: by the block
    /// builds so far, and before one by a sample of a partition. The stride
    /// form then takes no more of the cache than the block form, and its
    /// reads decode nothing, so the room does not say which to build.
    pub(super) fn z_block_no_smaller(&self) -> bool {
        let (block, stride) = match self.z_block_built {
            (_, 0) => self.z_block_sampled().unwrap_or_default(),
            built => built,
        };
        stride > 0 && block >= stride
    }

    /// What the largest partition comes to in the block form, by a sample of
    /// it, and in the stride form: each with what stands beside it, as
    /// `z_block_built` sums them. A store whose builds all took the stride
    /// form has no block file to say, and one reading of the room short of
    /// it by a burst's pieces then turned every output of a merge to the
    /// larger form.
    #[cold]
    #[inline(never)]
    fn z_block_sampled(&self) -> Option<(u64, u64)> {
        let _op = self.op();
        let parts = self.segs().iter().filter(|s| s.level > 0);
        let s = parts.max_by_key(|s| s.blob.keys())?;
        let (id, end) = Db::name_id(&s.name).zip(Db::name_end_seq(&s.name))?;
        let shape = zfile::FillShape {
            coding: self.opts.z_coding(),
            raw_tails: self.opts.zpages_raw_tails,
            parse: true,
            parse_chains: ZPARSE_CHAINS,
            own_decode: true,
            ..Default::default()
        };
        let sample = zfile::sample(s.blob.for_zfile(), id, end, 0, shape).ok()?;
        if sample.declined.is_some() {
            return None;
        }
        let block = sample.w_z.saturating_add(s.ord.file_bytes());
        Some((block, self.z_stride_bytes(s)))
    }

    /// What a build on this thread asks of the stride form now: what the
    /// options ask (`Options::z_stride_ask`), and nothing where they hold
    /// the ask to the room, the store in the stride form does not fit it
    /// (`Options::zpages_stride_room`) and the block form is the smaller
    /// (`z_block_no_smaller`), counted.
    pub(super) fn z_stride_ask_now(&self) -> zfile::StrideAsk {
        let ask = self.opts.z_stride_ask();
        if ask == zfile::StrideAsk::No
            || !self.opts.zpages_stride_room
            || self.z_stride_fits()
            || self.z_block_no_smaller()
        {
            return ask;
        }
        zfile::ZEvents::add(&self.shared.z.stride_no_room, 1);
        zfile::StrideAsk::No
    }

    /// What a merge's outputs ask of the stride form at their finish, and
    /// the key ranges they ask in. Under `ZStride::Chosen` an output is
    /// built in the form the partition it rewrites is served in: the ranges
    /// are those of the partitions the stride form serves now, each from
    /// its lower fence to its upper, with those of the partitions no form
    /// file serves yet that lie in a range the last plan asked the form in
    /// (`z_stride_spans`) -- a chain's next merge is planned at the landing
    /// of the one before, whose outputs' files are attached a tick later,
    /// and read as they stood the form's ranges ended with the first merge
    /// of a chain. Nothing is asked where there is no range, or where the
    /// forms as they stand with the pieces beside them do not fit the budget
    /// (`zselect::stride_fits`) -- the outputs are then built in the block form, which is the way
    /// out of the stride form that costs no build of its own. Elsewhere
    /// what a build on this thread asks (`z_stride_ask_now`), of every
    /// output.
    pub(super) fn z_stride_ask_finish(&mut self) -> (zfile::StrideAsk, Option<zfile::KeySpans>) {
        if self.opts.zpages_stride != ZStride::Chosen {
            return (self.z_stride_ask_now(), None);
        }
        let budget = self.z_budget_grown();
        let last = std::mem::take(&mut self.z_stride_spans);
        let dir = self.dir.clone();
        let (spans, held) = {
            let _op = self.op();
            let mut spans = Vec::new();
            let mut held = 0u64;
            for s in self.segs().iter() {
                if s.level == 0 {
                    held = held.saturating_add(s.data);
                    continue;
                }
                let span = || (s.lo.clone(), s.hi.clone().unwrap_or_default());
                match s.z.get().filter(|z| !z.damaged()) {
                    Some(z) => {
                        held = held.saturating_add(z.file_bytes());
                        if z.is_stride() {
                            spans.push(span());
                        } else {
                            held = held.saturating_add(s.ord.file_bytes());
                        }
                    }
                    // No form file serves it yet. An output of a merge that
                    // landed since the last plan was asked the form its
                    // range had then, and its file, built at the finish or
                    // still being built, is attached at a tick: taken for
                    // that form. Any other is what its file on disk holds,
                    // or its raw form where it has none.
                    None if zfile::in_spans(&last, &s.lo) => {
                        held = held.saturating_add(self.z_stride_bytes(s));
                        spans.push(span());
                    }
                    None => {
                        let on_disk = zfile::zpg_name_for(&s.name)
                            .and_then(|n| vault::len(dir.join(n)).ok())
                            .map(|len| len.saturating_add(s.ord.file_bytes()));
                        held = held.saturating_add(on_disk.unwrap_or_else(|| s.raw_bytes()));
                    }
                }
            }
            (spans, held)
        };
        if spans.is_empty() {
            return (zfile::StrideAsk::No, None);
        }
        if budget.is_some_and(|b| !zselect::stride_fits(b, held, 0, self.z_stride_price())) {
            // Every output of this plan is built in the block form, so
            // none of them is taken for the stride form at the next.
            zfile::ZEvents::add(&self.shared.z.stride_no_room, 1);
            return (zfile::StrideAsk::No, None);
        }
        self.z_stride_spans = spans.clone();
        (zfile::StrideAsk::OrBlock, Some(spans.into()))
    }

    /// The builds at a merge's output finish (`Options::zpages_build_at_finish`),
    /// where forms are wanted: under the controller, the store past the share
    /// of its budget the builds ahead start at, past its budget, or the form
    /// installed. The plan is the builds ahead's: past the selector's line,
    /// or installed, the records behind a build are dropped as a bought
    /// build's are and its file kept; under it the file's pages go and the
    /// records stay.
    pub(super) fn z_finish_plan(&mut self) -> Option<std::sync::Arc<ZFinish>> {
        if !self.opts.zpages_build_at_finish() || !self.z_auto || self.opts.zpages_land_pct == 0 {
            return None;
        }
        // Before the first install and the first retire, where the raw size
        // says a build is due (`z_land_look`), as the builds ahead
        // (`z_prebuild_next`). From then on, while the form serves or is
        // being built or tried: once it is left, or a purchase given up and
        // its files retired, nothing would read an output's file, and its
        // build would drop the records that are read.
        let decided = self.zsel.counts().installs > 0 || self.z_retired;
        let due = if decided {
            matches!(
                self.zsel.phase(),
                zselect::Phase::Building | zselect::Phase::Compact | zselect::Phase::Trial
            )
        } else {
            self.z_past_budget || self.z_land_due
        };
        // An output's form file is written beside the merge's next output.
        if !due || self.outputs_room() < 2 {
            return None;
        }
        let past = decided || self.z_land_past;
        let mut plan = zfile::BuildPlan::new(
            self.opts.zpages_min_bytes(),
            self.opts.zpages_drop_behind && past,
        );
        plan.drop_output = !past;
        (plan.stride_sparse, plan.stride_sparse_later) = self.z_sparse_now();
        plan.ahead = ZBUILD_AHEAD;
        plan.group_bytes = zpages::ZGROUP_BYTES;
        let (coding, raw_tails) = match self.z_coding_pick {
            Some(zselect::Coding::RawTails) => (zpages::ZCODING_RECORD, true),
            Some(zselect::Coding::Block) => (zpages::ZCODING_BLOCK, false),
            None => (self.opts.z_coding(), self.opts.zpages_raw_tails),
        };
        plan.coding = coding;
        plan.raw_tails = raw_tails;
        // A merge's output finish keeps the greedy encoder: the finish's
        // builds are on the merge chain's path, and the parse there is what
        // the lag sweep paid for.
        plan.parse = false;
        plan.parse_chains = ZPARSE_CHAINS;
        plan.own_decode = true;
        (plan.stride, plan.stride_spans) = self.z_stride_ask_finish();
        plan.hold = Some(self.shared.zbuild_hold.clone());
        plan.life = Some(self.shared.life.clone());
        plan.inject = self.opts.inject().cloned();
        Some(std::sync::Arc::new(ZFinish {
            dir: self.dir.clone(),
            plan,
            shared: self.shared.clone(),
            slots: self.opts.zpages_ahead_builders().max(1),
            trace: self.z_trace,
            epoch: self.z_epoch,
        }))
    }

    /// The partition a build ahead takes next, where one is due: the store past its budget at the model's last
    /// reading, the controller never yet in COMPACT, nothing landing,
    /// sealing or merging, and a live partition with no cell, no decline
    /// and no form file on disk, the newest first -- an ordered load's last
    /// partitions are the ones still in the page cache. Only before the
    /// first install and the first retire: the exit from COMPACT retires the
    /// form files because the raw form's touched pages fit, while the
    /// populations stay past the budget, a purchase given up retires what it
    /// had attached, and building them all again ahead each time would
    /// pay a build for each switch the dwell already prices. Read under
    /// the caller's pin.
    pub(super) fn z_prebuild_next(&self) -> Option<std::sync::Arc<Seg>> {
        // At landing (`Options::zpages_land_pct`): past the percent, and
        // beside a seal in flight, whose landing adds a partition and
        // supersedes none; never beside a merge.
        let land = self.opts.zpages_land_pct > 0;
        // Past the line a cold partition is built too, from the device: the
        // controller would build it so after its buy, under the readers.
        let cold_ok = land && self.z_land_past && self.opts.zpages_land_cold_past;
        // Why no build ahead starts, for the trace: one line a change of
        // reason, since the question is asked every tick.
        let held_by: u8 = if !land || !self.z_auto {
            1
        } else if !(self.z_past_budget || self.z_land_due) {
            2
        } else if self.zsel.counts().installs > 0 || self.z_retired {
            3
        } else if !self.compacting.is_empty() {
            4
        } else if self.opts.zpages_land_scans_far() && self.scans_near() {
            5
        } else {
            0
        };
        if self.z_trace && land && self.z_land_reason.replace(held_by) != held_by {
            eprintln!(
                "zland t={:.1} held_by {} due {} past_budget {} past_line {} compacting {} sealing {} partitions {}",
                self.z_epoch.elapsed().as_secs_f64(),
                ["none", "off", "under the line", "installed or retired", "a merge", "scans near"][held_by as usize],
                self.z_land_due,
                self.z_past_budget,
                self.z_land_past,
                !self.compacting.is_empty(),
                self.sealing.len(),
                self.segs().iter().filter(|s| s.level > 0).count(),
            );
        }
        if held_by != 0 {
            return None;
        }
        let in_flight = self.in_flight_inputs();
        let mut due: Vec<&std::sync::Arc<Seg>> = self
            .segs()
            .iter()
            .filter(|s| s.level > 0)
            .filter(|s| !in_flight.has(&s.name))
            .filter(|s| !self.z_ahead_holds(&s.name))
            .filter(|s| !self.z_finishing(&s.name))
            .filter(|s| !self.z_builder_holds(&s.name))
            // As `z_next_where`.
            .filter(|s| !s.copied())
            .filter(|s| s.z.get().is_none())
            .filter(|s| s.z_declined.load(AtomicOrdering::Relaxed) == 0)
            .filter(|s| cold_ok || !s.z_ahead_cold.load(AtomicOrdering::Relaxed))
            .filter(|s| {
                Db::name_id(&s.name).is_some()
                    && Db::name_end_seq(&s.name).is_some()
                    && !Db::z_on_disk(&self.dir, &s.name)
            })
            .collect();
        // Whether the builder keeps up with the landings: partitions waiting
        // by more than its last look left are partitions landed since, and
        // where that look left any it had not emptied its queue between two
        // landings. Until it has none waiting it is behind.
        let (left, behind) = self.z_ahead_queue.get();
        let waits = due.len();
        self.z_ahead_queue.set((
            waits.saturating_sub(1),
            waits > 0 && (behind || (left > 0 && waits > left)),
        ));
        // At landing, the oldest first, by the sequence and then the id a
        // partition was made under -- a direct run's partitions all end at
        // sequence zero -- since the page cache gives up its oldest pages
        // first and the builder, faster than the landings, catches up with
        // the newest; and, below the selector's line, only from records the
        // page cache still holds: a partition found cold is marked and not
        // looked at again until the store passes the line
        // (`Options::zpages_land_cold_past`), so a look costs one `mincore`
        // a partition over the store's life.
        due.sort_by_key(|s| {
            (
                Db::name_end_seq(&s.name).unwrap_or(0),
                Db::name_id(&s.name).unwrap_or(0),
            )
        });
        let inject = self.opts.inject().and_then(|i| i.records_resident());
        for s in due {
            if cold_ok {
                return Some(s.clone());
            }
            let resident = inject.unwrap_or_else(|| s.records_resident());
            if resident >= LAND_RESIDENT {
                return Some(s.clone());
            }
            s.z_ahead_cold.store(true, AtomicOrdering::Relaxed);
            zfile::ZEvents::add(&self.shared.z.ahead_cold, 1);
            if self.z_trace {
                eprintln!(
                    "zahead t={:.1} {} cold resident {:.3} past {}",
                    self.z_epoch.elapsed().as_secs_f64(),
                    zfile::trace_name(&s.name),
                    resident,
                    self.z_past_budget
                );
            }
        }
        None
    }

    /// Whether a build ahead is running: the sampler waits for it, so that
    /// its reading prices the attach of a file already written and not a
    /// build the builder is in the middle of. Not for the builds still
    /// due: at ten million keys under a bound the load's last partitions
    /// land as the reads begin, a build ahead is a third of a second, and
    /// a sampler that waited for every one due sampled after the read
    /// pass had ended, with thirty-six files on disk it never priced; the
    /// sample prices those as an attach and the rest as the build they
    /// are, and the buy attaches and builds.
    pub(super) fn z_prebuild_pending(&self) -> bool {
        if self.opts.zpages_land_pct == 0 {
            return false;
        }
        self.zbuild.as_ref().is_some_and(|b| b.dormant) || self.zahead.is_some()
    }

    /// Whether a form file may be built beside the merges' outputs and the
    /// builds in flight (`outputs_room`). Where it may not it is left, and
    /// asked for again at the turn a merge's end or a build's brings: the
    /// builds give way to the merges, no merge to a build, and nothing
    /// waits.
    pub(super) fn z_build_room(&self) -> bool {
        let writing = self.z_writing();
        writing == 0 || writing < self.outputs_room()
    }

    /// The files the merges and the form files' builds have in the writing,
    /// one of each at a time.
    fn z_writing(&self) -> usize {
        let building = |b: &Option<ZBuild>| {
            let b = b.as_ref();
            usize::from(b.is_some_and(|b| matches!(b.job, ZJob::Build(_))))
        };
        self.compacting.len()
            + building(&self.zbuild)
            + building(&self.zahead)
            + self.shared.z_finish_live.load(AtomicOrdering::Acquire)
    }

    /// A merge has begun: the builds in flight that take what is written at
    /// once past `outputs_room` are stopped, the one ahead first, and asked
    /// for again as one that found no room is (`z_build_room`). A build that
    /// began in the gap before a merge had its file beside the merge's
    /// output to the end of both.
    pub(super) fn z_give_way(&self) {
        let mut over = self.z_writing().saturating_sub(self.outputs_room());
        for b in [&self.zahead, &self.zbuild].into_iter().flatten() {
            if over > 0 && matches!(b.job, ZJob::Build(_)) {
                b.cancel.store(true, AtomicOrdering::Release);
                over -= 1;
            }
        }
    }

    /// One build ahead started where one is due and the builder is free.
    pub(super) fn z_prebuild_step(&mut self) {
        if self.opts.zpages_land_pct == 0 {
            return;
        }
        if self.zbuild.is_none() {
            let next = {
                let _op = self.op();
                self.z_prebuild_next()
            };
            if let Some(seg) = next {
                self.z_start(seg, ZKind::Build, true);
            }
        }
        // The second build ahead, beside a build ahead in the builder's
        // slot and never beside the controller's own job: started into the
        // builder's slot, which `z_start` fills, and moved to its own.
        // Held back while the writer commits with no read between
        // (`Maint::z_loading`): a form file's bytes are the device's to
        // flush at the next commit's sync, whoever wrote them, and two
        // builds at once are twice as many in a commit's way. Not where the
        // one falls behind the landings (`Maint::z_ahead_queue`): what
        // waits leaves the page cache unbuilt, is read back from the device
        // for its build, and is built under the first reads.
        if self.opts.zpages_ahead_builders() >= 2
            && (!self.z_loading || self.z_ahead_queue.get().1)
            && self.zahead.is_none()
            && self.zbuild.as_ref().is_some_and(|b| b.dormant)
            && self.z_build_room()
        {
            let next = {
                let _op = self.op();
                self.z_prebuild_next()
            };
            if let Some(seg) = next {
                let first = self.zbuild.take();
                self.z_start(seg, ZKind::Build, true);
                self.zahead = self.zbuild.take();
                self.zbuild = first;
                if self.zahead.is_some() {
                    zfile::ZEvents::add(&self.shared.z.ahead_paired, 1);
                }
            }
        }
    }

    /// Whether the partitions' files of a store under a cipher come to more
    /// than a percent of its own cache's budget
    /// (`Options::zpages_land_cache_pct`): the builds ahead's other line
    /// there. The files whole, since the cache holds a file it has just
    /// been handed whole, and their lengths and not what the cache holds
    /// at this instant, which is nothing just after it has given a pass's
    /// worth back. Nothing for a plain store. Read under the caller's
    /// tick, with a pin of its own for the segments.
    pub(super) fn z_land_cache_due(&self) -> bool {
        let pct = u128::from(self.opts.zpages_land_cache_pct);
        if pct == 0 {
            return false;
        }
        let Some(cache) = self.shared.pager.as_ref().map(|p| p.budget()) else {
            return false;
        };
        let files = {
            let _op = self.op();
            self.segs()
                .iter()
                .filter(|s| s.level > 0)
                .fold(0u64, |n, s| n.saturating_add(s.file_bytes()))
        };
        u128::from(files) * 100 > u128::from(cache) * pct
    }

    /// The line the builds ahead at landing start past
    /// (`Options::zpages_land_pct`): the raw populations against the
    /// percent of the budget, until the first install, taken at the tick
    /// of a landing or a retire and not with the model once a second, since
    /// an ordered load of five million keys lands a partition every quarter
    /// second and, a second late, its oldest partitions were leaving the
    /// page cache before the builder reached them. A tick whose partitions
    /// are those of the last reading reads the platform's budget a model's
    /// period after it (`zselect::S1_PERIOD`) and not before: a store at
    /// rest ticks ten times a second, and each look read the group's files
    /// for a population that had not moved. An injected budget is read at
    /// every tick, which reads no file.
    pub(super) fn z_land_look(&mut self, now: std::time::Duration) {
        let pct = u128::from(self.opts.zpages_land_pct);
        if pct == 0 || self.zsel.counts().installs > 0 {
            return;
        }
        let (hash, records, names) = {
            let _op = self.op();
            self.segs().iter().filter(|s| s.level > 0).fold(
                (0u64, 0u64, 0xcbf2_9ce4_8422_2325u64),
                |(h, r, n), s| {
                    let (sh, sr) = s.foot();
                    let n = s
                        .name
                        .bytes()
                        .chain([0])
                        .fold(n, |n, b| (n ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
                    (h.saturating_add(sh), r.saturating_add(sr), n)
                },
            )
        };
        let injected = self.opts.inject().and_then(|i| i.budget());
        if injected.is_none() {
            let moved = self.z_land_names != Some(names);
            let due = self
                .z_land_read
                .is_none_or(|t| now.saturating_sub(t) >= zselect::S1_PERIOD);
            if !moved && !due {
                return;
            }
            self.z_land_names = Some(names);
            self.z_land_read = Some(now);
            zfile::ZEvents::add(&self.shared.z.land_budget_reads, 1);
        }
        let Some(budget) = injected.or_else(|| self.shared.budget(&self.opts).map(|b| b.budget))
        else {
            self.z_land_due = false;
            return;
        };
        let raw = hash.saturating_add(records);
        self.z_land_due =
            u128::from(raw) * 100 > u128::from(budget) * pct || self.z_land_cache_due();
        self.z_past_budget = raw > budget;
        // Past the budget by a few percent the raw form still holds nearly
        // all of itself, and a store of three million keys under 640 MiB
        // sat there after its load, the model reading a few faults in a
        // hundred reads: the builds ahead swapped a quarter of its records
        // out and its read pass ran ten times longer. The line is the
        // selector's own to enter, by the model's prediction alone.
        let phi_raw = zselect::model_raw(budget, hash, records);
        self.z_land_past = phi_raw >= self.zsel.theta_enter(zselect::Class::Read);
        // The model is read at the tick the prediction first reaches the
        // line to suspect, not at the next second's reading, where the
        // selector suspects on that one reading
        // (`Options::zpages_suspect_at_crossing`).
        let sus = phi_raw >= self.zsel.theta_sus(zselect::Class::Read);
        if sus && !self.z_land_sus && self.opts.zpages_suspect_at_crossing() {
            self.z_last_s1 = None;
        }
        self.z_land_sus = sus;
        if self.z_land_past && !self.z_crossed {
            self.z_crossed = true;
            self.z_cross();
            self.z_ask_pending = Some(AskedInto::ColdRoom);
        }
    }

    /// The store's first look past the selector's line to enter under the
    /// builds at landing (`z_land_past`):
    /// every partition built ahead while the store was under it -- its records kept, its form
    /// file dropped as it was written -- turned into what a build past the
    /// budget leaves, its records dropped and its form file asked back
    /// (`zfile::swap_ahead`), so that the records the page cache gives up
    /// next are not those of the partitions still to be built. A build's
    /// reads keep the records it read the most recently used, and the
    /// kernel evicted the unbuilt partitions' records before them. Once a
    /// store, before any install.
    ///
    /// The kernel reads whatever it is asked for, so what is asked is held to
    /// what the cache can hold (`AskRoom`): the form files on disk first,
    /// the budget's margin with it (`zselect::Budget::cold_room`), the raw
    /// pages of the partitions without one in what those leave of the
    /// budget, and one partition where the room is under any. Past it the
    /// records of a partition
    /// with a form file are dropped as the others' are, and its file is left
    /// to the reads.
    pub(super) fn z_cross(&self) {
        let mut room = AskRoom::new(self.z_cold_room());
        let (mut n, mut asked, mut live) = (0u64, 0u64, 0u64);
        {
            let _op = self.op();
            let (mut forms, mut bare) = (Vec::new(), Vec::new());
            for s in self
                .segs()
                .iter()
                .filter(|s| s.level > 0 && s.z.get().is_none())
            {
                live += 1;
                let Some((id, end)) = Db::name_id(&s.name).zip(Db::name_end_seq(&s.name)) else {
                    continue;
                };
                if Db::z_on_disk(&self.dir, &s.name) {
                    let form = self.dir.join(zfile::zpg_name(id, end));
                    let ask = vault::len(&form).is_ok_and(|len| room.takes_one(len));
                    forms.push((s, form, ask));
                } else {
                    bare.push(s);
                }
            }
            // The records are asked for beside a load that may still be
            // writing: into the budget and none of its margin.
            room.budget = self.z_budget();
            // First the raw pages of the partitions with no form file to
            // ask for, where the cache has let their records go
            // (`Options::zpages_cross_asks_raw`): their reads are the raw
            // form's until the builder reaches them, and a build reads
            // those records whether one is in flight or to come.
            if !self.opts.zpages_cross_asks_raw {
                bare.clear();
            }
            for s in bare {
                let span = s.blob.for_zfile().raw_read_span().map_or(0, |(_, l)| l);
                if s.records_resident() >= HOT_RAW_RESIDENT || !room.takes_one(span) {
                    continue;
                }
                Maint::z_hot_ask(s);
                asked += span;
                zfile::ZEvents::add(&self.shared.z.cross_raw_asks, 1);
                if self.z_trace {
                    eprintln!(
                        "zahead t={:.1} crossed asked raw {} resident {:.3}",
                        self.z_epoch.elapsed().as_secs_f64(),
                        zfile::trace_name(&s.name),
                        s.records_resident()
                    );
                }
            }
            for (s, form, ask) in forms {
                let raw = s.blob.for_zfile();
                let Some((at, len)) = s.records_by_descriptor() else {
                    // A file of a store under a cipher: the same swap in
                    // the kernel's cache of the two envelopes, the
                    // records' ciphertext dropped and the form file's
                    // asked for.
                    if let Some((at, len)) = raw.record_region_place() {
                        use crate::bytes::Bytes as _;
                        raw.source().advise_dontneed_range(at, len);
                        if let Some(z) = ask.then(|| vault::map(&form).ok()).flatten() {
                            asked += z.advise_willneed(0, z.len() as usize) as u64;
                        }
                        n += 1;
                    }
                    continue;
                };
                let Ok(f) = vault::open(self.dir.join(&s.name)) else {
                    continue;
                };
                zfile::drop_records(&f, at, len);
                if ask {
                    asked += zfile::ask_file(&form);
                }
                n += 1;
            }
        }
        zfile::ZEvents::add(&self.shared.z.cross_ask_bytes, asked);
        zfile::ZEvents::add(&self.shared.z.ahead_swapped, n);
        if self.z_trace {
            // What the directory holds beside what the live partitions
            // are named: a form file for a partition no longer live is a
            // build ahead a merge retired.
            let on_disk = vault::names(&self.dir)
                .map(|d| d.iter().filter(|n| n.ends_with(".zpg")).count())
                .unwrap_or(0);
            let live_ids: Vec<String> = {
                let _op = self.op();
                self.segs()
                    .iter()
                    .filter(|s| s.level > 0)
                    .map(|s| Db::name_id(&s.name).unwrap_or(0).to_string())
                    .collect()
            };
            eprintln!(
                "zahead t={:.1} crossed swapped {} of {} live asked_mb {:.1} zpg_on_disk {} live_ids [{}]",
                self.z_epoch.elapsed().as_secs_f64(),
                n,
                live,
                asked as f64 / 1048576.0,
                on_disk,
                live_ids.join(" ")
            );
        }
    }

    /// The interval's census (S2): the slots' census words summed and
    /// differenced against the last tick's, the group's refaults over the
    /// interval, the threads whose windows closed since, and the costs --
    /// the price of a fault as the ratio of the commit-free windows' sums
    /// since the census began, since one preempted window would price it
    /// alone otherwise, and the least CPU an operation took by class and
    /// form. Nothing while the handles run none: the words do not move
    /// and the files are not read.
    pub(super) fn z_census(&mut self, now: std::time::Duration) -> zselect::Census {
        self.shared.z.ticks.fetch_add(1, AtomicOrdering::Relaxed);
        if !self.z_census_on {
            return zselect::Census::default();
        }
        // The table through the shared handle's own clone: `shared` is
        // reached through the deref to the handle, which would hold the
        // whole of `self` for the sums below.
        let shared = self.shared.clone();
        let rd = &shared.readers;
        let sums = ZCensusSums {
            reads: rd.stat(|s| &s.zcreads),
            rflt: rd.stat(|s| &s.zcrflt),
            scans: rd.stat(|s| &s.zcscans),
            sflt: rd.stat(|s| &s.zcsflt),
            fwall: rd.stat(|s| &s.zcfwall),
            fcpu: rd.stat(|s| &s.zcfcpu),
            fflt: rd.stat(|s| &s.zcfflt),
            mixed: rd.stat(|s| &s.zcmixed),
            skeys: rd.stat(|s| &s.zcskeys),
        };
        let last = std::mem::replace(&mut self.z_census_last, sums);
        let d = |a: u64, b: u64| a.saturating_sub(b);
        if d(sums.scans, last.scans) > 0 {
            self.z_scan_len = d(sums.skeys, last.skeys) as f64 / d(sums.scans, last.scans) as f64;
        }
        let mut threads = 0u32;
        for (i, s) in rd.slots.iter().enumerate() {
            if i == self.z_census_slots.len() {
                // A slot of a chunk the table made since the last tick.
                self.z_census_slots.push(0);
            }
            let n = s.zcwindows.load(AtomicOrdering::Relaxed);
            if n != self.z_census_slots[i] {
                threads += 1;
                self.z_census_slots[i] = n;
            }
        }
        let refaults = self.z_refault_delta();
        let least = |pick: fn(&Slot) -> &AtomicU64| -> Option<f64> {
            rd.slots
                .iter()
                .map(|s| f64::from_bits(pick(s).load(AtomicOrdering::Relaxed)))
                .filter(|v| *v > 0.0)
                .fold(None, |m: Option<f64>, v| Some(m.map_or(v, |m| m.min(v))))
        };
        let t_f = (sums.fflt > 0 && sums.fwall > sums.fcpu)
            .then(|| (sums.fwall - sums.fcpu) as f64 * 1e-9 / sums.fflt as f64);
        let costs = zselect::Costs {
            t_f,
            t_hit: least(|s| &s.zchit),
            t_hit_scan: least(|s| &s.zchitscan),
            t_z: least(|s| &s.zcz),
            t_z_scan: least(|s| &s.zczscan),
        };
        let ns = |c: Option<f64>| c.map_or(0, |v| (v * 1e9) as u64);
        for (i, c) in [
            costs.t_f,
            costs.t_hit,
            costs.t_hit_scan,
            costs.t_z,
            costs.t_z_scan,
        ]
        .into_iter()
        .enumerate()
        {
            self.shared.z.census_costs[i].store(ns(c), AtomicOrdering::Relaxed);
        }
        let _ = now;
        zselect::Census {
            reads: zselect::Window {
                ops: d(sums.reads, last.reads),
                faults: d(sums.rflt, last.rflt),
            },
            scans: zselect::Window {
                ops: d(sums.scans, last.scans),
                faults: d(sums.sflt, last.sflt),
            },
            mixed: d(sums.mixed, last.mixed),
            refaults,
            threads,
            costs,
        }
    }

    /// Once a second (`second_look`), whether the store is short of memory
    /// (`Options::forms_fit_when_short`): its partitions' raw bytes, the
    /// hash slots and records a read touches, over the budget the memory
    /// available leaves (`z_budget`). A budget that cannot be read is not
    /// short. The first look that finds it short starts the trim thread.
    pub(super) fn short_look(&mut self) {
        let raw = {
            let _op = self.op();
            self.segs()
                .iter()
                .filter(|s| s.level > 0)
                .fold(0u64, |acc, s| {
                    let (h, r) = s.foot();
                    acc.saturating_add(h).saturating_add(r)
                })
        };
        let short = self.z_budget().is_some_and(|budget| raw > budget);
        // The thread before the word, so that a handle that reads the
        // store short and asks for a trim finds a thread to ask.
        if short && self.opts.forms_fit_when_short {
            start_trimmer(&self.shared, &self.opts);
        }
        self.shared
            .forms_short
            .store(short, AtomicOrdering::Release);
    }

    /// Once a second (`second_look`), whether what is resident beyond the
    /// allocator's use may have come to a stride past what the last trim
    /// left (`Trim::worth`): one read of the kernel's and no lock of the
    /// allocator's, and only where it says so the trim thread, started by
    /// the first such look, walks the allocator to know. A store that stood
    /// since the look before, with no commit and no cache grown or shrunk,
    /// has nothing about to take the memory again (`TrimFor::Quiet`), and
    /// the loop does not sleep for good before one look has found it so
    /// (`clock_due`). At most once a period: a loop that looks again at the
    /// floor calls it each turn, as one that handles left something to look
    /// at does until the period is up (`fall_asleep`). And only for a store
    /// that held a stride since its last trim (`Shared::own_bytes`): the
    /// walk and the trim take the lock of every arena, for as long as what
    /// the whole program has free in it takes, and a smaller store has left
    /// it nothing to give back; or for one whose handles left half a stride
    /// of memos since the last look, which are in no count of what it held.
    pub(super) fn trim_ask(&mut self, now: std::time::Instant) {
        let stride = self.opts.forms_trim_bytes;
        if stride == 0 {
            return;
        }
        if self.trim_last.is_some_and(|t| {
            now.saturating_duration_since(t) < self.shared.second(SHORT_LOOK_PERIOD)
        }) {
            return;
        }
        self.trim_last = Some(now);
        // Taken before the look, so that a handle that goes meanwhile is
        // counted toward the next.
        let left = self.shared.handles_freed.swap(0, AtomicOrdering::SeqCst);
        IdleCounts::add(&self.shared.idle.trim_asks);
        let memos = self.shared.memos_freed.swap(0, AtomicOrdering::Relaxed);
        let memos = {
            let mut trim = self.shared.trim.lock().unwrap_or_else(|e| e.into_inner());
            trim.freed = trim.freed.wrapping_add(memos);
            trim.memos_left()
        };
        if self.shared.own_bytes() < stride && memos < stride.div_ceil(2) {
            self.trim_clock = false;
            return;
        }
        let Some(anon) = heap::resident_anon() else {
            return;
        };
        let cached = self.shared.cached_bytes();
        let stands = {
            let _op = self.op();
            (self.state().gen, self.mem().committed_log(), cached)
        };
        let stood = self.trim_stands.replace(stands) == Some(stands) && left == 0;
        let of = if stood {
            TrimFor::Quiet
        } else {
            TrimFor::Stride
        };
        let trim = {
            let mut trim = self.shared.trim.lock().unwrap_or_else(|e| e.into_inner());
            trim.saw(anon);
            *trim
        };
        self.trim_clock = !stood && trim.could(anon, stride);
        if !trim.worth(anon, cached, stride, of, now) {
            return;
        }
        start_trimmer(&self.shared, &self.opts);
        if of == TrimFor::Quiet {
            self.shared
                .trim_for_quiet
                .store(true, AtomicOrdering::Release);
        }
        self.shared.trim_wanted.store(true, AtomicOrdering::Release);
        IdleCounts::add(&self.shared.idle.trim_wants);
        if let Some(t) = self.shared.trim_thread.get() {
            t.unpark();
        }
    }

    /// The budget the model prices against: the seam's where a test has set
    /// one, else the platform's (`zfile::read_budget`), else none.
    pub(super) fn z_budget(&self) -> Option<u64> {
        self.opts
            .inject()
            .and_then(|i| i.budget())
            .or_else(|| self.shared.budget(&self.opts).map(|b| b.budget))
    }

    /// The room for form files a crossing asks for (`Budget::cold_room`):
    /// the seam's budget and margin where a test has set them.
    fn z_cold_room(&self) -> Option<u64> {
        if let Some((b, i)) = self.opts.inject().and_then(|i| Some((i.budget()?, i))) {
            return Some(b + i.margin());
        }
        self.shared.budget(&self.opts).map(|b| b.cold_room())
    }

    /// What a reading leaves the store (`Db::room_of`), followed where it is
    /// further from what the store is sized by than a thirty-second of that
    /// (`Db::limit_moved`): the store's own structures nobody counts move it
    /// by less at every landing.
    fn limit_note(&self, platform: Option<&zselect::Budget>) {
        let own = self.shared.own().total();
        let Some(limit) = Db::room_of(&self.opts, own, platform) else {
            return;
        };
        let was = self.shared.mem_limit.load(AtomicOrdering::Relaxed);
        if limit.abs_diff(was) <= was / 32 {
            return;
        }
        Db::limit_moved(&self.opts, &self.shared, limit);
    }

    /// The limit's look of a store whose form is not the controller's to
    /// choose, and which has no tick: at a landing, once a second at most
    /// and none in the second after the open's own reading, a reading being
    /// half a dozen small files.
    pub(super) fn limit_look(&mut self) {
        if self.z_auto || self.opts.memory_budget.is_some() {
            return;
        }
        let now = std::time::Instant::now();
        if now.duration_since(self.limit_looked) < zselect::S1_PERIOD {
            return;
        }
        self.limit_looked = now;
        let platform = self.shared.budget_of(&self.opts, zfile::Usage::Read);
        self.limit_note(platform.as_ref());
    }

    /// The model's reading (S1): the cache budget from the injection or the
    /// platform, the group's refaults a second over the tick, and the raw
    /// form's predicted faults a read over the partitions' footprint. None
    /// where the platform gives no budget.
    pub(super) fn z_model(&mut self, now: std::time::Duration) -> Option<zselect::Model> {
        let inject = self.opts.inject().cloned();
        let platform = self.shared.budget_of(&self.opts, zfile::Usage::Read);
        if let Some(b) = &platform {
            self.z_anon_note(b.anon);
        }
        self.limit_note(platform.as_ref());
        self.fill_bounded = self.opts.read_advice == ReadAdvice::Adaptive
            && match inject.as_ref().filter(|i| i.budget().is_some()) {
                Some(i) => i.slack(),
                None => platform.and_then(|b| b.slack()),
            }
            .is_some();
        let budget = inject
            .as_ref()
            .and_then(|i| i.budget())
            .or(platform.map(|b| b.budget))?;
        let refault_rate = match inject.as_ref().and_then(|i| i.refault_rate()) {
            Some(r) => r,
            None => {
                let refaults = platform.and_then(|b| b.refaults);
                let rate = match (refaults, self.z_refaults) {
                    (Some(r), Some((r0, t0))) if now > t0 => {
                        r.saturating_sub(r0) as f64 / (now - t0).as_secs_f64()
                    }
                    _ => 0.0,
                };
                if let Some(r) = refaults {
                    self.z_refaults = Some((r, now));
                }
                rate
            }
        };
        // The populations a read touches, the partitions', and beside
        // them the store's files whole: every segment's two regions and
        // its ordered index, the level-0 pieces' with the partitions'.
        let (hash, records, whole) = {
            let _op = self.op();
            self.segs().iter().fold((0u64, 0u64, 0u64), |(h, r, w), s| {
                let w = w.saturating_add(s.raw_bytes());
                if s.level == 0 {
                    return (h, r, w);
                }
                let (sh, sr) = s.foot();
                (h.saturating_add(sh), r.saturating_add(sr), w)
            })
        };
        self.shared
            .z
            .model_hash
            .store(hash, AtomicOrdering::Relaxed);
        self.shared
            .z
            .model_records
            .store(records, AtomicOrdering::Relaxed);
        self.shared
            .z
            .model_whole
            .store(whole, AtomicOrdering::Relaxed);
        self.z_past_budget = hash.saturating_add(records) > budget;
        // The store whole past the fill share of its budget: the cache then holds more of
        // the store's than the budget leaves it, whatever the model says
        // of the pages a read touches, and the kernel is taking some. Once
        // past, the store is one whose cache the kernel shrinks: a merge
        // that folds the pieces away takes the sum back under the line
        // while the pages it wrote stand in the cache still.
        self.z_past_fill |= whole > zselect::form_fill(budget);
        let (phi_z, phi_z_scan) = match self.z_sample_size {
            Some((w_z, resident, pages_per_key)) => {
                let z = zselect::model_z(budget, resident, w_z);
                (Some(z), Some(z * (self.z_scan_len * pages_per_key + 1.0)))
            }
            None => (None, None),
        };
        Some(zselect::Model {
            phi_raw: zselect::model_raw(budget, hash, records),
            phi_z,
            phi_z_scan,
            refault_rate,
            budget,
        })
    }

    /// A decision published: the gate word last, the phase and the counts
    /// beside it, and a trace line where asked.
    pub(super) fn z_apply(
        &mut self,
        d: &zselect::Decision,
        model: Option<&zselect::Model>,
        input: &zselect::Input,
    ) {
        // The group's refaults are counted from the interval the census
        // begins at, and not from the last one of the stretch before.
        if d.census && !self.z_census_on {
            self.z_census_refaults = None;
        }
        self.z_census_on = d.census;
        let ev = &self.shared.z;
        let was = self.shared.zgate.load();
        self.shared.zgate.store(d.gate);
        // The pool keeps blocks only while the raw form serves, and gives
        // back what it holds as the gate leaves it (`blocks::BlockPool`).
        if let Some(pool) = &self.shared.block_pool {
            pool.set_on(d.gate == zselect::GATE_RAW);
        }
        // The raw pages of every partition the form now serves, where the
        // attaches left them for the reads the gate kept raw (`z_drop_now`).
        if was != zselect::GATE_Z && d.gate == zselect::GATE_Z && self.opts.zpages_drop_raw {
            let segs: Vec<std::sync::Arc<Seg>> = {
                let _op = self.op();
                self.segs()
                    .iter()
                    .filter(|s| s.level > 0 && s.z.get().is_some())
                    .cloned()
                    .collect()
            };
            for seg in &segs {
                seg.drop_raw_pages(&self.dir, ev);
            }
            zfile::ZEvents::add(&ev.raw_dropped_at_install, segs.len() as u64);
        }
        ev.phase
            .store(u64::from(d.phase.code()), AtomicOrdering::Relaxed);
        ev.census
            .store(u64::from(d.census), AtomicOrdering::Relaxed);
        let c = self.zsel.counts();
        ev.sel_steps.store(c.steps, AtomicOrdering::Relaxed);
        ev.sel_s1.store(c.s1_ticks, AtomicOrdering::Relaxed);
        ev.sel_switches.store(c.switches, AtomicOrdering::Relaxed);
        ev.sel_trials.store(c.trials, AtomicOrdering::Relaxed);
        ev.sel_trials_back
            .store(c.trials_back, AtomicOrdering::Relaxed);
        ev.sel_mixed.store(c.mixed_windows, AtomicOrdering::Relaxed);
        ev.sel_threads
            .store(u64::from(self.zsel.threads()), AtomicOrdering::Relaxed);
        let m = self.zsel.measured();
        let ns = |c: Option<f64>| c.map_or(0, |v| (v * 1e9) as u64);
        for (i, c) in [m.t_f, m.t_hit, m.t_hit_scan, m.t_z, m.t_z_scan]
            .into_iter()
            .enumerate()
        {
            ev.sel_costs[i].store(ns(c), AtomicOrdering::Relaxed);
        }
        ev.sel_samples
            .store(c.samples_wanted, AtomicOrdering::Relaxed);
        ev.sel_builds.store(c.builds, AtomicOrdering::Relaxed);
        ev.sel_installs.store(c.installs, AtomicOrdering::Relaxed);
        ev.sel_cancelled
            .store(c.build_cancelled, AtomicOrdering::Relaxed);
        ev.sel_suspended
            .store(c.build_suspended, AtomicOrdering::Relaxed);
        for (i, n) in c.exits.into_iter().enumerate() {
            ev.sel_exits[i].store(n, AtomicOrdering::Relaxed);
        }
        ev.sel_retired.store(c.retired, AtomicOrdering::Relaxed);
        ev.sel_excess_ns
            .store(ns(Some(self.zsel.excess())), AtomicOrdering::Relaxed);
        // The last reading's price, kept past the install that forgets it:
        // a reading from the files on disk is bought in the step after it
        // lands, and a count read between steps saw none.
        let c_build = self.zsel.c_build();
        if c_build > 0.0 {
            ev.sel_c_build_ns
                .store(ns(Some(c_build)), AtomicOrdering::Relaxed);
        }
        // Once a second, at an event, and at every interval with operations
        // while a build runs, since the vanish rule reads those.
        let ops = input
            .census
            .reads
            .ops
            .saturating_add(input.census.scans.ops);
        if self.z_trace
            && (model.is_some()
                || d.event.is_some()
                || d.phase == zselect::Phase::Suspect
                || (d.phase == zselect::Phase::Building && ops > 0))
        {
            let (saving, vanished) = self.zsel.evidence_state();
            let buy = self.zsel.buy_state(input.now);
            eprintln!(
                "zselect t={:.2} {:?} gate {} census {} build {} sample {} event {:?} rewriting {} ops {} model {:?} e2 {:?} costs {:?} win r {}/{} s {}/{} refaults {:?} saving {:?} vanished {} theta {:.4}/{:.4} foot {}/{} gen {:x} inflight {}{} buy {:?}",
                self.z_epoch.elapsed().as_secs_f64(),
                d.phase,
                d.gate,
                d.census,
                d.build,
                d.sample,
                d.event,
                input.rewriting,
                ops,
                model,
                self.zsel.e2_state(),
                m,
                input.census.reads.ops,
                input.census.reads.faults,
                input.census.scans.ops,
                input.census.scans.faults,
                input.census.refaults,
                saving,
                vanished,
                self.zsel.theta_enter(zselect::Class::Read),
                self.zsel.theta_sus(zselect::Class::Read),
                ev.model_hash.load(AtomicOrdering::Relaxed),
                ev.model_records.load(AtomicOrdering::Relaxed),
                input.generation,
                u8::from(!self.compacting.is_empty()),
                self.sealing.len(),
                buy,
            );
        }
    }

    /// Whether the form has anything left to do: a build in flight, or a
    /// partition due one.
    pub(super) fn z_pending(&self) -> bool {
        if self.zbuild.is_some() || self.zahead.is_some() {
            return true;
        }
        let _op = self.op();
        self.z_next().is_some()
    }

    /// The first live partition due a job, and which: not an input of a
    /// merge in flight, which retires it. Where resident records count as
    /// covering a partition (`Options::zpages_cover_resident`), a build
    /// before any warm: the install comes before every partition has its
    /// file, and in key order the warms of the files attached took the
    /// builder for three seconds while the drain's last two partitions
    /// waited for their builds, into the next mix at ten million keys under
    /// 1.25 GiB. Read under the caller's pin.
    pub(super) fn z_next(&self) -> Option<(std::sync::Arc<Seg>, ZKind)> {
        if self.opts.zpages_cover_resident() {
            if let Some(next) = self.z_next_where(|k| k != ZKind::Warm) {
                return Some(next);
            }
        }
        self.z_next_where(|_| true)
    }

    /// `z_next` over the jobs `take` admits.
    pub(super) fn z_next_where(
        &self,
        take: impl Fn(ZKind) -> bool,
    ) -> Option<(std::sync::Arc<Seg>, ZKind)> {
        let in_flight = self.in_flight_inputs();
        for s in self.segs().iter().filter(|s| s.level > 0) {
            // A build reads the file by its name, which is not to be read
            // before its sync has answered (`Options::drain_lands_copied`).
            if in_flight.has(&s.name)
                || self.z_ahead_holds(&s.name)
                || self.z_finishing(&s.name)
                || s.copied()
            {
                continue;
            }
            let why = s.z_declined.load(AtomicOrdering::Relaxed);
            let kind = match s.z.get() {
                Some(z) if z.damaged() && (self.z_settling || self.z_want_build) => ZKind::Rebuild,
                Some(z)
                    if !z.damaged()
                        && self.opts.zpages_warm
                        && !s.z_warmed.load(AtomicOrdering::Relaxed) =>
                {
                    ZKind::Warm
                }
                Some(_) => continue,
                None if why == 0 || why == zfile::DECLINED_REFUSED => ZKind::Build,
                None if why == zfile::DECLINED_FAILED
                    && (self.z_settling || self.z_want_build)
                    && s.z_retry_due() =>
                {
                    ZKind::Retry
                }
                None => continue,
            };
            if !take(kind) {
                continue;
            }
            return Some((s.clone(), kind));
        }
        None
    }

    /// The coding check a build makes of a form file built ahead -- a file
    /// in the coding the selector's pick refused is given a dead name,
    /// unlinked at the idle tick, and built again -- then the attach of the
    /// file on disk: whether it attached. Not for a re-code, whose file
    /// under the name is the one it replaces.
    pub(super) fn z_attach_on_disk(
        &mut self,
        seg: &std::sync::Arc<Seg>,
        id: u64,
        end: u64,
        dormant: bool,
        refused: bool,
    ) -> bool {
        self.z_take_finish_codings();
        let shared = self.shared.clone();
        let ev = &shared.z;
        let name = zfile::zpg_name(id, end);
        // The word a build of this process left for the file it named, the
        // file this attach installs where its trailer is that word's.
        let seal = shared
            .z_left_seals
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&name);
        // What the build at the output's finish said of the stride form,
        // the segment's to keep now that it is live (`Seg::z_stride_no`).
        if let Some(code) = self.z_finish_stride.remove(&name) {
            seg.z_stride_no.store(code, AtomicOrdering::Relaxed);
        }
        if !dormant {
            let want = self.z_coding_pick.map(|c| c == zselect::Coding::RawTails);
            if let (Some(want), Some(&built)) = (want, self.z_ahead_coding.get(&name)) {
                // A build ahead cancelled or failed left no file to give.
                if built != want && Db::z_on_disk(&self.dir, &seg.name) {
                    match z_dead_rename(&shared, &self.dir, seg) {
                        Some(dead) => self.spares.push(dead),
                        None => self.unlink_retired(self.dir.join(&name)),
                    }
                    zfile::ZEvents::add(&ev.ahead_recoded, 1);
                }
                self.z_ahead_coding.remove(&name);
            }
        }
        !refused
            && Db::z_attach(
                &self.dir,
                seg,
                Db::z_advise(&self.opts),
                self.opts.zpages_memo,
                self.opts.zpages_scan_prefetch,
                ZAttachLines {
                    drop_raw: z_drop_now(&self.opts, &self.shared),
                    time_decodes: self.opts.z_times_decodes(),
                },
                &self.opts.z_stride_attach_sealed(seal),
                ev,
            )
    }

    /// `seg`'s build started on the builder's thread, or the segment given
    /// its reason without one: a file already under the form file's name that
    /// checks out is attached and nothing is built; a form file out of
    /// service is retired first and, past `ZREBUILDS`, the partition is
    /// declined. The segment's file is opened here and handed over, so a
    /// promotion's unlink of its old name between now and the build's open
    /// does not fail the build.
    pub(super) fn z_start(&mut self, seg: std::sync::Arc<Seg>, kind: ZKind, dormant: bool) {
        debug_assert!(!seg.copied(), "a form built from a file its sync is owed");
        let shared = self.shared.clone();
        let ev = &shared.z;
        let (Some(id), Some(end)) = (Db::name_id(&seg.name), Db::name_end_seq(&seg.name)) else {
            return;
        };
        if kind == ZKind::Warm {
            self.z_warm(seg, id, end);
            return;
        }
        // Left where the memory has no room for its file (`z_build_room`): a
        // first build once a file on disk has been asked for, below, and
        // the others before anything of the partition's is touched.
        let room = self.z_build_room();
        if !room && kind != ZKind::Build {
            return;
        }
        let retry_ms = self.opts.zpages_retry_ms();
        match kind {
            ZKind::Rebuild => {
                if let Some(dead) = z_retire_cell(&shared, &self.dir, &seg) {
                    self.spares.push(dead);
                }
                if seg.z_rebuilds.load(AtomicOrdering::Relaxed) >= zfile::ZREBUILDS {
                    zfile::ZEvents::add(&ev.declined_damage, 1);
                    seg.z_declined
                        .store(zfile::DECLINED_DAMAGE, AtomicOrdering::Relaxed);
                    return;
                }
                seg.z_rebuilds.fetch_add(1, AtomicOrdering::Relaxed);
                zfile::ZEvents::add(&ev.rebuilds, 1);
            }
            ZKind::Retry => zfile::ZEvents::add(&ev.build_retries, 1),
            ZKind::Build | ZKind::Warm | ZKind::Convert => {}
        }
        let refused = seg.z_declined.load(AtomicOrdering::Relaxed) == zfile::DECLINED_REFUSED;
        // A conversion re-codes the served partition into the other form:
        // the partition is served by the file under the name, which is the
        // one being replaced.
        let convert = kind == ZKind::Convert;
        if !convert && self.z_attach_on_disk(&seg, id, end, dormant, refused) {
            return;
        }
        if !room {
            return;
        }
        // Read again, since the attach just asked may be the one that
        // refused the file: the build that declines removes it.
        let refused = seg.z_declined.load(AtomicOrdering::Relaxed) == zfile::DECLINED_REFUSED;
        let failed = |why: u8| {
            if convert {
                // The partition is served as it was.
                zfile::ZEvents::add(&ev.recode_failed, 1);
                return;
            }
            zfile::ZEvents::add(&ev.build_failed, 1);
            seg.z_declined.store(why, AtomicOrdering::Relaxed);
            seg.z_schedule_retry(retry_ms);
        };
        let seg_path = self.dir.join(&seg.name);
        let file = match zfile::open_seg(&seg_path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // Retired since it was listed: outrun, not failed.
                zfile::ZEvents::add(&ev.build_orphaned, 1);
                seg.z_declined
                    .store(zfile::DECLINED_FAILED, AtomicOrdering::Relaxed);
                return;
            }
            Err(_) => {
                failed(zfile::DECLINED_FAILED);
                return;
            }
        };
        // One builder of a form file at a time: its temporary name, and under
        // a cipher its envelope's, are made of the file's name alone.
        debug_assert!(
            !(self.z_builder_holds(&seg.name)
                || self.z_ahead_holds(&seg.name)
                || self.z_finishing(&seg.name)),
            "a second build of a form file"
        );
        let out = self.dir.join(zfile::zpg_name(id, end));
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        // A build ahead leaves the raw form's cache as it found it while
        // the raw form fits its budget: the records it reads stay, since
        // the reads still want them, and its own pages go once written,
        // since nothing reads them before a buy and a store that fits wants
        // that cache for its raw form -- with both as a bought build has
        // them, a store of three million keys under 640 MiB that fits read
        // at a twelfth of its rate after builds ahead it never bought. Past
        // the selector's line to enter (`z_land_past`) the records behind
        // the build go as a bought build's do, so that the records of the
        // partitions still to be built stay.
        let past = if self.opts.zpages_land_pct > 0 {
            self.z_land_past
        } else {
            self.z_past_budget
        };
        let mut plan = zfile::BuildPlan::new(
            self.opts.zpages_min_bytes(),
            self.opts.zpages_drop_behind && (!dormant || past),
        );
        plan.verify = seg.build_verify(&self.shared.store_checks);
        // A conversion's file goes the same way where the option says
        // (`Options::zpages_convert_drops_output`), and is asked back
        // where it is taken in: the pages a write leaves in the cache
        // carry buffer heads, and the pages a read brings carry none.
        plan.drop_output = (dormant && !past) || (convert && self.opts.zpages_convert_drops_output);
        // A conversion's ask is the reads' own, made by a look that priced
        // them: it takes a run with gaps now and leaves nothing for later,
        // or the partition it was left for would be left again at every
        // look.
        (plan.stride_sparse, plan.stride_sparse_later) = if convert {
            (self.opts.zpages_stride_sparse, false)
        } else {
            self.z_sparse_now()
        };
        plan.ahead = ZBUILD_AHEAD;
        plan.group_bytes = zpages::ZGROUP_BYTES;
        // The coding: the selector's pick where it chooses one, taken
        // again against the
        // partitions as they stand (`Maint::z_repick`), else the options'.
        self.z_repick();
        let stride_served = convert && seg.z.get().is_some_and(|z| z.is_stride());
        // Nothing serves it any more: nothing to convert.
        if convert && seg.z.get().is_none() {
            return;
        }
        // A conversion out of the stride form builds the block body a build
        // of the partition's own would; into it the body is the stride
        // form's and no coding is read.
        let (coding, raw_tails) = match self.z_coding_pick {
            Some(zselect::Coding::RawTails) => (zpages::ZCODING_RECORD, true),
            Some(zselect::Coding::Block) => (zpages::ZCODING_BLOCK, false),
            None => (self.opts.z_coding(), self.opts.zpages_raw_tails),
        };
        plan.coding = coding;
        plan.raw_tails = raw_tails;
        if dormant {
            self.z_ahead_coding
                .insert(zfile::zpg_name(id, end), z_coded_record(&plan));
        }
        plan.parse = true;
        plan.parse_chains = ZPARSE_CHAINS;
        plan.own_decode = true;
        // A partition's own build -- its first, a retry, a rebuild, a build
        // ahead -- asks what the options ask of the stride form.
        // A conversion asks for the form its partition is not served in:
        // the stride form alone of a block file's, so that a partition the
        // form declines serves on as it was, and nothing of a stride file's.
        plan.stride = if convert && !stride_served {
            zfile::StrideAsk::Only
        } else if convert {
            zfile::StrideAsk::No
        } else {
            self.z_stride_ask_now()
        };
        if raw_tails && plan.stride != zfile::StrideAsk::Only {
            zfile::ZEvents::add(&ev.builds_raw_tails, 1);
        }
        plan.cancel = Some(cancel.clone());
        plan.hold = Some(shared.zbuild_hold.clone());
        plan.life = Some(shared.life.clone());
        plan.inject = self.opts.inject().cloned();
        let fail = shared.fail_zbuild.swap(false, AtomicOrdering::AcqRel);
        let hold = shared.zbuild_hold.clone();
        let cancelled = cancel.clone();
        let wake = self.wake.clone();
        // Counted started before the thread exists: counted after the
        // spawn, a wait for every build to be collected returned between
        // the thread's first write and the count, and a test read the
        // temp name as a build nobody had started.
        zfile::ZEvents::add(&ev.build_starts, 1);
        let io_ev = shared.clone();
        let low_io = self.opts.zpages_build_low_io();
        let builder = thread_named("supdb-zbuild");
        let spawned = shared.life.clone().thread(builder, move || {
            // Counted before the wake, so that a turn the wake brings finds the
            // job ended (`ZCounts::job_ends`).
            let _end = ZJobEnd {
                shared: io_ev.clone(),
                wake,
            };
            #[cfg(test)]
            _end.panics(1);
            // Derived data, built when the store is short of memory
            // and the readers are faulting: the device's queue after
            // the store's other threads, at the lowest best-effort
            // level and not in the idle class, and the core in the
            // store's own class. The builder takes what every thread of
            // the store waits on -- the map lock of the process at each
            // mapping, a store's table of files in one data file, a
            // cache's hold under a cipher -- and a thread of the idle
            // class holding one runs only when nothing else wants its
            // core: a builder off its core beside four busy threads
            // held the cipher's evictor 120 to 400 ms. Under debug
            // assertions the locks refuse a thread of that class
            // (`onefile::idle_class_refused`). The class and level the
            // kernel reports are counted.
            low_background(low_io, &io_ev.z.build_io_class, &io_ev.z.build_io_level);
            io_ev
                .z
                .build_cpu_idle
                .store(u64::from(cpu_class_idle()), AtomicOrdering::Relaxed);
            let go = Some(&*cancelled);
            let r = if zbuild_hold_wait_unless(&hold, ZHOLD_START, Some(&io_ev.life), go) {
                Ok(zfile::Outcome::Cancelled)
            } else if fail {
                Err(err("the form file's build was made to fail"))
            } else {
                zfile::build_file(file, &seg_path, &out, id, end, &plan)
            };
            zbuild_hold_wait(&hold, ZHOLD_END, Some(&io_ev.life));
            r
        });
        match spawned {
            Ok(handle) => {
                self.zbuild = Some(ZBuild {
                    seg,
                    job: ZJob::Build(handle),
                    started: std::time::Instant::now(),
                    cancel,
                    refused,
                    dormant,
                    convert,
                });
            }
            Err(_) => {
                failed(zfile::DECLINED_FAILED);
                zfile::ZEvents::add(&ev.job_ends, 1);
                zfile::ZEvents::add(&ev.build_collected, 1);
            }
        }
    }

    /// A finished build taken in: its form file attached to the target as it
    /// stands -- the same segment, or a promotion's re-open over the same
    /// bytes, which keeps the two fields the form file is named by -- or,
    /// the target gone with a merge's landing, its file given a dead name
    /// for the idle tick to unlink and counted an orphan.
    pub(super) fn z_collect(&mut self, b: ZBuild) {
        let shared = self.shared.clone();
        let ev = &shared.z;
        let ZBuild {
            seg,
            job,
            started,
            refused,
            dormant,
            convert,
            ..
        } = b;
        let handle = match job {
            ZJob::Build(h) => h,
            ZJob::Warm(h) => {
                // A warm that could not open its file -- retired meanwhile
                // -- warmed nothing, and is nobody's failure.
                if let Ok(Ok(w)) = self.r.unlent(|| thread_joined("joins a warm", h)) {
                    ev.warmed(&w);
                }
                zfile::ZEvents::add(&ev.warm_collected, 1);
                return;
            }
        };
        // The build counted collected on the way out, whichever way that
        // is, after everything it took in: a wait that reads the count reads
        // a build whose outcome has landed (`ZCounts::build_collected`).
        struct Collected<'a>(&'a AtomicU64);
        impl Drop for Collected<'_> {
            fn drop(&mut self) {
                zfile::ZEvents::add(self.0, 1);
            }
        }
        let _collected = Collected(&ev.build_collected);
        // A turn takes in a build that has ended, and the join returns at
        // once. The sweep at the end of a settle of the form takes in a
        // build still in flight -- inline, the conversion that settle has
        // just started for a test's request (`Db::zpages_settle`) --
        // and waits here for its length under the segment work's pin, so
        // the wait says it holds nothing: pinned and silent, it holds the
        // evictor of a store under a cipher for as long.
        let outcome = self
            .r
            .unlent(|| thread_joined("joins a form's build", handle))
            .unwrap_or_else(|_| Err(internal("the form file's build panicked")));
        // A build's own wall, CPU and major faults beside the time from its
        // spawn to this collect, and the time since the last collect: what
        // a controller's build from the buy to the install is made of.
        if self.z_trace {
            let gap = self.z_last_collect.map_or(0.0, |t| {
                started.saturating_duration_since(t).as_secs_f64() * 1e3
            });
            match &outcome {
                Ok(zfile::Outcome::Built(b)) => eprintln!(
                    "zbuild t={:.1} {}{} wall_ms {:.0} cpu_ms {:.0} majflt {} file_mb {:.1} asked_mb {:.1} sync_ms {:.1} collect_ms {:.0} gap_ms {:.0}",
                    self.z_epoch.elapsed().as_secs_f64(),
                    zfile::trace_name(&seg.name),
                    if dormant { " ahead" } else { "" },
                    b.wall_us as f64 / 1e3,
                    b.cpu_us as f64 / 1e3,
                    b.majflt,
                    b.file_bytes as f64 / 1e6,
                    b.asked as f64 / 1e6,
                    b.sync_us as f64 / 1e3,
                    started.elapsed().as_secs_f64() * 1e3,
                    gap,
                ),
                other => eprintln!(
                    "zbuild t={:.1} {} {} collect_ms {:.0}",
                    self.z_epoch.elapsed().as_secs_f64(),
                    zfile::trace_name(&seg.name),
                    match other {
                        Ok(zfile::Outcome::Cancelled) => "cancelled",
                        Ok(zfile::Outcome::Declined(_)) => "declined",
                        Ok(zfile::Outcome::NotStride(_)) => "not stride",
                        Ok(zfile::Outcome::Built(_)) => "built",
                        Err(_) => "failed",
                    },
                    started.elapsed().as_secs_f64() * 1e3,
                ),
            }
        }
        self.z_last_collect = Some(std::time::Instant::now());
        let (Some(id), Some(end)) = (Db::name_id(&seg.name), Db::name_end_seq(&seg.name)) else {
            return;
        };
        let retry_ms = self.opts.zpages_retry_ms();
        let out = self.dir.join(zfile::zpg_name(id, end));
        let live: Option<std::sync::Arc<Seg>> = self
            .segs()
            .iter()
            .find(|s| zfile::zpg_fields(&s.name) == Some((id, end)))
            .cloned();
        let failed = |why: u8| {
            if convert {
                // The partition is served as it was.
                zfile::ZEvents::add(&ev.recode_failed, 1);
                return;
            }
            zfile::ZEvents::add(&ev.build_failed, 1);
            seg.z_declined.store(why, AtomicOrdering::Relaxed);
            seg.z_schedule_retry(retry_ms);
        };
        if let Ok(o) = &outcome {
            o.note_stride(&seg.z_stride_no);
            // A conversion's partition may be a promotion's re-open of the
            // segment the build began on, and the look that would ask again
            // reads the live one's reason.
            if let Some(target) = live.as_ref().filter(|_| convert) {
                o.note_stride(&target.z_stride_no);
            }
        }
        // The record of the codings took the plan's for a build ahead at
        // its plan (`z_coded_record`), before the body was known: a stride
        // file is on no record (`z_coded_entry`).
        if let Ok(zfile::Outcome::Built(b)) = &outcome {
            if !convert {
                self.z_report.spent += std::time::Duration::from_micros(b.wall_us);
            }
            if b.coding != zfile::FileCoding::Stride && !convert {
                let seg = live.as_ref().unwrap_or(&seg);
                let (block, stride) = self.z_block_built;
                self.z_block_built = (
                    block.saturating_add(b.file_bytes.saturating_add(seg.ord.file_bytes())),
                    stride.saturating_add(self.z_stride_bytes(seg)),
                );
            }
            if !z_on_record(b) {
                self.z_ahead_coding.remove(&zfile::zpg_name(id, end));
            }
        }
        match outcome {
            // A re-code: the new form file attached and swapped into the
            // cell, the old one retired through the epoch -- the build's
            // rename unlinked its name, so there is nothing to rename -- and
            // the raw pages the build read dropped again where the store
            // drops them.
            Ok(zfile::Outcome::Built(built)) if convert && live.is_some() => {
                let target = live.expect("checked");
                // A file its build dropped as it wrote it
                // (`Options::zpages_convert_drops_output`) is asked of the
                // kernel whole before it serves: the attach's mapping is
                // advised random, and the file serves from this turn on.
                if built.dropped {
                    let asked = zfile::ask_file(&out);
                    zfile::ZEvents::add(&ev.dropped_asks, 1);
                    zfile::ZEvents::add(&ev.dropped_ask_bytes, asked);
                    zfile::ZEvents::add(&ev.convert_dropped, 1);
                    if self.z_trace {
                        eprintln!(
                            "zask t={:.1} {} dropped by its conversion, asked_mb {:.1}",
                            self.z_epoch.elapsed().as_secs_f64(),
                            zfile::trace_name(&seg.name),
                            asked as f64 / 1048576.0
                        );
                    }
                }
                match zfile::ZFile::attach(
                    &out,
                    target.blob.for_zfile(),
                    id,
                    end,
                    Db::z_advise(&self.opts),
                    self.opts.zpages_memo,
                    self.opts.zpages_scan_prefetch,
                    true,
                    zpages::FenceSearch::Words,
                    true,
                    &self.opts.z_stride_attach_built(&built),
                ) {
                    Ok(mut side) => {
                        side.time_decodes = self.opts.z_times_decodes();
                        side.own_decoder = true;
                        side.flat_decoder = true;
                        side.flat_slack = true;
                        side.cursor_view = true;
                        side.group_ahead = true;
                        let stride = side.is_stride();
                        let old = target.z.replace(side);
                        if !old.is_null() {
                            z_retire(&shared, &target, old, None);
                        }
                        ev.built(&built);
                        zfile::ZEvents::add(&ev.attached, 1);
                        if stride {
                            zfile::ZEvents::add(&ev.stride_converts, 1);
                        } else {
                            zfile::ZEvents::add(&ev.stride_converts_back, 1);
                        }
                        if z_drop_now(&self.opts, &self.shared) {
                            target.drop_raw_pages(&self.dir, ev);
                        }
                    }
                    Err(_) => {
                        // The reader's own attach refuses what the builder
                        // wrote: the old form file serves on, unlinked, and
                        // the partition is built again at the next open.
                        let _ = vault::remove_file(&out);
                        zfile::ZEvents::add(&ev.recode_failed, 1);
                    }
                }
            }
            Ok(zfile::Outcome::Cancelled) if convert => {
                zfile::ZEvents::add(&ev.build_cancelled, 1);
                zfile::ZEvents::add(&ev.recode_failed, 1);
            }
            // A build's failed sync is the store's to keep, as any failed
            // sync of its files is (`keep_sync_failure`), a conversion's
            // too: the build is counted failed and never tried again,
            // since under a kept failure nothing is, and in a store kept
            // in one file the sync was the data file's.
            Err(e) if self.keep_sync_failure(&e) => {
                if convert {
                    zfile::ZEvents::add(&ev.recode_failed, 1);
                } else {
                    zfile::ZEvents::add(&ev.build_failed, 1);
                    seg.z_declined
                        .store(zfile::DECLINED_FAILED, AtomicOrdering::Relaxed);
                }
                self.z_report.failed += 1;
            }
            Ok(zfile::Outcome::Declined(_)) | Err(_) if convert => {
                zfile::ZEvents::add(&ev.recode_failed, 1);
            }
            // Built ahead and not wanted yet: on disk, dormant, for the
            // attach the controller's build makes when it comes; counted
            // as built here, where its bytes were written.
            Ok(zfile::Outcome::Built(built)) if dormant && !self.z_want_build && live.is_some() => {
                // The word before the counts, as at a finish.
                z_leave_seal(&shared, zfile::zpg_name(id, end), &built);
                ev.built(&built);
                zfile::ZEvents::add(&ev.prebuilt, 1);
                // In flight at the crossing and begun before it: what the
                // crossing did for the files then on disk, done for this
                // one (`Options::zpages_ask_dropped`, `z_cross`).
                if self.opts.zpages_ask_dropped && built.dropped && self.z_crossed {
                    let target = live.as_ref().expect("checked");
                    if let (Some((at, len)), Ok(f)) = (
                        target.records_by_descriptor(),
                        vault::open(self.dir.join(&target.name)),
                    ) {
                        let asked = zfile::swap_ahead(&f, at, len, &out);
                        zfile::ZEvents::add(&ev.dropped_asks, 1);
                        zfile::ZEvents::add(&ev.dropped_ask_bytes, asked);
                        zfile::ZEvents::add(&ev.ahead_swapped, 1);
                    }
                }
                self.z_prebuilt_landed();
            }
            Ok(zfile::Outcome::Built(built)) => match live {
                Some(target) => {
                    // The file's pages asked of the kernel before it
                    // serves, where its build dropped them
                    // (`Options::zpages_ask_dropped`): the attach's mapping
                    // is advised random, and a file with nothing in the
                    // cache came a page a fault under it.
                    if self.opts.zpages_ask_dropped && built.dropped {
                        let asked = zfile::ask_file(&out);
                        zfile::ZEvents::add(&ev.dropped_asks, 1);
                        zfile::ZEvents::add(&ev.dropped_ask_bytes, asked);
                        if self.z_trace {
                            eprintln!(
                                "zask t={:.1} {} dropped by its build, asked_mb {:.1}",
                                self.z_epoch.elapsed().as_secs_f64(),
                                zfile::trace_name(&seg.name),
                                asked as f64 / 1048576.0
                            );
                        }
                    }
                    match zfile::ZFile::attach(
                        &out,
                        target.blob.for_zfile(),
                        id,
                        end,
                        Db::z_advise(&self.opts),
                        self.opts.zpages_memo,
                        self.opts.zpages_scan_prefetch,
                        true,
                        zpages::FenceSearch::Words,
                        true,
                        &self.opts.z_stride_attach_built(&built),
                    ) {
                        Ok(mut side) => {
                            side.time_decodes = self.opts.z_times_decodes();
                            side.own_decoder = true;
                            side.flat_decoder = true;
                            side.flat_slack = true;
                            side.cursor_view = true;
                            side.group_ahead = true;
                            if target.z_install(side) {
                                ev.built(&built);
                                zfile::ZEvents::add(&ev.attached, 1);
                                self.z_report.installed += 1;
                                if z_drop_now(&self.opts, &self.shared) {
                                    target.drop_raw_pages(&self.dir, ev);
                                }
                            }
                        }
                        Err(_) => {
                            // The reader's own attach refuses what the
                            // builder wrote: the build failed.
                            let _ = vault::remove_file(&out);
                            failed(zfile::DECLINED_FAILED);
                        }
                    }
                }
                None => {
                    // Finished after the landing that retired its segment:
                    // a dead name, unlinked at the idle tick.
                    self.z_report.superseded += 1;
                    let n = shared.next_dead.fetch_add(1, AtomicOrdering::Relaxed);
                    let dead = self.dir.join(zfile::zpg_dead_name(n));
                    if vault::rename(&out, &dead).is_ok() {
                        self.spares.push(dead);
                    } else {
                        self.unlink_retired(out);
                    }
                    zfile::ZEvents::add(&ev.build_orphaned, 1);
                }
            },
            Ok(zfile::Outcome::Declined(d)) => {
                ev.declined(d);
                seg.z_declined.store(d.code(), AtomicOrdering::Relaxed);
                if refused {
                    // The file under the name was not this segment's, and
                    // no build is replacing it.
                    let _ = vault::remove_file(&out);
                }
            }
            Ok(zfile::Outcome::Cancelled) => {
                zfile::ZEvents::add(&ev.build_cancelled, 1);
                self.z_report.spent += started.elapsed();
                // By the merge that took its partition (`z_cancel_inputs`),
                // and not by a decision that wants no build: a build
                // wasted, as one that ended past the landing is. One ahead
                // that nothing waited for was no purchase of the
                // controller's.
                if live.is_none() && (!dormant || self.z_want_build) {
                    self.z_report.superseded += 1;
                }
            }
            // The answer to a conversion's ask alone (`StrideAsk::Only`):
            // the reason is noted above, and the form the partition has
            // serves on.
            Ok(zfile::Outcome::NotStride(why)) => ev.stride_declined(why),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                zfile::ZEvents::add(&ev.build_orphaned, 1);
                seg.z_declined
                    .store(zfile::DECLINED_FAILED, AtomicOrdering::Relaxed);
                self.z_report.superseded += 1;
            }
            Err(_) => {
                failed(zfile::DECLINED_FAILED);
                self.z_report.failed += 1;
            }
        }
    }

    /// Whether a warm reads what is cold of a form file: the live files all
    /// together within the page cache (`z_cache_holds`) beside what stands
    /// in it and stays, counted where not. That is what is resident of the
    /// ordered indexes, of level 0 and of the partitions left raw
    /// (`Seg::z_declined`), as a rewarm counts it (`z_rewarm_look`); not of
    /// a partition whose form is still to come, whose records go as it
    /// does. The kernel is asked only where the answer turns on it.
    pub(super) fn z_warm_fits(&self) -> bool {
        let fits = {
            let _op = self.op();
            let sum = |of: &dyn Fn(&Seg) -> u64| {
                self.segs()
                    .iter()
                    .fold(0u64, |n, s| n.saturating_add(of(s)))
            };
            let raw = |s: &Seg| {
                let stays = s.level == 0
                    || (s.z.get().is_none() && s.z_declined.load(AtomicOrdering::Relaxed) != 0);
                let (hash, records) = s.foot();
                if stays {
                    hash.saturating_add(records)
                } else {
                    0
                }
            };
            let forms = sum(&|s| match s.z.get() {
                Some(z) if s.level > 0 => z.file_bytes(),
                _ => 0,
            });
            let holds = |beside: u64| self.z_cache_holds(forms.saturating_add(beside));
            holds(0)
                && (holds(sum(&|s| s.ord.file_bytes().saturating_add(raw(s))))
                    || holds(sum(&|s| {
                        let ord = s.ord.resident_share() * s.ord.file_bytes() as f64;
                        let raw = match raw(s) {
                            0 => 0.0,
                            bytes => s.records_resident() * bytes as f64,
                        };
                        (ord + raw) as u64
                    })))
        };
        if !fits {
            zfile::ZEvents::add(&self.shared.z.warms_unfit, 1);
        }
        fits
    }

    /// `seg`'s form file read into the page cache on a thread of its own at the
    /// lowest best-effort I/O level (`Options::zpages_warm`,
    /// `zfile::warm_file`), once per process: the segment is marked before the
    /// thread starts, so the next turn does not pick it again, and a merge that
    /// retires the partition cancels the job as it cancels a build. Where the
    /// form files cannot all stand in the page cache at once (`z_warm_fits`)
    /// none is read: each would push out one read before it, and the reads
    /// running beside the warm would wait behind the whole of it.
    pub(super) fn z_warm(&mut self, seg: std::sync::Arc<Seg>, id: u64, end: u64) {
        seg.z_warmed.store(true, AtomicOrdering::Relaxed);
        let fits = self.z_warm_fits();
        let path = self.dir.join(zfile::zpg_name(id, end));
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = cancel.clone();
        let wake = self.wake.clone();
        // Counted started before the thread exists, and ended by the thread
        // before its wake, as a build is (`ZCounts::job_ends`).
        zfile::ZEvents::add(&self.shared.z.warm_starts, 1);
        let shared = self.shared.clone();
        let hold = self.shared.zbuild_hold.clone();
        let builder = thread_named("supdb-zwarm");
        let low_io = self.opts.zpages_build_low_io();
        let spawned = self.shared.life.thread(builder, move || {
            // Counted before the wake, so that a turn the wake brings finds the
            // job ended (`ZCounts::job_ends`).
            let _end = ZJobEnd {
                shared: shared.clone(),
                wake,
            };
            #[cfg(test)]
            _end.panics(2);
            // As the builder's: the lowest best-effort level, in the
            // store's own scheduling class (`Maint::z_start`).
            low_background(low_io, &shared.z.warm_io_class, &shared.z.warm_io_level);
            // A test's hold before the warm reads anything; in a store
            // that was crashed the warm ends there, its work undone.
            if zbuild_hold_wait(&hold, ZHOLD_WARM, Some(&shared.life)) {
                Err(err("a warm held in a store that was crashed"))
            } else {
                zfile::warm_file(&path, Some(&flag), fits)
            }
        });
        if spawned.is_err() {
            zfile::ZEvents::add(&self.shared.z.job_ends, 1);
            zfile::ZEvents::add(&self.shared.z.warm_collected, 1);
        }
        if let Ok(handle) = spawned {
            self.zbuild = Some(ZBuild {
                seg,
                job: ZJob::Warm(handle),
                started: std::time::Instant::now(),
                cancel,
                refused: false,
                dormant: false,
                convert: false,
            });
        }
    }

    /// The job in flight cancelled if its target's form file is an input's
    /// among `inputs`, the segments a landing is about to retire, under
    /// whatever name a promotion has given the target since its start;
    /// collected at the next turn.
    pub(super) fn z_cancel_inputs(&self, inputs: &[String]) {
        for b in [&self.zbuild, &self.zahead].into_iter().flatten() {
            if inputs.iter().any(|n| zfile::same_zpg(n, &b.seg.name)) {
                b.cancel.store(true, AtomicOrdering::Release);
            }
        }
    }
}
