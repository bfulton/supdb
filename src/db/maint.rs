//! The segment work: collecting seals, landing them, and planning merges.

use super::*;

/// A spare log file held to about what a log grows to before it is rotated
/// (`Db::rotate_wal_by_size`): one more than twice as long, which a batch
/// far past that size left, is cut to `seal` bytes in whole pages. A
/// recycled file keeps its length and is recycled again, so without the cut
/// the longest log ever written was the store's for the life of the process.
/// A file a small batch carried past the size keeps its length, so that a
/// store of ordinary batches cuts none.
pub(super) fn hold_spare(spare: &Path, seal: u64) -> Result<()> {
    if vault::len(spare)? > seal.saturating_mul(2) {
        vault::open_write(spare)?.set_len(seal.next_multiple_of(zselect::PAGE))?;
    }
    Ok(())
}

/// Whether a seal's segments are partitions, none of them a level-0 piece:
/// what a drain answered ahead of their syncs leaves (`Maint::drain_early`).
fn partitions(names: &[String]) -> bool {
    names.iter().all(|n| n.starts_with("par-"))
}

impl Maint {
    /// What a dead process holds no longer, given up at a crash
    /// (`Db::crash`) with no owner's drop run: this work's description of
    /// the store's directory closed.
    ///
    /// # Safety
    ///
    /// The work is never dropped after this, and nothing of it runs: each
    /// field read here is read once.
    pub(super) unsafe fn give_up_dead(&self) {
        // SAFETY: the caller's.
        unsafe {
            drop(std::ptr::read(&self.dir_held));
        }
    }

    /// The segment work's own thread: every job in the order it came,
    /// then whatever finished meanwhile landed, then asleep until woken.
    /// Whether it ended at the tests' crash, with nothing joined and the
    /// work to be given up as a dead process's (`give_up_dead`).
    pub(super) fn run(&mut self, rx: &std::sync::mpsc::Receiver<MaintJob>) -> bool {
        self.wake = Some(std::thread::current());
        let _ = self.shared.maint_thread.set(std::thread::current());
        self.opened();
        loop {
            self.shared
                .maint_cpu_ns
                .store(thread_cpu_ns(), AtomicOrdering::Relaxed);
            if self.shared.life.dead() {
                // The tests' crash (`Db::crash`): nothing more landed,
                // joined, synced or freed, where the close below does all
                // four, and the thread ends so that the crash can return.
                return true;
            }
            if self.shared.maint_stop.load(AtomicOrdering::Acquire) {
                break;
            }
            match rx.try_recv().map(MaintJob::unless_paused) {
                Ok(None) => continue,
                Ok(Some(job)) => {
                    self.handle(job);
                    continue;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => break,
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
            self.collect();
            self.idle_plan();
            self.shape_if_read(false);
            self.z_step();
            if self.shared.attn_bits.load(AtomicOrdering::Acquire) & ATTN_LAZY != 0 {
                self.key_check_step(KEY_CHECK_STEP);
            }
            self.one_look(false);
            self.second_look(rx);
            self.sweep_spares();
            self.unlink_owed();
            self.run_spare_look();
            // Kept where it fails (`pay_ord`), and told by what comes next.
            if self.ords_look().is_ok_and(|wrote| wrote) {
                continue;
            }
            std::thread::park_timeout(self.poll_floor());
        }
        self.sweep_spares();
        // Closing: whatever was handed over and not landed is joined, as
        // the writer's own drop joined its seal, and landed by no one.
        while let Ok(job) = rx.try_recv() {
            match job {
                MaintJob::Seal(job) => {
                    let _ = job.handle.join();
                }
                MaintJob::Ask(_, reply) => {
                    let _ = reply.send(Err(internal("the store is closing")));
                }
                MaintJob::Plan => {}
                #[cfg(feature = "testing")]
                MaintJob::Pause(..) | MaintJob::Panic => {}
            }
        }
        self.shared
            .maint_cpu_ns
            .store(thread_cpu_ns(), AtomicOrdering::Relaxed);
        self.stop();
        false
    }

    /// What an open owes its store: one of pieces and no partition is shaped
    /// now, and what is due by its deletes is merged once it has been open
    /// for a while (`open_plan`). Where nothing is due nothing is owed: a
    /// store is not at rest while a plan is (`idle_now`).
    pub(super) fn opened(&mut self) {
        self.shape_if_read(true);
        let op = self.op();
        let due = self.opts.compact() && self.opts.merge_chains() && self.range_behind(usize::MAX);
        drop(op);
        self.open_plan =
            due.then(|| std::time::Instant::now() + self.shared.second(OPEN_PLAN_AFTER));
    }

    /// The segment work past a panic of its own thread: nothing is landed,
    /// planned or written for the rest of the open, whose seal queue has
    /// stopped (`Db::go_away`), an ask is refused, and at the close every
    /// thread the work had in flight, and every seal handed since, is
    /// joined. The channel is kept until the writer drops its end, since a
    /// seal in it would be let go with it. Whether it ended at the tests'
    /// crash, as `run` answers.
    #[cold]
    #[inline(never)]
    pub(super) fn end_unwound(&mut self, rx: &std::sync::mpsc::Receiver<MaintJob>) -> bool {
        loop {
            if self.shared.life.dead() {
                return true;
            }
            match rx.try_recv() {
                Ok(MaintJob::Seal(job)) => self.sealing.push_back(job),
                Ok(MaintJob::Ask(_, reply)) => {
                    let _ = reply.send(Err(internal("the store's segment work has stopped")));
                }
                Ok(MaintJob::Plan) => {}
                #[cfg(feature = "testing")]
                Ok(MaintJob::Pause(..) | MaintJob::Panic) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => break,
                // Woken by the writer's sends, its close and a crash.
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    std::thread::park_timeout(IDLE_FOREVER)
                }
            }
        }
        self.join_forms();
        for job in std::mem::take(&mut self.sealing) {
            let _ = job.handle.join();
        }
        // What a merge wrote is left to the open's sweep: the work's own
        // record of what is live is as the panic left it.
        for m in std::mem::take(&mut self.compacting) {
            let _ = m.handle.join();
        }
        self.join_finishes();
        false
    }

    /// One job of the writer's, wherever the loop found it. A merge the job
    /// joined is owed no plan by it.
    pub(super) fn handle(&mut self, job: MaintJob) {
        self.do_job(job);
        self.plan_made();
    }

    fn do_job(&mut self, job: MaintJob) {
        let op = self.op();
        match job {
            MaintJob::Seal(job) => {
                // Landed by `collect` as the seal thread signals its
                // phases, in its turn behind the seals before it, and not
                // joined here: joined, this thread sat in the join for
                // the seal's whole run -- 700 ms at three hundred thousand
                // keys -- and landed nothing else meanwhile, a finished
                // merge and a piece to promote among them.
                self.sealing.push_back(job);
                drop(op);
            }
            MaintJob::Ask(ask, reply) => {
                let drained = matches!(ask, MaintAsk::Drain { .. });
                let out = self.answer(ask);
                // A failed sync or barrier kept here, before this thread
                // writes anything more or the writer reads the answer
                // (`post`).
                if let Err(e) = &out {
                    self.keep_sync_failure(e);
                }
                // Unpinned before the answer goes: the writer's operation
                // ends on the reply and sweeps what the answer's publishes
                // retired, and a slot still pinned here kept those states
                // until the next publish.
                drop(op);
                let _ = reply.send(out);
                // A drain's slot made durable once the writer has its
                // answer, off its wait.
                if let Err(e) = self.sync_owed_slot(true) {
                    self.post(e);
                }
                if drained {
                    self.flush_answered = Some(std::time::Instant::now());
                }
            }
            MaintJob::Plan => {
                self.plan_for_writer();
                drop(op);
            }
            #[cfg(feature = "testing")]
            MaintJob::Pause(..) => unreachable!("taken by the loop, before a pin"),
            #[cfg(feature = "testing")]
            MaintJob::Panic => {
                panic!("a test's panic of the segment work (Db::panic_segment_work)")
            }
        }
    }

    /// The builds at the merges' finishes and the crossing's rewarm waited
    /// out, holding nothing the cache may be asked for (`Reader::unlent`):
    /// a build reads its segment through the cache and rests for it to be
    /// given back, which is a wait for this thread's pin.
    ///
    /// Inline, the look alone where neither is there.
    #[inline(always)]
    pub(super) fn join_z_finishes(&mut self) {
        if self.shared.z_finish_live.load(AtomicOrdering::Acquire) != 0 || self.z_rewarm.is_some() {
            self.join_z_finishes_slow();
        }
    }

    #[cold]
    #[inline(never)]
    fn join_z_finishes_slow(&mut self) {
        let rewarm = self.z_rewarm.take();
        self.r.unlent(|| {
            z_finish_wait(&self.shared);
            if let Some(h) = rewarm {
                let _ = thread_joined("joins a rewarm", h);
            }
        });
    }

    /// What the writer waits for; see `MaintAsk`.
    pub(super) fn answer(&mut self, ask: MaintAsk) -> Result<()> {
        match ask {
            MaintAsk::Drain { early } => {
                if early && self.drain_early()? {
                    self.shared.drain_steps.stamp(12);
                    SealCounts::add(&self.shared.seal_counts.drains_early, 1);
                    return Ok(());
                }
                self.join_seal(true)?;
                self.waited_for = self.opts.compact() && self.opts.partition_on_flush;
                self.flush_waits = self.waited_for;
                let out = self.drain();
                (self.waited_for, self.flush_waits) = (false, false);
                self.shared.drain_steps.stamp(12);
                out
            }
            // And the ordered indexes owed of what landed, whatever a landing
            // met: the ask is made ahead of a step that needs the room they
            // take (`Db::seals_land`).
            MaintAsk::Seals => {
                let landed = self.join_seal(false);
                landed.and(self.pay_ords())
            }
            MaintAsk::Settle => {
                self.join_seal(false)?;
                self.waited_for = true;
                let merged = self.settle_merges();
                self.waited_for = false;
                merged?;
                // Every piece the open left to the reads verified, and the
                // segments returned to the plain mapping
                // (`KeyCheck::AtFirstRead`), while a turn makes progress.
                while self.shared.attn_bits.load(AtomicOrdering::Acquire) & ATTN_LAZY != 0 {
                    if !self.key_check_step(KEY_CHECK_STEP) {
                        break;
                    }
                }
                self.join_z_finishes();
                self.z_join_asks();
                self.z_raw_settle();
                self.sync_owed_slot(true)?;
                self.pay_ords()
            }
            MaintAsk::Checkpoint(dest) => {
                // Every seal landed and durable, and the slot a drain left
                // owed synced: what the state holds is on the device, and
                // nothing lands while this thread links it.
                self.join_seal(false)?;
                self.sync_owed_slot(true)?;
                self.pay_ords()?;
                // The checkpoint's own syncs are of the caller's directory:
                // a failed one lost nothing of the store's and is the
                // checkpoint's answer, once (`vault::unmarked`), where a
                // failed sync above, of the store's own files, is kept.
                self.checkpoint_into(&dest).map_err(vault::unmarked)
            }
            MaintAsk::ZSettle => {
                self.join_seal(false)?;
                self.join_compact()?;
                self.join_z_finishes();
                self.z_join_asks();
                // Every partition given its form file or its reason, one
                // build at a time, with whatever lands meanwhile landed:
                // a merge's outputs are partitions of their own and get
                // theirs in turn, and a merge's inputs are left to it.
                self.z_settling = true;
                // Woken by what it waits for: a seal's end, a merge's, a
                // build's at a merge's finish and the builder's job's, each
                // through the wait it holds a slot of, armed before the
                // turn's look; an unpark wakes the thread whichever slot
                // named it. The ask is the segment work's own thread's
                // alone: inline the writer builds each file itself
                // (`Db::zpages_settle`). Where a seal's, a
                // merge's or the builder's thread has said its end and
                // not yet exited, the landing's floor (`poll_floor`).
                let shared = self.shared.clone();
                let waits = [shared.seal_wakers.enter(), shared.merge_wakers.enter()];
                let (finish, job) = (shared.z_finish_wakers.enter(), shared.z_job_wakers.enter());
                loop {
                    for w in &waits {
                        w.arm();
                    }
                    finish.arm();
                    job.arm();
                    self.collect();
                    self.z_step();
                    let quiet = self.compacting.is_empty() && self.sealing.is_empty();
                    if quiet && !self.z_pending() {
                        break;
                    }
                    if self.shared.maint_stop.load(AtomicOrdering::Acquire) {
                        break;
                    }
                    let floor = self.settle_floor(job.floor());
                    job.count_park();
                    self.r
                        .unlent(|| parked("waits for the work a settle asks for", floor));
                }
                drop((waits, finish, job));
                // Swept here, where nothing is building and nothing starts
                // before the answer, and not by the caller after it, which
                // could meet a build this thread started next in flight
                // (`Maint::z_sweep_settled`).
                let swept = if self.shared.maint_stop.load(AtomicOrdering::Acquire) {
                    Ok(())
                } else {
                    self.z_sweep_settled()
                };
                self.z_settling = false;
                swept?;
                self.sync_owed_slot(true)
            }
        }
    }

    /// Whatever finished, landed: a seal's phase as its thread signals it,
    /// a merge. On the thread of its own, nothing else
    /// would; inline, the next seal or the commit that finds a seal
    /// finished does the same through `Db::commit`.
    pub(super) fn collect(&mut self) {
        let (readable, sealed) = self.seal_phases_due();
        let merged = self.merge_finished();
        if !(readable || sealed || merged) {
            return;
        }
        // A test's hold, asked where the landings' syscalls follow.
        if readable && self.shared.seal_hold.load(AtomicOrdering::Relaxed) & SEAL_HOLD_READABLE != 0
        {
            SealCounts::add(&self.shared.seal_counts.readable_held, 1);
            return;
        }
        let mut op = self.op();
        self.collecting = true;
        self.landed_unasked = true;
        let mut done = loop {
            match self.collect_seal() {
                Ok(true) => {
                    drop(op);
                    op = self.op();
                }
                r => break r.map(|_| ()),
            }
        };
        if done.is_err() {
            seal_hold_wait(&self.shared, SEAL_HOLD_FAILED);
        }
        // A merge's landing writes the manifest, and a manifest written
        // while a seal is between its phases names segments whose names no
        // fsync of the directory may cover yet, with a covered sequence
        // past the WAL that holds their writes: a crash then opens a
        // manifest that names a file the directory has lost. The landing
        // waits for phase D.
        let between = self.seal_between_phases();
        if between && merged {
            SealCounts::add(&self.shared.seal_counts.held_landings, 1);
        }
        if merged && done.is_ok() && !between {
            done = self.join_finished();
        }
        // The merges the landed set makes due, planned here as a seal's
        // durable landing plans them (`Options::merge_chains`), while reads
        // are around -- the store's scan life moved since the last landing.
        // The planner ran at the seals alone, so a store nothing wrote
        // after a burst kept the burst's pieces for as long as it was read:
        // under 1.25 GiB at ten million keys the full rewrite's pass met
        // 336 of them, seventeen a range, with one merge in flight and
        // nothing to start the next. A write-only stretch keeps its seals'
        // plans, since merges chained through a burst ran beside its
        // writes -- until a range is behind (`Reader::range_behind`): each
        // seal leaves a piece in every range and its plan starts one merge,
        // of a range or two, so that with nothing chained the ranges of a
        // store of many hold about as many pieces each as there are ranges --
        // or a partition an older release left holds a deleted key, which no
        // piece makes due (`Reader::bare_due`). A
        // settle joins the merge in flight itself and goes on with the
        // ranges due by their deletes (`settle_merges`).
        if merged && done.is_ok() && !between {
            let life = self.scan_life();
            let reads = life != self.chain_life;
            self.chain_life = life;
            // Out of core a write-only stretch chains as well under
            // `Options::merge_chains_writes`, so a burst's merge debt is paid
            // beside its writes rather than beside the scans after it.
            let writes = self.opts.merge_chains_writes()
                && !self.shared.zgate.is_raw()
                && self.forms_uncovered();
            let base = self.opts.l0_trigger.max(1);
            let plans = self.opts.merge_chains()
                && self.opts.compact()
                && (reads
                    || writes
                    || self.range_behind(base.saturating_mul(2))
                    || self.bare_due());
            if plans {
                self.merge_why.1 = true;
                self.unasked = self.landed_unasked && !self.seal_landed;
                done = self.plan_merges(base);
                self.unasked = false;
                self.merge_why.1 = false;
                SealCounts::add(&self.shared.seal_counts.plans, 1);
                self.plan_made();
            }
            // Behind the merges planned here: none is begun beside one in
            // flight. A range left to the next seal's plan holds none back,
            // since no join is over a range a piece lies over.
            if done.is_ok() {
                done = self.join_ranges(false).map(|_| ());
            }
        }
        // A merge landed with no plan after it, or one that failed: the
        // plan it was owed is not coming from this turn, and the writer
        // reads so.
        self.plan_made();
        self.collecting = false;
        let posted = std::mem::take(&mut self.stop_posted);
        if let Err(e) = done {
            if !posted {
                self.post(e);
            }
        }
        drop(op);
    }

    /// How long the loop sleeps: `MAINT_POLL`, or the landing's floor
    /// where a seal's or a merge's thread has said its end and not yet
    /// exited. Their wake comes from the thread before its exit, and its
    /// handle reads finished only after, so a loop woken between the two
    /// finds nothing to land and would sleep its whole poll.
    pub(super) fn poll_floor(&self) -> std::time::Duration {
        let seal = self
            .sealing
            .front()
            .is_some_and(|s| s.readable.ended() && !s.handle.is_finished());
        let merge = self
            .compacting
            .iter()
            .any(|m| m.ended.load(AtomicOrdering::Acquire) && !m.handle.is_finished());
        if seal || merge {
            MAINT_LAND_POLL
        } else {
            MAINT_POLL
        }
    }

    /// The loop's look at itself, once a second, in the turn the look at
    /// whether the store is short of memory is made (`short_look`), and on
    /// that look's clock, so that a turn pays nothing for it that it did
    /// not pay: where nothing is in flight or owed at this look and was
    /// not at the last, asleep until woken (`fall_asleep`). A store at
    /// rest woke its thread a hundred times a second for the life of the
    /// store, and a look at every turn of a busy store's loop cost the
    /// loads twelve thousand instructions by `cost`.
    #[inline]
    pub(super) fn second_look(&mut self, rx: &std::sync::mpsc::Receiver<MaintJob>) {
        let now = std::time::Instant::now();
        if self
            .short_last
            .is_some_and(|t| now.duration_since(t) < self.shared.second(SHORT_LOOK_PERIOD))
        {
            return;
        }
        self.second_look_due(now, rx);
    }

    /// The next turn's look made due at once, off its once-a-second clock
    /// (`second_look`): where a quiet sweep left something it must look at
    /// again (`fall_asleep`), the look comes at the floor and the loop
    /// pays nothing a turn for it -- the clock's check is the turn's one
    /// test either way.
    pub(super) fn relook(&mut self) {
        self.short_last =
            std::time::Instant::now().checked_sub(self.shared.second(SHORT_LOOK_PERIOD));
    }

    /// `second_look` past its clock, out of line: once a second, so the
    /// loop it is a turn of keeps the shape it had.
    #[cold]
    #[inline(never)]
    pub(super) fn second_look_due(
        &mut self,
        now: std::time::Instant,
        rx: &std::sync::mpsc::Receiver<MaintJob>,
    ) {
        self.short_last = Some(now);
        if self.opts.forms_fit_when_short {
            self.short_look();
        }
        self.trim_ask(now);
        if self.quiet_looks >= 1
            && self.shared.seal_hold.load(AtomicOrdering::Relaxed) & SEAL_HOLD_IDLE != 0
        {
            IdleCounts::add(&self.shared.idle.held);
            seal_hold_wait(&self.shared, SEAL_HOLD_IDLE);
        }
        self.open_look(now);
        if !self.idle_now() {
            self.quiet_looks = 0;
            return;
        }
        self.quiet_looks += 1;
        if self.quiet_looks < 2 || !self.opts.idle_sleep {
            return;
        }
        let Some(d) = self.fall_asleep() else {
            self.quiet_looks = 0;
            return;
        };
        // The jobs channel read again past the flag. A job handed since
        // the turn's read of it gave an unpark alone, which a wait in the
        // turn's own work takes (a test's hold of the turn,
        // `Db::hold_one_look`), and the park below then slept over it
        // with no deadline. The words `idle_now` read are read after any
        // such wait; a job handed after this read is unparked after it,
        // and nothing parks between. Not the store-buffering shape: no
        // side that hands a job reads the flag. Every send unparks the
        // thread after it, whatever the flag (`hand_seal`,
        // `maint_request`, the pause and the panic seams), and the close
        // drops the sender before its unpark, so the order is the
        // channel's: a send before this read is found here, and one
        // after it is followed by an unpark the park takes.
        match rx.try_recv() {
            Ok(job) => {
                self.awake(false);
                IdleCounts::add(&self.shared.idle.late_jobs);
                if let Some(job) = job.unless_paused() {
                    self.handle(job);
                }
                return;
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.awake(false);
                return;
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
        }
        // A look again at the floor (`fall_asleep`, `QuietEnd::Floor`)
        // is no sleep, in the store's counts or the process's.
        if !std::mem::take(&mut self.floor_look) {
            IdleCounts::add(if d < IDLE_FOREVER {
                &self.shared.idle.clock_sleeps
            } else {
                &self.shared.idle.sleeps
            });
            IdleCounts::add(&IDLE_PROCESS_SLEEPS);
        }
        parked("sleeps until it is woken", d);
        self.awake(true);
    }

    /// Whether a scan has come that the idle plan has not looked at and
    /// will: under a stop it looks at none (`idle_plan`).
    fn plan_unlooked(&self) -> bool {
        self.opts.merge_plan_idle
            && self.opts.merge_chains()
            && self.opts.compact()
            && !self.stopped()
            && self.scan_life() != self.idle_life
    }

    /// Whether the seal queue is stopped, by this thread's word or by the
    /// flag another raised it with (`Shared::wedge`).
    pub(super) fn stopped(&self) -> bool {
        self.seals_stopped || self.shared.seal_wedged.load(AtomicOrdering::Acquire)
    }

    /// Whether nothing is in flight and nothing is owed: no seal, merge,
    /// build, warm, sample or rewarm, no landing or look the loop would
    /// make again at its next turn whatever happened meanwhile, and the
    /// controller (`ZPages::Auto`) at the raw gate, settled, or watching a
    /// store it may have work for later (`watch_rest`). Each word read
    /// here is one whose change wakes the thread, or one the loop itself
    /// writes. Anything this does not know of keeps the loop polling.
    /// A stopped seal queue (`Shared::seal_wedged`, `seals_stopped`) is
    /// nothing in flight: a seal the stop left queued is not one, since
    /// under the stop nothing moves the queue but the close, which joins
    /// (`seal_phases_due` answers neither phase), every waiter on this
    /// thread reads the stop itself and is woken by its raise
    /// (`Shared::wedge`), and the writer's `join_seal` and `settle` answer
    /// the stop themselves. Nor is a merge that has ended, whose landing
    /// writes the manifest and is the close's to drop, nor what a read
    /// asked for, a shape (`Shared::unshaped_wake`) or a plan
    /// (`idle_plan`), which the stop leaves unanswered
    /// (`seal_between_phases`). A stopped store with nothing else in flight
    /// or owed sleeps, and sweeps on its way
    /// (`a_store_the_writer_stopped_sleeps_and_frees_a_held_state_at_the_holders_leave`,
    /// `a_stopped_store_sleeps_over_a_merge_it_may_not_land`,
    /// `a_stopped_store_sleeps_past_the_reads_after_the_stop`).
    pub(super) fn idle_now(&mut self) -> bool {
        // A drain's owed scheduling (`flush_owed`) is owed to a merge in
        // flight, which the first term asks after: the last landing pays
        // it (`Maint::pay_owed`).
        debug_assert!(!self.flush_owed || !self.compacting.is_empty());
        // The writer's stop at a failed presync always leaves its seal
        // queued; the one-file clause below reads the same word.
        let stopped = self.stopped();
        if !((self.sealing.is_empty() || stopped)
            && self
                .compacting
                .iter()
                .all(|m| stopped && m.ended.load(AtomicOrdering::Acquire))
            && self.zbuild.is_none()
            && self.zahead.is_none()
            && self.z_sampling.is_none()
            && self.z_rewarm.is_none()
            && self.spares.is_empty()
            // The segments a stretch of commits left the kernel's advice are
            // put back a step at a time (`quiet_look`).
            && self.quiet.is_empty()
            && self.retiring_tmps.is_empty()
            && (stopped || !self.shared.ords.any())
            && (stopped || self.open_plan.is_none()))
        {
            return false;
        }
        let sh = &self.shared;
        if sh.spare_run_first.load(AtomicOrdering::Acquire)
            || (!stopped && sh.unshaped_wake.load(AtomicOrdering::Acquire))
            || sh.z_redrop_owe.load(AtomicOrdering::Acquire)
            || sh.z_finish_live.load(AtomicOrdering::Acquire) != 0
            || sh.retired_heads.len() > 0
            // The trim thread unparks this one, but a wait in the turn's
            // own work may have taken that.
            || sh.refill_due.load(AtomicOrdering::Acquire)
        {
            return false;
        }
        // Pieces of a key section to verify, or a segment to return
        // (`key_check_step`).
        if sh.attn_bits.load(AtomicOrdering::Acquire) & ATTN_LAZY != 0 && self.key_checks_owed() {
            return false;
        }
        if self.plan_unlooked() {
            return false;
        }
        // The store kept in one file: a look owed, or its ride's wait.
        // Neither under a stop, where the look lists nothing and records
        // nothing (`one_look`): a look the stop forbids is not owed.
        if let Some(one) = self.one.clone().filter(|_| !stopped) {
            if self.one_wait.is_some() {
                return false;
            }
            let _op = self.op();
            if (one.news(), self.state().gen) != self.one_seen {
                return false;
            }
        }
        // A test's clock (`ZInject`), which moves when the test moves it
        // and wakes nobody: the controller's steps are that clock's work,
        // so the loop polls for them as it always has.
        if self.opts.inject().is_some_and(|i| i.clock().is_some()) {
            return false;
        }
        if self.z_auto {
            // In SUSPECT it looks at its clock (`clock_due`), and a read
            // wakes it: a neighbour that refaults keeps the selector there
            // for as long as it goes on, with nothing for this store to do.
            // A store past the fill share (`z_past_fill`) sleeps so as well:
            // the heads it copies (`z_heads_look`) are for scans.
            let suspect = self.zsel.phase() == zselect::Phase::Suspect;
            let gate = if suspect {
                zselect::GATE_CENSUS
            } else {
                zselect::GATE_RAW
            };
            if self.shared.zgate.load() != gate
                || !(suspect || self.zsel.phase() == zselect::Phase::Fits)
                || self.z_conv_waits
            {
                return false;
            }
        } else if self.opts.zpages == ZPages::Always {
            if self.z_settling || self.shared.z_convert_ask.load(AtomicOrdering::Acquire) != 0 {
                return false;
            }
            // Under `Options::zpages_eager` the loop builds every partition
            // that has no form file: at rest once there is none to build.
            if self.opts.zpages_eager {
                let _op = self.op();
                if self.z_next().is_some() {
                    return false;
                }
            }
        }
        true
    }

    /// Asleep with no deadline, or with only the clock's own work's
    /// (`clock_due`) or the next look at a store the selector suspects
    /// or one past the fill share (`watch_rest`): the flag raised and,
    /// under the controller, the raw gate marked (`ZGate::sleep`), so that the first read under the
    /// census wakes the thread; a job, a landing's thread, a read that
    /// asks for the store's shaping, a test's seam, the close and a crash
    /// unpark it as they did. The sleep's length, for `second_look`'s
    /// park: the clock's deadline, or one past any store's life; none
    /// where the idle plan has a scan it has not looked at, which the
    /// loop takes at its next turn.
    pub(super) fn fall_asleep(&mut self) -> Option<std::time::Duration> {
        if self.plan_unlooked() {
            return None;
        }
        let mut clock = self.clock_due();
        let mut rest = std::time::Duration::ZERO;
        if self.z_auto && (self.zsel.phase() == zselect::Phase::Suspect || self.z_past_fill) {
            rest = if self.zsel.calming() {
                SHORT_LOOK_PERIOD
            } else {
                watch_rest_after(self.watch_rest)
            };
            clock = Some(clock.map_or(rest, |c| c.min(rest)));
            // Read afresh at the next step: what the group refaulted while
            // the store rested is no interval's (`z_refault_delta`).
            self.z_census_refaults = None;
        }
        raise_asleep(&self.shared.idle_asleep.0);
        if self.z_auto {
            self.shared.zgate.sleep();
        }
        // After the flag too, which a handle that goes from here on reads:
        // one that went since this turn's look at what is resident is
        // looked for in the next (`Reader::leave_forms`).
        if self.shared.handles_freed_due(self.opts.forms_trim_bytes) {
            self.relook();
            self.floor_look = true;
            return Some(MAINT_POLL);
        }
        // After the flag, which a retirement from here on reads and wakes
        // the thread by (`Shared::owe`): what is retired and waits, swept
        // (`Shared::sweep_quiet`).
        match self.shared.sweep_quiet(true) {
            QuietEnd::Nothing | QuietEnd::Sleep => {}
            // A read in flight holds what is left, and a handle's leave
            // sweeps nothing: the loop looks again at the floor, its next
            // turn's look made due at once (`relook`), until no such pin
            // stands. The sleeper bounds this wait, where CLAUDE.md has
            // whoever changes the condition bound a sleeper's sleep: the
            // condition's changer is every read's unpin, and to have it
            // wake the loop would put a load and a test of the retire
            // lists on every read of every handle. The wait is a read's
            // length, at a poll of the floor, and only where a read held
            // something retired as the loop went quiet.
            QuietEnd::Floor => {
                IdleCounts::add(&self.shared.idle.floor_looks);
                self.relook();
                self.floor_look = true;
                return Some(MAINT_POLL);
            }
        }
        // Taken only here: a look at the floor is no rest to double.
        self.watch_rest = rest;
        // An unlink owed is tried again by the turn after the sleep.
        let owed = self
            .unlinks_owed
            .iter()
            .map(|o| o.at.saturating_duration_since(std::time::Instant::now()))
            .min();
        Some(owed.into_iter().chain(clock).min().unwrap_or(IDLE_FOREVER))
    }

    /// After a sleep (`fall_asleep`), whatever woke it: the flag down and
    /// the gate's mark off. A read that took the flag down itself means
    /// reads are about, and the loop looks twice more before it sleeps
    /// again, as it does where it did not sleep at all; a wake of the
    /// clock's, a job's or a landing's leaves it to sleep at the next
    /// look that finds it at rest.
    /// `slept` false where the reads past the flag found work and the
    /// thread never parked: the flag and the mark taken down, no wake
    /// counted.
    pub(super) fn awake(&mut self, slept: bool) {
        let mine = self
            .shared
            .idle_asleep
            .0
            .swap(false, AtomicOrdering::SeqCst);
        self.shared.zgate.wake();
        if slept {
            IdleCounts::add(&self.shared.idle.wakes);
        }
        if !mine {
            self.quiet_looks = 0;
            self.watch_rest = std::time::Duration::ZERO;
        }
    }

    /// The clock's own work in a store at rest, and when it is next due:
    /// the look at whether the store is short of memory
    /// (`Options::forms_fit_when_short`), where no controller runs to be
    /// woken by the reads the look's word is for and the store has
    /// partitions to weigh; and the idle plan's look for a scan
    /// (`Options::merge_plan_idle`), where the store holds what a plan
    /// would merge -- pieces, or a partition due by itself
    /// (`Reader::bare_due`); and the retiring of the form files kept since
    /// the form was left (`ZSelect::retires_at`). A scan asks nothing of the segment work: a
    /// question at a scan's count was two to four instructions a scan by
    /// `cost`, and a store that holds nothing a plan merges has nothing
    /// for a scan to start. And the look at what is resident, until one has
    /// found the store as the one before it did (`trim_ask`): a writer and
    /// its handles free memory beside a loop that sleeps. None where
    /// nothing is.
    pub(super) fn clock_due(&self) -> Option<std::time::Duration> {
        let (parts, plannable) = {
            let _op = self.op();
            let segs = self.segs();
            (
                segs.iter().any(|s| s.level > 0),
                segs.iter().any(|s| s.level == 0) || self.bare_due(),
            )
        };
        let plan = (self.opts.merge_plan_idle
            && self.opts.merge_chains()
            && self.opts.compact()
            && plannable)
            .then_some(self.shared.second(SHORT_LOOK_PERIOD));
        let short = (!self.z_auto && self.opts.forms_fit_when_short && parts)
            .then(|| {
                self.short_last.map(|t| {
                    self.shared
                        .second(SHORT_LOOK_PERIOD)
                        .saturating_sub(t.elapsed())
                })
            })
            .flatten();
        let trim = self
            .trim_clock
            .then_some(self.shared.second(SHORT_LOOK_PERIOD));
        let retire = (self.zsel.retires_at()).map(|at| at.saturating_sub(self.z_now()));
        [plan, short, trim, retire].into_iter().flatten().min()
    }

    /// `poll_floor` for the second form's settle, which waits for the
    /// builder's job too: the landing's floor where the job has counted its
    /// end and not been collected (`ZCounts::job_ends`), since its handle
    /// reads finished only after the thread's exit.
    /// Else the waits' own floor, `wait`.
    pub(super) fn settle_floor(&self, wait: std::time::Duration) -> std::time::Duration {
        let z = &self.shared.z;
        let ended = z.job_ends.load(AtomicOrdering::Acquire);
        let collected = z.build_collected.load(AtomicOrdering::Acquire)
            + z.warm_collected.load(AtomicOrdering::Acquire);
        if ended > collected || self.poll_floor() == MAINT_LAND_POLL {
            MAINT_LAND_POLL
        } else {
            wait
        }
    }

    /// Whether every one of the `opened` is among the `copied`, wholly in
    /// memory: what may be published ahead of its syncs.
    fn all_copied(opened: &[std::sync::Arc<Seg>], copied: &[std::sync::Arc<Seg>]) -> bool {
        !opened.is_empty() && opened.len() == copied.len() && copied.iter().all(|s| s.copied())
    }

    /// The phases of the oldest seal in flight that are due: its next step
    /// towards the readers -- its segments in place and not yet opened, or
    /// opened, and synced, in memory or asked for, and not yet published, or
    /// its names' sync still owed -- and its thread finished. The front
    /// alone: a seal behind it lands only once the front is durable, so one
    /// seal at most is between its phases and the landings keep hand
    /// order. Inline, `Db::seal_due` asks this at every commit.
    pub(super) fn seal_phases_due(&mut self) -> (bool, bool) {
        if self.shared.seal_wedged.load(AtomicOrdering::Acquire) {
            // A stop the writer raised (its run's failed presync) held
            // from this look on, as one this work raised is.
            self.seals_stopped = true;
            return (false, false);
        }
        self.sealing.front().map_or((false, false), |s| {
            (
                match &s.opened {
                    _ if s.landed => false,
                    None => s.readable.placed().is_some(),
                    Some(segs) => {
                        s.readable.synced()
                            || Maint::all_copied(segs, &s.copied)
                            || self.copy_asked()
                    }
                },
                s.handle.is_finished(),
            )
        })
    }

    /// The seal phases that are due, landed in order: the front's whole
    /// landing while its thread has returned (`land_front`), then the next
    /// front's, and the front's steps towards the readers where its thread
    /// has not yet returned (`step_front`).
    ///
    /// True where a seal has just landed for readers, and the caller asks
    /// again, under a new pin where it holds one: the table it landed is held
    /// by the state that named it, which a pin over the durable part -- the
    /// slot's sync, the promotions' -- would keep as long, and a writer that
    /// freezes the next table waits for it (`Db::landed_let_go`). So that
    /// landing is a step of its own though the thread has returned.
    pub(super) fn collect_seal(&mut self) -> Result<bool> {
        loop {
            let (readable, sealed) = self.seal_phases_due();
            let whole = sealed && !self.sealing.front().is_some_and(|j| j.awaits_writer);
            // Beside a thread that has returned, where its syncs answered:
            // one that failed is the whole landing's to say.
            let step = self.sealing.front().is_some_and(|j| match whole {
                true => j.readable.synced(),
                false => !j.early_hint,
            });
            if readable && step {
                self.step_front()?;
                if self.sealing.front().is_some_and(|j| j.landed) {
                    return Ok(true);
                }
                continue;
            }
            // A run's close whose records the writer is syncing lands
            // durable at the writer's ask alone (`SealJob::awaits_writer`).
            if whole {
                let draining = self.sealing.front().is_some_and(|j| j.draining);
                self.land_front(draining)?;
                continue;
            }
            return Ok(false);
        }
    }

    /// The front seal's next step towards the readers, where its thread has
    /// said it may be taken (`seal_phases_due`): its segments opened, then
    /// published, then their names synced where that was left behind the
    /// publish. A step that fails stops the queue.
    pub(super) fn step_front(&mut self) -> Result<()> {
        let Some(front) = self.sealing.front() else {
            return Ok(());
        };
        let ready = front
            .opened
            .as_ref()
            .is_some_and(|segs| front.readable.synced() || Maint::all_copied(segs, &front.copied));
        let done = if ready {
            self.land_front_readable()
        } else {
            self.open_front()
        };
        done.map_err(|e| self.front_failed(e))
    }

    /// Everything of the front seal's readable landing that shows nothing to
    /// a reader, made once its segments are in place and beside their syncs:
    /// the segments opened, over pages the kernel still holds, and their
    /// names in the directory synced. Where a table's flush is answered ahead
    /// of that the names' sync goes to a thread (`names_begin`), so that a
    /// read which asks for the segments from memory (`Reader::ask_copy`) does
    /// not wait for the device: they are then opened again, copied
    /// (`landing_copy`), and published ahead of it. Dropped where a sync of
    /// the segments fails before they are published, and the table answers
    /// for good.
    fn open_front(&mut self) -> Result<()> {
        let Some(front) = self.sealing.front() else {
            return Ok(());
        };
        let asked = self.copy_asked();
        // Opened again, the names' sync is made or on its way.
        let (first, early) = (front.opened.is_none(), front.early_due);
        let readable = front.readable.clone();
        let names = readable.placed().cloned().unwrap_or_default();
        let t = std::time::Instant::now();
        let charge = asked.then(|| self.landing_copy(&names)).flatten();
        let segs = self.open_placed(&names, &readable, charge)?;
        let held = |s: &&std::sync::Arc<Seg>| s.blob.source().copied() || s.ord.source().copied();
        let copied: Vec<_> = segs.iter().filter(held).cloned().collect();
        // One ask, one answer: made or refused, it is not asked again. One
        // that came while these were opened is the loop's next step.
        if asked {
            self.copy_ask(COPY_SHUT);
        }
        if first && early && self.lends_copies() {
            self.names_begin()?;
        } else if first {
            self.seal_dir_sync()?;
        }
        if let Some(s) = self.sealing.front_mut() {
            (s.copied, s.opened) = (copied, Some(segs));
        }
        SealCounts::add(
            &self.shared.seal_counts.seal_ns,
            t.elapsed().as_nanos() as u64,
        );
        Ok(())
    }

    /// Whether a flush's segments may be read from memory ahead of their
    /// syncs (`Options::drain_lands_copied`): on Linux alone, which moves
    /// a file's mapping over another, and not in a store under a cipher or
    /// in one file, whose segments are no files of their own to move.
    fn lends_copies(&self) -> bool {
        cfg!(target_os = "linux")
            && self.opts.drain_lands_copied
            && vault::lends_copied(&self.dir.join(MANIFEST_SLOTS[0]))
    }

    /// Whether a read has asked for the front seal's segments from memory
    /// (`Reader::ask_copy`).
    fn copy_asked(&self) -> bool {
        self.shared.read_asks.load(AtomicOrdering::Acquire) & COPY_BITS == COPY_ASKED
    }

    fn copy_ask(&self, to: u8) {
        set_copy_ask(&self.shared.read_asks, to);
    }

    /// The charge of the copies the front seal's segments `names` are lent
    /// from until their syncs answer (`Options::drain_lands_copied`), and
    /// `None` where they are to be lent from their files, behind those
    /// syncs: no read has asked, the syncs have answered, the files are past
    /// one `seal_bytes` together, or their copies would leave the live table
    /// no room.
    fn landing_copy(&self, names: &[String]) -> Option<LandingCopy> {
        let front = self.sealing.front()?;
        if front.readable.synced() {
            return None;
        }
        let mut bytes = 0u64;
        for name in names {
            let seg = self.dir.join(name);
            let ord = Db::ord_name_for(name)?;
            bytes += vault::len(seg).ok()?;
            // One in memory already is lent as it is, and no copy made.
            if self.shared.ords.of(&ord).is_none() {
                // Under its temp name until its sync has answered.
                let tmp = vault::len(self.dir.join(format!("{ord}.tmp")));
                bytes += tmp.or_else(|_| vault::len(self.dir.join(ord))).ok()?;
            }
        }
        let bytes = usize::try_from(bytes).ok()?;
        if bytes > self.opts.seal_bytes {
            return None;
        }
        let pool = &self.shared.table_pool;
        let charge = LandingCopy::new(&front.table.as_ref()?.charge, pool.2.as_ref(), bytes);
        // Out of reach of the top last read, the copies charged, there is
        // room and nothing is read; in reach it is read again, the copies
        // left out of it, and has to leave the live table its bytes.
        let Some(room) = pool.2.as_ref().filter(|_| Options::room_near(pool)) else {
            return Some(charge);
        };
        self.r.reads_pinned();
        // SAFETY: this handle is pinned for its operation, and a state is
        // freed only past every pinned slot.
        let st = unsafe { &*self.shared.state.load(AtomicOrdering::Acquire) };
        let live = &st.mem;
        let reread = || room_reread(&self.opts, &self.shared, live, self.shared.standing(st));
        reread();
        if live.charge.bytes().max(SEAL_CAP_FLOOR) <= room.top.load(AtomicOrdering::Relaxed) {
            return Some(charge);
        }
        drop(charge);
        reread();
        None
    }

    /// A seal's segments opened, `open_front`'s work. Whether their syncs have
    /// all returned, so that their ordered indexes have their names, is read
    /// at each: over many segments the syncs return while they are opened.
    /// Lent from copies in memory where `copies` charges them
    /// (`landing_copy`).
    fn open_placed(
        &mut self,
        names: &[String],
        readable: &SealReadable,
        copies: Option<LandingCopy>,
    ) -> Result<Vec<std::sync::Arc<Seg>>> {
        let copies =
            copies.map(|c| std::sync::Arc::new(c) as std::sync::Arc<dyn crate::bytes::MapHeld>);
        let facts = readable.facts.get().map_or(&[][..], |f| f);
        let mut segs = Vec::with_capacity(names.len());
        for (i, name) in names.iter().enumerate() {
            // Opened as a segment this process has just written: the key
            // section's checksum row is not read back, and the Bloom and
            // the tombstone flag are the writer's where it has them, not a
            // walk of every record. The walk and the row's check were three
            // quarters of the segment work's time over an ordered load,
            // inside the sync the load ends in.
            let (dir, random) = (self.shared.home(&self.dir), self.opens_random());
            let advise_ord = self.opts.read_advice != ReadAdvice::Normal;
            let checks = self.opts.segment.checksums;
            let fact = facts.get(i).cloned().flatten();
            let seg = if readable.synced() {
                Seg::open_landed(dir, name, random, advise_ord, checks, fact)?
            } else if copies.is_some() {
                let sum = readable.blocks_sum.get().copied();
                Seg::open_copied(dir, name, random, advise_ord, checks, fact, sum)?
            } else {
                Seg::open_landing(dir, name, random, advise_ord, checks, fact)?
            };
            if let Some(c) = &copies {
                seg.charge_copies(c);
            }
            segs.push(std::sync::Arc::new(seg));
        }
        Ok(segs)
    }

    /// Phase R of the front seal: its opened segments, whose every sync has
    /// returned `Ok` or which are lent from memory whole, published for
    /// readers and its table retired (`land_readable`); the seal is between
    /// its phases from here until its thread returns.
    fn land_front_readable(&mut self) -> Result<()> {
        self.copy_ask(COPY_SHUT);
        let Some(front) = self.sealing.front_mut() else {
            return Ok(());
        };
        let Some(table) = front.table.clone() else {
            return Ok(());
        };
        let segs = front.opened.take().unwrap_or_default();
        let owed = !front.readable.synced();
        if owed {
            debug_assert!(
                Maint::all_copied(&segs, &front.copied),
                "published ahead of its syncs and not from memory"
            );
        }
        let names = front.readable.placed().cloned().unwrap_or_default();
        if owed {
            SealCounts::add(&self.shared.seal_counts.landings_copied, 1);
        }
        let t = std::time::Instant::now();
        self.shared.drain_steps.stamp(8);
        self.land_readable(&names, segs, &table)?;
        self.shared.drain_steps.stamp(9);
        if let Some(s) = self.sealing.front_mut() {
            s.landed = true;
            s.table = None;
        }
        SealCounts::add(
            &self.shared.seal_counts.seal_ns,
            t.elapsed().as_nanos() as u64,
        );
        Ok(())
    }

    /// A step of the front seal failed before its segments were durable.
    #[cold]
    #[inline(never)]
    fn front_failed(&mut self, e: std::io::Error) -> std::io::Error {
        // Nothing of the seal is landed: its segments are unnamed
        // and its sequence uncovered, and only its WAL holds its
        // writes. The thread is joined and the seal counted out,
        // and no seal behind it lands from here (`seal_wedged`):
        // the first version let the next one land, and its
        // manifest covered this seal's sequence with its segments
        // unnamed, so a reopen skipped the WAL that had them.
        self.copy_ask(COPY_SHUT);
        if let Some(s) = self.sealing.pop_front() {
            let _ = self
                .r
                .unlent(|| thread_joined("joins a failed seal", s.handle));
        }
        // Stopped before it is counted out, so no reader of the
        // count finds it gone beside a table no landing will
        // retire and the queue still going: the writer waits for
        // room or the stop and reads no count (`land_seal`,
        // `take_fresh_mem`), and a decision against the store plus
        // its seals in flight reads the count first
        // (`seals_first_partition`).
        self.stop_seals(&e);
        self.shared.in_seal.fetch_sub(1, AtomicOrdering::AcqRel);
        e
    }

    /// A seal this work landed or joined failed: the queue stopped for the
    /// life of the open (`Shared::wedge`), and every manifest held from
    /// here (`seals_stopped`).
    #[cold]
    #[inline(never)]
    pub(super) fn stop_seals(&mut self, e: &std::io::Error) {
        self.stop_seals_as(KEPT_SEAL, e);
    }

    /// The segment work's failure kept (`Db::lost`): `what` failed and
    /// `e` why. No manifest is written from here (`seals_stopped`), and the
    /// queue stops for the life of the open, with the store's answer left
    /// for the writer in place of whatever was waiting (`Shared::wedge`),
    /// so that a commit whose look comes after it refuses before it takes
    /// anything, and every call after it answers it until the store is
    /// reopened. On the segment work's own turn the answer is all the
    /// turn's end has to post: it posts nothing more (`stop_posted`).
    #[cold]
    #[inline(never)]
    pub(super) fn stop_seals_as(&mut self, what: &'static str, e: &std::io::Error) {
        self.seals_stopped = true;
        if self.collecting {
            self.stop_posted = true;
        }
        self.shared.wedge(what, e);
    }

    /// `e` kept where it is a failed sync or barrier of the store's files
    /// (`vault::SyncFailed`), whoever's: a seal's or a merge's step, a
    /// merge's private output, a form file's build. Whether it was.
    #[cold]
    #[inline(never)]
    pub(super) fn keep_sync_failure(&mut self, e: &std::io::Error) -> bool {
        let marked = vault::is_sync_failure(e);
        if marked {
            self.stop_seals_as(KEPT_SYNC, e);
        }
        marked
    }

    /// An error the segment work met, left for the writer
    /// (`Shared::put_maint_err`): a failed sync or barrier kept here, on
    /// the work's own thread, before it writes anything more
    /// (`keep_sync_failure`); any other answered once.
    #[cold]
    #[inline(never)]
    pub(super) fn post(&mut self, e: std::io::Error) {
        if !self.keep_sync_failure(&e) {
            self.shared.put_maint_err(e);
        }
    }

    /// Whether a seal's segments are published and not yet durable: the
    /// window in which no manifest may be written. The front's, since no
    /// other seal's phases land while it is in flight -- and for good once
    /// the seal queue stopped (`seals_stopped`), whose failed seal's
    /// segments may be published and will never be durable. A stop the
    /// writer raised at its run's failed presync holds from this work's
    /// next look at the queue (`seal_phases_due`), which every path to a
    /// manifest makes first: `collect` and the loop's plans after it, and
    /// inline the commit's look; the writer's asks end at `join_seal`,
    /// which answers the stop before anything. A landing already past that
    /// look names nothing of the failed seal: its job waits at the front
    /// for the writer's word (`SealJob::awaits_writer`), its segments live
    /// only once its readable landing has held this window shut.
    pub(super) fn seal_between_phases(&self) -> bool {
        self.sealing.front().is_some_and(|s| s.landed) || self.seals_stopped
    }

    /// Partition a store that has pieces and no partition; see
    /// `Options::adaptive_shape`. A promotion rewrites nothing, so it waits
    /// for no read: at a landing, at open, or when a read wakes the thread.
    /// A merge is a rewrite, so it waits until something has read the
    /// store since the last decision. Nothing else is in flight when either
    /// starts, so the pieces taken are every piece the store has.
    ///
    /// `look` is a landing or the open, which decide regardless of the
    /// wake flag; the loop passes false and decides only when a read has
    /// set it since the last look, and leaves it set while the store has
    /// no segment to shape, so the reads over a memtable-only store wake
    /// the thread once and not once each.
    pub(super) fn shape_if_read(&mut self, look: bool) {
        // A promotion writes the manifest, so not between a seal's phases
        // either; the seal's durable landing looks again.
        if !(self.opts.adaptive_shape && self.opts.compact())
            || !self.compacting.is_empty()
            || self.seal_between_phases()
        {
            return;
        }
        if !look && !self.shared.unshaped_wake.load(AtomicOrdering::Acquire) {
            return;
        }
        let read = self.shared.handles_unshaped()
            + self
                .shared
                .seal_counts
                .unshaped
                .load(AtomicOrdering::Relaxed);
        let op = self.op();
        let segs = self.segs();
        if segs.is_empty() {
            drop(op);
            return;
        }
        self.shared
            .unshaped_wake
            .store(false, AtomicOrdering::Release);
        if segs.iter().any(|s| s.level > 0) {
            // A partitioned store: a piece whose keys lie above its
            // partition's last key -- an ordered tail's, landed as a piece
            // over the last range -- becomes a partition by link at the
            // landing, as the flush's drain would have made it. No merge
            // starts here; that waits for `l0_trigger` pieces, or a flush.
            // Before this the piece stayed a piece: `maybe_compact` waits
            // for the trigger and this returned, so every read consulted
            // it and every scan took the merge path for the store's life.
            if look && self.opts.promote() {
                let done = match self.merge_due(1, false) {
                    Some(due) if !due.is_empty() => self.promote_ranges(due).map(|_| ()),
                    _ => Ok(()),
                };
                if let Err(e) = done {
                    self.post(e);
                }
            }
            drop(op);
            return;
        }
        let done = match self.promote_unpartitioned() {
            Ok(true) => Ok(()),
            Ok(false) if read != self.shaped_at => {
                self.shaped_at = read;
                match self.whole_refused() {
                    false => self.start_compact(None, false),
                    true => Ok(()),
                }
            }
            Ok(false) => Ok(()),
            Err(e) => Err(e),
        };
        if let Err(e) = done {
            self.post(e);
        }
        drop(op);
    }

    /// Every thread in flight joined and nothing landed: the store is
    /// being dropped, and a seal thread left running would go on mutating
    /// the directory under whoever reopens it.
    pub(super) fn stop(&mut self) {
        self.join_forms();
        // A drain answered with its seal's segments in place left their
        // landings to the loop (`Options::drain_answers_readable`): a
        // store dropped before the loop came to it lands it here, so that
        // a flush followed by a drop leaves what a strict flush's did, the
        // segments named by a synced slot and nothing for the open to
        // recover. The seals handed after it are joined and left, as every
        // seal in flight at a drop is, and so is this one where the queue
        // has stopped, from when no manifest is written.
        if !self.stopped() && self.sealing.front().is_some_and(|j| j.early) {
            let op = self.op();
            if let Err(e) = self.land_front(false) {
                self.post(e);
            }
            drop(op);
        }
        // A seal joined here that failed stops the queue as a landing's
        // failure does, so the close names nothing of it durable below.
        while let Some(job) = self.sealing.pop_front() {
            let joined = thread_joined("joins a seal at the close", job.handle)
                .map_err(|_| std::io::Error::other("seal thread panicked"))
                .and_then(|r| r);
            if let Err(e) = joined {
                self.stop_seals(&e);
            }
        }
        // A merge that ended whole leaves its outputs to the open's sweep,
        // which tells them from the live set by the manifest; one that
        // failed gives back what it wrote, as at its landing.
        for m in std::mem::take(&mut self.compacting) {
            let e = match thread_joined("joins a merge at the close", m.handle) {
                Ok(Ok(_)) => continue,
                Ok(Err(e)) => e,
                Err(_) => std::io::Error::other("compaction thread panicked"),
            };
            let e = self.merge_failed(m.inputs, &m.taken, m.join, e);
            self.post(e);
        }
        self.join_finishes();
        let _ = self.sync_owed_slot(true);
        // Kept where it fails, which the close answers (`Db::close_ended`).
        let _ = self.pay_ords();
        self.one_look(true);
    }

    /// The threads of the form files' work joined, for the close.
    fn join_forms(&mut self) {
        // The build cancelled and joined: a test's hold on it is lifted
        // before the close, as the seal holds are.
        for b in [self.zbuild.take(), self.zahead.take()]
            .into_iter()
            .flatten()
        {
            b.cancel.store(true, AtomicOrdering::Release);
            #[cfg(test)]
            self.shared
                .form_joining
                .store(true, AtomicOrdering::Release);
            // A build past its last look at the cancel syncs its file: a
            // failure of that sync is kept, as one collected is.
            if let Some(e) = b.job.join() {
                self.keep_sync_failure(&e);
            }
        }
        if let Some(s) = self.z_sampling.take() {
            let _ = thread_joined("joins a sample", s.handle);
        }
        // The rewarm's asks, which map the store's files by name, joined
        // as every other job is: left, it ran on past the close.
        if let Some(h) = self.z_rewarm.take() {
            let _ = thread_joined("joins a rewarm", h);
        }
    }

    /// The threads that build the form files of the merges' outputs at
    /// their finish joined, for the close.
    fn join_finishes(&mut self) {
        // After the merges: a merge joined before this may have started the
        // build of its outputs' form files at its finish, and joined before
        // them, that build ran on past the close, writing and renaming in
        // the directory. Every such thread's handle is kept at its spawn,
        // on the merge's thread, so with the merges joined the list holds
        // them all; joined, and not only counted out, since the count is
        // given back before the thread's last drops and a wait for it
        // returned with the thread still running.
        let threads = std::mem::take(
            &mut *self
                .shared
                .z_finish_threads
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
        );
        for h in threads {
            #[cfg(test)]
            self.shared
                .finish_joining
                .store(true, AtomicOrdering::Release);
            let _ = thread_joined("joins a merge's build", h);
        }
    }

    /// In a store kept in one file, the files beside its segments that no
    /// manifest lists yet -- a form file built since the last landing, an
    /// ordered index composed again -- listed by a manifest of their own,
    /// since a file no manifest lists is free room to the open after a
    /// kill, where a store of files finds it in its directory. A manifest
    /// lists what a sync has covered: one that rode is covered by the
    /// store's next sync, and where none has come for `ONE_RIDE_WAIT`, or
    /// at once where `now` says so (the close), the data file is
    /// synced here. Only with no seal and no merge in flight, whose
    /// landing's manifest lists everything covered by then and whose
    /// bytes a sync here would wait for; and never once a seal failed. A
    /// sync that fails here is kept as a seal's is: it took the device's
    /// only report of the writes it lost, and a segment laid over their
    /// room would sync with an `Ok`.
    /// Nothing of a store of files but the first test.
    ///
    /// A look that found nothing left to do is not made again until what
    /// it read has moved, and what it read is two things: the table, whose
    /// count moves with every ride, sync and new name, and the state, whose
    /// segments are the ones it asked the table after. Kept by the count
    /// alone, a look that ran after a seal's index rode and before the
    /// seal's segment was the state's -- the seal handed and not yet
    /// taken off the queue, so that nothing said one was in flight -- found
    /// no file to ask after and was the last: nothing moved the count
    /// again, the close's look returned at its first test, and a run of
    /// ordered ingest's index, which no sync but this look's covers, was
    /// listed by no manifest and composed again by the next open.
    pub(super) fn one_look(&mut self, now: bool) {
        let Some(one) = self.one.clone() else {
            return;
        };
        // A test's hold, before anything is read.
        if !now && self.shared.seal_hold.load(AtomicOrdering::Relaxed) & SEAL_HOLD_LOOK != 0 {
            SealCounts::add(&self.shared.seal_counts.looks_held, 1);
            seal_hold_wait(&self.shared, SEAL_HOLD_LOOK);
        }
        let op = self.op();
        // Read before anything they are the news of: the count first, so
        // that a ride after it is the next look's, and the state this
        // operation holds, which is the one the segments below are of.
        let seen = (one.news(), self.state().gen);
        if seen == self.one_seen && self.one_wait.is_none() {
            return;
        }
        if !self.sealing.is_empty()
            || !self.compacting.is_empty()
            || self.seal_between_phases()
            || self.shared.seal_wedged.load(AtomicOrdering::Acquire)
        {
            return;
        }
        // By the names the table holds them under: their own, or under a
        // cipher their envelopes'.
        let with: Vec<String> = match vault::under(&self.dir) {
            Some(v) => v.beside(self.segs().iter().map(|s| s.name.as_str())),
            None => self
                .segs()
                .iter()
                .flat_map(|s| [Db::ord_name_for(&s.name), zfile::zpg_name_for(&s.name)])
                .flatten()
                .collect(),
        };
        let (mut list, sync) = one.owed(&with);
        if sync {
            let since = *self.one_wait.get_or_insert_with(std::time::Instant::now);
            if now || since.elapsed() >= ONE_RIDE_WAIT {
                self.one_wait = None;
                let synced = {
                    let _io = self.r.unlend();
                    one.sync()
                };
                if let Err(e) = synced {
                    self.post(e);
                    return;
                }
                list = true;
            }
        } else {
            self.one_wait = None;
        }
        if list {
            if let Err(e) = self.publish() {
                self.post(e);
            }
        }
        drop(op);
        if self.one_wait.is_none() {
            self.one_seen = seen;
        }
    }

    pub(super) fn new(
        r: Reader,
        dir: &Path,
        covered_seq: u64,
        retiring_wals: Vec<RetiringWal>,
        manifest_seq: u64,
        slot: SlotChoice,
        (needs_log, has_log): (u64, bool),
    ) -> Result<Maint> {
        let dir_held = std::sync::Arc::new(std::sync::Mutex::new(vault::hold_dir(dir)?));
        r.shared
            .manifest_seq
            .store(manifest_seq, AtomicOrdering::Release);
        let z_auto = r.opts.zpages == ZPages::Auto && !z_auto_inert(&r.opts);
        let z_eager = r.opts.zpages_build_eager;
        let z_attach_eager = r.opts.zpages_attach_eager();
        let z_suspect_crossing = r.opts.zpages_suspect_at_crossing();
        if switch!("SUPDB_ZPAGES_TRACE") {
            // The epoch the trace's `t=` counts from, on the monotonic clock
            // the suite's lag marks print, so its events can be read against
            // the passes they ran beside.
            eprintln!("zepoch mono={:.6}", mono_secs());
        }
        let one = vault::one_of(dir);
        if one.is_some() {
            r.shared
                .slot_watching
                .fetch_or(SLOT_TOLD_ONE, AtomicOrdering::AcqRel);
        }
        let now = std::time::Instant::now();
        Ok(Maint {
            r,
            dir: dir.to_path_buf(),
            dir_held,
            names: None,
            dir_unheard: None,
            one,
            one_seen: (0, 0),
            one_wait: None,
            covered_seq,
            manifest_seq,
            slot,
            slot_sync_due: None,
            flush_answered: None,
            ords_again: None,
            flush_waits: false,
            slot_unsynced: false,
            slot_covers: covered_seq,
            retiring_wals,
            needs_log,
            has_log,
            retiring_tmps: Vec::new(),
            spares: Vec::new(),
            unlinks_owed: Vec::new(),
            compacting: Vec::new(),
            merges_refused: Vec::new(),
            merge_unstarted: None,
            failing: Vec::new(),
            refused_due: None,
            promotion_due: None,
            refused: Vec::new(),
            sealing: std::collections::VecDeque::new(),
            seals_stopped: false,
            collecting: false,
            stop_posted: false,
            flush_merge: false,
            flush_owed: false,
            chain_life: 0,
            idle_life: 0,
            idle_none: None,
            wake: None,
            shaped_at: 0,
            zbuild: None,
            zahead: None,
            z_last_d: None,
            z_settling: false,
            zsel: {
                let mut sel = zselect::ZSelect::default();
                sel.set_eager(z_eager);
                sel.set_attach_eager(z_attach_eager);
                sel.set_suspect_at_reading(z_suspect_crossing);
                sel.set_attach_on_reads(z_suspect_crossing);
                sel
            },
            z_auto,
            // By the open, whose reading sized the store (`Platform`).
            limit_looked: now,
            z_trace: switch!("SUPDB_ZPAGES_TRACE"),
            merge_trace: switch!("SUPDB_MERGE_TRACE"),
            plan_marks: [0.0; 4],
            merge_why: (0, false),
            unasked: false,
            landed_unasked: false,
            seal_landed: false,
            waited_for: false,
            replan_owed: false,
            short_last: None,
            open_plan: None,
            quiet_looks: 0,
            watch_rest: std::time::Duration::ZERO,
            trim_stands: None,
            trim_clock: false,
            trim_last: None,
            floor_look: false,
            z_last_collect: None,
            z_epoch: now,
            z_last_step: None,
            z_last_s1: None,
            z_refaults: None,
            z_census_on: false,
            z_census_last: ZCensusSums::default(),
            z_census_refaults: None,
            z_refill: 0,
            z_refill_cures: false,
            z_refill_came: None,
            z_kept: (0, std::time::Duration::ZERO),
            z_lately: Lately::default(),
            z_walked: 0,
            z_waited: 0,
            z_census_slots: Vec::new(),
            z_want_build: false,
            z_sampling: None,
            z_sample_ready: None,
            z_sample_size: None,
            z_sample_last: None,
            z_handed_gen: u64::MAX,
            z_refresh_due: false,
            z_leaves_raw: false,
            fill_bounded: false,
            fill_wait: 0,
            fill_refused: 0,
            fill_faults: 0,
            z_loading: false,
            z_ahead_queue: std::cell::Cell::new((0, false)),
            z_commits_read: 0,
            quiet: Vec::new(),
            quiet_at: 0,
            z_log_mark: 0,
            z_misfit_caches: false,
            z_past_fill: false,
            z_coding_pick: None,
            z_pick_size: None,
            z_ops_life: 0,
            z_report: zselect::Build::default(),
            z_scan_len: 0.0,
            z_past_budget: false,
            z_land_past: false,
            z_land_sus: false,
            z_land_reason: std::cell::Cell::new(u8::MAX),
            z_crossed: false,
            z_retired: false,
            z_ask_pending: None,
            z_block_built: (0, 0),
            z_land_due: false,
            z_land_names: None,
            z_land_read: None,
            z_ahead_coding: std::collections::HashMap::new(),
            z_finish_stride: std::collections::HashMap::new(),
            z_conv_last: None,
            z_conv_seen: std::collections::HashMap::new(),
            z_conv_heat: std::collections::HashMap::new(),
            z_conv_rent: std::collections::HashMap::new(),
            z_conv_waits: false,
            z_form_read: false,
            z_redrop: Vec::new(),
            z_conv_done: None,
            z_anon_peak: std::cell::Cell::new(zselect::WindowMax::new(zselect::RETAIN_FLOOR)),
            z_conv_decode: None,
            z_stride_spans: Vec::new(),
            z_finish_seen: 0,
            z_hot_last: None,
            z_hot_seen: std::collections::HashMap::new(),
            z_hot_raw_seen: std::collections::HashMap::new(),
            z_hot_heat: std::collections::HashMap::new(),
            z_hot_win: std::collections::HashMap::new(),
            z_hot_ask: None,
            z_hot_fill_asks: Vec::new(),
            z_hot_fill_writes: None,
            z_hot_back_ask: None,
            z_hot_hold: None,
            z_rewarm_life: 0,
            z_rewarm_quiet: None,
            z_rewarm_due: false,
            z_rewarm: None,
        })
    }

    /// The merge's fences: `given` resolved to the partitions standing now
    /// and grown over the pieces, in key order (`resolve_fences`). Resolved
    /// first, since the fences a caller planned may be a landing old:
    /// `start_compact` joins a finished merge before it plans, the landing
    /// replaces the partitions that merge rewrote, and a fence of a
    /// partition that was gone named a range two of the new partitions
    /// tiled -- the merge cut its keys at both, pieces [0, 1500) and
    /// [0, 750) of one key list, and refused its own key ("merge slices
    /// leave a key unassigned"), one run in a few hundred of the
    /// reader-thread tests and once in an out-of-core sitting's load.
    pub(super) fn cover_inputs(&self, given: Vec<Fence>) -> Vec<Fence> {
        let parts: Vec<Fence> = self
            .segs()
            .iter()
            .filter(|s| s.level > 0)
            .map(|s| (s.lo.clone(), s.hi.clone()))
            .collect();
        let pieces: Vec<Fence> = self
            .segs()
            .iter()
            .filter(|s| s.level == 0)
            .map(|s| (s.lo.clone(), s.hi.clone()))
            .collect();
        resolve_fences(&parts, &pieces, &given)
    }

    /// Whether the partitions of `segs`, in the live order, tile the key
    /// space: the first open below, each opening where the last closed and
    /// closing above where it opened, the last open above. A read routes
    /// by that and nothing else, so a set that breaks it loses keys without
    /// raising; and a partition of no width shares its lower fence with the
    /// next, whose pieces a scan then walks twice.
    pub(super) fn partitions_tile(segs: &[std::sync::Arc<Seg>]) -> bool {
        let mut parts = segs.iter().filter(|s| s.level > 0);
        let Some(first) = parts.next() else {
            return true;
        };
        let mut hi = &first.hi;
        if !first.lo.is_empty() || hi.as_ref().is_some_and(|h| h.is_empty()) {
            return false;
        }
        for p in parts {
            if hi.as_ref() != Some(&p.lo) {
                return false;
            }
            if p.hi
                .as_ref()
                .is_some_and(|h| h.as_slice() <= p.lo.as_slice())
            {
                return false;
            }
            hi = &p.hi;
        }
        hi.is_none()
    }

    /// The inputs of the merges in flight, to ask names among them: once
    /// for a look over the partitions, and not a walk of them a partition.
    /// A promotion renames what it promotes, and a merge's landing
    /// replaces its inputs by name, so a partition promoted under a merge
    /// survived its landing beside the outputs that replaced it: two
    /// generations of partitions over one range, and the next merge over
    /// them found keys outside every fence it was given. The ranges it
    /// holds wait for it instead.
    pub(super) fn in_flight_inputs(&self) -> Among<'_> {
        Among::of(self.compacting.iter().flat_map(|m| &m.inputs))
    }

    /// A merge's writers' options (`Db::segment_opts`), their arrays
    /// mapped as a job's are (`Shared::job_buffers`).
    pub(super) fn merge_opts(&self) -> SegmentOptions {
        let mut s = Db::segment_opts(&self.opts);
        self.shared.job_buffers(&mut s);
        s
    }

    /// The guard of one of this handle's operations: see `Op`.
    pub(super) fn op(&self) -> Op {
        std::mem::forget(self.r.entered());
        Op(&self.r)
    }

    /// The wait for the front seal's next phase, where it has not landed
    /// readable: true once a step of its landing may be taken
    /// (`step_front`) and its thread runs on; false once its thread has
    /// ended or the queue has stopped. Woken by the seal at either
    /// (`Shared::seal_wakers`), the floor under a missed wake its timeout.
    /// Under `unlent`, as a wait for another thread's work is, which in a
    /// plain store is the wait.
    ///
    /// Never inlined: how many turns the wait takes is how long the seal's
    /// thread takes, which follows the machine. Inline in its callers, as
    /// the poll it replaced was, the turns were each caller's own count,
    /// and the `land` probe read `join_seal` +74 and +283 against the same
    /// source; here they are this function's, held to a bound of their own
    /// (`scripts/cost-hot.txt`), and the callers' counts are their own work.
    #[inline(never)]
    pub(super) fn seal_phase_wait(&mut self) -> Result<bool> {
        let shared = self.shared.clone();
        let mut waiting = None;
        loop {
            if let Some(w) = &waiting {
                Waiting::arm(w);
            }
            let (readable, sealed) = self.seal_phases_due();
            let ended = self.sealing.front().is_none_or(|s| s.readable.ended());
            if sealed || ended || shared.seal_wedged.load(AtomicOrdering::Acquire) {
                return Ok(false);
            }
            if readable {
                return Ok(true);
            }
            match &waiting {
                Some(w) => {
                    w.count_park();
                    let floor = w.floor();
                    self.r.unlent(|| parked("waits for a seal's phase", floor));
                }
                None => waiting = Some(shared.seal_wakers.enter()),
            }
        }
    }

    /// The front seal's segments waited for until they are in place, and
    /// whether they are: false once its thread has ended or the queue has
    /// stopped. Woken as `seal_phase_wait` is, and under `unlent` and never
    /// inlined for its reasons.
    #[inline(never)]
    fn seal_placed_wait(&mut self) -> bool {
        let shared = self.shared.clone();
        let mut waiting = None;
        loop {
            if let Some(w) = &waiting {
                Waiting::arm(w);
            }
            let Some(front) = self.sealing.front() else {
                return false;
            };
            if front.readable.placed().is_some() {
                return true;
            }
            if front.readable.ended() || shared.seal_wedged.load(AtomicOrdering::Acquire) {
                return false;
            }
            match &waiting {
                Some(w) => self.r.unlent(|| w.park()),
                None => waiting = Some(shared.seal_wakers.enter()),
            }
        }
    }

    /// Every seal in flight landed, oldest first, whichever of its phases
    /// have not run: the thread joined, its segments published for readers
    /// if the poll has not done that (`land_readable`), then the durable
    /// landing (`land_durable`). `draining` books the waits as a flush's.
    ///
    /// A failure of a seal's own stops the queue and ends this. What a
    /// landing decides, a merge or a promotion that failed, stops nothing:
    /// the seals behind are landed all the same, and the first such failure
    /// is the answer. A seal that lands at the writer's word alone
    /// (`SealJob::awaits_writer`) may be among them, and this is the word.
    pub(super) fn join_seal(&mut self, draining: bool) -> Result<()> {
        if self.shared.seal_wedged.load(AtomicOrdering::Acquire) {
            return Err(self.shared.kept_err());
        }
        let mut decided = None;
        while let Some(front) = self.sealing.front() {
            let draining = draining || front.draining;
            // Readable first, where the seal has not landed so yet: its
            // segments opened and published while its fsyncs run, as the
            // poll lands them, rather than after its thread is joined.
            // Joined whole, a flush waited for the fsyncs and then for the
            // open -- the key index's checksums and a level-0 piece's
            // Bloom -- one after the other.
            // The wait is woken where the seal names its segments and at
            // its thread's end (`Shared::seal_wakers`).
            while !self.sealing.front().is_none_or(|f| f.landed) {
                let due = self.seal_phase_wait()?;
                // The stop again, past the wait: one raised while this
                // thread waited (a build's failed sync at a merge's finish,
                // on a thread of its own) ends the wait, and the seal is
                // left queued as the look above leaves it, neither landed
                // readable nor joined for a slot nothing will write
                // (`write_slot`).
                if self.shared.seal_wedged.load(AtomicOrdering::Acquire) {
                    self.seals_stopped = true;
                    return Err(self.shared.kept_err());
                }
                if !due {
                    break;
                }
                self.step_front()?;
            }
            self.land_front_whole(draining)?;
            if let Err(e) = self.landed_decisions() {
                // A failed sync is kept before anything more is written.
                if self.keep_sync_failure(&e) {
                    return Err(e);
                }
                decided.get_or_insert(e);
            }
        }
        decided.map_or(Ok(()), Err)
    }

    /// A drain answered once its seal's segments are in place
    /// (`Options::drain_answers_readable`): every one written whole, none
    /// synced yet, the drain's own seal the one in flight, and true where
    /// that leaves the drain nothing to do -- no level-0 piece and no merge
    /// in flight. The log holds every write and the table answers every
    /// read until the segments are in memory or their syncs have returned, so
    /// the seal's opens, its syncs and its two landings follow in the loop
    /// (`collect_seal`), which lands it as no flush's: the slot it writes is
    /// synced there, since nobody waits for it to be. What a program could see
    /// of the landing left owed is waited for where it looks
    /// (`Shared::await_owed_landing`). False, and the drain goes on as a
    /// strict one from where this left the queue, where the drain still has
    /// work, where the seal's thread returned before its segments were in
    /// place, and where a seal handed before the drain's is still in flight.
    /// The work is what `drain` does, named as it names it: a merge to join,
    /// and a level-0 piece to partition. A merge holds a level-0 input while
    /// it runs, so the piece is what a store reaching here shows, and the two
    /// are asked apart all the same, as the joins they are.
    pub(super) fn drain_early(&mut self) -> Result<bool> {
        if self.sealing.len() != 1 || self.shared.seal_wedged.load(AtomicOrdering::Acquire) {
            return Ok(false);
        }
        // A run's close whose records the writer synced after the
        // hand-over lands durable at the writer's word alone
        // (`SealJob::awaits_writer`), and this ask is that word: an early
        // one is made once that sync has returned `Ok`.
        if !self.seal_placed_wait() {
            return Ok(false);
        }
        if !self.compacting.is_empty()
            || self.segs().iter().any(|s| s.level == 0)
            || self
                .sealing
                .front()
                .and_then(|f| f.readable.placed())
                .is_none_or(|names| !partitions(names))
        {
            return Ok(false);
        }
        if let Some(front) = self.sealing.front_mut() {
            front.draining = false;
            front.awaits_writer = false;
            front.early = true;
            front.early_hint = false;
            if !front.landed {
                self.shared
                    .landing_owed
                    .store(true, AtomicOrdering::Release);
                if self.lends_copies() {
                    self.copy_ask(COPY_OPEN);
                }
            }
        }
        Ok(true)
    }

    /// The oldest seal in flight landed whole: its thread joined first if
    /// it is still writing, its segments published for readers if the
    /// poll has not done that (`land_readable`), then the durable landing
    /// (`land_durable`). The seal is counted out whether the landing
    /// succeeds or not, and a failure
    /// stops the queue before it is: the writer waits for room in the
    /// frozen list or for the stop, and a count left up for a seal that
    /// will never land would read as a seal in flight to every decision
    /// made against the seals to come (`seals_first_partition`,
    /// `Db::in_flight`).
    /// `draining` books the wait as a flush's.
    fn land_front_whole(&mut self, draining: bool) -> Result<()> {
        self.copy_ask(COPY_SHUT);
        let Some(job) = self.sealing.pop_front() else {
            return Ok(());
        };
        let SealJob {
            handle,
            landed,
            table,
            wal,
            tmp,
            readable,
            opened,
            copied,
            wal_unsynced,
            ..
        } = job;
        let t = std::time::Instant::now();
        let blocked = !handle.is_finished();
        #[cfg(feature = "testing")]
        self.shared
            .seal_joins_begun
            .fetch_add(1, AtomicOrdering::AcqRel);
        let joined = self
            .r
            .unlent(|| thread_joined("joins a seal", handle))
            .map_err(|_| std::io::Error::other("seal thread panicked"));
        self.shared.drain_steps.stamp(10);
        let waited = t.elapsed().as_nanos() as u64;
        let counts = &self.shared.seal_counts;
        SealCounts::add(&counts.joins, 1);
        if draining {
            SealCounts::add(&counts.drain_wait_ns, waited);
        } else if blocked {
            SealCounts::add(&counts.join_wait_ns, waited);
            SealCounts::add(&counts.blocked_joins, 1);
        }
        let names = match joined.and_then(|r| r) {
            Ok(names) => names,
            Err(e) => {
                // The seal thread failed: before its segments were in
                // place, or at a sync of them. Nothing of it is landed,
                // and readers keep its table, or the copies in memory they
                // were given in its place, which no file is put back for.
                // The queue stops and no
                // manifest is written from here (`seal_wedged`): a later
                // landing's would cover the seal's sequence over bytes no
                // fsync had covered. The WAL is not retired: it retires
                // only behind a manifest that names what covers it.
                self.stop_seals(&e);
                self.shared.in_seal.fetch_sub(1, AtomicOrdering::AcqRel);
                return Err(e);
            }
        };
        // The table goes with the landing, ahead of the slot's sync.
        if let (false, Some(table)) = (landed, table) {
            // What of the readable landing the loop has not come to.
            let opened = match opened {
                Some(segs) => Ok(segs),
                None => self
                    .open_placed(&names, &readable, None)
                    .and_then(|segs| self.seal_dir_sync().map(|_| segs)),
            };
            if let Err(e) = opened.and_then(|segs| self.land_readable(&names, segs, &table)) {
                self.stop_seals(&e);
                self.shared.in_seal.fetch_sub(1, AtomicOrdering::AcqRel);
                return Err(e);
            }
        }
        // Nothing the names' sync covers is let go, and no slot written,
        // ahead of its answer.
        if let Err(e) = self.names_end() {
            self.stop_seals(&e);
            self.shared.in_seal.fetch_sub(1, AtomicOrdering::AcqRel);
            return Err(e);
        }
        // Every sync has answered: the files take their copies' places,
        // under the readers of a segment published from memory.
        for seg in &copied {
            seg.file_back();
        }
        if !copied.is_empty() {
            SealCounts::add(&self.shared.seal_counts.copies_back, 1);
        }
        drop(copied);
        let defer = draining && !wal_unsynced;
        let out = self.land_durable(t, wal, tmp, defer);
        self.shared.drain_steps.stamp(11);
        // Counted out once the manifest names the segments, or the landing
        // failed: from here the seal is not in flight, and the next seal
        // in the queue may land.
        if let Err(e) = out {
            // The seal's names were made durable before this.
            // A slot whose write or sync failed is kept where it failed
            // (`slot_failed`): the queue has stopped, and no slot is
            // written from here.
            self.shared.in_seal.fetch_sub(1, AtomicOrdering::AcqRel);
            return Err(e);
        }
        // The plan this landing is owed, marked before the seal is counted
        // out, as a merge's is before the merge is (`join_merge`): a
        // writer that waits on the merges for the pieces and finds neither
        // in flight reads the mark (`Db::pieces_past`).
        if let Some(room) = &self.shared.table_pool.2 {
            room.plan_owed.store(true, AtomicOrdering::Release);
        }
        self.shared.in_seal.fetch_sub(1, AtomicOrdering::AcqRel);
        Ok(())
    }

    /// The oldest seal in flight landed whole (`land_front_whole`), and the
    /// decisions a landing makes.
    pub(super) fn land_front(&mut self, draining: bool) -> Result<()> {
        self.land_front_whole(draining)?;
        self.landed_decisions()
    }

    /// Phase R of a seal's landing: its opened segments published, with the retirement of `table` -- the one the seal wrote out, from
    /// whichever slot of the state holds it (`publish_segs_with`) -- as
    /// one state: two publishes, as the writer made them, left a state
    /// between with the table's keys in the piece and the table alike.
    /// Then the pieces ranked. The sequence the segments cover is taken
    /// here, since from here on they are live and the next manifest,
    /// whichever landing writes it, names them; the manifest itself waits
    /// for phase D.
    pub(super) fn land_readable(
        &mut self,
        names: &[String],
        opened: Vec<std::sync::Arc<Seg>>,
        table: &std::sync::Arc<MemTable>,
    ) -> Result<()> {
        if self.shared.fail_landing.swap(false, AtomicOrdering::AcqRel) {
            return Err(err("a test failed this landing"));
        }
        // Before the slot and the publish: a table another stands frozen
        // before, whose seal never came, is not this landing's to pass. Its
        // segments published beside it, its values were read twice, and the
        // sequence they cover took in the older table's commits, which the
        // next open then skipped.
        if !self.lands_next(table) {
            return Err(internal(
                "a seal landed out of its order: a table frozen before its own has no seal",
            ));
        }
        let mut segs = self.segs().to_vec();
        for seg in opened {
            // Counted through the `Arc` it is published in: counted before
            // it, the segment was moved once more on its way into it.
            self.count_install(&seg);
            segs.push(seg);
        }
        self.rank_before_publish(&segs)?;
        // The live table that replaces a handed one, made before the
        // publish: a block the kernel or the allocator will not give fails
        // the landing here, as a failed rank does, with nothing published.
        self.r.reads_pinned();
        // SAFETY: this handle is pinned for its operation, as the publish
        // below reads the state.
        let now = unsafe { &*self.shared.state.load(AtomicOrdering::Acquire) };
        let live = std::sync::Arc::ptr_eq(&now.mem, table);
        let fresh = if live {
            SealCounts::add(&self.shared.seal_counts.landing_tables, 1);
            // Bound by its records as every table the writer makes is
            // (`Db::fresh_table`): made unbound, it took writes past the key
            // section's limit and its seal was refused.
            let mut t = self.opts.live_table(
                &self.shared.table_pool,
                self.shared.shared_cap.load(AtomicOrdering::Relaxed),
                // What a merge over the set this publishes would hold for
                // its cuts, which the room a fresh table is given leaves
                // out.
                Standing {
                    segs: &segs,
                    ..self.shared.standing(now)
                },
                &self.shared.seal_counts.publishes,
                Platform::Unread(&self.shared.table_pool.3),
            )?;
            t.born = self.shared.readers.birth();
            t.recs_bound
                .store(recs_bound(&self.opts), AtomicOrdering::Relaxed);
            Some(std::sync::Arc::new(t))
        } else {
            None
        };
        self.seal_landed = true;
        if let Some(room) = &self.shared.table_pool.2 {
            room.seal_pieces.store(names.len(), AtomicOrdering::Relaxed);
        }
        self.publish_segs_with(segs, Some(table), fresh);
        self.shared.drain_steps.stamp(17);
        if self.shared.landing_owed.load(AtomicOrdering::Relaxed) {
            self.shared.landing_paid();
        }
        for name in names {
            self.covered_seq = self.covered_seq.max(Db::name_end_seq(name).unwrap_or(0));
        }
        Ok(())
    }

    /// Whether `table` is the one a landing retires next: the oldest frozen
    /// table, or with none frozen the live one.
    pub(super) fn lands_next(&self, table: &std::sync::Arc<MemTable>) -> bool {
        self.r.reads_pinned();
        // SAFETY: this handle is pinned for its operation, and a state is
        // freed only past every pinned slot.
        let st = unsafe { &*self.shared.state.load(AtomicOrdering::Acquire) };
        std::sync::Arc::ptr_eq(st.frozen.first().unwrap_or(&st.mem), table)
    }

    /// The segment work's own description of the store's directory, once a
    /// sync of a seal's names through it has ended: one party's, used by one
    /// thread at a time.
    pub(super) fn dir_held(&self) -> std::sync::MutexGuard<'_, vault::HeldDir> {
        self.dir_held.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The store's directory fsynced through the segment work's own
    /// description (`dir_held`): every fsync of the directory it makes --
    /// a seal's names, a promotion's, the spare run file's.
    pub(super) fn dir_sync(&mut self) -> Result<()> {
        // A failure told to the names' sync is told to nobody after it.
        if let Some(n) = &mut self.names {
            n.wait()?;
        }
        let _io = self.r.unlend();
        let r = self.dir_held().sync();
        if let Err(e) = &r {
            self.dir_failed_beside(e);
        }
        r
    }

    /// A failure of the directory's fsync through the segment work's
    /// description, kept for the next seal's sync of the directory where a
    /// seal is in flight (`dir_unheard`): its names may stand made, and
    /// the description will not report the failure again. In flight by the
    /// writer's count, which moves at the hand-off (`Shared::in_seal`),
    /// ahead of this thread's own list. With no seal in flight the names
    /// in doubt are the failed step's own, which it takes back or answers
    /// for.
    #[cold]
    #[inline(never)]
    pub(super) fn dir_failed_beside(&mut self, e: &std::io::Error) {
        let in_flight = self.shared.in_seal.load(AtomicOrdering::Acquire) > 0;
        if in_flight && self.dir_unheard.is_none() {
            self.dir_unheard = Some(vault::reworded(e, e.to_string()));
        }
    }

    /// The directory's fsync for a seal's names, beside the syncs of its
    /// segments (`open_placed`), with the spare run file's
    /// (`sync_dir_and_spare`). A test's failure in its place
    /// (`Db::fail_next_seal_dir_sync`) is left on the directory as a real
    /// one's is (`vault::HeldDir::failed_here`).
    ///
    /// The segments' entries -- the seal's renames, the direct run's link --
    /// made durable ahead of the slot that names them, which is then written
    /// alone. A failure leaves the segments unnamed, the state a crash
    /// before the slot leaves: the WAL holds the writes.
    pub(super) fn seal_dir_sync(&mut self) -> Result<()> {
        if self.seal_dir_asked()? {
            return Maint::seal_dir_failed(&mut self.dir_held());
        }
        self.sync_dir_and_spare()
    }

    /// What a seal's sync of the directory asks first. A failure the
    /// description reported beside this seal, to a fsync that was not its
    /// own, is this one's answer. Whether a test fails it.
    fn seal_dir_asked(&mut self) -> Result<bool> {
        if let Some(e) = self.dir_unheard.take() {
            return Err(e);
        }
        let fails = &self.shared.fail_seal_dir_sync;
        Ok(fails.load(AtomicOrdering::Relaxed) && fails.swap(false, AtomicOrdering::AcqRel))
    }

    /// A test's failure of it.
    #[cold]
    fn seal_dir_failed(dir: &mut vault::HeldDir) -> Result<()> {
        dir.failed_here();
        Err(err("a test failed this seal's directory fsync"))
    }

    /// `seal_dir_sync` begun on a thread of its own, beside the segments'
    /// syncs, for a seal whose reads may ask for its segments from memory
    /// (`Reader::ask_copy`): the ask is this thread's to answer, and made
    /// here the sync would leave it for as long as the device takes. Made
    /// here all the same where the system has no thread to give. `names_end`
    /// has its answer.
    pub(super) fn names_begin(&mut self) -> Result<()> {
        debug_assert!(self.names.is_none(), "one seal's names at a time");
        let fails = self.seal_dir_asked()?;
        let spare = self.run_spare_make();
        let dir = self.dir_held.clone();
        let sync = move || {
            let mut dir = dir.lock().unwrap_or_else(|e| e.into_inner());
            match fails {
                true => Maint::seal_dir_failed(&mut dir),
                false => dir.sync(),
            }
        };
        let builder = self.shared.store_thread("supdb-names", REFUSE_NAMES);
        let (thread, answer) = match self.shared.life.thread(builder, sync.clone()) {
            Ok(t) => (Some(t), Ok(())),
            Err(_) => (None, sync()),
        };
        self.names = Some(NamesSync {
            thread,
            answer,
            spare,
        });
        Ok(())
    }

    /// The answer of the sync `names_begin` began, waited for, ahead of the
    /// slot that names the segments; `Ok` where none was begun. A failure is
    /// the seal's, as one of its segments' own syncs is: readers keep what
    /// they were given, and no manifest names it.
    pub(super) fn names_end(&mut self) -> Result<()> {
        let Some(mut names) = self.names.take() else {
            return Ok(());
        };
        names.wait()?;
        self.run_spare_synced(names.spare);
        Ok(())
    }

    /// The pieces' bounds against the partitions they meet
    /// (`BuildCtx::table_bounds`), taken before the
    /// publish that makes `segs` the live set. Each is a function of two
    /// immutable segments, keyed by the partition's blob id, and taken
    /// once; taken after the publish, the writer's next scan found the
    /// new piece's missing and took them itself, on the read path -- the
    /// ranks 0.6 ms at ten thousand keys, 4.4 at a hundred thousand for a
    /// seal's piece, and 17 for every piece over a partition a merge had
    /// rewritten, the bounds 0.3 and 0.7 ms at a hundred and three hundred
    /// thousand, in a scan pass of 0.2 and 4.5 ms. A promotion took none
    /// at all, and its re-opened partition has a new id. Nothing where
    /// the block cache is off, since nothing reads them then.
    pub(super) fn rank_before_publish(&self, segs: &[std::sync::Arc<Seg>]) -> Result<()> {
        if self.shared.pager.is_some() {
            self.tops_before_publish(segs);
        }
        // Far from reads the pieces go without, and a reader that comes
        // takes them.
        let near = self.shared.reads_near.load(AtomicOrdering::Acquire);
        if self.cache_on() && near {
            // Only where a table stands to read them
            // (`Options::land_bounds_read`): the writer with its forms
            // given up makes none, and a handle that comes walks its own.
            // Nor where no table stands at all and no handle is live to
            // make one: a load no scan has run beside builds no table, and
            // its landings' bounds were held by pieces nobody read before
            // the merges that retired them -- at thirty million keys under
            // 332 MiB, 1,400 pieces held 117 MB of them in the sync the
            // shuffled load ends in.
            if self.opts.land_bounds_read
                && (self.shared.writer_forms_off.load(AtomicOrdering::Acquire)
                    || self.shared.own().block_tables.load(AtomicOrdering::Relaxed) == 0)
                && self.shared.table_handles.load(AtomicOrdering::Relaxed) == 0
            {
                self.shared
                    .asks
                    .land_bounds_left
                    .fetch_add(1, AtomicOrdering::Relaxed);
                return Ok(());
            }
            let ask = out_of_core(&self.opts, self.shared.zgate.load()).then_some(&*self.shared);
            let by_heads = (self.opts.bounds_by_heads, &self.shared.asks);
            bound_pieces_of(segs, ask, by_heads, &self.shared.asks.land_bounds, &self.r)?;
        }
        Ok(())
    }

    /// The window a merge asks ahead of its walk of each input: a store
    /// under a cipher's (`Options::merge_read_ahead_cipher`), and none for
    /// a plain store's.
    pub(super) fn merge_window(&self) -> usize {
        if self.shared.pager.is_some() {
            self.opts.merge_read_ahead_cipher
        } else {
            0
        }
    }

    /// The ordered indexes' top levels read before the publish that makes
    /// `segs` the live set, in a store under a cipher, where an index's
    /// level is read at its first seek and not at its open
    /// (`OrdIndex::top_now`). A landing's segments were written a moment
    /// ago and their indexes are in the store's cache still, so the read
    /// is of memory; left to the first seek it fell where the cache had
    /// given the heads back, on a reader, a wait for the device a
    /// partition at the start of every pass that seeks. A segment whose
    /// level is read already is one load.
    #[cold]
    #[inline(never)]
    pub(super) fn tops_before_publish(&self, segs: &[std::sync::Arc<Seg>]) {
        for seg in segs {
            seg.ord.top_now();
        }
    }

    /// Phase D of a seal's landing, once its thread has returned: the
    /// manifest, then the WAL and the temp name it retires -- this seal's
    /// own, `wal` and `tmp`, and whatever the open left. `t` is when the
    /// landing began, for the counters. The seal's end and the decisions a
    /// landing makes are the caller's (`land_front`), past the count.
    pub(super) fn land_durable(
        &mut self,
        t: std::time::Instant,
        wal: Vec<PathBuf>,
        tmp: Option<PathBuf>,
        defer_sync: bool,
    ) -> Result<()> {
        // The log files this landing retires counted before the slot that
        // licenses their retirement is written.
        self.slot_needs_log(&wal, self.covered_seq);
        #[cfg(feature = "testing")]
        seal_hold_wait(&self.shared, SEAL_HOLD_SLOT);
        if defer_sync {
            // A drain's: the slot written now, its fdatasync once the
            // writer has its answer (`sync_owed_slot`), the retirement
            // behind that.
            let tp = std::time::Instant::now();
            self.publish_unsynced()?;
            SealCounts::add(
                &self.shared.seal_counts.publish_ns,
                tp.elapsed().as_nanos() as u64,
            );
        } else {
            let tp = std::time::Instant::now();
            self.publish()?;
            SealCounts::add(
                &self.shared.seal_counts.publish_ns,
                tp.elapsed().as_nanos() as u64,
            );
        }
        // This seal's WAL and temp name, retired now that the manifest
        // names the segments that cover them -- durably, the seal's thread
        // having returned; the ones the open left are covered by the first
        // landing after it.
        self.retiring_wals
            .extend(wal.into_iter().map(|path| RetiringWal {
                next: Db::wal_after(&path).unwrap_or(0),
                path,
                end: 0,
                found: false,
            }));
        self.retiring_tmps.extend(tmp);
        if self.slot_sync_due.is_none() {
            self.retire_covered(self.slot_covers);
        }
        SealCounts::add(
            &self.shared.seal_counts.seal_ns,
            t.elapsed().as_nanos() as u64,
        );
        Ok(())
    }

    /// The WAL files and temp names a durable manifest covers, `covered`
    /// being the sequence that manifest covers up to whichever slot an open
    /// takes, retired: one WAL kept as the spare where the writer recycles
    /// one. A file the open found whose records end past it
    /// (`RetiringWal::end`) waits for the publish that covers them: an open
    /// that replayed into several tables (`Db::seal_replayed`) seals them
    /// one after another.
    pub(super) fn retire_covered(&mut self, covered: u64) {
        let _io = self.r.unlend();
        for w in std::mem::take(&mut self.retiring_wals) {
            if w.end > covered {
                self.retiring_wals.push(w);
                continue;
            }
            let old = w.path;
            self.shared.note_retired(&old);
            // A file the open found before the live one is no spare
            // (`RetiringWal::found`).
            if w.found {
                self.unlink_retired(old);
                continue;
            }
            // One spare is enough for the common shape, a seal landed
            // before the next rotation; a table handed beside a seal in
            // flight retires two WALs at one landing, and the second is
            // removed rather than kept.
            if self.opts.recycle_wal()
                && self
                    .shared
                    .spare_wal
                    .load(AtomicOrdering::Acquire)
                    .is_null()
            {
                let id = Db::wal_id_of(&old).unwrap_or(0);
                let spare = Db::spare_path(&self.dir, id);
                vault::door_waits("keeps a spare log");
                if vault::rename(&old, &spare).is_ok() {
                    if hold_spare(&spare, self.opts.seal_bytes as u64).is_ok() {
                        self.shared.offer_spare(spare);
                    } else {
                        let _ = vault::remove_file(spare);
                    }
                    continue;
                }
            }
            self.unlink_retired(old);
        }
        for tmp in std::mem::take(&mut self.retiring_tmps) {
            self.shared.note_retired(&tmp);
            self.unlink_retired(tmp);
        }
        // With no turn of its own, the segment work tries what it owes at
        // the landings that retire something.
        if self.wake.is_none() {
            self.unlink_owed();
        }
    }

    /// The decisions a landing makes once its seal is durable and counted
    /// out: the merges the new segment set makes due, and the shaping.
    pub(super) fn landed_decisions(&mut self) -> Result<()> {
        self.refused_due = None;
        if self.opts.compact() {
            self.maybe_compact()?;
            self.join_ranges(false)?;
        }
        self.chain_life = self.scan_life();
        SealCounts::add(&self.shared.seal_counts.plans, 1);
        self.plan_made();
        self.shape_if_read(true);
        // A range due over a damaged input, and nothing else: told at each
        // seal's landing, and not at the plans the reads make between. And
        // a promotion's failure since the last, once.
        match self
            .refused_due
            .take()
            .or_else(|| self.promotion_due.take())
        {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// A plan made: the one a landed seal was owed, where one was, and the
    /// writer that waits on the merges for the pieces woken to read what
    /// the plan started (`Db::pieces_past`).
    #[inline]
    pub(super) fn plan_made(&self) {
        if let Some(room) = &self.shared.table_pool.2 {
            if room.plan_owed.load(AtomicOrdering::Relaxed) {
                self.plan_answered(room);
            }
        }
    }

    /// The plan a writer that waits for the pieces asked for
    /// (`Db::plan_asked`), and the writer woken to read what it started. A
    /// seal between its phases is left to its landing, whose plan this is:
    /// a promotion made here would name its segments in a manifest first.
    #[cold]
    #[inline(never)]
    fn plan_for_writer(&mut self) {
        if !self.seal_between_phases() {
            SealCounts::add(&self.shared.seal_counts.plans, 1);
            if let Err(e) = self.plan_and_join(self.opts.l0_trigger.max(1)) {
                self.post(e);
            }
        }
        if let Some(room) = &self.shared.table_pool.2 {
            room.plan_asked.store(false, AtomicOrdering::Release);
        }
        self.shared.room_wakers.wake();
    }

    #[cold]
    #[inline(never)]
    pub(super) fn plan_answered(&self, room: &Room) {
        room.plan_owed.store(false, AtomicOrdering::Release);
        if self.wake.is_some() {
            self.shared.room_wakers.wake();
        }
    }

    /// The store's scan life: the scans the block path served and those it
    /// did not, the count the seals read reads by (`reads_around`).
    pub(super) fn scan_life(&self) -> u64 {
        self.shared.scans_life.load(AtomicOrdering::Relaxed)
            + self.shared.scans_merged.load(AtomicOrdering::Relaxed)
    }

    /// A merge planned with none in flight where a scan has come since the
    /// last look (`Options::merge_plan_idle`), so a store that is only
    /// read after a burst drains its pieces whether or not a merge was
    /// in flight when the writes stopped.
    pub(super) fn idle_plan(&mut self) {
        if !(self.opts.merge_plan_idle && self.opts.merge_chains() && self.opts.compact()) {
            return;
        }
        // As the landing's chain: no plan while a merge runs, and none
        // while a seal is between its phases, since a promotion the plan
        // makes publishes a manifest that would name the seal's segments
        // before their names are durable; the count is left as it was, so
        // the next turn of the loop looks again.
        if self.compacting.len() >= self.merges_room() || self.seal_between_phases() {
            return;
        }
        let life = self.scan_life();
        if life == self.idle_life {
            return;
        }
        self.idle_life = life;
        let op = self.op();
        if self.idle_settled() {
            SealCounts::add(&self.shared.seal_counts.plans_kept, 1);
            self.plan_made();
            return;
        }
        let base = self.opts.l0_trigger.max(1);
        self.idle_none = Some((self.state().gen, std::time::Instant::now()));
        self.merge_unstarted = None;
        let done = self.plan_and_join(base);
        // A merge the system refused a thread for is due still.
        if done.is_err() || self.merge_unstarted.is_some() {
            self.idle_none = None;
        }
        SealCounts::add(&self.shared.seal_counts.plans, 1);
        self.plan_made();
        if let Err(e) = done {
            self.post(e);
        }
        drop(op);
    }

    /// Whether an idle plan now would find what the last one did, which
    /// started nothing: a scan alone makes no range due, and the plan is a
    /// walk of every segment at each turn of the loop beside the scans.
    fn idle_settled(&self) -> bool {
        self.idle_none.is_some_and(|(gen, looked)| {
            let due = |f: &FailedMerge| f.until > looked && f.until <= std::time::Instant::now();
            gen == self.state().gen && !self.failing.iter().any(due)
        })
    }

    /// Whether the writer's block forms leave the store's pieces to its
    /// scans, where the chain through writes runs
    /// (`Options::merge_chains_writes`): no block cache or none kept at
    /// commits, a budget given or the store's own bound, so that a block
    /// may hold no form; the forms given up for the merge
    /// path; scans far, where a commit files into none; or a point read
    /// near (`Shared::points_far`), since a point read probes every piece
    /// over its key whatever the forms hold, and four of the suite's six
    /// mixes are point reads and writes with no scan between them. Covered,
    /// a scan walks a form for every block a piece overlays and no piece. A store
    /// that files no form at its commits counts no scan either unless a
    /// keeper counts them for it (`Reader::signal_scan`), which is the one
    /// way the second term is reached.
    pub(super) fn forms_uncovered(&self) -> bool {
        !self.cache_on()
            || !self.opts.commit_forms()
            || self.opts.scan_cache_bytes > 0
            || self.shared.cache_bound_any.load(AtomicOrdering::Acquire)
            || self.shared.writer_forms_off.load(AtomicOrdering::Acquire)
            || !self.scans_near()
            || !self.shared.points_far.load(AtomicOrdering::Acquire)
    }

    /// `Shared::scans_near`.
    pub(super) fn scans_near(&self) -> bool {
        self.shared.scans_near()
    }

    pub(super) fn publish_segs(&mut self, segs: Vec<std::sync::Arc<Seg>>) {
        self.publish_segs_with(segs, None, None)
    }

    /// What a flush does once its seal has landed: the merges in flight
    /// collected, then the store left partitioned, or the partitioning
    /// scheduled where the flush does not partition; see `Db::flush`.
    pub(super) fn drain(&mut self) -> Result<()> {
        self.retry_failing();
        if !(self.opts.compact() && self.opts.partition_on_flush) {
            return self.and_join(Maint::drain_to_background);
        }
        self.join_compact()?;
        // One nobody asked for failed in silence there (`join_merge`): its
        // ranges are the flush's to merge.
        self.end_the_wait();
        // Leave the store routed. A flush is a caller saying it has
        // stopped writing, and what it leaves behind otherwise is a set of
        // OVERLAPPING full-range segments -- each one costing every
        // subsequent read a Bloom check, because nothing tells them apart.
        // Partitioning them costs one merge now and makes every later read
        // touch exactly one segment, which is the arrangement the read
        // lead was measured in.
        self.drain_rounds(&mut Maint::drain_round)?;
        // And its small neighbours joined, a step at a time while each
        // leaves fewer partitions than it found.
        let mut parts = usize::MAX;
        while self.join_ranges(true)? {
            self.join_compact()?;
            let now = self.segs().iter().filter(|s| s.level > 0).count();
            if now >= parts {
                break;
            }
            parts = now;
        }
        match self.promotion_due.take() {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// `drain` where the flush does not partition.
    fn drain_to_background(&mut self) -> Result<()> {
        // A flush that does not partition promises its seal's landing,
        // which the ask joined before this, and leaves the merges to
        // the background: one in flight is not the flush's to wait
        // for. Joined here, the closing sync of a shuffled load waited
        // out a merge of the whole store begun at the load's last
        // trigger, 1.1 to 1.4 s at three million keys, in about half
        // the loads. What the drain would schedule is owed to that
        // merge's landing instead (`flush_owed`).
        self.join_finished()?;
        // One that failed is scheduled again below, at once.
        self.end_the_wait();
        if !self.compacting.is_empty() {
            // What is owed is what `flush_schedule` decides at the
            // landing, nothing where the flush schedules nothing.
            self.flush_owed = true;
            SealCounts::add(&self.shared.seal_counts.drains_owed, 1);
            // Inline, the commit that finds the merge finished lands
            // it (`Db::flush_merge_finished`).
            self.flush_merge = true;
            return Ok(());
        }
        self.flush_schedule()
    }

    /// The merges in flight joined, those that failed and may be made yet
    /// made again (`settle_failed`), and then every range due by its deletes
    /// merged (`dead_due`): a settle that joined alone ended the chain the
    /// landings keep (`collect`), and the ranges behind the one in flight
    /// kept their dead values until the next seal, which a store that
    /// stands still never makes. A range due by its count of pieces is left
    /// as it was. `Options::merge_chains` off leaves what it left.
    pub(super) fn settle_merges(&mut self) -> Result<()> {
        self.join_round()?;
        let waits = self.joins_waiting();
        if !self.failing.is_empty() && self.opts.compact() {
            self.settle_failed()?;
        }
        let chains = self.opts.compact() && self.opts.merge_chains();
        let dead = chains && self.range_behind(usize::MAX);
        if dead {
            self.settle_dead()?;
        }
        self.joins_wait_on(waits);
        match (chains, dead) {
            (false, _) => Ok(()),
            (_, true) => self.join_emptied(),
            // What the merge landed here emptied, as the merges a settle makes.
            (_, false) => self.fold_emptied(),
        }
    }

    /// Every merge and promotion that failed for what may pass, made again
    /// at once and waited for, a join of small partitions excepted, which is
    /// nobody's to ask for. What stands in the way of one is the answer: it
    /// was put off, and a settle's `Ok` says that nothing is.
    #[cold]
    #[inline(never)]
    fn settle_failed(&mut self) -> Result<()> {
        self.retry_failing();
        self.merge_unstarted = None;
        let sets: Vec<Vec<String>> = self
            .failing
            .iter()
            .filter(|f| !f.join)
            .map(|f| f.inputs.clone())
            .collect();
        for set in sets {
            // One an input of which is gone was made meanwhile, or is
            // another merge now.
            if !self.all_live(&set) {
                continue;
            }
            self.make_again(&set)?;
            if self.all_live(&set) {
                let why = self.merge_unstarted.take();
                return Err(why
                    .or_else(|| self.promotion_due.take())
                    .unwrap_or_else(|| {
                        err("a merge that was put off holds a segment no merge may take")
                    }));
            }
        }
        Ok(())
    }

    fn all_live(&self, names: &[String]) -> bool {
        let segs = self.segs();
        names.iter().all(|n| segs.iter().any(|s| s.name == *n))
    }

    /// The ranges of `set`'s segments promoted or merged, whatever they
    /// hold, and the merge landed.
    fn make_again(&mut self, set: &[String]) -> Result<()> {
        let of = |s: &&std::sync::Arc<Seg>| set.contains(&s.name);
        let fences = (self.segs().iter().filter(of))
            .map(|s| (s.lo.clone(), s.hi.clone()))
            .collect();
        let promote = self.opts.promote();
        if self.segs().iter().all(|s| s.level == 0) {
            if !(promote && self.promote_unpartitioned()?) {
                self.start_compact(None, false)?;
            }
        } else {
            let mut due = self.cover_inputs(fences);
            if promote {
                due = self.promote_ranges(due)?;
            }
            if !due.is_empty() {
                self.start_compact(Some(due), false)?;
            }
        }
        self.join_round()
    }

    /// The merges of one of a settle's rounds landed, and what they replaced
    /// let go before the next round writes: this operation's pin given up and
    /// taken again, as `collect` takes it past each seal it lands for the
    /// readers. Held from the settle's start, it would keep the inputs of
    /// every round, and the blocks of their files with them, until the settle
    /// answered. The caller keeps nothing of the state across it, and the
    /// writer, which waits for the answer, is in no operation
    /// (`Db::settle_work`).
    fn join_round(&mut self) -> Result<()> {
        self.join_compact()?;
        self.r.unpinned(|| ());
        Ok(())
    }

    /// The rounds of `settle_merges`. No seal lands under a settle, so each
    /// round takes pieces from level 0 and adds none, and they end. A merge
    /// that failed for what may pass is tried again at once: held off, its
    /// range would be left due behind an `Ok`.
    #[cold]
    #[inline(never)]
    fn settle_dead(&mut self) -> Result<()> {
        self.end_the_wait();
        self.merge_unstarted = None;
        self.refused_due = None;
        while self.range_behind(usize::MAX) {
            let held = self.l0_len();
            self.plan_merges(usize::MAX)?;
            self.join_round()?;
            let left = self.l0_len();
            debug_assert!(left <= held, "a settle's merge left more pieces");
            // None taken: no merge of what is due was started, or none may
            // be (`past_kept_out`, `merges_refused`).
            if left >= held {
                let why = self.merge_unstarted.take();
                return Err(why.or_else(|| self.refused_due.take()).unwrap_or_else(|| {
                    err("a range due by its deletes holds a segment no merge may take")
                }));
            }
        }
        Ok(())
    }

    /// What the merges of `settle_dead` emptied, joined as a landing joins it.
    #[cold]
    #[inline(never)]
    fn join_emptied(&mut self) -> Result<()> {
        let mut parts = usize::MAX;
        while self.join_ranges(false)? {
            self.join_round()?;
            let now = self.segs().iter().filter(|s| s.level > 0).count();
            if now >= parts {
                break;
            }
            parts = now;
        }
        Ok(())
    }

    /// The merges the store was opened with begun, where that is due
    /// (`open_plan`). As the idle plan (`idle_plan`), not while a seal is
    /// between its phases, since a promotion the plan makes writes a
    /// manifest, which would name the seal's segments before they are
    /// durable; a later look asks again.
    pub(super) fn open_look(&mut self, now: std::time::Instant) {
        if !self.open_plan.is_some_and(|t| now >= t)
            || self.shared.maint_stop.load(AtomicOrdering::Acquire)
            || self.compacting.len() >= self.merges_room()
            || self.seal_between_phases()
        {
            return;
        }
        self.open_plan = None;
        self.plan_at_open();
    }

    /// The ranges a store was opened with that are due by their deletes:
    /// the first planned here, a while after the open (`OPEN_PLAN_AFTER`),
    /// and the rest by its landing (`collect`).
    /// Of the segment work's thread, as `shape_if_read`: with
    /// `Options::publish_in_background` off they wait for the next seal or
    /// settle. Nobody asked for these merges, so that a failure of one is
    /// posted for no commit (`unasked`), a failed sync excepted, which is
    /// kept as ever.
    pub(super) fn plan_at_open(&mut self) {
        let op = self.op();
        if self.opts.compact() && self.opts.merge_chains() && self.range_behind(usize::MAX) {
            self.unasked = !self.seal_landed;
            let done = self.plan_and_join(usize::MAX);
            self.unasked = false;
            if let Some(e) = done.err().filter(vault::is_sync_failure) {
                self.post(e);
            }
            self.plan_made();
        }
        drop(op);
    }

    /// One round of a flush's drain: the ranges that hold pieces merged,
    /// under the live fences -- one piece is enough to be due here, where
    /// the background trigger waits for several -- so a flush after an
    /// ordered or skewed load rewrites the partitions it touched and not
    /// the store. Before the first partitioning everything is partitioned
    /// from every key. Pieces aligned to no partition are taken together,
    /// the ranges of all of them one merge (`merge_due`'s `every`).
    pub(super) fn drain_round(&mut self) -> Result<()> {
        match self.merge_due(1, true) {
            Some(fences) if !fences.is_empty() => {
                let fences = if self.opts.promote() {
                    self.promote_ranges(fences)?
                } else {
                    fences
                };
                // Over a damaged input alone, or a range whose promotion
                // failed, the round answers the failure; beside one it
                // merges the rest, and the round after it answers.
                let (fences, refused) = self.past_kept_out(fences, 1, true);
                if !fences.is_empty() {
                    self.start_compact(Some(fences), false)?;
                } else if let Some(e) = refused.or_else(|| self.promotion_due.take()) {
                    return Err(e);
                }
            }
            Some(_) => {}
            None => {
                if !(self.opts.promote() && self.promote_unpartitioned()?) {
                    if let Some(e) = self.promotion_due.take() {
                        return Err(e);
                    }
                    self.start_compact(None, false)?;
                }
            }
        }
        self.join_compact()
    }

    /// What a flush's drain has left to do: the pieces at level 0 and the
    /// partitions due a merge by themselves (`bare_due`, `Seg::bare`).
    pub(super) fn drain_left(&self) -> usize {
        let bare = self.bare_due();
        self.segs()
            .iter()
            .filter(|s| s.level == 0 || (bare && s.bare))
            .count()
    }

    /// `round` made until the drain has nothing left (`drain_left`), each
    /// round held to leaving less than it found: the count falls or the
    /// flush answers, so the loop ends by what it drained and not by how
    /// many turns it took. The first version answered an error at the
    /// sixty-fifth round, whatever the rounds had drained, and a store
    /// whose pieces were cut at fences a merge had since replaced, which
    /// the planner then took a piece a round (`merge_due`), had its flush
    /// refused for work that was going well.
    /// A round that drains nothing is a planner that named nothing it
    /// could merge, which no number of turns mends -- except a round that
    /// moved nothing beside a merge refused for its output's size
    /// (`merges_refused`), which is the last: that merge was answered once,
    /// at its landing, and the pieces it would have merged stay as they
    /// are, durable and read, until its inputs change.
    pub(super) fn drain_rounds(
        &mut self,
        round: &mut dyn FnMut(&mut Maint) -> Result<()>,
    ) -> Result<()> {
        let mut left = self.drain_left();
        self.merge_unstarted = None;
        while left > 0 {
            let before: Vec<String> = self.segs().iter().map(|s| s.name.clone()).collect();
            round(self)?;
            // Read every round, which drops a refused set whose inputs the
            // round retired (`refusals_standing`).
            let standing = self.refusals_standing();
            let now = self.drain_left();
            if let Some(e) = self.merge_unstarted.take() {
                return Err(e);
            }
            if now >= left {
                if standing
                    && self.compacting.is_empty()
                    && self
                        .segs()
                        .iter()
                        .map(|s| s.name.as_str())
                        .eq(before.iter().map(|n| n.as_str()))
                {
                    return Ok(());
                }
                return Err(internal(&format!(
                    "flush: a merge round drained nothing: {now} pieces and partitions were due \
                     after it and {left} before"
                )));
            }
            left = now;
        }
        Ok(())
    }

    /// What a flush that does not partition schedules, once no merge is in
    /// flight: not partitioning leaves the partitioning to the background,
    /// and the background waits for `l0_trigger` pieces first; so what
    /// promotion alone makes partitions is done now, for the price of a
    /// link, and a merge is started for the rest.
    pub(super) fn flush_schedule(&mut self) -> Result<()> {
        if self.opts.compact() && self.opts.flush_schedules {
            if self.opts.promote() && self.segs().iter().all(|s| s.level == 0) {
                self.promote_unpartitioned()?;
            }
            // And where no piece is left but a partition is due by
            // itself (`bare_due`).
            if self.segs().iter().any(|s| s.level == 0) || self.bare_due() {
                match self.merge_due(1, false) {
                    None => self.start_compact(None, false)?,
                    Some(due) if !due.is_empty() => {
                        let due = if self.opts.promote() {
                            self.promote_ranges(due)?
                        } else {
                            due
                        };
                        let (due, refused) = self.past_kept_out(due, 1, false);
                        if !due.is_empty() {
                            self.start_compact(Some(due), false)?;
                        }
                        if let Some(e) = refused {
                            self.flush_merge = !self.compacting.is_empty();
                            return Err(e);
                        }
                    }
                    Some(_) => {}
                }
                self.flush_merge = !self.compacting.is_empty();
            }
        }
        match self.promotion_due.take() {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// `segs` published as the live set, with the memtable `landed` --
    /// the table a seal wrote out -- retired in the same state: from the
    /// front of the frozen list where the writer froze it, or from the
    /// live slot, replaced by an empty table, where a `sync` handed it
    /// live and the writer has not written since. The segments are this
    /// work's alone to change, so a publish another thread made first --
    /// the writer's freeze or its switch of memtable -- changes nothing
    /// here but the memtables, which are taken again from the state that
    /// won and the swap tried once more; the writer's freeze of a handed
    /// table moves it from the live slot to the back of the frozen list,
    /// and the retry finds it there, at the front once the seals before it
    /// have landed. The published forms are carried by the publish
    /// (`State::carry_published`), and the writer carries its own at its
    /// next look at the log (`Reader::rebase_tables`). Not where the landing
    /// replaces the live table: a freeze files the writer's backlog first,
    /// so every form of the state it replaces is current to the frozen
    /// table's whole log, but a hand-off files nothing, and a form copied
    /// out of that state is current to a position short of the table's
    /// end while the piece the landing publishes holds the rest. Carried,
    /// such a form stood as the block once the writer's next maintenance
    /// stamped the new state's position over it, and a handle's scan read
    /// a key short of the handed table's last batch while the point read
    /// beside it, through the piece, answered right. The new state starts
    /// with no forms, as a freeze that carries nothing does, and the
    /// writer's tables go at its next look at the log, which carries
    /// nothing across a changed live table.
    /// `fresh` is the live table a landing of the live table installs,
    /// made by the caller where `landed` was live as it looked: a table
    /// goes from live to frozen and never back, so one not live then is
    /// never live at the swap.
    pub(super) fn publish_segs_with(
        &mut self,
        mut segs: Vec<std::sync::Arc<Seg>>,
        landed: Option<&std::sync::Arc<MemTable>>,
        fresh: Option<std::sync::Arc<MemTable>>,
    ) {
        self.r.reads_pinned();
        if landed.is_some() {
            self.limit_look();
        }
        let l0_aligned = sort_segs(&mut segs);
        let (parts, piece_runs, placed, fence_words) = State::placing(&segs, l0_aligned);
        // One fresh table for every attempt: a landing that lost the swap
        // installs the same empty table on its retry. Made by the caller
        // only where the table it retires is live, the one branch that
        // installs it: a landing that retires the oldest frozen table
        // installs none, and a table made for it anyway was built and
        // dropped on the landing's path, which is a drain's.
        debug_assert!(
            Self::partitions_tile(&segs),
            "a segment publish left partitions that do not tile the key space: {:?}",
            segs.iter()
                .filter(|s| s.level > 0)
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>()
        );
        let mean_key_bytes = Db::mean_key_bytes_of(&segs);
        let data_bytes = Db::data_bytes_of(&segs);
        let part_totals = PartTotals::of(&segs);
        self.shared
            .raw_ahead
            .store(raw_ahead_on(data_bytes), AtomicOrdering::Relaxed);
        let segs_tombs = segs.iter().any(|s| s.tombs);
        let segs_bare = segs.iter().any(|s| s.level > 0 && s.bare);
        let parts_scan = !segs_bare && segs.first().is_some_and(|s| s.level > 0);
        loop {
            debug_assert!(self.r.depth.get() > 0, "a state read under no pin");
            let cur_p = self.shared.state.load(AtomicOrdering::Acquire);
            // The library's own tests' hold: a publish that lands no table
            // held between its load of the state and its use of it.
            #[cfg(test)]
            if landed.is_none() {
                Db::kept_held(&self.shared, 1);
            }
            // SAFETY: this handle is pinned for its operation, and a state
            // is freed only past every pinned slot.
            let cur = unsafe { &*cur_p };
            let layout = Db::layout_of(cur, &segs, &self.shared.same_blocks_asked, Some(&self.r));
            let from = Db::replaced_from(&self.opts, &self.shared);
            let mut swapped_live = false;
            let mut retired_table = false;
            let (mem, frozen) = match landed {
                Some(t) if std::sync::Arc::ptr_eq(&cur.mem, t) => {
                    // A handed table still live: the seals before it have
                    // landed, and a freeze since would have frozen it.
                    debug_assert!(
                        cur.frozen.is_empty(),
                        "a live table lands after the frozen ones"
                    );
                    swapped_live = true;
                    retired_table = true;
                    let made = fresh
                        .clone()
                        .expect("the landing made the table for a live one");
                    (made, cur.frozen.clone())
                }
                Some(t)
                    if cur
                        .frozen
                        .first()
                        .is_some_and(|f| std::sync::Arc::ptr_eq(f, t)) =>
                {
                    retired_table = true;
                    (cur.mem.clone(), cur.frozen[1..].to_vec())
                }
                Some(_) => {
                    // Neither the live table nor the oldest frozen one: the
                    // table's own seal is the only publish that retires it,
                    // seals land in the order they were handed, and the
                    // landing looked before it began (`lands_next`). Left
                    // as it is rather than a list emptied of some other
                    // table, whose seal has not landed.
                    debug_assert!(
                        false,
                        "a landed table is the live one or the oldest frozen one"
                    );
                    (cur.mem.clone(), cur.frozen.clone())
                }
                None => (cur.mem.clone(), cur.frozen.clone()),
            };
            let mut next = State {
                layout,
                forms: Reader::forms_for(&segs),
                snap: AtomicPtr::new(std::ptr::null_mut()),
                reader_scans: AtomicU64::new(cur.reader_scans.load(AtomicOrdering::Relaxed)),
                forms_at: AtomicUsize::new(FORMS_AT_NONE),
                forms_complete: std::sync::atomic::AtomicBool::new(false),
                scans: AtomicU64::new(0),
                forms_bytes: AtomicUsize::new(0),
                forms_carried: AtomicUsize::new(0),
                segs: segs.clone(),
                mem,
                frozen,
                gen: cur.gen + 1,
                forms_gen: if landed.is_none() && Db::same_blobs(&cur.segs, &segs) {
                    cur.forms_gen
                } else {
                    cur.gen + 1
                },
                born: 0,
                lives: cur.lives + u64::from(swapped_live),
                replaced: std::sync::Mutex::new(
                    cur.replaced_after(swapped_live.then_some(&cur.mem), from),
                ),
                mean_key_bytes,
                data_bytes,
                part_totals,
                l0_aligned,
                parts,
                piece_runs: piece_runs.clone(),
                placed: placed.clone(),
                fence_words: fence_words.clone(),
                segs_tombs,
                segs_bare,
                parts_scan,
            };
            let rebases = if swapped_live {
                0
            } else {
                cur.carry_published(&mut next, self.opts.counts_capacity(), None)
            };
            let p = Box::into_raw(Box::new(next));
            if landed.is_some() {
                Db::kept_held(&self.shared, 1);
            }
            if !Db::swap_state(&self.opts, &self.shared, cur_p, p) {
                // SAFETY: never published, still this call's.
                drop(unsafe { Box::from_raw(p) });
                continue;
            }
            self.shared
                .forms_rebased
                .fetch_add(rebases, AtomicOrdering::Relaxed);
            if retired_table {
                self.shared
                    .tables_landed
                    .fetch_add(1, AtomicOrdering::Release);
            }
            // And a landing that retired no table where the writer may be
            // waiting on the merges for the pieces (`Db::pieces_over`): a
            // merge's, which retired some.
            let for_pieces =
                || {
                    self.shared.table_pool.2.as_ref().is_some_and(|room| {
                        segs.len() > room.piece_allow.load(AtomicOrdering::Relaxed)
                    })
                };
            if self.wake.is_some() && (retired_table || for_pieces()) {
                // Room in the frozen list, or the handed table replaced
                // (a live table swapped is one retired): the writer's
                // waits for either (`Shared::room_wakers`), which only a
                // writer beside the segment work's own thread makes; the
                // writer that drives it inline is the thread here.
                self.shared.room_wakers.wake();
            }
            if swapped_live {
                SealCounts::add(&self.shared.seal_counts.tail_by_landing, 1);
                // SAFETY: just published, and this operation is pinned.
                Db::ask_abandon(&self.opts, &self.shared, unsafe { &*p }, from);
            }
            // This operation reads what it published from here on.
            if !self.r.held.load(AtomicOrdering::Relaxed).is_null() {
                self.r.held.store(p, AtomicOrdering::Relaxed);
            }
            // The room read again at a landing, a seal's, a merge's or a
            // promotion's, that finds the tables in reach of the top last
            // read, and the live table's top set to it (`room_reread`). A
            // store far from its limit pays the question alone.
            if Options::room_near(&self.shared.table_pool) {
                // SAFETY: just published, and this operation is pinned.
                let st = unsafe { &*p };
                room_reread(&self.opts, &self.shared, &st.mem, self.shared.standing(st));
            }
            retire_state(&self.shared, cur_p);
            break;
        }
        self.sweep_retired_forms();
    }

    /// Unlink a retired segment, and the ordered index named after it when
    /// no live segment still claims that index.
    ///
    /// The index has to go here rather than wait for the sweep at open. That
    /// sweep is the backstop for a crash window; a merge is not a crash
    /// window, it is the steady state, so a process that merges for hours
    /// leaked one index per input it retired and nothing reclaimed them
    /// until the store was reopened -- a run at a hundred million keys was
    /// found with 53,596 files in one store directory, most of them indexes
    /// whose segments were long gone.
    ///
    /// The liveness check is not defensive. A promotion renames a segment
    /// and keeps the id and end-sequence its index is named by, so the
    /// retired name and the live one address the SAME index file; unlinking
    /// it by name alone took the index of a segment that was still open, and
    /// seven tests said so.
    ///
    /// The live segments' fields are read once for all the names one landing
    /// retires: read again for each, a merge over the whole of a store of
    /// two thousand partitions spent most of its landing here.
    pub(super) fn retire_segs(&mut self, names: &[String]) {
        let mut live: Vec<(u64, u64)> = self
            .segs()
            .iter()
            .filter_map(|s| zfile::zpg_fields(&s.name))
            .collect();
        live.sort_unstable();
        for name in names {
            self.retire_seg(name, &live);
        }
    }

    /// One name of `retire_segs`, with the two fields of every live
    /// segment's name, sorted.
    fn retire_seg(&mut self, name: &str, live: &[(u64, u64)]) {
        self.unlink_retired(self.dir.join(name));
        let Some(fields) = zfile::zpg_fields(name) else {
            return;
        };
        let claimed = live.binary_search(&fields).is_ok();
        if !claimed {
            let ord = Db::ord_name(fields.0, fields.1);
            let unwritten = self.shared.ords.forget(&ord);
            SealCounts::add(&self.shared.seal_counts.ords_unwritten, unwritten);
            self.unlink_retired(self.dir.join(ord));
        }
        // A form file is named by the same two fields and claimed by the same
        // test: a promotion keeps them, so the retired name and the live one
        // address one file. Unlinked here and not swept at the next open
        // because a merge is the steady state, and a store that merges for
        // hours would leave a file per input it retired. A mapping a pinned
        // reader holds outlives the name, so for a form file that is attached
        // the unlink removes the name and the blocks go with the last
        // mapping, wherever the segment holding it is dropped; for one
        // nobody maps, left by a store that ran with the form and is not
        // running with it, they go here, on the thread every landing goes
        // through, as the segment's own do above. A freed inode is a device
        // round trip on this filesystem, so under the forced arm that is a
        // cost of every merge, and it is read in the cells that merge.
        //
        // Renamed to a dead name here and unlinked at the idle tick, where
        // the segment work has a thread of its own: a rename frees no inode,
        // and the unlink's round trip is paid where nobody waits, as the
        // manifest's spares are. Inline, on the writer's thread, unlinked
        // now. A dead name no live segment claims, so a crash between the
        // two leaves a file the next open sweeps.
        if !claimed {
            let zpg = self.dir.join(zfile::zpg_name(fields.0, fields.1));
            if vault::exists(&zpg) {
                if self.z_trace {
                    eprintln!(
                        "zretire t={:.1} {} form file unlinked with its segment",
                        self.z_epoch.elapsed().as_secs_f64(),
                        zfile::trace_name(name)
                    );
                }
                self.z_file_removed(&zfile::zpg_name(fields.0, fields.1));
            }
        }
    }

    /// `path`, a file the store has retired -- a log file or a temp name a
    /// durable manifest covers, a segment, its index or its form file that
    /// no manifest to come names, a name a failed promotion made --
    /// unlinked: the one way the segment work lets such a file go. One
    /// whose unlink fails is counted, and tried again (`unlink_owed`): its
    /// failure was dropped, and the file stood for the life of the open,
    /// its room taken with nothing to say so.
    pub(super) fn unlink_retired(&mut self, path: PathBuf) {
        // A freed inode is a wait on the device.
        let _io = self.r.unlend();
        vault::door_waits("frees a file");
        if let Err(e) = vault::remove_file(&path) {
            self.unlink_failed(path, &e);
        }
    }

    /// A file no manifest names whose unlink the system refused with `e`: the
    /// segment work's own or an open's, kept to be tried again.
    #[cold]
    #[inline(never)]
    pub(super) fn unlink_failed(&mut self, path: PathBuf, e: &std::io::Error) {
        if e.kind() == std::io::ErrorKind::NotFound {
            return;
        }
        SealCounts::add(&self.shared.seal_counts.unlinks_failed, 1);
        if self.unlinks_owed.iter().any(|o| o.path == path) {
            return;
        }
        if self.unlinks_owed.len() < UNLINKS_OWED_MOST {
            let wait = self.shared.second(MERGE_RETRY_FIRST);
            self.unlinks_owed.push(UnlinkOwed {
                path,
                at: std::time::Instant::now() + wait,
                wait,
            });
            self.unlinks_counted();
        }
    }

    fn unlinks_counted(&self) {
        self.shared
            .seal_counts
            .unlinks_owed
            .store(self.unlinks_owed.len() as u64, AtomicOrdering::Relaxed);
    }

    /// The unlinks owed and due, tried again: at a turn of the segment
    /// work's loop, or where it has none at a landing (`retire_covered`).
    #[inline]
    pub(super) fn unlink_owed(&mut self) {
        if !self.unlinks_owed.is_empty() {
            self.unlink_owed_at(std::time::Instant::now());
        }
    }

    /// `unlink_owed` as of `now`: the first `UNLINKS_A_TURN` due, in the
    /// order they were retired. A name a live segment has again -- a
    /// promotion asks for the same names at each try -- is nobody's to
    /// remove and is owed no longer.
    #[cold]
    #[inline(never)]
    pub(super) fn unlink_owed_at(&mut self, now: std::time::Instant) {
        if self.unlinks_owed.iter().all(|o| o.at > now) {
            return;
        }
        let live: std::collections::HashSet<PathBuf> = {
            let _op = self.op();
            self.segs()
                .iter()
                .flat_map(|s| {
                    [
                        Some(s.name.clone()),
                        Db::ord_name_for(&s.name),
                        zfile::zpg_name_for(&s.name),
                    ]
                })
                .flatten()
                .map(|n| self.dir.join(n))
                .collect()
        };
        // Nothing is lent here: a turn of the loop is in no operation, and a
        // landing's (`retire_covered`) has said it holds nothing.
        vault::door_waits("frees the files it owes");
        let mut tries = UNLINKS_A_TURN;
        self.unlinks_owed.retain_mut(|o| {
            if live.contains(&o.path) {
                return false;
            }
            if tries == 0 || o.at > now {
                return true;
            }
            tries -= 1;
            match vault::remove_file(&o.path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    o.wait = (o.wait * 2).min(MERGE_RETRY_MOST);
                    o.at = now + o.wait;
                    true
                }
                _ => false,
            }
        });
        self.unlinks_counted();
    }

    /// The form file `name`, which no segment has any more, given a dead
    /// name for the idle tick to unlink, or unlinked here where the segment
    /// work is inline (`retire_seg`).
    #[cold]
    #[inline(never)]
    pub(super) fn z_file_removed(&mut self, name: &str) {
        let zpg = self.dir.join(name);
        if self.wake.is_some() {
            let n = self.shared.next_dead.fetch_add(1, AtomicOrdering::Relaxed);
            let dead = self.dir.join(zfile::zpg_dead_name(n));
            if vault::rename(&zpg, &dead).is_ok() {
                self.spares.push(dead);
                return;
            }
        }
        self.unlink_retired(zpg);
    }

    /// A merge is due when any one range has accumulated `l0_trigger`
    /// aligned pieces, or, before the first partitioning, when that many
    /// full-range segments have piled up.
    pub(super) fn maybe_compact(&mut self) -> Result<()> {
        self.maybe_compact_at(self.opts.l0_trigger)
    }

    /// `maybe_compact` with the trigger given: a range is due at `trigger`
    /// pieces.
    pub(super) fn maybe_compact_at(&mut self, trigger: usize) -> Result<()> {
        self.plan_once(trigger)?;
        if self.replan_owed {
            return self.replan(trigger);
        }
        Ok(())
    }

    /// A plan that collected a landing before it could act gave up and
    /// owes another (`replan_owed`): made at once, against the store as
    /// that landing left it, through the hold as every plan is. A landing
    /// is collected at most once, so the merges in flight bound how deep
    /// this goes. Out of line, so that a plan that owes nothing pays one
    /// test for it.
    #[cold]
    #[inline(never)]
    pub(super) fn replan(&mut self, trigger: usize) -> Result<()> {
        self.replan_owed = false;
        self.maybe_compact_at(trigger)
    }

    /// One plan of the merges `maybe_compact_at` makes: its body, inlined
    /// there, its one caller, as it was before the plan could be owed.
    #[inline(always)]
    pub(super) fn plan_once(&mut self, trigger: usize) -> Result<()> {
        self.merge_why.0 = trigger;
        // Collect a finished merge BEFORE deciding. Its outputs are the
        // partitions the decision depends on, and deciding first meant
        // deciding against a store that still looked unpartitioned: every
        // merge then took the full re-partitioning path and the
        // incremental one never ran once in a whole load.
        self.join_finished()?;
        plan_hold_wait(&self.shared);
        // Level 0 is newer than the level below it, every piece of it, so
        // a partition merge may take only a prefix of a range's pieces by
        // age: the pieces present when it starts.
        // One selection rule for both schedulers, so they cannot drift: a
        // range is due when it holds `l0_trigger` pieces, a piece not
        // aligned to the live ranges selects every range it overlaps, and
        // before the first partitioning the trigger counts every piece.
        // The trace's marks are taken out of line: a plan that is not
        // traced pays a test at each and nothing else.
        if self.merge_trace {
            self.plan_mark(0);
        }
        let due_all = self.merge_due(trigger, false);
        if self.merge_trace {
            self.plan_mark(1);
        }
        match due_all {
            None => {
                if self.l0_len() >= trigger || self.whole_dead() {
                    if self.opts.promote() && self.promote_unpartitioned()? {
                        return Ok(());
                    }
                    if self.whole_refused() {
                        return Ok(());
                    }
                    return self.start_compact(None, false);
                }
                Ok(())
            }
            Some(due) if !due.is_empty() => {
                // Beside merges in flight under `merge_parallel`, the ranges
                // they hold are not due again: the next merge takes the
                // next capped run of the rest. At one, a merge in flight
                // defers the start whatever is due, as it always has.
                let due = if self.merges_room() > 1 && !self.compacting.is_empty() {
                    // No two merges in flight hold one range
                    // (`merges_meet`).
                    let mut held: Vec<Fence> = self
                        .compacting
                        .iter()
                        .flat_map(|m| m.fences.iter().flatten().cloned())
                        .collect();
                    held.sort_unstable();
                    due.into_iter()
                        .filter(|(lo, hi)| fences_met(&held, lo, hi).is_empty())
                        .collect()
                } else {
                    due
                };
                if due.is_empty() {
                    if self.merge_trace {
                        eprintln!(
                            "plantrace t={:.6} trigger {} chain {} due_ms {:.1} held-all inflight {}",
                            mono_secs(),
                            trigger,
                            self.merge_why.1,
                            (self.plan_marks[1] - self.plan_marks[0]) * 1e3,
                            self.compacting.len()
                        );
                    }
                    return Ok(());
                }
                let due_free_n = due.len();
                let due = if self.opts.promote() {
                    self.promote_ranges(due)?
                } else {
                    due
                };
                let (due, refused) = self.past_kept_out(due, trigger, false);
                if due.is_empty() {
                    if refused.is_some() {
                        self.refused_due = refused;
                    }
                    return Ok(());
                }
                let rest_n = due.len();
                if self.merge_trace {
                    self.plan_mark(2);
                }
                let due = self.cap_due(due);
                if self.merge_trace {
                    self.plan_mark(3);
                    let m = self.plan_marks;
                    // The plan's trace (`SUPDB_MERGE_TRACE`): what each
                    // step of it took, the ranges in key order with the
                    // pieces each holds, and which the capped run took.
                    let mut parts: Vec<Fence> = self
                        .segs()
                        .iter()
                        .filter(|s| s.level > 0)
                        .map(|s| (s.lo.clone(), s.hi.clone()))
                        .collect();
                    parts.sort();
                    parts.dedup();
                    let mut by = vec![0usize; parts.len()];
                    let mut wide = 0usize;
                    for s in self.segs().iter().filter(|s| s.level == 0) {
                        match parts.binary_search(&(s.lo.clone(), s.hi.clone())) {
                            Ok(i) => by[i] += 1,
                            Err(_) => wide += 1,
                        }
                    }
                    let took: Vec<String> = due
                        .iter()
                        .map(|f| match parts.binary_search(f) {
                            Ok(i) => format!("{i}:{}", by[i]),
                            Err(_) => "?".to_string(),
                        })
                        .collect();
                    eprintln!(
                        "plantrace t={:.6} trigger {} chain {} due_ms {:.1} promote_ms {:.1} cap_ms {:.1} ranges {} due_free {} after_promote {} inflight {} room {} wide {} took [{}] by [{}]",
                        mono_secs(),
                        trigger,
                        self.merge_why.1,
                        (m[1] - m[0]) * 1e3,
                        (m[2] - m[1]) * 1e3,
                        (m[3] - m[2]) * 1e3,
                        parts.len(),
                        due_free_n,
                        rest_n,
                        self.compacting.len(),
                        self.merges_room(),
                        wide,
                        took.join(" "),
                        by.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(" ")
                    );
                }
                self.start_compact(Some(due), false)
            }
            Some(_) => Ok(()),
        }
    }

    /// The most partition merges that may be in flight now:
    /// `Options::merge_parallel`, or `merge_parallel_quiet` where it is
    /// more, the writer's last commit saw no read since the one before, no
    /// read having come since (`Shared::write_quiet`), and the compact form
    /// is installed; and no more than the memory has room to hold the
    /// outputs of, where those are memory files (`outputs_room`).
    pub(super) fn merges_room(&self) -> usize {
        let base = self.opts.merge_parallel().max(1);
        let most = if self.opts.merge_parallel_quiet > base
            && self.shared.write_quiet.load(AtomicOrdering::Acquire)
            && self.shared.zgate.is_z()
        {
            self.opts.merge_parallel_quiet
        } else {
            base
        };
        if self.compacting.is_empty() {
            return most;
        }
        most.min(self.outputs_room())
    }

    /// The most files the merges and the form files' builds may write at
    /// once (`zselect::outputs_most`), but for a build a merge's start has
    /// told to stop (`z_give_way`), until it looks: under a cipher each is memory the
    /// kernel cannot take back until it is durable. A store in the clear
    /// has no such bound, nor one whose memory has none.
    #[inline]
    pub(super) fn outputs_room(&self) -> usize {
        if self.shared.mem_files().is_none() {
            return usize::MAX;
        }
        self.outputs_room_read()
    }

    #[cold]
    #[inline(never)]
    fn outputs_room_read(&self) -> usize {
        if let Some(n) = self.opts.inject().and_then(|i| i.outputs_room()) {
            return n;
        }
        let part = self.opts.partition_limit() as u64;
        self.shared
            .budget(&self.opts)
            .map_or(usize::MAX, |b| zselect::outputs_most(b.limit, part))
    }

    /// A mark of the plan's trace, on the clock its lines print.
    #[cold]
    #[inline(never)]
    pub(super) fn plan_mark(&mut self, i: usize) {
        self.plan_marks[i] = mono_secs();
    }

    /// The landing's chain and the idle plan: merges planned at `trigger`
    /// until as many run as may (`Options::merge_parallel`) or a plan
    /// starts none.
    pub(super) fn plan_merges(&mut self, trigger: usize) -> Result<()> {
        loop {
            let before = self.compacting.len();
            self.maybe_compact_at(trigger)?;
            let after = self.compacting.len();
            if after <= before || after >= self.merges_room() {
                break;
            }
        }
        Ok(())
    }

    /// `plan_merges` outside a landing. A plan lands the merges it finds
    /// ended (`plan_once`), and in a store at rest no landing follows.
    fn plan_and_join(&mut self, trigger: usize) -> Result<()> {
        self.and_join(|m| m.plan_merges(trigger))
    }

    /// `work`, which may land merges outside `collect`, and then the look for
    /// what may be joined that their landing there would have made.
    pub(super) fn and_join(&mut self, work: impl FnOnce(&mut Maint) -> Result<()>) -> Result<()> {
        let landed = |m: &Maint| m.shared.seal_counts.merges.load(AtomicOrdering::Relaxed);
        let before = landed(self);
        work(self)?;
        if landed(self) != before && self.join_ranges(false)? {
            // Inline, the next commit lands a join begun here.
            self.flush_merge = !self.compacting.is_empty();
        }
        Ok(())
    }

    /// The due ranges one merge takes under the landing's plan
    /// (`Options::merge_bytes_cap`, with `merge_chains`): from the range
    /// that holds the most pieces, the lowest of several that hold as
    /// many, in key order, the partitions' bytes summed up to the cap and
    /// at least one range, the rest left due for the plan the landing
    /// makes. A merge over every due range landed all of them at once at
    /// its end, and under a bound a full rewrite's pass read beside it the
    /// whole way. A wide piece's ranges stay one merge whatever the cap
    /// (`cover_inputs`).
    ///
    /// Taken from the lowest key whatever each held, the run starved the
    /// ranges behind it where the writer outran the merges: every range
    /// due at once, the first few merged again each time they reached the
    /// trigger, four pieces a merge, and the rest never reached -- under
    /// 332 MiB at thirty million keys the first four of 92 ranges were
    /// merged eleven times each while the others stood at 40 and 58
    /// pieces. A store that keeps up merges in the order it did: its due
    /// ranges hold the trigger's count, and the tie is the lowest key's.
    ///
    /// Past the pieces the room allows, where the writer waits for the merge
    /// to land (`Db::pieces_over`), no more ranges than give back the pieces a
    /// seal adds (`pieces_wanted`): what the writer waits for, and the
    /// shortest merge that ends its wait.
    pub(super) fn cap_due(&self, due: Vec<Fence>) -> Vec<Fence> {
        let cap = self.opts.merge_bytes_cap();
        if cap == 0 || !self.opts.merge_chains() || due.len() <= 1 {
            return due;
        }
        let (from, held) = self.most_pieces(&due);
        let wanted = self.pieces_wanted();
        let parts = &self.segs()[..self.segs().partition_point(|s| s.level > 0)];
        let mut taken: Vec<Fence> = Vec::new();
        let mut bytes = 0u64;
        let mut gives = 0usize;
        for (f, n) in due.into_iter().zip(held).skip(from) {
            if gives >= wanted {
                break;
            }
            let size = part_at(parts, &f.0, &f.1)
                .and_then(|i| vault::len(self.dir.join(&parts[i].name)).ok())
                .unwrap_or(0);
            if !taken.is_empty() && bytes.saturating_add(size) > cap {
                break;
            }
            bytes = bytes.saturating_add(size);
            gives += n;
            taken.push(f);
        }
        taken
    }

    /// The pieces after which a merge takes no further range: those the last
    /// seal added, where more stand than the room allows, and no bound
    /// otherwise.
    fn pieces_wanted(&self) -> usize {
        match &self.shared.table_pool.2 {
            Some(room)
                if pieces_standing(self.segs())
                    > room.piece_allow.load(AtomicOrdering::Relaxed) =>
            {
                room.seal_pieces.load(AtomicOrdering::Relaxed).max(1)
            }
            _ => usize::MAX,
        }
    }

    /// Which of `due`, the due ranges in key order, holds the most pieces
    /// cut at its fences, the first of those that hold as many, and how many
    /// each holds. One walk of the pieces, each found among the ranges by its
    /// lower fence.
    pub(super) fn most_pieces(&self, due: &[Fence]) -> (usize, Vec<usize>) {
        // The search below is by the lower fence, and the tie is the
        // lowest key's: both rest on the ranges' order.
        debug_assert!(due.windows(2).all(|w| w[0].0 < w[1].0));
        let mut held = vec![0usize; due.len()];
        for s in self.segs().iter().filter(|s| s.level == 0) {
            if let Ok(i) = due.binary_search_by(|f| f.0.as_slice().cmp(s.lo.as_slice())) {
                if due[i].1 == s.hi {
                    held[i] += 1;
                }
            }
        }
        let most = held.iter().copied().max().unwrap_or(0);
        (held.iter().position(|&n| n == most).unwrap_or(0), held)
    }

    /// Try to promote the aligned pieces of each of `due`'s ranges instead
    /// of merging them; return the ranges that still need a merge.
    ///
    /// A range qualifies when its partition's last key lies below every
    /// piece's first key and the pieces are disjoint in key order. Then the
    /// partition keeps its data and its fence closes at the first piece's
    /// first key, and each piece becomes a partition running to the next
    /// piece's first key, the last inheriting the range's upper fence. A
    /// piece and a partition are the same file from the same writer; only
    /// the name and the level differ, so this is hard links, one manifest
    /// write, and the old names unlinked -- in that order, so a crash on
    /// either side of the manifest leaves exactly one complete set for the
    /// orphan sweep to reconcile.
    ///
    /// A range that holds a segment no merge may take now is promoted no
    /// more than it is merged, and one whose promotion fails is such a
    /// range from then on (`promotion_failed`): both are left to
    /// `past_kept_out`, and the ranges beside go on. Where the filesystem
    /// takes no link, this range and those after it are left to the merge,
    /// and the next call asks again. The error is one that is kept: a
    /// failed sync, or a manifest's.
    pub(super) fn promote_ranges(&mut self, due: Vec<Fence>) -> Result<Vec<Fence>> {
        let mut rest = Vec::new();
        let flying: Vec<String> = self
            .compacting
            .iter()
            .flat_map(|m| m.inputs.iter().cloned())
            .collect();
        let flying = Among::of(&flying);
        let out = self.names_kept_out();
        let mut due = due.into_iter();
        while let Some(f) = due.next() {
            // The range's pieces: those cut at its fences and, for the last
            // range, those cut open-ended against an older set of fences,
            // whose range reached at least as low -- a tail's, named while
            // the piece ahead of it was in flight, whose landing promoted
            // that piece and closed the partition the tail was aligned to.
            // Such a piece is promoted on its keys as an aligned one is: a
            // promotion checks every key against the partition's last and
            // the pieces' order, and the fence in the name says nothing a
            // check does not. Left to the merge, an ordered load whose
            // seals overlap merged its last partitions at every landing.
            let candidate = |s: &Seg| {
                s.level == 0
                    && ((s.lo == f.0 && s.hi == f.1)
                        || (f.1.is_none() && s.hi.is_none() && s.lo <= f.0))
            };
            let np = self.segs().partition_point(|s| s.level > 0);
            let part = part_at(&self.segs()[..np], &f.0, &f.1);
            // The segments a piece over the range may be among.
            let over = self.pieces_at(np, part);
            let mut pieces: Vec<usize> = over
                .clone()
                .filter(|&i| candidate(&self.segs()[i]))
                .collect();
            let Some(pi) = part else {
                self.z_refused("promotion: no partition over the range");
                rest.push(f);
                continue;
            };
            if !out.is_empty()
                && pieces
                    .iter()
                    .chain([&pi])
                    .any(|&i| out.contains(&self.segs()[i].name))
            {
                rest.push(f);
                continue;
            }
            if flying.has(&self.segs()[pi].name)
                || pieces.iter().any(|&i| flying.has(&self.segs()[i].name))
            {
                self.z_refused(&format!(
                    "promotion: {} or a piece over it is a merge's input",
                    self.segs()[pi].name
                ));
                rest.push(f);
                continue;
            }
            // A piece over the range and not cut at its fences -- one a
            // merge's landing left over ranges it was not cut at -- may be
            // older than the pieces promoted, and a promoted piece becomes
            // a partition, older than every piece: that piece's values
            // would read as newer than theirs. The range is merged instead.
            let unaligned = self.segs()[over]
                .iter()
                .any(|s| !candidate(s) && fences_overlap(&s.lo, &s.hi, &f.0, &f.1));
            if unaligned {
                self.z_refused(&format!(
                    "promotion: a piece over {} is cut at other fences",
                    self.segs()[pi].name
                ));
                rest.push(f);
                continue;
            }
            // The partition's last key, or nothing if it is empty: one that
            // does not read leaves the range to the merge, which refuses a
            // damaged input by its name.
            let floor: Option<Vec<u8>> = match self.segs()[pi].last_key() {
                Ok(k) => k.map(<[u8]>::to_vec),
                Err(e) => {
                    self.z_refused(&format!("promotion: {e}"));
                    rest.push(f);
                    continue;
                }
            };
            // Counted before the renames, which change the fences the
            // count reads.
            let open_cut = pieces
                .iter()
                .filter(|&&i| {
                    let s = &self.segs()[i];
                    !(s.lo == f.0 && s.hi == f.1)
                })
                .count() as u64;
            match self.promotion_chain(&f, floor, &mut pieces) {
                Some(bounds) => {
                    // Piece i takes (bounds[i], bounds[i+1]); the partition
                    // keeps its low fence and closes at bounds[0].
                    let mut renames: Vec<(usize, Fence)> = Vec::with_capacity(pieces.len() + 1);
                    renames.push((pi, (f.0.clone(), Some(bounds[0].clone()))));
                    for (j, &si) in pieces.iter().enumerate() {
                        let hi = if j + 1 < pieces.len() {
                            Some(bounds[j + 1].clone())
                        } else {
                            f.1.clone()
                        };
                        renames.push((si, (bounds[j].clone(), hi)));
                    }
                    match self.promote(renames, &[], (pieces.len() as u64, open_cut))? {
                        Promotion::Made => {}
                        Promotion::Left => rest.push(f),
                        Promotion::NoLinks => {
                            rest.push(f);
                            rest.extend(due.by_ref());
                        }
                    }
                }
                None => rest.push(f),
            }
        }
        // A range refused for a piece over it that a later range's
        // promotion took -- an open-ended piece over the last ranges,
        // promoted at the last -- has nothing left to merge, unless its
        // partition holds a record with no value, which is due by itself
        // (`merge_due`).
        let np = self.segs().partition_point(|s| s.level > 0);
        rest.retain(|f| {
            let part = part_at(&self.segs()[..np], &f.0, &f.1);
            part.is_some_and(|i| self.segs()[i].bare)
                || self.segs()[self.pieces_at(np, part)]
                    .iter()
                    .any(|s| fences_overlap(&s.lo, &s.hi, &f.0, &f.1))
        });
        Ok(rest)
    }

    /// Where the live segments hold the pieces that may stand over the
    /// partition at `part`, of `np`: the run aligned to it while every
    /// piece is aligned to one (`State::l0_aligned`), and every piece
    /// otherwise, or with no partition named.
    fn pieces_at(&self, np: usize, part: Option<usize>) -> std::ops::Range<usize> {
        let st = self.r.state();
        match part {
            Some(i) if st.l0_aligned => {
                let (from, to) = State::aligned_run(&st.segs[i].lo, &st.segs[np..]);
                np + from..np + to
            }
            _ => np..st.segs.len(),
        }
    }

    /// Before the first partitioning: if the full-range segments are
    /// disjoint in key order, they become the first partitions as they
    /// are, tiling the space from the bottom.
    ///
    /// One piece qualifies too, and refusing it was expensive. A flush that
    /// leaves a single full-range piece -- every store up to about one seal,
    /// which is every rung of the suite's `quick` ladder below 300k keys --
    /// fell through to a merge that read that piece back and wrote it out
    /// again as one partition covering the same range. Measured at 100k keys:
    /// a quarter of the load window, and 4.06 device bytes a stored byte
    /// against 2.63 without it, where 300k keys -- two pieces, so promotion
    /// already fired -- spent nothing and wrote 2.69.
    ///
    /// Two conditions keep the promoted store the shape the merge would have
    /// left. The piece must fit a partition, or a merge would have cut it
    /// into several and promotion would not be the same store; and it must
    /// carry no tombstone, because a merge writes the bottom level and drops
    /// them, and a promotion keeps the file exactly as it is.
    ///
    /// A partitioned store answers false here, whoever asks. The full flush
    /// asked on every round, partitioned or not, and pieces that happened to
    /// be disjoint became partitions from the bottom over ranges partitions
    /// already held; it took a merge in flight holding pieces back for a
    /// flush to meet more than one of them.
    pub(super) fn promote_unpartitioned(&mut self) -> Result<bool> {
        if self.segs().iter().any(|s| s.level > 0) {
            return Ok(false);
        }
        let mut pieces: Vec<usize> = self
            .segs()
            .iter()
            .enumerate()
            .filter(|(_, s)| s.level == 0)
            .map(|(i, _)| i)
            .collect();
        let in_flight = self.in_flight_inputs();
        if pieces.is_empty() || pieces.iter().any(|&i| in_flight.has(&self.segs()[i].name)) {
            if !pieces.is_empty() {
                self.z_refused("promotion: a full-range piece is a merge's input");
            }
            return Ok(false);
        }
        if pieces.len() == 1 {
            let s = &self.segs()[pieces[0]];
            if s.tombs {
                return Ok(false);
            }
            let pb = self.opts.partition_limit() as u64;
            match vault::len(self.dir.join(&s.name)) {
                Ok(len) if len <= pb => {}
                _ => return Ok(false),
            }
        }
        let out = self.names_kept_out();
        if !out.is_empty() && self.segs().iter().any(|s| out.contains(&s.name)) {
            return Ok(false);
        }
        let whole: Fence = (Vec::new(), None);
        let Some(bounds) = self.promotion_chain(&whole, None, &mut pieces) else {
            return Ok(false);
        };
        let mut renames: Vec<(usize, Fence)> = Vec::with_capacity(pieces.len());
        for (j, &si) in pieces.iter().enumerate() {
            let lo = if j == 0 {
                Vec::new()
            } else {
                bounds[j].clone()
            };
            let hi = if j + 1 < pieces.len() {
                Some(bounds[j + 1].clone())
            } else {
                None
            };
            renames.push((si, (lo, hi)));
        }
        Ok(self.promote(renames, &[], (0, 0))? == Promotion::Made)
    }

    /// The promotion that gives each of `renames`' segments its new fence,
    /// and what came of it: left where a name refuses it
    /// (`promotion_names`), and where it failed and was put back
    /// (`promotion_failed`). An error is one that is kept. `counted` is
    /// the pieces to count promoted, and those of them cut open-ended;
    /// `gone` are partitions that hold no key, whose ranges the renames
    /// give to a neighbour, retired with the old names.
    pub(super) fn promote(
        &mut self,
        renames: Vec<(usize, Fence)>,
        gone: &[usize],
        counted: (u64, u64),
    ) -> Result<Promotion> {
        let inputs: Vec<String> = renames
            .iter()
            .map(|r| &r.0)
            .chain(gone)
            .map(|&si| self.segs()[si].name.clone())
            .collect();
        match self.promotion_names(renames) {
            Ok(Some(named)) => self.apply_promotion(inputs, named, gone, counted),
            Ok(None) => Ok(Promotion::Left),
            Err(e) => self.promotion_failed(inputs, e).map(|()| Promotion::Left),
        }
    }

    /// A segment this store wrote, opened to be installed: an index its
    /// open rebuilt is counted (`Db::ord_rebuilt_at_install`).
    pub(super) fn count_install(&self, seg: &Seg) {
        seg.born
            .store(self.shared.readers.birth(), AtomicOrdering::Relaxed);
        if seg.ord_rebuilt {
            self.shared
                .ord_rebuilt_at_install
                .fetch_add(1, AtomicOrdering::Relaxed);
        }
    }

    /// Give each segment its new fence and level by hard link, publish,
    /// then unlink the old names.
    /// The renames are `promotion_names`' of the store as it stands, and
    /// a promotion that fails before its publish leaves the store as it
    /// stood, its links taken back (`unlink_promoted`), and is not made
    /// again at once (`promotion_failed`). A link refused for good
    /// (`Linked::NoLinks`) is no failure: the merge does without one.
    pub(super) fn apply_promotion(
        &mut self,
        inputs: Vec<String>,
        named: Vec<(usize, String, String)>,
        gone: &[usize],
        counted: (u64, u64),
    ) -> Result<Promotion> {
        let (mut linked, mut no_links) = (0, false);
        let made = self.link_promoted(&named, gone, &mut linked, &mut no_links);
        let Linked { segs, replaced } = match made {
            Ok(made) => made,
            Err(e) => {
                self.unlink_promoted(&named[..linked]);
                if no_links {
                    return Ok(Promotion::NoLinks);
                }
                return self.promotion_failed(inputs, e).map(|()| Promotion::Left);
            }
        };
        // Past the last step that can refuse it, and before a reader can
        // see it: whoever finds the partitions finds them counted.
        let counts = &self.shared.seal_counts;
        SealCounts::add(&counts.promoted, counted.0);
        SealCounts::add(&counts.promoted_open, counted.1);
        SealCounts::add(&counts.ranges_given, gone.len() as u64);
        let empty: Vec<String> = gone.iter().map(|&i| self.segs()[i].name.clone()).collect();
        self.publish_segs(segs);
        for (old, new) in &replaced {
            self.builds_follow(old, new);
            self.advice_follows(old, new, false);
        }
        self.publish()?;
        self.shared
            .merge_put_off_for
            .store(0, AtomicOrdering::Relaxed);
        let retired = named.into_iter().map(|(_, old, _)| old).chain(empty);
        self.retire_segs(&retired.collect::<Vec<String>>());
        Ok(Promotion::Made)
    }

    /// The new names of a promotion that failed before its publish
    /// removed: they are made of the segments' ids, sequences and fences,
    /// so the next try of the same promotion asks for the same ones, and a
    /// link onto a name that stands is refused. The names alone, and only
    /// those this promotion linked: the ordered index and the form file go
    /// by the id and the sequence, which the live old name shares.
    #[cold]
    #[inline(never)]
    pub(super) fn unlink_promoted(&mut self, linked: &[(usize, String, String)]) {
        for (_, _, new) in linked {
            self.unlink_retired(self.dir.join(new));
        }
    }

    /// `old` linked under `new` in the store's directory.
    pub(super) fn link_name(&self, old: &str, new: &str) -> Result<vault::Linked> {
        #[cfg(test)]
        {
            let (refused, asked) = &self.shared.refuse_links;
            let code = refused.load(AtomicOrdering::Acquire);
            if code != 0 {
                asked.fetch_add(1, AtomicOrdering::AcqRel);
                let e = std::io::Error::from_raw_os_error(code);
                return if vault::takes_no_link(&e) {
                    Ok(vault::Linked::NoLinks(e))
                } else {
                    Err(e)
                };
            }
        }
        match vault::hard_link(self.dir.join(old), self.dir.join(new)) {
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                self.link_over_former(old, new, e)
            }
            r => r,
        }
    }

    /// `link_name` where a file stands at `new`: a name no live segment
    /// has is one `old`'s segment had before and whose unlink failed, since
    /// a name says its segment's id (`Maint::fold_ranges` gives a partition
    /// back a range it had). That name is removed and the link made; left
    /// standing it refused the same step at every flush. Where the system
    /// refuses the removal again, the name is not to be had, and the ranges
    /// are merged as where no link is (`Linked::NoLinks`): no flush answers
    /// an error for a name.
    #[cold]
    #[inline(never)]
    fn link_over_former(&self, old: &str, new: &str, e: std::io::Error) -> Result<vault::Linked> {
        let live =
            |s: &std::sync::Arc<Seg>| s.name == new || vault::one_name(&self.dir, &s.name, new);
        if self.segs().iter().any(live) {
            return Err(e);
        }
        let at = self.dir.join(new);
        match vault::remove_file(&at) {
            Ok(()) => vault::hard_link(self.dir.join(old), at),
            Err(e) => Ok(vault::Linked::NoLinks(e)),
        }
    }

    /// A promotion up to its publish: each segment linked under its new
    /// name and opened there, the links made durable, and the live set
    /// that has them. `linked` counts the names made, and `no_links` says
    /// the error is a link's, refused for good. The segments replaced are
    /// left as they stood, whatever the outcome: what a promoted one takes
    /// over it shares.
    pub(super) fn link_promoted(
        &mut self,
        named: &[(usize, String, String)],
        gone: &[usize],
        linked: &mut usize,
        no_links: &mut bool,
    ) -> Result<Linked> {
        let mut segs = self.segs().to_vec();
        let mut replaced = Vec::with_capacity(named.len());
        for (si, old, new) in named {
            let si = *si;
            if let vault::Linked::NoLinks(e) = self.link_name(old, new)? {
                *no_links = true;
                return Err(e);
            }
            *linked += 1;
            // A segment is immutable once open, so the promoted one is
            // opened again under its new name: the partition's fences and
            // level come from the name. Its key index's checksum row is not
            // read again: the link is the same file, whose open under the
            // old name read it, and reading it again was most of the
            // promotion a drain waits for, 6-7 ms for a run of three
            // hundred thousand keys.
            // Read as the old name's reader read it: checked as it is read
            // where that reader had pieces left to its reads, an open's
            // under `AtFirstRead`, through the checks it made, so that what
            // it verified is not hashed again and a piece that failed under
            // it stays failed; and unchecked where it had none, the open
            // having verified it or its writer handed it. Checks that are
            // done say nothing of the directory's order, which only a
            // verifying open and a checked walk ask, so it is asked before
            // they are let go (`Maint::key_check_return`).
            let random = self.opens_random();
            let first_read = |checks| {
                Seg::open_first_read(
                    self.shared.home(&self.dir),
                    new,
                    random,
                    self.opts.read_advice != ReadAdvice::Normal,
                    self.opts.segment.checksums,
                    &self.shared.store_checks,
                    Some(checks),
                )
            };
            let plain = || {
                Seg::open_full(
                    self.shared.home(&self.dir),
                    new,
                    random,
                    self.opts.read_advice != ReadAdvice::Normal,
                    self.opts.segment.checksums,
                    KeyRow::Reopened,
                    None,
                )
            };
            let opened = match segs[si].lazy.as_ref().and_then(|l| l.keys.clone()) {
                Some(checks) if !checks.all() => first_read(checks),
                Some(checks) => match plain() {
                    Ok(seg) if !seg.blob.0.directory_ascends() => first_read(checks),
                    opened => opened,
                },
                None => plain(),
            };
            let mut seg = opened.map_err(|e| input_failed(&self.dir, "promotion", old, e))?;
            self.count_install(&seg);
            // What the old name's open found of its records goes with the
            // file: a partition the open found holding a record with no
            // value, its fence closed by the pieces promoted above it,
            // holds it still (`Seg::bare`).
            seg.learned_from(&segs[si]);
            // A file nothing verified is not verified by a new name, and a
            // file verified is not unverified by one: the plain open above
            // is of a segment whose checks were done or that nothing checks,
            // so the old segment says which.
            if let Some(old) = segs[si].lazy.as_deref().filter(|old| old.unverified) {
                let new = SegLazy::unverified();
                if let Some(c) = old.build_checks.get() {
                    let _ = new.build_checks.set(c.clone());
                }
                seg.lazy = Some(Box::new(new));
            }
            // A partition whose fence closes under the pieces promoted
            // above it is the partition it was, over the same bytes and
            // under the same form file's name: what the store decided of it
            // and the form file that serves it are taken over
            // (`Seg::take_over`). Dropped on purpose is what stands on its
            // fences or its reader: the ranks and the bounds a piece keeps
            // against the partitions, which no partition is asked for, and
            // the identity of its key sequence, by which a cached block
            // vouches for its keys' ranks, since the blocks are cut and the
            // last one ends by the fences that have changed.
            seg.take_over(&segs[si]);
            // The open above read the ordered index whole, where the form
            // file serving the partition had its pages dropped: dropped again.
            if seg.z.get().is_some() && z_drop_now(&self.opts, &self.shared) {
                seg.drop_ord_again(&self.dir);
            }
            let seg = std::sync::Arc::new(seg);
            replaced.push((std::mem::replace(&mut segs[si], seg.clone()), seg));
        }
        for &i in gone.iter().rev() {
            debug_assert!(segs[i].level > 0 && segs[i].blob.keys() == 0);
            segs.remove(i);
        }
        // A promotion decided over a file that did not read is not named,
        // as a merge's outputs are not (`compact_run`). A piece of keys
        // that failed its check between a segment's first key and its last
        // is no question of a promotion, which copies nothing: the reads
        // answer it, before and after (`Reader::lazy_end`), and the merge
        // that takes the segment.
        vault::check(&self.dir)?;
        self.dir_sync()?;
        self.rank_before_publish(&segs)?;
        Ok(Linked { segs, replaced })
    }

    /// A promotion's renames as names: each segment whose fences change,
    /// with its name and the one it takes -- the id and the covered
    /// sequence kept, the prefix and the fences new. Nothing, and the
    /// promotion refused, where a segment's new name and its old one are
    /// one name in the directory: two names past what a directory takes
    /// whose short forms' hashes collide (`vault::fitted`), which a link
    /// cannot tell apart. The range is then left to the merge, whose
    /// outputs take ids of their own.
    pub(super) fn promotion_names(
        &self,
        renames: Vec<(usize, Fence)>,
    ) -> Result<Option<Vec<(usize, String, String)>>> {
        let segs = self.segs();
        let mut named: Vec<(usize, String, String)> = Vec::with_capacity(renames.len());
        for (si, (lo, hi)) in renames {
            let old = segs[si].name.clone();
            // Keep the id and covered-sequence fields verbatim; only the
            // prefix and the fences change.
            let stem = old.trim_end_matches(".sup");
            let fields: Vec<&str> = stem.split('-').collect();
            if fields.len() < 3 {
                return Err(err("promotion: segment name is malformed"));
            }
            let new = format!(
                "par-{}-{}-{}-{}.sup",
                fields[1],
                fields[2],
                fence_hex(&lo),
                hi.as_deref().map(fence_hex).unwrap_or_default()
            );
            if new == old {
                continue;
            }
            if vault::one_name(&self.dir, &old, &new) {
                self.z_refused(&format!(
                    "promotion: {old} and its new name are one name in the directory"
                ));
                return Ok(None);
            }
            named.push((si, old, new));
        }
        Ok(Some(named))
    }

    /// `publish` for a drain's landing: the slot written and the sequence
    /// named, the fdatasync owed (`sync_owed_slot`).
    pub(super) fn publish_unsynced(&mut self) -> Result<()> {
        // A wait on the device, the names' envelopes written and synced
        // before the slot that says them (`Reader::unlend`).
        let _io = self.r.unlend();
        debug_assert!(
            !self.seal_between_phases(),
            "a manifest written while a seal's segments are published and not durable"
        );
        SealCounts::add(&self.shared.seal_counts.publishes, 1);
        self.manifest_seq += 1;
        // The slot the last durable publish did not write, which a slot
        // still owed its sync from before is already in: written over, it
        // was never the only newer manifest on the device.
        let to = self.slot.next();
        self.watch_slot(to, self.manifest_seq, true);
        let live = self.live_names();
        let (f, _) = self.write_slot(to, self.covered_seq, &live)?;
        if self.shared.seal_hold.load(AtomicOrdering::Relaxed) & SEAL_HOLD_OWED_SLOT != 0 {
            self.shared
                .owed_slots_held
                .fetch_add(1, AtomicOrdering::AcqRel);
        }
        self.shared
            .manifest_seq
            .store(self.manifest_seq, AtomicOrdering::Release);
        self.slot_sync_due = Some(f);
        Ok(())
    }

    /// `covered` is on the device, in a manifest whose every name is a
    /// segment on the device: told to the writer, whose log may drop the
    /// frames it holds below it (`Shared::log_covered`). Only ever with
    /// the sequence a manifest was written with, after the write that
    /// made it durable returned. A slot a drain left owed its sync
    /// (`publish_unsynced`) is not told when the sync is paid: a drain is
    /// answered ahead of its slot only where the log held nothing as its
    /// seal was handed (`SealJob::wal_unsynced`), so nothing the log holds
    /// ends below what that slot covers, and the next publish tells it.
    ///
    /// The log's pages name it (`Wal::name_covered`), and an open whose
    /// history ends before what a page names refuses the store: so never of
    /// a slot whose sync has not returned `Ok`, or failed.
    pub(super) fn note_covered(&self, covered: u64) {
        debug_assert!(!self.slot_unsynced, "a slot no sync has answered for");
        self.shared
            .log_covered
            .fetch_max(covered, AtomicOrdering::AcqRel);
    }

    /// Every segment a merge about to start may take named durable by a
    /// slot on the device, which the open trusts: the slot a drain left
    /// owed its fdatasync synced. A merge's output covers the sequence the
    /// live set does, and its records are its inputs'; over a segment only
    /// an unsynced slot names, the output stood past what the slot on the
    /// device covers, and the merge's landing then wrote over the owed slot
    /// and retired what held the segment's records -- a run's temp name, a
    /// seal's log -- behind its own slot alone. A crash before that slot's
    /// sync left the output past the slot the open took, so the open swept
    /// it as a seal's whatever damage had taken the slot after
    /// (`MERGE_NOTE_MAGIC`); with the inputs named durable first, no crash
    /// leaves a merge's output past its slot, and the open holds one there
    /// to its last key (`Db::unnamed_refusals`). The owed slot's sync here
    /// is no drain's answer's and waits at no test's hold of it; a slot
    /// whose sync was never reached is written again, whole, and synced,
    /// as the next publish would, and one whose sync failed is kept
    /// (`slot_failed`) and is this call's answer.
    pub(super) fn inputs_named_durable(&mut self) -> Result<()> {
        if self.slot_sync_due.is_some() {
            self.sync_owed_slot(false)?;
        }
        if self.slot_unsynced {
            self.publish()?;
        }
        Ok(())
    }

    /// The slot a drain left unsynced made durable, and the WAL and temp
    /// names it covers retired: after the drain's answer, before a settle
    /// returns, at the close, and before a merge starts
    /// (`inputs_named_durable`). After a failure the store keeps too
    /// (`stop_seals_as`), at the drain's answer, a settle's and the close:
    /// the slot was written before the failure, of segments durable when
    /// it was written, and is synced once, never written again. At a test's hold where `held`
    /// (`Db::hold_owed_slot`), and otherwise past it: a slot synced past the hold is no longer one a power cut
    /// may take, so it leaves the hold's count.
    pub(super) fn sync_owed_slot(&mut self, held: bool) -> Result<()> {
        let _io = self.r.unlend();
        if let Some(f) = self.slot_sync_due.take() {
            if held {
                seal_hold_wait(&self.shared, SEAL_HOLD_OWED_SLOT);
            } else if self.shared.seal_hold.load(AtomicOrdering::Relaxed) & SEAL_HOLD_OWED_SLOT != 0
            {
                let _ = self.shared.owed_slots_held.try_update(
                    AtomicOrdering::AcqRel,
                    AtomicOrdering::Acquire,
                    |n| n.checked_sub(1),
                );
            }
            self.sync_slot(&f)?;
            // The owed slot is the one the last durable publish did not
            // write, of the sequence last written (`slot_sync_due`).
            let slot = self.slot.next();
            self.slot.landed(slot);
            self.slot_unsynced = false;
            self.slot_synced(slot, self.manifest_seq);
            self.retire_covered(self.slot_covers);
        }
        Ok(())
    }

    /// The write of the manifest of `self.manifest_seq` into `to`, its
    /// file returned for the caller to sync, and whether a slot a drain
    /// left owed its fdatasync was given up for it. The owed slot is `to`
    /// itself, the one the last durable publish did not write, and is
    /// given up before the write and never synced after it: a sync of the
    /// owed descriptor once this write has begun covers this write's
    /// bytes, whole or torn, and not the manifest it was owed for, so it
    /// may not name anything durable (`sync_owed_slot`). What waited
    /// behind it retires behind the next durable publish.
    pub(super) fn write_slot(
        &mut self,
        to: usize,
        covered: u64,
        names: &[String],
    ) -> Result<(vault::File, bool)> {
        // No slot is written once a failure is kept, whoever raised the
        // stop: the segment work, the writer at its run's failed presync,
        // or a build at a merge's finish, a third thread, which no look a
        // caller made before its wait or its join has seen. Asked here,
        // where every slot is written -- a seal's landings, a merge's, a
        // promotion's, the one file's list -- before anything of the slot
        // owed its sync is given up. A stop raised between this look and
        // the write changes nothing the slot says: a slot names only what
        // syncs that returned on their own descriptions covered, and a
        // later failure of another sync un-syncs none of it.
        if self.shared.seal_wedged.load(AtomicOrdering::Acquire) {
            self.seals_stopped = true;
            return Err(self.shared.kept_err());
        }
        let tear = self.shared.tear_slot.load(AtomicOrdering::Relaxed)
            && self.slot_sync_due.is_some()
            && self.shared.tear_slot.swap(false, AtomicOrdering::AcqRel);
        let owed = self.slot_sync_due.take().is_some();
        self.slot_unsynced = true;
        if owed && self.shared.seal_hold.load(AtomicOrdering::Relaxed) & SEAL_HOLD_OWED_SLOT != 0 {
            // A test's: the slot it counted owed is owed no longer.
            let _ = self.shared.owed_slots_held.try_update(
                AtomicOrdering::AcqRel,
                AtomicOrdering::Acquire,
                |n| n.checked_sub(1),
            );
        }
        self.slot_covers = covered;
        let needs_log = self.slot_needs_log(&[], covered);
        // The slot says a log stands (`MANIFEST_HAS_LOG`). Where the slot
        // this life took did not, the live file's name may be behind no
        // barrier yet, so one comes first, once: through this party's own
        // description, which hears of a failure another's fsync reported.
        if !self.has_log {
            self.dir_sync().map_err(|e| self.slot_failed(e))?;
            self.has_log = true;
        }
        let says = self.parts_say() | MANIFEST_HAS_LOG;
        let f = manifest_write_slot_unsynced(
            &self.dir,
            to,
            self.manifest_seq,
            covered,
            needs_log,
            says,
            names,
            tear,
        )
        .map_err(|e| self.slot_failed(e))?;
        Ok((f, owed))
    }

    /// The log file the slot about to be written needs (`needs_log`),
    /// raised past every log file waiting to retire whose records
    /// `covered`, what the slot covers, reaches, and past `also`, the ones
    /// the caller is about to hand to the retirement, which its landing
    /// covers.
    pub(super) fn slot_needs_log(&mut self, also: &[PathBuf], covered: u64) -> u64 {
        let waiting = self
            .retiring_wals
            .iter()
            .filter(|w| w.end <= covered)
            .map(|w| w.next);
        self.needs_log = waiting
            .chain(also.iter().filter_map(|p| Db::wal_after(p)))
            .fold(self.needs_log, u64::max);
        self.needs_log
    }

    /// A manifest slot's write or fdatasync failed: kept (`stop_seals_as`).
    /// The slot on the device is not known to be the one written, whole or
    /// torn, nor the one before it, and a sync of it again answers `Ok`
    /// over pages Linux marked clean: no manifest is written from here,
    /// and an open takes the newest slot that reads whole, over the logs
    /// the manifest it names does not cover.
    #[cold]
    #[inline(never)]
    pub(super) fn slot_failed(&mut self, e: std::io::Error) -> std::io::Error {
        self.stop_seals_as(KEPT_SLOT, &e);
        e
    }

    /// A slot's file fdatasynced: what a publish's own sync and a drain's
    /// owed one call, so a test can fail either (`Db::fail_next_slot_sync`).
    pub(super) fn sync_slot(&mut self, f: &vault::File) -> Result<()> {
        if self.shared.fail_slot_sync.load(AtomicOrdering::Relaxed)
            && self
                .shared
                .fail_slot_sync
                .swap(false, AtomicOrdering::AcqRel)
        {
            return Err(self.slot_failed(err("a test failed this manifest slot's fdatasync")));
        }
        f.plain().sync_data().map_err(|e| self.slot_failed(e))
    }

    /// A test's: the slot watch told of the write of `seq` into `slot`,
    /// covering what the manifests cover (`covered_seq`). Read past the
    /// look at the watch, so a publish nobody watches loads nothing for it.
    pub(super) fn watch_slot(&self, slot: usize, seq: u64, deferred: bool) {
        if self.shared.slot_watching.load(AtomicOrdering::Relaxed) & SLOT_TOLD_TEST == 0 {
            return;
        }
        self.slot_watch_told(slot, seq, self.covered_seq, deferred);
    }

    #[cold]
    #[cfg(not(feature = "testing"))]
    #[inline(always)]
    pub(super) fn slot_watch_told(&self, _: usize, _: u64, _: u64, _: bool) {}

    #[cfg(feature = "testing")]
    #[inline(never)]
    pub(super) fn slot_watch_told(&self, slot: usize, seq: u64, covered: u64, deferred: bool) {
        let w = self
            .shared
            .slot_watch
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(w) = w {
            let synced = [0, 1].map(|i| self.shared.slot_synced[i].load(AtomicOrdering::Acquire));
            w(&SlotWrite {
                seq,
                covered,
                slot,
                deferred,
                synced,
            });
        }
    }

    /// `slot`'s file fdatasynced over the write of `seq`, the manifest of
    /// that sequence on the device: told to whoever asked to be
    /// (`Shared::slot_watching`), on the one test a store nobody asked of
    /// makes here. A test's record of it (`SLOT_TOLD_TEST`); and a store
    /// kept in one file, whose table may from now give away the room no
    /// manifest from this one on lists (`SLOT_TOLD_ONE`,
    /// `onefile::One::durable`).
    pub(super) fn slot_synced(&self, slot: usize, seq: u64) {
        let told = self.shared.slot_watching.load(AtomicOrdering::Relaxed);
        if told != 0 {
            self.slot_told(told, slot, seq);
        }
    }

    #[cold]
    #[inline(never)]
    pub(super) fn slot_told(&self, told: u8, slot: usize, seq: u64) {
        if told & SLOT_TOLD_TEST != 0 {
            self.shared.slot_synced[slot].store(seq, AtomicOrdering::Release);
        }
        if let Some(one) = &self.one {
            one.durable(seq);
        }
    }

    /// The store as the state holds it made a store at `dest`
    /// (`Db::checkpoint`): built under a temp name beside `dest` and
    /// renamed, so `dest` is either absent or a whole store, and a
    /// directory a crash left under the temp name is removed by the next
    /// checkpoint to the same place. A half-made checkpoint under its final
    /// name would be a directory with segments and no manifest, which an open
    /// refuses as damage and a creation as a store.
    // The door (tests/data/door.txt): the caller's destination; refused under a cipher in
    // Db::checkpoint.
    #[allow(clippy::disallowed_methods)]
    pub(super) fn checkpoint_into(&mut self, dest: &Path) -> Result<()> {
        let tmp = checkpoint_tmp(dest)?;
        let _held = checkpoint_claim(&tmp, dest)?;
        let made = self
            .checkpoint_fill(&tmp)
            .and_then(|()| vault::rename_dir(&tmp, dest));
        if let Err(e) = made {
            let _ = std::fs::remove_dir_all(&tmp);
            return Err(e);
        }
        // The name itself durable: the parent's entry. Where it cannot be
        // made so the checkpoint is taken back, under its temp name first,
        // so that `dest` is never part of a store.
        let parent = parent_of(dest);
        vault::sync_dir_alone(parent).map_err(|e| {
            if let Err(back) = vault::rename_dir(dest, &tmp) {
                let at = dest.display();
                let what = format!(
                    "{e}; the checkpoint stands at {at}, its name not known durable: it could not \
                     be taken back: {back}"
                );
                return vault::reworded(&e, what);
            }
            let _ = std::fs::remove_dir_all(&tmp);
            let _ = vault::sync_dir_alone(parent);
            e
        })
    }

    /// The checkpoint's files in `tmp`: every live segment with the
    /// ordered index and the form file it has, then a manifest that names
    /// the segments and covers what this store's does, synced, and the
    /// directory's entries synced behind it. No log: every record the
    /// manifest covers is in a segment, and an open makes the log it
    /// appends to. Nothing lands while this runs -- it is the segment
    /// work's own thread -- so the names are the state's at one moment and
    /// none is retired under the links.
    pub(super) fn checkpoint_fill(&self, tmp: &Path) -> Result<()> {
        let names = self.live_names();
        for name in &names {
            checkpoint_file(&self.dir, tmp, name, true)?;
            // The companions are regenerable and a store runs without
            // either: an open composes a missing index, and a form file is
            // built where the store wants one.
            let companions = [Db::ord_name_for(name), zfile::zpg_name_for(name)];
            for companion in companions.into_iter().flatten() {
                checkpoint_file(&self.dir, tmp, &companion, false)?;
            }
        }
        // A checkpoint holds no log, so its slot needs none.
        manifest_write_slot(
            tmp,
            0,
            1,
            self.covered_seq,
            0,
            self.parts_say(),
            &names,
            false,
        )?;
        vault::sync_dir_alone(tmp)
    }

    /// Name the live set durably. Everything before this call is a file on
    /// disk that nothing reaches; everything after it is the store.
    ///
    /// Never while a seal is between its phases: the live set then holds
    /// segments whose seal has not ended, and may yet fail, and a manifest
    /// naming them covers a sequence the WAL still has to hold. `collect` holds a
    /// merge's landing back for that window, and the seal's own phase D
    /// is the only landing that ends it.
    pub(super) fn publish(&mut self) -> Result<()> {
        // Nothing is named after a seal failed to make its segments
        // durable, and nothing here asks: the paths that write a manifest
        // are held where they already hold one while a seal is between its
        // phases, which a stopped queue is for good
        // (`seal_between_phases`): a merge's landing
        // (`collect`, and inline the commit's look), a promotion
        // (`shape_if_read`) and the idle plan; the writer's asks (a drain,
        // a settle) end at `join_seal`, which answers the stopped queue
        // before anything and again past each wait; a seal's own landings
        // -- this and `publish_unsynced` -- are not reached, since no seal
        // lands from then (`seal_phases_due`, `join_seal`); and the close asks the queue
        // itself (`stop`). Those looks are of a stop this work has seen. A
        // stop another thread raised -- the writer at its run's failed
        // presync, a build at a merge's finish -- after a caller's look is
        // read where the slot is written (`write_slot`), which refuses it.
        // The assertion below is the check of the callers' looks.
        let _io = self.r.unlend();
        debug_assert!(
            !self.seal_between_phases(),
            "a manifest written while a seal's segments are published and not durable"
        );
        SealCounts::add(&self.shared.seal_counts.publishes, 1);
        self.manifest_seq += 1;
        // The slot alone: the seal's directory entries were made
        // durable at its readable landing (`land_readable`), and a
        // merge's or a promotion's by the job itself before this.
        // Into the slot the last durable publish did not write, which
        // is the one a slot owed its sync is in.
        let to = self.slot.next();
        self.watch_slot(to, self.manifest_seq, false);
        let live = self.live_names();
        // A slot owed its sync is superseded by this one, and what
        // waited behind it retires once this one is durable.
        let (f, owed) = self.write_slot(to, self.covered_seq, &live)?;
        self.sync_slot(&f)?;
        self.slot.landed(to);
        self.slot_unsynced = false;
        self.slot_synced(to, self.manifest_seq);
        self.shared
            .manifest_seq
            .store(self.manifest_seq, AtomicOrdering::Release);
        self.note_covered(self.covered_seq);
        if owed {
            // On the device now: what waited for the owed slot retires.
            self.retire_covered(self.slot_covers);
        }
        Ok(())
    }
}
