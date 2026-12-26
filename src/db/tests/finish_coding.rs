use super::*;

/// The record a build at a merge's output finish leaves of its file's
/// coding is the one the builds ahead keep for the same plan
/// (`z_coded_record`), not one read from the body the file came out in:
/// the raw tails asked for under the options' block coding -- the plan
/// both `Maint::z_finish_plan` and `Maint::z_start` make before any
/// pick under `Options::zpages_raw_tails` -- build a block-coded file,
/// and an entry for it that one site took from the body and the other
/// from the plan is a file `Maint::z_file_refused` refuses by which site
/// built it.
#[test]
fn a_finish_build_records_the_coding_the_builds_ahead_record_for_its_plan() {
    let base =
        std::env::temp_dir().join(format!("supdb-next-finish-coding-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let (store, segs) = (base.join("store"), base.join("segs"));
    std::fs::create_dir_all(&segs).unwrap();
    let db = Db::create(&store, Options::default()).unwrap();
    // A partition's segment, written where the store does not look.
    let opts = Options::default();
    let name = Db::seg_name(7, 7);
    let tmp = segs.join("seal-00000007.tmp");
    let mut w = PieceWriter::create(&tmp, &Db::segment_opts(&opts), 0, opts.inline_bytes).unwrap();
    w.reserve_keys(3000, 3000 * 16);
    for i in 0..3000u32 {
        w.begin(format!("key-{i:08}").as_bytes()).unwrap();
        w.value(&[i as u8; 100]);
        w.end_with(false).unwrap();
    }
    drop(w.finish_unsynced().unwrap());
    std::fs::rename(&tmp, segs.join(&name)).unwrap();
    let (id, end) = (
        Db::name_id(&name).unwrap(),
        Db::name_end_seq(&name).unwrap(),
    );

    let mut plan = zfile::BuildPlan::new(0, false);
    plan.coding = zpages::ZCODING_BLOCK;
    plan.raw_tails = true;
    // The body that plan builds, through the builder alone.
    let alone = segs.join("alone.zpg");
    let made = zfile::build(&segs.join(&name), &alone, id, end, &plan).unwrap();
    assert!(
        matches!(
            made,
            zfile::Outcome::Built(zfile::Built {
                coding: zfile::FileCoding::Block,
                ..
            })
        ),
        "the raw tails make a raw-tailed file only under the record coding: {made:?}"
    );

    let finish = ZFinish {
        dir: segs.clone(),
        plan: plan.clone(),
        shared: db.shared.clone(),
        slots: 1,
        trace: false,
        epoch: std::time::Instant::now(),
    };
    finish.build(&name);
    crate::bytes::wait_for("the finish build ends", || {
        db.shared.z_finish_live.load(AtomicOrdering::Acquire) == 0
    });
    let coded = db
        .shared
        .z_finish_coded
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    assert_eq!(
        coded,
        vec![(zfile::zpg_name(id, end), Some(z_coded_record(&plan)), None)],
        "the finish build's record is the builds ahead's for its plan"
    );
    // The same plan asking for the stride form, which the partition's
    // numbered keys of one value each take: a stride file, on no record
    // whatever the plan's raw tails say -- the pick is the block body's,
    // and a stride file on record under the plan's flag was given back
    // at its attach and built again whenever the pick moved.
    db.shared
        .z_finish_coded
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    let _ = std::fs::remove_file(segs.join(zfile::zpg_name(id, end)));
    let mut stride = plan.clone();
    stride.stride = zfile::StrideAsk::OrBlock;
    let finish = ZFinish {
        plan: stride,
        ..finish
    };
    finish.build(&name);
    crate::bytes::wait_for("the finish build ends", || {
        db.shared.z_finish_live.load(AtomicOrdering::Acquire) == 0
    });
    let bytes = std::fs::read(segs.join(zfile::zpg_name(id, end))).unwrap();
    assert_eq!(
        zpages::trailer_magic(&bytes[bytes.len() - zpages::ZTRAILER..]),
        Some(zpages::STRIDE_MAGIC),
        "a stride file"
    );
    let coded = db
        .shared
        .z_finish_coded
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    assert_eq!(
        coded,
        vec![(zfile::zpg_name(id, end), None, Some(0))],
        "a stride file is on no record of the block body's codings"
    );
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&base);
}
/// The waits on a build at a merge's finish -- a merge's for a slot,
/// a settle's or a close's for every build to end (`z_finish_wait`)
/// -- are woken by the build's end (`Shared::z_finish_wakers`): here
/// the wait for a build held at its start, woken once the hold lifts
/// and the build ends.
#[test]
fn the_end_of_a_finish_build_wakes_its_waiters() {
    let base = std::env::temp_dir().join(format!("supdb-next-finish-wake-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let (store, segs) = (base.join("store"), base.join("segs"));
    std::fs::create_dir_all(&segs).unwrap();
    let db = Db::create(&store, Options::default()).unwrap();
    let opts = Options::default();
    let name = Db::seg_name(7, 7);
    let tmp = segs.join("seal-00000007.tmp");
    let mut w = PieceWriter::create(&tmp, &Db::segment_opts(&opts), 0, opts.inline_bytes).unwrap();
    w.reserve_keys(3000, 3000 * 16);
    for i in 0..3000u32 {
        w.begin(format!("key-{i:08}").as_bytes()).unwrap();
        w.value(&[i as u8; 100]);
        w.end_with(false).unwrap();
    }
    drop(w.finish_unsynced().unwrap());
    std::fs::rename(&tmp, segs.join(&name)).unwrap();
    let mut plan = zfile::BuildPlan::new(0, false);
    plan.coding = zpages::ZCODING_BLOCK;
    let finish = ZFinish {
        dir: segs.clone(),
        plan,
        shared: db.shared.clone(),
        slots: 1,
        trace: false,
        epoch: std::time::Instant::now(),
    };
    // The wait's one way out its wake (`Reader::set_wait_floor`).
    db.shared.set_wait_floor(WAKE_TEST_FLOOR);
    let before = db.shared.z_finish_wakers.counts();
    db.shared
        .zbuild_hold
        .fetch_or(ZHOLD_START, AtomicOrdering::AcqRel);
    finish.build(&name);
    // Lifted once the wait has parked, or at a deadline past which the
    // test fails on its count.
    let shared = db.shared.clone();
    let lift = std::thread::spawn(move || {
        let t = std::time::Instant::now();
        crate::bytes::wait_for("the wait's park, or the deadline", || {
            shared.z_finish_wakers.counts().0 > before.0 || t.elapsed() >= WAKE_TEST_DEADLINE
        });
        shared
            .zbuild_hold
            .fetch_and(!ZHOLD_START, AtomicOrdering::AcqRel);
    });
    z_finish_wait(&db.shared);
    let after = db.shared.z_finish_wakers.counts();
    lift.join().unwrap();
    assert!(after.0 > before.0, "the wait parked for the held build");
    assert!(
        after.1 > before.1,
        "the build's end woke its wait: {} parks, {} wakes",
        after.0 - before.0,
        after.1 - before.1
    );
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&base);
}

/// A build at a merge's finish says it has ended (`ZFinishEnd`), which
/// is what a close waits for, and from that word on its thread holds
/// nothing of the store but the guard that said it, under the count a
/// crash waits on. It held its captures past the word and past the
/// count: a close that went on at the word dropped the store's own
/// hold of its shared state, and the builder, the last holder, dropped
/// the store's files on a thread no crash waited for, which under a
/// cipher the door refuses (one run in four of the fuzz past the
/// gate's ranges with the options varied). Held here at the word by a
/// seam: the thread's holds of the shared state are the guard's one,
/// and its count stands.
#[test]
fn a_finish_build_that_said_it_ended_holds_the_store_under_its_count_alone() {
    let base = std::env::temp_dir().join(format!("supdb-next-finish-end-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let (store, segs) = (base.join("store"), base.join("segs"));
    std::fs::create_dir_all(&segs).unwrap();
    // No trim thread, which would hold the shared state too, and the segment
    // work on this thread, whose own takes a hold for a moment as it runs.
    let opts = Options {
        forms_trim_bytes: 0,
        publish_in_background: false,
        ..Options::default()
    };
    let db = Db::create(&store, opts.clone()).unwrap();
    let name = Db::seg_name(7, 7);
    let tmp = segs.join("seal-00000007.tmp");
    let mut w = PieceWriter::create(&tmp, &Db::segment_opts(&opts), 0, opts.inline_bytes).unwrap();
    w.reserve_keys(3000, 3000 * 16);
    for i in 0..3000u32 {
        w.begin(format!("key-{i:08}").as_bytes()).unwrap();
        w.value(&[i as u8; 100]);
        w.end_with(false).unwrap();
    }
    drop(w.finish_unsynced().unwrap());
    std::fs::rename(&tmp, segs.join(&name)).unwrap();
    let mut plan = zfile::BuildPlan::new(0, false);
    plan.coding = zpages::ZCODING_BLOCK;
    let finish = ZFinish {
        dir: segs.clone(),
        plan,
        shared: db.shared.clone(),
        slots: 1,
        trace: false,
        epoch: std::time::Instant::now(),
    };
    let holds = || std::sync::Arc::strong_count(&db.shared);
    let jobs = || db.shared.life.jobs.load(AtomicOrdering::SeqCst);
    let (held, counted) = (holds(), jobs());
    db.shared
        .finish_end_pause
        .store(true, AtomicOrdering::Release);
    finish.build(&name);
    crate::bytes::wait_for("the finish build says it has ended", || {
        db.shared.z_finish_live.load(AtomicOrdering::Acquire) == 0
    });
    // The premise: the build ran, and its thread stands at its word.
    assert_eq!(
        db.shared
            .z_finish_coded
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len(),
        1,
        "the build was made"
    );
    let (at_word, counted_at_word) = (holds(), jobs());
    db.shared
        .finish_end_pause
        .store(false, AtomicOrdering::Release);
    assert_eq!(
        (at_word - held, counted_at_word - counted),
        (1, 1),
        "the holds of the store's shared state a builder keeps past its word, and its count"
    );
    crate::bytes::wait_for("the builder's thread ends", || {
        holds() == held && jobs() == counted
    });
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&base);
}

/// A build at a merge's finish whose thread the kernel refuses gives
/// its slot back through the same guard, dropped once with the closure
/// std could not start (`ZFinishEnd`): the count of builds in flight
/// is back to nothing, not past it, and its name is off the list. The
/// failed spawn is a stack no address space holds.
#[test]
fn a_finish_build_whose_spawn_fails_gives_its_slot_back() {
    let base = std::env::temp_dir().join(format!("supdb-next-finish-spawn-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let (store, segs) = (base.join("store"), base.join("segs"));
    std::fs::create_dir_all(&segs).unwrap();
    let db = Db::create(&store, Options::default()).unwrap();
    let finish = ZFinish {
        dir: segs.clone(),
        plan: zfile::BuildPlan::new(0, false),
        shared: db.shared.clone(),
        slots: 1,
        trace: false,
        epoch: std::time::Instant::now(),
    };
    let failed = db.shared.z.finish_failed.load(AtomicOrdering::Acquire);
    db.shared
        .fail_finish_spawn
        .store(true, AtomicOrdering::Release);
    finish.build(&Db::seg_name(7, 7));
    assert_eq!(
        db.shared.z.finish_failed.load(AtomicOrdering::Acquire),
        failed + 1,
        "the spawn failed"
    );
    assert_eq!(db.shared.z_finish_live.load(AtomicOrdering::Acquire), 0);
    assert!(
        db.shared
            .z_finish_names
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty(),
        "the build that never started is off the builds in flight"
    );
    z_finish_wait(&db.shared);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&base);
}

/// A store's close joins the builds at a merge's finish, and does not
/// only wait for their count: a build's slot is given back before its
/// thread's last drops, and a close that waited for the count alone
/// returned with the thread still running, as it would with a build a
/// merge joined by the close started after the wait. The thread is
/// kept past its give-back (`Shared::finish_end_pause`) to widen that.
#[test]
fn a_close_joins_the_builds_at_a_merges_finish() {
    let base = std::env::temp_dir().join(format!("supdb-next-finish-join-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let (store, segs) = (base.join("store"), base.join("segs"));
    std::fs::create_dir_all(&segs).unwrap();
    let db = Db::create(&store, Options::default()).unwrap();
    let finish = ZFinish {
        dir: segs.clone(),
        plan: zfile::BuildPlan::new(0, false),
        shared: db.shared.clone(),
        slots: 1,
        trace: false,
        epoch: std::time::Instant::now(),
    };
    db.shared
        .finish_end_pause
        .store(true, AtomicOrdering::Release);
    finish.build(&Db::seg_name(7, 7));
    drop(finish);
    crate::bytes::wait_for("the build's end", || {
        db.shared.z_finish_live.load(AtomicOrdering::Acquire) == 0
    });
    let shared = db.shared.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    let closing = std::thread::spawn(move || {
        db.close().unwrap();
        let _ = tx.send(());
    });
    // The close at its join of the build's thread, which lingers: a
    // close that only waited for the count never comes to it.
    crate::bytes::wait_for("the close's join of the build's thread", || {
        shared.finish_joining.load(AtomicOrdering::Acquire)
    });
    assert!(
        rx.try_recv().is_err(),
        "the close returned with a build's thread running"
    );
    shared
        .finish_end_pause
        .store(false, AtomicOrdering::Release);
    closing.join().unwrap();
    assert!(rx.try_recv().is_ok(), "the close returned once joined");
    let _ = std::fs::remove_dir_all(&base);
}

/// A stop raised by a third thread, as a build's failed sync at a
/// merge's finish raises it, while a settle waits for a seal: the
/// settle answers the kept failure and no manifest slot is written.
/// `before_names` holds the seal's thread before it has named its
/// segments, where the settle waits for the phase, and otherwise after,
/// where it waits in the join.
fn a_third_threads_stop_under_a_waiting_settle(tag: &str, before_names: bool) {
    let dir = std::env::temp_dir().join(format!(
        "supdb-next-third-stop-{tag}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let mut db = Db::create(&dir, Options::default()).unwrap();
    db.put(b"k", b"v");
    db.commit().unwrap();
    // After its names, the poll lands nothing readable, so the settle
    // does, and its readable landing's count says it is past its look
    // and on its way to the join.
    let hold = if before_names {
        SEAL_HOLD_LANDING
    } else {
        SEAL_HOLD_DURABLE | SEAL_HOLD_READABLE
    };
    db.shared.seal_hold.fetch_or(hold, AtomicOrdering::AcqRel);
    if before_names {
        // The wait's one way out its wake (`Reader::set_wait_floor`):
        // on the floor it ships with, a timeout that lands between the
        // stop's flag and the stop's wake ends the wait by its own
        // look, and the wake is counted for nobody.
        db.shared.set_wait_floor(WAKE_TEST_FLOOR);
    }
    db.seal().unwrap();
    let slots = |dir: &Path| {
        let mut v: Vec<(String, Vec<u8>)> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap())
            .filter(|e| e.file_name().to_string_lossy().starts_with("manifest"))
            .map(|e| {
                (
                    e.file_name().to_string_lossy().into_owned(),
                    std::fs::read(e.path()).unwrap(),
                )
            })
            .collect();
        v.sort();
        v
    };
    let before = slots(&dir);
    let shared = db.shared.clone();
    let (parks, landed, joins) = (
        shared.seal_wakers.counts().0,
        shared.seal_counts.seal_ns.load(AtomicOrdering::Relaxed),
        shared.seal_counts.joins.load(AtomicOrdering::Relaxed),
    );
    let counts = db.shared.clone();
    let third = std::thread::spawn(move || {
        // The settle is past its look at the stop: parked for the
        // phase, or in its join of the seal's thread.
        let t = std::time::Instant::now();
        if before_names {
            while shared.seal_wakers.counts().0 == parks {
                if t.elapsed().as_secs() >= 60 {
                    // Lifted before the panic: the settle ends.
                    shared.seal_hold.fetch_and(!hold, AtomicOrdering::AcqRel);
                    panic!("the settle never waited");
                }
                std::thread::yield_now();
            }
        } else {
            while shared.seal_counts.seal_ns.load(AtomicOrdering::Relaxed) == landed {
                if t.elapsed().as_secs() >= 60 {
                    shared.seal_hold.fetch_and(!hold, AtomicOrdering::AcqRel);
                    panic!("the settle never landed the seal readable");
                }
                std::thread::yield_now();
            }
        }
        let woken = shared.seal_wakers.counts().1;
        shared.wedge(
            KEPT_SYNC,
            &vault::sync_failed(std::io::Error::other("a third thread's (injected)")),
        );
        // Whether the stop woke the wait it ends, read with the seal's
        // thread still held and nothing else to wake it but its floor.
        let woke = shared.seal_wakers.counts().1 > woken;
        shared.seal_hold.fetch_and(!hold, AtomicOrdering::AcqRel);
        woke
    });
    let out = db.settle();
    let woke = third.join().unwrap();
    assert!(
        woke || !before_names,
        "the stop woke no wait for a seal's phase"
    );
    let e = out.expect_err("a settle over a kept failure answers it");
    assert!(e.to_string().contains(KEPT_SYNC), "{e}");
    assert_eq!(
        slots(&dir),
        before,
        "a slot written after the failure was kept"
    );
    if before_names {
        // Stopped past its wait, the settle left the seal queued:
        // neither landed readable nor joined.
        assert_eq!(
            (
                counts.seal_counts.seal_ns.load(AtomicOrdering::Relaxed),
                counts.seal_counts.joins.load(AtomicOrdering::Relaxed)
            ),
            (landed, joins),
            "the seal was landed or joined after the stop"
        );
    }
    // The segment work's thread ended as its channel closed: a panic
    // of its is a slot's write it reached, which the debug profile
    // stops at the write.
    if let MaintHome::Away(a) = &mut db.maint {
        drop(a.tx.take());
        if let Some(h) = a.handle.take() {
            h.join()
                .expect("the segment work's thread reached a slot's write");
        }
    }
    let _ = db.close();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_third_threads_stop_while_a_settle_waits_for_a_seals_names_writes_no_slot() {
    a_third_threads_stop_under_a_waiting_settle("names", true);
}

#[test]
fn a_third_threads_stop_while_a_settle_joins_a_seal_writes_no_slot() {
    a_third_threads_stop_under_a_waiting_settle("join", false);
}

/// The same stop while a settle joins a merge, past its look at the
/// queue: the merge's landing writes no slot and retires no input.
#[test]
fn a_third_threads_stop_while_a_settle_joins_a_merge_writes_no_slot() {
    let dir = std::env::temp_dir().join(format!(
        "supdb-next-third-stop-merge-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        partition_bytes: Some(64 << 20),
        l0_trigger: 2,
        ..Options::default()
    };
    let mut db = Db::create(&dir, opts).unwrap();
    // One partition over every key, then two pieces inside it: the
    // second's landing plans their merge.
    for j in 0..4000u32 {
        db.put(format!("k{j:06}").as_bytes(), b"p");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    assert_eq!(db.levels(), (1, 0), "premise: one partition");
    db.hold_merge_sync(true);
    for i in 0..2u32 {
        for j in 0..10u32 {
            db.put(format!("k{:06}", 1000 * (i + 1) + j).as_bytes(), b"q");
        }
        db.commit().unwrap();
        db.seal().unwrap();
        crate::bytes::wait_for("the seal's landing", || !db.in_flight().0);
    }
    // Counted in flight too: the count is the segment work's thread's,
    // published once the merge's thread is on its list
    // (`Maint::publish_in_merge`), and the merge's thread can reach
    // its hold first.
    crate::bytes::wait_for(
        "the merge at its directory's sync, counted in flight",
        || db.merge_waits_at_sync() && db.in_flight().1,
    );
    assert_eq!(
        db.in_flight(),
        (false, true),
        "premise: one merge held at its directory's sync and no seal in flight"
    );
    let files = |dir: &Path| {
        let mut v: Vec<(String, Vec<u8>)> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap())
            .map(|e| {
                let n = e.file_name().to_string_lossy().into_owned();
                let b = if n.starts_with("manifest") {
                    std::fs::read(e.path()).unwrap()
                } else {
                    Vec::new()
                };
                (n, b)
            })
            .filter(|(n, _)| n.starts_with("manifest") || n.ends_with(".sup"))
            .collect();
        v.sort();
        v
    };
    let before = files(&dir);
    let shared = db.shared.clone();
    let third = std::thread::spawn(move || {
        // The settle took the merge off the list for its join, past
        // its look at the stop.
        let t = std::time::Instant::now();
        while shared.in_merge.load(AtomicOrdering::Acquire) != 0 {
            if t.elapsed().as_secs() >= 60 {
                Db::set_hold(&shared.merge_hold, MERGE_HOLD_SYNC, false);
                panic!("the settle never joined the merge");
            }
            std::thread::yield_now();
        }
        shared.wedge(
            KEPT_SYNC,
            &vault::sync_failed(std::io::Error::other("a third thread's (injected)")),
        );
        Db::set_hold(&shared.merge_hold, MERGE_HOLD_SYNC, false);
    });
    let out = db.settle();
    third.join().unwrap();
    let e = out.expect_err("a settle over a kept failure answers it");
    assert!(e.to_string().contains(KEPT_SYNC), "{e}");
    let after = files(&dir);
    for f in &before {
        assert!(
            after.contains(f),
            "{} was rewritten or retired after the failure was kept",
            f.0
        );
    }
    if let MaintHome::Away(a) = &mut db.maint {
        drop(a.tx.take());
        if let Some(h) = a.handle.take() {
            h.join()
                .expect("the segment work's thread reached a slot's write");
        }
    }
    let _ = db.close();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A build of the builder's that panics, and a warm, is said ended as it
/// unwinds (`ZJobEnd`), is collected, and the store goes on and closes.
#[test]
fn a_builders_job_that_panics_is_said_ended() {
    for (kind, what) in [(1, "build"), (2, "warm")] {
        let dir =
            std::env::temp_dir().join(format!("supdb-next-z{what}-panic-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut db = Db::create(
            &dir,
            Options {
                zpages: ZPages::Always,
                ..Options::default()
            },
        )
        .unwrap();
        db.shared.panic_zjob.store(kind, AtomicOrdering::Release);
        for i in 0..40_000u32 {
            db.append(format!("key-{i:06}").as_bytes(), &[b'v'; 100]);
        }
        db.commit().unwrap();
        db.flush().unwrap();
        // The jobs follow the flush on the segment work's thread, one at a
        // time: the one that panicked is over once its end is counted.
        crate::bytes::wait_for_with(
            || {
                let c = db.zpage_counts();
                db.shared.panic_zjob.load(AtomicOrdering::Acquire) == 0
                    && c.build_collected >= 1
                    && c.build_collected == c.build_starts
                    && c.warm_collected == c.warm_starts
                    && c.job_ends == c.build_starts + c.warm_starts
            },
            || {
                format!(
                    "a {what} taking the panic, and every job said ended: {:?}",
                    db.zpage_counts()
                )
            },
        );
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// What the selector sizes its dwell by is reported by the collect of every
/// build: how long each ran on its thread (`zselect::Build::spent`), one
/// cancelled for the merge that took its partition too.
#[test]
fn the_builds_time_is_reported_to_the_selector() {
    let dir = std::env::temp_dir().join(format!("supdb-next-zspent-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        zpages: ZPages::Always,
        publish_in_background: false,
        zpages_build_at_finish: false,
        ..Options::default()
    };
    let mut db = Db::create(&dir, opts).unwrap();
    for i in 0..40_000u32 {
        db.append(format!("key-{i:06}").as_bytes(), &[b'v'; 100]);
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    let MaintHome::Here(m) = &mut db.maint else {
        panic!("the segment work is the writer's here");
    };
    let op = m.op();
    let part = (m.segs().iter().find(|s| s.level > 0)).cloned();
    drop(op);
    let part = part.expect("a partition");
    m.z_start(part.clone(), ZKind::Build, false);
    let b = m.zbuild.take().expect("a build started");
    crate::bytes::wait_for("the build's end", || b.job.is_finished());
    let op = m.op();
    m.z_collect(b);
    drop(op);
    let wall = m.shared.z.build_wall_us.load(AtomicOrdering::Relaxed);
    assert!(wall > 0, "the premise: a build timed");
    let spent = m.z_report.spent.as_micros() as u64;
    assert_eq!(spent, wall);

    m.z_report = zselect::Build::default();
    Db::set_zhold(&m.shared.zbuild_hold, ZHOLD_START, true);
    m.z_start(part, ZKind::Build, false);
    let b = m.zbuild.take().expect("a build started");
    b.cancel.store(true, AtomicOrdering::Release);
    Db::set_zhold(&m.shared.zbuild_hold, ZHOLD_START, false);
    crate::bytes::wait_for("the cancelled build's end", || b.job.is_finished());
    let ran = b.started.elapsed();
    let cancelled = |m: &Maint| m.shared.z.build_cancelled.load(AtomicOrdering::Relaxed);
    let before = cancelled(m);
    let op = m.op();
    m.z_collect(b);
    drop(op);
    assert_eq!(cancelled(m), before + 1, "the premise: a build cancelled");
    assert!(m.z_report.spent >= ran, "{:?}", m.z_report.spent);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// The room of the stride form is weighed at the store's own prices as soon
/// as it has them: the conversion's of a decode, the census's of a fault.
#[test]
fn the_stride_forms_room_is_weighed_at_the_stores_own_prices() {
    let dir = std::env::temp_dir().join(format!("supdb-next-zprice-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        publish_in_background: false,
        ..Options::default()
    };
    let mut db = Db::create(&dir, opts).unwrap();
    let MaintHome::Here(m) = &mut db.maint else {
        panic!("the segment work is the writer's here");
    };
    let prior = m.z_stride_price();
    assert_eq!(
        (prior.t_decode, prior.t_fault),
        (
            zselect::PRIOR_T_Z - zselect::PRIOR_T_HIT,
            zselect::PRIOR_T_F
        )
    );
    m.z_conv_decode = Some(3e-6);
    m.shared.z.census_costs[0].store(200_000, AtomicOrdering::Relaxed);
    let own = m.z_stride_price();
    assert_eq!(own.t_decode, 3e-6);
    assert!((own.t_fault - 219e-6).abs() < 1e-12, "{own:?}");

    // A wait shorter than a decode is no fault cheaper than one: a store of
    // ten times its room does not fit.
    m.shared.z.census_costs[0].store(2_000, AtomicOrdering::Relaxed);
    let own = m.z_stride_price();
    let wait = zselect::FormCosts {
        t_fault: 2e-6,
        ..own
    };
    assert!(zselect::stride_fits(100, 1000, 0, wait), "the premise");
    assert!(!zselect::stride_fits(100, 1000, 0, own), "{own:?}");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A store at rest that keeps the form files of a form it left wakes to
/// retire them: a sleep with no deadline would keep them for good.
#[test]
fn a_store_at_rest_wakes_to_retire_the_form_files_it_kept() {
    let dir = std::env::temp_dir().join(format!("supdb-next-zretire-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        publish_in_background: false,
        ..Options::default()
    };
    let mut db = Db::create(&dir, opts).unwrap();
    let MaintHome::Here(m) = &mut db.maint else {
        panic!("the segment work is the writer's here");
    };
    assert_eq!(m.clock_due(), None, "the premise: nothing else is due");
    let hour = std::time::Duration::from_secs(3600);
    let at = m.z_now() + hour;
    m.zsel = zselect::ZSelect::retaining(at);
    let due = m.clock_due().expect("a deadline");
    assert!(
        due <= hour && due >= at.saturating_sub(m.z_now()),
        "{due:?}"
    );
    m.zsel = zselect::ZSelect::retaining(std::time::Duration::ZERO);
    assert_eq!(m.clock_due(), Some(std::time::Duration::ZERO));
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A build at a merge's finish that panics gives its slot back as it
/// unwinds (`ZFinishEnd`): the count of builds in flight is back to
/// nothing, its name off the list, the wait for every build ends, and
/// the store closes. Its last lines did that once, and a panic skipped
/// them: the detached thread left the count up, and a settle or a close
/// waited on it for good.
#[test]
fn a_finish_build_that_panics_gives_its_slot_back() {
    let base = std::env::temp_dir().join(format!("supdb-next-finish-panic-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let (store, segs) = (base.join("store"), base.join("segs"));
    std::fs::create_dir_all(&segs).unwrap();
    let db = Db::create(&store, Options::default()).unwrap();
    let name = Db::seg_name(7, 7);
    let finish = ZFinish {
        dir: segs.clone(),
        plan: zfile::BuildPlan::new(0, false),
        shared: db.shared.clone(),
        slots: 1,
        trace: false,
        epoch: std::time::Instant::now(),
    };
    db.shared.panic_finish.store(true, AtomicOrdering::Release);
    finish.build(&name);
    // The wait ends: its deadline is the watchdog's, as a wait on a
    // count left up for good would not.
    // A wait left on a count up for good is the failure, and the store,
    // whose close waits on the same count, is let go unclosed so that
    // the test ends on it rather than hang in the close.
    let shared = db.shared.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        z_finish_wait(&shared);
        let _ = tx.send(());
    });
    if rx.recv_timeout(std::time::Duration::from_secs(60)).is_err() {
        std::mem::forget(db);
        panic!("the wait for a build that panicked never ended");
    }
    assert!(
        !db.shared.panic_finish.load(AtomicOrdering::Acquire),
        "the build took the panic"
    );
    assert_eq!(db.shared.z_finish_live.load(AtomicOrdering::Acquire), 0);
    assert!(
        db.shared
            .z_finish_names
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty(),
        "the panicked build's name is off the builds in flight"
    );
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&base);
}
