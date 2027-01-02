use super::*;

fn fresh(name: &str) -> PathBuf {
    let dir = crate::scratch::path(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A segment longer than `sync_ahead` is synced behind its writer at
/// least once -- the thread cannot exit while an `ahead`'s worth is
/// unsynced -- and reads back whole, the thread's syncs changing
/// nothing a reader sees.
#[test]
fn a_long_segment_is_synced_behind_its_writer() {
    let dir = fresh("sync-ahead");
    let sopts = SegmentOptions {
        write_piece: 4096,
        sync_ahead: 16384,
        ..Default::default()
    };
    let path = dir.join("seg.sup");
    let mut w = SegmentWriter::create(&path, &sopts).unwrap();
    w.set_inline_max(256);
    let (flushes, hashed) = w.helper_counts();
    for i in 0..2000u32 {
        let key = format!("key-{i:08}");
        w.begin(key.as_bytes()).unwrap();
        w.value(format!("value-{i:0100}").as_bytes());
        w.end_with(false).unwrap();
        // The thread syncs once an `ahead` is unsynced on the file and
        // begins no sync once the finish asks it to stop, and a writer
        // this fast finishes before the thread's first turn: on one
        // host the test read no sync at all. Held here, with several
        // `ahead`s on the file, until the thread has had its turn.
        if i == 600 {
            let t = std::time::Instant::now();
            while flushes.load(AtomicOrdering::Relaxed) == 0 {
                assert!(
                    t.elapsed() < std::time::Duration::from_secs(10),
                    "the helper never synced the pieces on the file"
                );
                std::thread::yield_now();
            }
        }
    }
    w.finish(1).unwrap();
    assert!(
        flushes.load(AtomicOrdering::Relaxed) >= 1,
        "a segment of a quarter megabyte was synced behind its writer"
    );
    assert!(
        hashed.load(AtomicOrdering::Relaxed) >= 8,
        "the helper hashed most of a quarter megabyte of section in 16 KB pieces, not {}",
        hashed.load(AtomicOrdering::Relaxed)
    );
    let blob =
        crate::blob::Blob::open(crate::bytes::MmapBytes::open_store(&path).unwrap()).unwrap();
    assert_eq!(blob.count(b"key-00000000").unwrap(), 1);
    assert_eq!(blob.count(b"key-00001999").unwrap(), 1);
    assert_eq!(blob.count(b"key-00002000").unwrap(), 0);
    let mut got = Vec::new();
    blob.read_all(b"key-00001234", |v| got.push(v.to_vec()))
        .unwrap();
    assert_eq!(got, vec![format!("value-{:0100}", 1234).into_bytes()]);
}

/// A seamed helper's syncs that succeed count as no failure: the seam
/// counts a sync only once its error is stored, so a test that waits
/// for the count waits for a failure.
#[test]
fn an_unarmed_seams_helper_counts_no_failure() {
    let dir = fresh("unarmed-helper");
    let fault = std::sync::Arc::new(HelperFault::default());
    let sopts = SegmentOptions {
        write_piece: 4096,
        sync_ahead: 16384,
        helper_fault: Some(fault.clone()),
        ..Default::default()
    };
    let path = dir.join("seg.sup");
    let mut w = SegmentWriter::create(&path, &sopts).unwrap();
    w.set_inline_max(256);
    let (flushes, _) = w.helper_counts();
    for i in 0..3000u32 {
        let key = format!("key-{i:08}");
        w.begin(key.as_bytes()).unwrap();
        w.value(format!("value-{i:0100}").as_bytes());
        w.end_with(false).unwrap();
        if i == 1000 || i == 2000 {
            let t = std::time::Instant::now();
            let want = if i == 1000 { 1 } else { 2 };
            while flushes.load(AtomicOrdering::Relaxed) < want {
                assert!(
                    t.elapsed() < std::time::Duration::from_secs(10),
                    "the helper never synced the pieces on the file"
                );
                std::thread::yield_now();
            }
        }
    }
    assert_eq!(
        fault.failed(),
        0,
        "the helper's {} syncs succeeded",
        flushes.load(AtomicOrdering::Relaxed)
    );
    w.finish(1).unwrap();
    assert_eq!(fault.failed(), 0, "nor did the finish count one");
}

/// The helper of a run that gives its blocks up is woken by the landing that
/// owes it something -- a range to wait for, a sync, a buffer of the section
/// to hash -- and by no other, each cause by itself and with the thread
/// asleep before it; any other writer's by every landing.
#[test]
fn a_helper_is_woken_for_each_kind_of_work_and_for_nothing_else() {
    const PIECE: u64 = 64 << 10;
    const MIB: u64 = 1 << 20;
    let dir = fresh("helper-wakes");
    // `step` is what the cause is owed for. The thread starts at an `ahead`
    // of the file, so the hash is asked for past its first sync. A `back` no
    // file reaches is owed no wait.
    for (cause, ahead, back, section, step, end) in [
        ("a wait", 1 << 30, MIB / 2, None, MIB / 2, 4 * MIB),
        ("a sync", MIB / 2, 1 << 40, None, MIB / 2, 4 * MIB),
        ("a hash", 8 * MIB, 1 << 40, Some(0), MIB, 15 * MIB),
        ("a landing", MIB / 2, 0, None, PIECE, 4 * MIB),
    ] {
        let file = crate::db::vault::create_rw(dir.join("file")).unwrap();
        let maps = SegmentOptions::default().piece_maps();
        let mut out = AlignedWriter::new(file, PIECE as usize, ahead, maps).unwrap();
        out.back = back;
        out.section = section;
        // Every filesystem answers its waits, by a sync where by no range.
        let fault = std::sync::Arc::new(HelperFault::default());
        fault.answer_ranges(true);
        out.helper_fault = Some(fault);
        let (mut done, mut woken) = (0, 0);
        while out.written < end {
            // A whole piece, which is written at once: one landing.
            out.write_all(&[7; PIECE as usize]).unwrap();
            let landed = out.written;
            let Some(h) = &out.helper else { continue };
            if landed - done >= step {
                woken += 1;
                done = landed / step * step;
            }
            assert_eq!(h.wakes, woken, "{cause}: at {landed} bytes");
            let s = &h.shared;
            let reached = || match cause {
                "a wait" => s.taken.load(AtomicOrdering::Acquire),
                "a sync" => s.synced.load(AtomicOrdering::Acquire),
                "a landing" => landed,
                _ => s.hashed_to.load(AtomicOrdering::Acquire),
            };
            let began = std::time::Instant::now();
            // And nothing else is owed, so that the thread sleeps before the
            // next landing: a sync falls due beside the hash at its start.
            while reached() < done || s.owes(landed) {
                assert!(
                    began.elapsed() < std::time::Duration::from_secs(30),
                    "{cause}: {} done of {done} owed at {landed} bytes",
                    reached()
                );
                std::thread::yield_now();
            }
        }
        assert!(woken >= 7, "{cause}: the premise, {woken} wakes");
    }
}

/// A range the helper waits for ends at bytes on the file, whatever the
/// writer's own sync covered since the helper found the wait owed: past
/// them it would be told of a writeback of nothing, and the blocks of the
/// bytes written there next be given up unwritten.
#[test]
fn a_helpers_wait_ends_at_what_is_written() {
    const PIECE: usize = 64 << 10;
    const MIB: u64 = 1 << 20;
    let dir = fresh("helper-wait-end");
    let file = crate::db::vault::create_rw(dir.join("file")).unwrap();
    let maps = SegmentOptions::default().piece_maps();
    let mut out = AlignedWriter::new(file, PIECE, 1 << 30, maps).unwrap();
    out.back = MIB / 2;
    let fault = std::sync::Arc::new(HelperFault::default());
    fault.answer_ranges(true);
    fault.hold_wait(true);
    out.helper_fault = Some(fault.clone());
    let until = |what: &str, done: &dyn Fn() -> bool| {
        let began = std::time::Instant::now();
        while !done() {
            assert!(
                began.elapsed() < std::time::Duration::from_secs(20),
                "{what}"
            );
            std::thread::yield_now();
        }
    };
    let write_to = |out: &mut AlignedWriter, end: u64| {
        while out.written < end {
            out.write_all(&[7; PIECE]).unwrap();
        }
    };
    write_to(&mut out, MIB);
    until("the helper never came to its wait", &|| fault.at_wait());
    // The file grows and the writer syncs it, with the wait found owed.
    write_to(&mut out, 2 * MIB);
    out.file.sync_data().unwrap();
    out.synced_all().unwrap();
    assert_eq!(out.file_taken(), 2 * MIB, "the premise: the sync covers it");
    fault.hold_wait(false);
    out.helper.as_mut().expect("a helper runs").stop();
    assert_eq!(out.file_taken(), out.written, "taken past what is written");
}

/// The helper of a run whose table takes its blocks from a pool starts where
/// the run has filled two, and keeps two more ready, made before it waits for
/// the device. The finish begun, it makes no more.
#[test]
fn a_runs_helper_makes_the_tables_next_blocks_before_it_waits() {
    const PIECE: usize = 64 << 10;
    const BLOCK: usize = 1 << STREAM_SHIFT;
    const AHEAD: u64 = 8 << 20;
    let dir = fresh("helper-stocks");
    let file = crate::db::vault::create_rw(dir.join("file")).unwrap();
    let maps = SegmentOptions::default().piece_maps();
    let mut out = AlignedWriter::new(file, PIECE, AHEAD, maps).unwrap();
    let pool = std::sync::Arc::new(blocks::BlockPool::new(64 << 20, true));
    let src = blocks::Source::new(true, Some(pool.clone()));
    let fault = std::sync::Arc::new(HelperFault::default());
    fault.answer_ranges(true);
    fault.hold_wait(true);
    out.back = RUN_BACK;
    out.stock = Some(pool.clone());
    out.helper_fault = Some(fault.clone());
    let ready = || pool.counts().0 / BLOCK;
    let write_to = |out: &mut AlignedWriter, end: u64| {
        while out.written < end {
            out.write_all(&[7; PIECE]).unwrap();
        }
    };
    write_to(&mut out, 2 * BLOCK as u64 - PIECE as u64);
    assert!(out.helper.is_none(), "a thread for a run of two blocks");
    write_to(&mut out, 2 * BLOCK as u64);
    crate::bytes::wait_for("the helper at its wait", || fault.at_wait());
    assert_eq!(ready(), 2, "before the wait");
    let shared = out.helper.as_ref().expect("a helper runs").shared.clone();
    // The writer comes to the first of them.
    let (p, fresh) = src.alloc_told(BLOCK, true).unwrap();
    assert!(!fresh, "the block made for it");
    out.end_waits();
    fault.hold_wait(false);
    // A sync falls due, so the thread has a turn past the wait.
    write_to(&mut out, AHEAD + BLOCK as u64);
    crate::bytes::wait_for("the sync past the wait", || {
        shared.synced.load(AtomicOrdering::Acquire) >= AHEAD
    });
    out.helper.as_mut().expect("a helper runs").stop();
    assert_eq!(ready(), 1, "made for a finish");
    // SAFETY: from this source with this length, read no more here.
    unsafe { src.free(p, BLOCK) };
}

/// A helper that starts sooner, for the work a short `ahead` asks for, makes
/// no block before the run has filled two.
#[test]
fn a_helper_started_for_its_waits_makes_no_block_for_a_run_of_a_few_records() {
    const PIECE: usize = 4 << 10;
    const BLOCK: u64 = 1 << STREAM_SHIFT;
    const AHEAD: u64 = 64 << 10;
    let dir = fresh("helper-stocks-short");
    let file = crate::db::vault::create_rw(dir.join("file")).unwrap();
    let maps = SegmentOptions::default().piece_maps();
    let mut out = AlignedWriter::new(file, PIECE, AHEAD, maps).unwrap();
    let pool = std::sync::Arc::new(blocks::BlockPool::new(64 << 20, true));
    let fault = std::sync::Arc::new(HelperFault::default());
    fault.answer_ranges(true);
    fault.hold_wait(true);
    out.back = AHEAD / 4;
    out.stock = Some(pool.clone());
    out.helper_fault = Some(fault.clone());
    let write_to = |out: &mut AlignedWriter, end: u64| {
        while out.written < end {
            out.write_all(&[7; PIECE]).unwrap();
        }
    };
    write_to(&mut out, AHEAD / 2 - PIECE as u64);
    assert!(out.helper.is_none(), "a thread before its first wait");
    write_to(&mut out, AHEAD / 2);
    assert!(out.helper.is_some(), "no thread at its first wait");
    crate::bytes::wait_for("the helper at its wait", || fault.at_wait());
    assert_eq!(pool.counts().0, 0, "a block for a run of a few records");
    fault.hold_wait(false);
    write_to(&mut out, 2 * BLOCK - PIECE as u64);
    let h = out.helper.as_ref().expect("a helper runs");
    h.shared.stock(out.written);
    assert_eq!(pool.counts().0, 0, "a block for a run of two");
    write_to(&mut out, 2 * BLOCK);
    // A turn past the last landing, which its waits and syncs may have left
    // it none for.
    out.helper.as_ref().expect("a helper runs").unpark();
    crate::bytes::wait_for("the run's next blocks", || pool.counts().0 > 0);
    let shared = out.helper.as_ref().expect("a helper runs").shared.clone();
    out.helper.as_mut().expect("a helper runs").stop();
    // Off and on again, the pool holds none, and a thread told to stop makes
    // none for it.
    pool.set_on(false);
    pool.set_on(true);
    let made = pool.made();
    shared.stock(out.written);
    assert_eq!(pool.made(), made, "a block for a run that ended");
}

/// A store's run maps its table's second block fresh, and starts no thread
/// for it. One whose commits are not synced finds the fourth made: its helper,
/// which starts where two are full, puts the next in the pool the table takes
/// its blocks from, while the device has given none back. One whose commits
/// are synced has none made for it. Elsewhere than on Linux the helper starts
/// with its first sync, which gives the blocks back.
#[cfg(target_os = "linux")]
#[test]
fn a_run_of_unsynced_commits_finds_its_next_block_made() {
    const BLOCK: u64 = 1 << STREAM_SHIFT;
    for (name, sync, made) in [
        ("run-blocks", SyncPolicy::EveryN(u32::MAX), true),
        ("run-blocks-synced", SyncPolicy::Always, false),
    ] {
        let dir = fresh(name);
        let fault = std::sync::Arc::new(HelperFault::default());
        fault.hold_wait(true);
        let mut opts = Options {
            sync,
            // Room in the pool for the next two, whatever the machine has free.
            memory_budget: Some(table_ends::ROOM),
            ..Options::default()
        };
        opts.segment.helper_fault = Some(fault.clone());
        let mut db = Db::create(&dir, opts).unwrap();
        // The writer's blocks a step at a time, whatever this processor is.
        let pool = db.shared.block_pool.clone().expect("the store's pool");
        pool.set_large(false);
        let mut key = 0u64;
        let mut grow = |db: &mut Db, to: u64| {
            while db.run_written_and_held().is_none_or(|(w, _)| w < to) {
                for _ in 0..500 {
                    db.put(&key.to_be_bytes(), &[7; 100]);
                    key += 1;
                }
                db.commit().unwrap();
            }
        };
        // The block the table's tail is in, and whether all of its pages are
        // there: one mapped fresh is given them a step at a time.
        let tail = |db: &Db| {
            let _op = db.op();
            // SAFETY: this thread is the store's writer, inside no write.
            let writing = unsafe { Writing::for_test() };
            let tail = &db.r.mem().vals.tail;
            tail.with(writing, |t| {
                (t.block_start as u64 / BLOCK, t.ready == t.block_end)
            })
        };
        grow(&mut db, BLOCK + STREAM_STEP as u64);
        assert_eq!(tail(&db), (1, false), "{name}: the second block");
        let out = &db.direct.as_ref().expect("a run is open").w.0.out;
        assert!(out.written < 2 * BLOCK, "{name}: the premise");
        assert!(out.helper.is_none(), "{name}: a thread for the second");
        grow(&mut db, 2 * BLOCK);
        if made {
            // Past the making, and held there: a block made while the writer
            // takes the first of the two would be a third.
            crate::bytes::wait_for("the helper at its wait", || fault.at_wait());
            assert_eq!(pool.made(), 2, "{name}: the next two");
        }
        grow(&mut db, 3 * BLOCK + STREAM_STEP as u64);
        assert_eq!(tail(&db), (3, true), "{name}: the fourth block");
        assert_eq!(pool.made(), if made { 2 } else { 0 }, "{name}: made");
        assert_eq!(pool.counts().1 > 0, made, "{name}: taken");
        fault.hold_wait(false);
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A store under the held log whose run's helper is `fault`'s, and which may
/// hold `most` bytes of commits.
fn behind_opts(fault: &std::sync::Arc<HelperFault>, most: usize) -> Options {
    let mut opts = Options {
        sync: SyncPolicy::Explicit,
        wal_hold_bytes: most,
        ..Options::default()
    };
    opts.segment.helper_fault = Some(fault.clone());
    opts
}

/// Commits of five hundred records into the store's run, whose keys go on
/// from `n`, until its writer has `to` bytes for the file in all.
fn behind_commits(db: &mut Db, n: &mut u64, to: u64) {
    while db.run_written_and_held().is_none_or(|(w, h)| w + h < to) {
        behind_commit(db, n);
    }
}

fn behind_commit(db: &mut Db, n: &mut u64) {
    for _ in 0..500 {
        db.put(&n.to_be_bytes(), &[*n as u8; 100]);
        *n += 1;
    }
    db.commit().unwrap();
}

/// `behind_commits` until a run has closed with commits no sync covered, and
/// its segment landed: the run is noted still, for the next sync
/// (`Db::loose_runs`). Answers what its table held.
pub(super) fn landed_loose_run(db: &mut Db, n: &mut u64) -> usize {
    db.hold_seal_landing(true);
    while db.loose_runs.is_empty() {
        behind_commit(db, n);
    }
    let run = {
        let _e = db.entered();
        db.state().frozen[0].charge.bytes()
    };
    db.hold_seal_landing(false);
    db.settle().unwrap();
    assert!(
        db.loose_runs[0].helper.is_some(),
        "premise: noted, with what its helper says"
    );
    let _e = db.entered();
    assert!(db.state().frozen.is_empty(), "premise: landed");
    run
}

/// How many of `behind_commits`'s records the store holds, the first so many
/// of them and in whole commits.
fn behind_held(db: &Db, what: &str) -> u64 {
    let mut k = 0u64;
    db.scan(b"", usize::MAX, |key, value| {
        assert_eq!(
            (key, value),
            (&k.to_be_bytes()[..], &[k as u8; 100][..]),
            "{what}"
        );
        k += 1;
    })
    .unwrap();
    assert_eq!(k % 500, 0, "{what}: a commit in part");
    k
}

/// The whole pieces of a held run are its helper's to write: no commit waits
/// for one, a `sync` waits for every one asked for, and each is on the file as
/// the writer would have written it, by a write of its own. One the helper is
/// refused is written by the writer from there on, and so is every one where the
/// helper's thread is refused, or ends in a panic, and nothing is answered of
/// any.
#[test]
fn a_held_runs_pieces_are_written_behind_its_commits() {
    const PIECE: u64 = HELD_RUN_PIECE as u64;
    assert!(
        crate::bytes::processors() > 1,
        "premise: a processor for each"
    );
    for (tag, refuse) in [("held", 0), ("first", 1), ("ends", 0), ("thread", u64::MAX)] {
        let dir = fresh(&format!("run-behind-{tag}"));
        let fault = std::sync::Arc::new(HelperFault::default());
        fault.hold_writes(true);
        match refuse {
            u64::MAX => fault.refuse_thread(true),
            n => fault.refuse_writes(n),
        }
        if tag == "ends" {
            fault.die_at_write();
        }
        let opts = behind_opts(&fault, 64 << 20);
        let mut db = Db::create(&dir, opts.clone()).unwrap();
        let mut n = 0;
        behind_commits(&mut db, &mut n, 4 * PIECE + PIECE / 2);
        let (written, held) = db.run_written_and_held().unwrap();
        if refuse == u64::MAX {
            assert_eq!(written, 4 * PIECE, "{tag}: the writer's own");
        } else {
            assert!(
                written < PIECE && held > 4 * PIECE,
                "{tag}: {written}, {held}"
            );
        }
        assert_eq!(behind_held(&db, tag), n, "{tag}: read as they wait");
        assert_eq!(fault.waits(), 0, "{tag}: a commit waited");
        fault.hold_writes(false);
        if tag == "ends" {
            let h = db.direct.as_ref().unwrap().w.0.out.helper.as_ref();
            let h = h.expect("premise: a helper");
            let thread = h.thread.as_ref().unwrap();
            crate::bytes::wait_for("the helper's thread to end", || thread.is_finished());
            // Told here where it was not, or the writer would wait for good.
            let told = std::mem::replace(&mut *h.shared.refused.lock().unwrap(), true);
            assert!(told, "its writer is not told that it writes no more");
        }
        let (written, held) = db.run_pieces_written().unwrap();
        if refuse == 1 || tag == "ends" {
            // Its pieces are the writer's, which writes them at its next.
            assert!(
                written < PIECE && held > 4 * PIECE,
                "{tag}: {written}, {held}"
            );
            assert_eq!(fault.writes_to_refuse(), 0, "{tag}: premise");
            behind_commits(&mut db, &mut n, 5 * PIECE);
            assert_eq!(db.run_written_and_held().unwrap().0, 5 * PIECE, "{tag}");
            assert_eq!(fault.pieces(), 1, "{tag}: the helper wrote on");
        } else {
            assert_eq!(written, 4 * PIECE, "{tag}");
            let by_helper = if refuse == 0 { 4 } else { 0 };
            assert_eq!(fault.pieces(), by_helper, "{tag}: a write a piece");
        }
        db.sync().unwrap();
        assert_eq!(
            db.run_written_and_held().unwrap().1,
            0,
            "{tag}: behind a sync"
        );
        db.crash();
        let db = Db::open(&dir, opts).unwrap();
        assert_eq!(behind_held(&db, tag), n, "{tag}: reopened");
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A `sync` returns behind every piece the helper was asked for, and a commit
/// waits only where more of them wait than the log may hold
/// (`Options::wal_hold_bytes`): held at its first piece, the helper lets the
/// one by, then the other, and no sooner.
#[test]
fn a_sync_and_a_full_hold_wait_for_the_pieces_behind_them() {
    const PIECE: u64 = HELD_RUN_PIECE as u64;
    assert!(
        crate::bytes::processors() > 1,
        "premise: a processor for each"
    );
    for by in ["sync", "commit"] {
        let dir = fresh(&format!("run-behind-wait-{by}"));
        let fault = std::sync::Arc::new(HelperFault::default());
        fault.hold_writes(true);
        let opts = behind_opts(&fault, 2 * PIECE as usize);
        let mut db = Db::create(&dir, opts.clone()).unwrap();
        let mut n = 0;
        behind_commits(&mut db, &mut n, 2 * PIECE - (64 << 10));
        assert!(
            db.run_written_and_held().unwrap().0 < PIECE,
            "{by}: premise"
        );
        assert_eq!(fault.waits(), 0, "{by}: a commit waited sooner");
        let returned = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|s| {
            s.spawn(|| {
                match by {
                    "sync" => db.sync().unwrap(),
                    _ => behind_commits(&mut db, &mut n, 3 * PIECE),
                }
                returned.store(true, AtomicOrdering::Release);
            });
            crate::bytes::wait_for("the writer to wait or return", || {
                fault.waits() > 0 || returned.load(AtomicOrdering::Acquire)
            });
            assert!(
                !returned.load(AtomicOrdering::Acquire),
                "{by}: did not wait"
            );
            fault.hold_writes(false);
        });
        let (written, held) = db.run_written_and_held().unwrap();
        assert!(written >= PIECE, "{by}: {written}");
        assert!(held <= 2 * PIECE, "{by}: {held}");
        drop(db);
        let db = Db::open(&dir, opts).unwrap();
        assert_eq!(behind_held(&db, by), n, "{by}: reopened");
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Where a run's commits do not wait for a piece, each is on the run's file as
/// it returns: on one processor, which a helper would share with the writer;
/// where the log may not hold two pieces; and where the options ask for no
/// helper.
#[cfg(target_os = "linux")]
#[test]
fn a_held_run_writes_each_commit_where_no_helper_runs_beside_it() {
    assert!(
        crate::bytes::processors() > 1,
        "premise: a processor for each"
    );
    for why in ["held", "hold", "helper", "processor"] {
        let fault = std::sync::Arc::new(HelperFault::default());
        let mut opts = behind_opts(&fault, 64 << 20);
        match why {
            "hold" => opts.wal_hold_bytes = 2 * HELD_RUN_PIECE - 1,
            "helper" => opts.segment.sync_ahead = 0,
            // The thread this test is on, and those it makes from here.
            // SAFETY: the set is written by the calls that take it, and is of
            // the size passed.
            "processor" => unsafe {
                let mut one: libc::cpu_set_t = std::mem::zeroed();
                libc::CPU_SET(usize::try_from(libc::sched_getcpu()).unwrap(), &mut one);
                let size = std::mem::size_of_val(&one);
                assert_eq!(libc::sched_setaffinity(0, size, &one), 0);
            },
            _ => {}
        }
        let dir = fresh(&format!("run-behind-each-{why}"));
        let mut db = Db::create(&dir, opts).unwrap();
        let mut n = 0;
        behind_commits(&mut db, &mut n, 256 << 10);
        let (_, held) = db.run_written_and_held().unwrap();
        assert_eq!(held > 0, why == "held", "{why}: {held} bytes held");
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A commit the device refuses in a store that takes each write by itself is
/// committed all the same (`Db::run_batch_stays`), and written by the next
/// commit with its own where a commit writes itself out: the store counts its
/// writes as any commit's, whether a write piece of them is refused or what is
/// short of one, those made after it stand past them, and the run's segment
/// covers every one.
#[test]
fn a_commit_that_stays_in_its_run_is_counted_as_any_is() {
    // The records a refused commit leaves are short of a piece, or are more.
    for (piece, batch) in [(1 << 20, 50), (4096, 500)] {
        let dir = fresh("run-stays-counted");
        let mut opts = Options {
            sync: SyncPolicy::Unlogged,
            atomicity: super::Atomicity::Write,
            direct_puts: true,
            // Each commit writes itself out.
            wal_hold_bytes: 1 << 20,
            ..Options::default()
        };
        opts.segment.write_piece = piece;
        let mut db = Db::create(&dir, opts.clone()).unwrap();
        let (from, mut made) = (db.wal.seq, 0);
        for refused in [false, true, false, true, false] {
            if refused {
                db.fail_next_run_write();
            }
            for _ in 0..batch {
                db.put(format!("k{made:06}").as_bytes(), b"v");
                made += 1;
            }
            let r = db.commit();
            assert_eq!(r.is_err(), refused, "premise: {r:?}");
            let what = format!("pieces of {piece}, past a refused {refused}");
            let (_, held) = db.run_written_and_held().expect("premise: a run");
            assert_eq!(held > 0, refused, "{what}: {held} held");
            assert_eq!(
                held > piece as u64,
                refused && batch > 50,
                "{what}: {held} held"
            );
            let run = db.direct.as_ref().expect("a run");
            assert_eq!(run.committed as u64, made, "{what}");
            assert_eq!(db.wal.seq - from, made, "{what}");
        }
        db.close().unwrap();
        let db = Db::open(&dir, opts).unwrap();
        let mut n = 0;
        db.scan(b"", usize::MAX, |k, v| {
            assert_eq!((k, v), (format!("k{n:06}").as_bytes(), &b"v"[..]));
            n += 1;
        })
        .unwrap();
        assert_eq!((n, db.wal.seq - from), (made, made), "reopened");
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A held run starts its helper for the first whole piece its commits leave to
/// it, and for nothing else. A `sync`, a flush, a close and a drop of a shorter
/// run write what there is, the index of a run that closes past the end of a
/// piece among it, and ask for no thread, however long the file is; nor does the
/// file's head, ahead of the stream the thread is to write, however early in the
/// file the thread is asked for and however short the pieces are; and a `sync`
/// leaves a thread that runs its work.
#[test]
fn a_held_run_starts_its_helper_for_the_first_whole_piece_left_to_it() {
    const PIECE: u64 = HELD_RUN_PIECE as u64;
    assert!(
        crate::bytes::processors() > 1,
        "premise: a processor for each"
    );
    let fault = std::sync::Arc::new(HelperFault::default());
    let opts = behind_opts(&fault, 64 << 20);
    for end in ["sync", "flush", "close", "drop"] {
        let dir = fresh(&format!("run-short-{end}"));
        // Counted, each asked for (`HelperFault::refused`).
        fault.refuse_thread(true);
        let mut db = Db::create(&dir, opts.clone()).unwrap();
        let mut n = 0;
        behind_commits(&mut db, &mut n, PIECE - PIECE / 16);
        let (_, held) = db.run_written_and_held().unwrap();
        assert!(held > PIECE / 2, "{end}: premise: {held} bytes wait");
        match end {
            "sync" => {
                db.sync().unwrap();
                let (written, held) = db.run_written_and_held().unwrap();
                assert!(written > PIECE / 2 && held == 0, "premise: on the file");
                db.crash();
            }
            "flush" => {
                db.flush().unwrap();
                db.crash();
            }
            "close" => db.close().unwrap(),
            _ => drop(db),
        }
        assert_eq!(fault.refused(), 0, "{end}: a thread for a short run");
        fault.refuse_thread(false);
        let past = std::fs::read_dir(&dir).unwrap().any(|f| {
            let f = f.unwrap();
            let segment = f.path().extension().is_some_and(|e| e == "sup");
            segment && f.metadata().unwrap().len() > PIECE
        });
        let closes = matches!(end, "flush" | "close");
        assert_eq!(past, closes, "{end}: premise: an index past a piece's end");
        let db = Db::open(&dir, opts.clone()).unwrap();
        assert_eq!(behind_held(&db, end), n, "{end}: reopened");
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    let helper = |db: &Db| {
        let out = &db.direct.as_ref().expect("a run is open").w.0.out;
        out.helper.as_ref().map(|h| h.shared.clone())
    };
    let dir = fresh("run-first-piece");
    let mut db = Db::create(&dir, opts.clone()).unwrap();
    let mut n = 0;
    behind_commits(&mut db, &mut n, PIECE - PIECE / 8);
    db.sync().unwrap();
    assert!(helper(&db).is_none(), "ahead of a whole piece");
    behind_commits(&mut db, &mut n, PIECE + PIECE / 8);
    let started = helper(&db).expect("a whole piece, and no thread for it");
    db.sync().unwrap();
    let after = helper(&db).expect("the thread gone with a sync");
    assert!(std::sync::Arc::ptr_eq(&started, &after), "another thread");
    behind_commits(&mut db, &mut n, 2 * PIECE + PIECE / 8);
    let (written, _) = db.run_pieces_written().unwrap();
    assert_eq!((written, fault.pieces()), (2 * PIECE, 2), "its pieces");
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);

    // Pieces longer than any run's file is at its helper's start.
    let dir = fresh("run-long-piece");
    let ahead = opts.segment.sync_ahead;
    let mut long = opts.clone();
    long.segment.write_piece = 2 * ahead as usize;
    let mut db = Db::create(&dir, long).unwrap();
    let mut n = 0;
    behind_commits(&mut db, &mut n, ahead + ahead / 4);
    db.sync().unwrap();
    let (written, _) = db.run_written_and_held().unwrap();
    let past = written > ahead && written < 2 * ahead;
    assert!(past, "premise: {written} bytes, and no whole piece");
    assert!(helper(&db).is_none(), "a thread with no piece to write");
    behind_commits(&mut db, &mut n, 2 * ahead + ahead / 8);
    assert!(helper(&db).is_some(), "a whole piece, and no thread for it");
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);

    // A first sync that is due at the file's head, and, of pieces as short as
    // that, before the run says what its thread is to write.
    for piece in [None, Some(4 << 10)] {
        let dir = fresh("run-short-ahead");
        let mut short = opts.clone();
        short.segment.sync_ahead = 4 << 10;
        if let Some(bytes) = piece {
            short.segment.write_piece = bytes;
        }
        fault.refuse_thread(true);
        let asked = fault.refused();
        let mut db = Db::create(&dir, short.clone()).unwrap();
        let mut n = 0;
        behind_commit(&mut db, &mut n);
        let out = &db.direct.as_ref().expect("a run is open").w.0.out;
        assert!(out.written >= out.ahead, "premise: a sync is due");
        let before = fault.refused() > asked;
        assert_eq!(before, piece.is_some(), "pieces of {piece:?}");
        fault.refuse_thread(false);
        behind_commits(&mut db, &mut n, PIECE + PIECE / 8);
        db.sync().unwrap();
        db.crash();
        let db = Db::open(&dir, short).unwrap();
        assert_eq!(behind_held(&db, "a short first sync"), n);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The table of an ordered run goes where its segment's landing lets it go,
/// the run closed with commits no sync covered and noted for the next one
/// (`LooseRun`): what the store counts of its tables then is what its state
/// names.
#[test]
fn a_landed_runs_table_goes_while_the_run_is_noted_for_the_next_sync() {
    for sync in [SyncPolicy::Explicit, SyncPolicy::Unlogged] {
        let dir = fresh("run-loose-landed");
        let opts = Options {
            sync,
            seal_bytes: 4 << 20,
            ..Options::default()
        };
        let mut db = Db::create(&dir, opts).unwrap();
        let mut n = 0;
        let run = landed_loose_run(&mut db, &mut n);
        assert!(run > HELD_RUN_PIECE, "premise: {run} bytes of a run");
        {
            let _e = db.entered();
            let tables = db.shared.own().tables.load(AtomicOrdering::Relaxed);
            let (named, _) = Shared::named(db.state());
            assert_eq!(tables, named, "{sync:?}: counted, and the state's");
        }
        assert_eq!(behind_held(&db, "landed"), n);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// A commit that waits for no sync starts the device on nothing once the run
/// has a helper, since it may be made to wait: the helper starts it, and a
/// sync. Ahead of the helper it does, and one that is synced starts each whole
/// piece as it lands. And what the finish of a run writes is started, no
/// commit behind it.
#[cfg(target_os = "linux")]
#[test]
fn a_commit_that_waits_for_no_sync_starts_the_device_ahead_of_the_helper_alone() {
    const PIECE: u64 = 1 << 20;
    for (name, sync, starts) in [
        ("run-starts", SyncPolicy::EveryN(u32::MAX), false),
        ("run-starts-synced", SyncPolicy::Always, true),
    ] {
        let dir = fresh(name);
        let opts = Options {
            sync,
            ..Options::default()
        };
        assert_eq!(opts.segment.write_piece as u64, PIECE, "premise");
        let mut db = Db::create(&dir, opts).unwrap();
        let mut key = 0u64;
        for to in [3 * PIECE + PIECE / 2, 6 * PIECE + PIECE / 2] {
            while db.run_written_and_held().is_none_or(|(w, _)| w < to) {
                for _ in 0..500 {
                    db.put(&key.to_be_bytes(), &[7; 100]);
                    key += 1;
                }
                db.commit().unwrap();
            }
            let out = &db.direct.as_ref().expect("a run is open").w.0.out;
            let whole = out.written / PIECE * PIECE;
            let ahead = whole.min(3 * PIECE);
            let want = if starts { whole } else { ahead };
            assert_eq!(out.begun.get(), want, "{name}: at {}", out.written);
            assert_eq!(out.helper.is_some(), !starts && ahead < whole, "{name}");
        }
        db.close().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
    let dir = fresh("run-starts-finish");
    let file = crate::db::vault::create_rw(dir.join("file")).unwrap();
    let maps = SegmentOptions::default().piece_maps();
    let mut out = AlignedWriter::new(file, PIECE as usize, 1 << 30, maps).unwrap();
    (out.back, out.helper_done) = (PIECE / 2, true);
    let piece = vec![7; PIECE as usize];
    out.write_all(&piece).unwrap();
    assert_eq!(out.begun.get(), 0, "ahead of the finish");
    out.end_waits();
    out.write_all(&piece).unwrap();
    assert_eq!(out.begun.get(), PIECE, "by the finish");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A helper started early for a run's waits is handed the hashing where
/// any helper starts, an `ahead` into the file, and waits for nothing once
/// the finish begins, nor is one started there; the section's row is right
/// wherever the finish falls.
#[test]
fn a_runs_early_helper_hashes_from_ahead_and_waits_for_nothing_at_the_finish() {
    const AHEAD: u64 = 256 << 10;
    let dir = fresh("early-helper");
    // By the keys: a file under two waits, one between those and `ahead`,
    // and one past it.
    for (keys, helped, hashes) in [(300, false, false), (1500, true, false), (6000, true, true)] {
        for early in [false, true] {
            let fault = std::sync::Arc::new(HelperFault::default());
            fault.answer_ranges(true);
            // The writer alone asks for a helper that is refused it.
            fault.refuse_reopen(!early);
            let sopts = SegmentOptions {
                write_piece: 4096,
                sync_ahead: AHEAD,
                helper_fault: Some(fault),
                ..Default::default()
            };
            let path = dir.join(format!("{keys}-{early}.sup"));
            let mut w = SegmentWriter::create(&path, &sopts).unwrap();
            w.set_inline_max(256);
            w.out.back = if early { AHEAD / 4 } else { 0 };
            let (_, hashed) = w.helper_counts();
            for i in 0..keys {
                w.begin(format!("key-{i:08}").as_bytes()).unwrap();
                w.value(format!("value-{i:0100}").as_bytes());
                w.end_with(false).unwrap();
            }
            if early {
                let at = w.out.written;
                assert_eq!(at >= AHEAD / 2, helped, "{keys}: the premise, {at}");
                assert_eq!(at >= AHEAD, hashes, "{keys}: the premise, {at}");
                assert_eq!(w.out.helper.is_some(), helped, "{keys}: at {at}");
                assert_eq!(!w.out.own_on, hashes, "{keys}: who hashes at {at}");
            }
            let shared = w.out.helper.as_ref().map(|h| h.shared.clone());
            w.finish(1).unwrap();
            if let Some(s) = &shared {
                let back = s.back.load(AtomicOrdering::Relaxed);
                assert_eq!(back, 0, "{keys}: the finish waits still");
            }
            let n = hashed.load(AtomicOrdering::Relaxed);
            assert_eq!(n > 0, early && hashes, "{keys}: {n} pieces hashed behind");
            // Every piece of the section held to its row, whoever hashed it.
            let blob = crate::blob::Blob::open(crate::bytes::MmapBytes::open_store(&path).unwrap())
                .unwrap();
            let checks = blob.key_piece_checks().expect("the section has a row");
            blob.verify_through(&checks).unwrap();
            let last = format!("key-{:08}", keys - 1);
            assert_eq!(blob.count(last.as_bytes()).unwrap(), 1);
        }
    }
    // And a finish whose own writes take the file past two waits starts no
    // helper for them.
    let fault = std::sync::Arc::new(HelperFault::default());
    fault.refuse_reopen(true);
    let sopts = SegmentOptions {
        write_piece: 4096,
        sync_ahead: AHEAD,
        helper_fault: Some(fault.clone()),
        ..Default::default()
    };
    let path = dir.join("crossed.sup");
    let mut w = SegmentWriter::create(&path, &sopts).unwrap();
    w.set_inline_max(256);
    w.out.back = AHEAD / 4;
    let mut i = 0;
    while w.out.written + 8192 < AHEAD / 2 {
        w.begin(format!("key-{i:08}").as_bytes()).unwrap();
        w.value(format!("value-{i:0100}").as_bytes());
        w.end_with(false).unwrap();
        i += 1;
    }
    w.finish(1).unwrap();
    let len = std::fs::metadata(&path).unwrap().len();
    assert!(
        (AHEAD / 2..AHEAD).contains(&len),
        "the premise: the finish crosses two waits and no `ahead`, {len}"
    );
    assert_eq!(fault.refused(), 0, "a helper asked for at the finish");
}

/// A writer whose helper cannot open the file goes on hashing its own
/// row, so the finish has nothing of the section to read back.
#[test]
fn a_writer_with_no_helper_keeps_its_own_row() {
    let dir = fresh("no-helper-row");
    let fault = std::sync::Arc::new(HelperFault::default());
    fault.refuse_reopen(true);
    let sopts = SegmentOptions {
        write_piece: 4096,
        sync_ahead: 16384,
        helper_fault: Some(fault.clone()),
        ..Default::default()
    };
    let path = dir.join("seg.sup");
    let mut w = SegmentWriter::create(&path, &sopts).unwrap();
    w.set_inline_max(256);
    for i in 0..3000u32 {
        let key = format!("key-{i:08}");
        w.begin(key.as_bytes()).unwrap();
        w.value(format!("value-{i:0100}").as_bytes());
        w.end_with(false).unwrap();
    }
    assert_eq!(fault.refused(), 1, "the helper's open was asked for");
    assert!(w.out.helper.is_none(), "no helper runs");
    assert!(w.out.own_on, "the writer hashes its own row still");
    assert!(
        w.out.own_row.len() >= 8,
        "the writer's row holds the section's pieces so far, not {}",
        w.out.own_row.len()
    );
    w.finish(1).unwrap();
    let blob =
        crate::blob::Blob::open(crate::bytes::MmapBytes::open_store(&path).unwrap()).unwrap();
    assert_eq!(blob.count(b"key-00002999").unwrap(), 1);
}

/// Nor does a thread the system refuses fail the write that asked for it:
/// the writer goes on alone, its row and every key in the file.
#[test]
fn a_helpers_thread_refused_is_no_failure_of_the_write() {
    let dir = fresh("no-helper-thread");
    let fault = std::sync::Arc::new(HelperFault::default());
    fault.refuse_thread(true);
    let sopts = SegmentOptions {
        write_piece: 4096,
        sync_ahead: 16384,
        helper_fault: Some(fault.clone()),
        ..Default::default()
    };
    let path = dir.join("seg.sup");
    let mut w = SegmentWriter::create(&path, &sopts).unwrap();
    w.set_inline_max(256);
    let key = |i: u32| format!("key-{i:08}");
    for i in 0..3000u32 {
        w.put_one(key(i).as_bytes(), format!("value-{i:0100}").as_bytes())
            .unwrap();
    }
    assert_eq!(fault.refused(), 1, "asked for once");
    assert!(w.out.helper.is_none(), "no helper runs");
    let whole = (w.out.own_at - w.out.own_from) >> crate::flatindex::PIECE_SHIFT;
    assert!(whole >= 8, "premise: pieces of the section: {whole}");
    assert_eq!(w.out.own_row.len() as u64, whole, "the writer's own row");
    w.finish(1).unwrap();
    reads_verified(&path, 3000, key);
}

/// A commit of an ordered batch that fails past the batch's whole pieces --
/// at the tail's write, or under a cipher at the log's -- cuts the run's
/// file back to the commit before, and gives up no block of the batch: a
/// cursor of a handle that reads the batch staged goes on in the table's
/// memory, where through the run's mapping it would read past the file's
/// end and be killed. So the length the table is read through the mapping
/// below is held to the last commit's before the cursor goes on. The batch
/// made again gives its blocks up.
#[cfg(feature = "testing")]
pub(super) fn a_failed_commit_gives_up_no_block(arm: Options, sealed: bool) {
    const N: u32 = 16_500;
    let key = |i: u32| format!("key-{i:06}").into_bytes();
    for before in [false, true] {
        let what = format!("sealed {sealed}, a commit before {before}");
        let dir = crate::scratch::path(&format!("run-blocks-{sealed}-{before}"));
        let _ = std::fs::remove_dir_all(&dir);
        let opts = Options {
            seal_bytes: 64 << 20,
            sync: SyncPolicy::Always,
            direct_ingest: true,
            ..arm.clone()
        };
        let mut db = Db::create(&dir, opts).unwrap();
        let put = |db: &mut Db, from: u32| {
            for i in from..from + N {
                db.append(&key(i), &[b'v'; 200]);
            }
        };
        let mut from = 0;
        if before {
            put(&mut db, 0);
            db.commit().unwrap();
            from = N;
        }
        let r = db.reader().unwrap();
        r.set_isolation(Isolation::Dirty);
        put(&mut db, from);
        let mem = {
            let _op = db.op();
            db.r.mem().clone()
        };
        let flushed = || mem.run_flushed.load(AtomicOrdering::Acquire);
        let was = flushed();
        assert_eq!(was > 0, before, "{what}: premise");
        let mut c = r.cursor(b"", usize::MAX);
        assert!(c.next_value().unwrap().is_some(), "{what}");
        if sealed {
            db.fail_next_wal_write(0);
        } else if before {
            db.run_fault(RUN_FAULT_TAIL);
        } else {
            db.run_fault_open = RUN_FAULT_TAIL;
        }
        db.commit().expect_err(&what);
        assert!(db.lost.is_none(), "{what}: premise: the batch taken back");
        assert_eq!(flushed(), was, "{what}: read through the file");
        let mut read = 1;
        while let Some((k, v)) = c.next_value().unwrap() {
            assert_eq!((k, v), (&key(read)[..], &[b'v'; 200][..]), "{what}");
            read += 1;
        }
        // Its batch is in the table until the cut takes the entries out.
        assert!((from.max(1)..=from + N).contains(&read), "{what}: {read}");
        drop(c);
        let gone = db.stream_recycled();
        put(&mut db, from);
        db.commit().unwrap();
        assert!(db.stream_recycled() > gone, "{what}: premise: blocks go");
        assert_eq!(db.count(&key(from)).unwrap(), 1, "{what}");
        drop((r, mem, db));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(feature = "testing")]
#[test]
fn a_failed_commit_of_a_run_gives_up_no_block_of_its_batch() {
    a_failed_commit_gives_up_no_block(Options::default(), false);
}

/// The file of a run that could not be begun is emptied before its name
/// goes, so that a name a power cut brings back is no run to the open: read
/// here through a second name of the file. One that cannot be emptied is
/// kept for every call after to answer.
#[test]
fn a_run_not_begun_empties_its_file_before_its_name_goes() {
    let dir = fresh("run-not-begun");
    let mut db = Db::create(&dir, Options::default()).unwrap();
    let (tmp, second) = (dir.join("direct-77777777.tmp"), dir.join("second"));
    std::fs::write(&tmp, [7; 5000]).unwrap();
    std::fs::hard_link(&tmp, &second).unwrap();
    let e = db.run_not_begun(&tmp, std::io::Error::other("the step's"));
    assert_eq!(e.to_string(), "the step's");
    assert!(!tmp.exists());
    assert_eq!(std::fs::metadata(&second).unwrap().len(), 0);
    assert!(db.lost.is_none());
    // A directory in the file's place: no open of it writes.
    std::fs::create_dir(&tmp).unwrap();
    std::fs::write(tmp.join("in it"), b"x").unwrap();
    db.run_not_begun(&tmp, std::io::Error::other("the step's"));
    assert!(db.lost.is_some(), "kept");
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A batch of an ordered run whose marker would take the run past its
/// section's limit is refused at its commit, the store as it was: the
/// marker is counted with the records it closes. Acknowledged, it was
/// refused at the run's finish and at every open after.
#[test]
fn a_batch_whose_marker_passes_the_sections_limit_is_refused() {
    let key = |i: u32| format!("key-{i:06}").into_bytes();
    let batch = |db: &mut Db| {
        for i in 0..2_000 {
            db.put(&key(i), &[7; 100]);
        }
        db.commit()
    };
    let made = |max_recs: Option<usize>| {
        let dir = fresh("marker-limit");
        let mut opts = Options {
            direct_ingest: true,
            ..Default::default()
        };
        if let Some(n) = max_recs {
            opts.segment.max_recs = n;
        }
        (dir.clone(), Db::create(&dir, opts.clone()).unwrap(), opts)
    };
    let (dir, mut db, _) = made(None);
    batch(&mut db).unwrap();
    let whole = db.direct.as_ref().expect("premise: a run").stream_from;
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
    for (short, takes) in [(0, true), (1, false), (DIRECT_MARK_LEN, false)] {
        let (dir, mut db, opts) = made(Some(whole - short));
        let got = batch(&mut db);
        assert_eq!(got.is_ok(), takes, "{short} short: {got:?}");
        if let Err(e) = got {
            assert!(e.to_string().contains("key section exceeds"), "{e}");
        }
        db.put(&key(9_000), b"after");
        db.commit().unwrap();
        db.flush().unwrap();
        drop(db);
        let db = Db::open(&dir, opts).unwrap();
        for (k, n) in [(0, takes), (1_999, takes), (9_000, true)] {
            assert_eq!(db.count(&key(k)).unwrap(), n as u64, "{short}: key {k}");
        }
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Every key of a finished segment read back under checks at its open.
fn reads_verified(path: &Path, keys: u32, key: impl Fn(u32) -> String) {
    let blob = crate::blob::Blob::open_with(
        crate::bytes::MmapBytes::open_store(path).unwrap(),
        crate::blob::BlobOptions {
            verify_index: true,
            ..Default::default()
        },
    )
    .unwrap();
    for i in 0..keys {
        assert_eq!(blob.count(key(i).as_bytes()).unwrap(), 1, "{i}");
    }
}

/// A key refused at its `end` for a value past what a length names takes its
/// values with it: the next key is written with its own alone.
#[test]
fn a_key_refused_for_a_values_length_leaves_nothing_for_the_next() {
    let dir = fresh("refused-length");
    let path = dir.join("seg.sup");
    let mut w = SegmentWriter::create(&path, &SegmentOptions::default()).unwrap();
    w.set_max_extent(8);
    w.begin(b"k").unwrap();
    w.value(&[b'x'; 16]);
    // As a value 4 GiB longer leaves it.
    w.lens[0] = 3;
    let e = w.end().unwrap_err();
    assert_eq!(e.kind(), crate::ErrorKind::Refused, "{e}");
    w.begin(b"l").unwrap();
    w.value(b"own");
    w.end().unwrap();
    w.finish(1).unwrap();
    let blob =
        crate::blob::Blob::open(crate::bytes::MmapBytes::open_store(&path).unwrap()).unwrap();
    assert_eq!(blob.keys(), 1);
    assert_eq!(blob.count(b"l").unwrap(), 1);
}

/// A helper is handed the row the writer hashed before it is told of a byte
/// to hash, whatever the writer had synced by then: held to the hand-over
/// made wide (`HelperFault::hold_row`), it begins no pass ahead of it, and
/// the finished section's checksums are its pieces'.
#[test]
fn a_helper_hashes_nothing_before_it_is_handed_the_row() {
    let dir = fresh("helper-handed");
    let fault = std::sync::Arc::new(HelperFault::default());
    let ahead = 65_536;
    let sopts = SegmentOptions {
        write_piece: 4096,
        sync_ahead: ahead,
        helper_fault: Some(fault.clone()),
        ..Default::default()
    };
    let path = dir.join("seg.sup");
    let mut w = SegmentWriter::create(&path, &sopts).unwrap();
    w.set_inline_max(256);
    let key = |i: u32| format!("key-{i:08}");
    let mut n = 0;
    let mut put_to = |w: &mut SegmentWriter, upto: u64| {
        while w.file_written() < upto {
            w.put_one(key(n).as_bytes(), format!("value-{n:0100}").as_bytes())
                .unwrap();
            n += 1;
        }
        n
    };
    put_to(&mut w, 48 << 10);
    w.sync().unwrap();
    assert!(
        w.out.helper.is_none() && (48 << 10..ahead).contains(&w.out.synced),
        "premise: synced {} with no helper yet",
        w.out.synced
    );
    fault.hold_row(true);
    let keys = put_to(&mut w, 1 << 20);
    assert!(w.out.helper.is_some(), "premise: a helper started");
    let (_, hashed) = w.helper_counts();
    w.finish(1).unwrap();
    assert!(
        hashed.load(AtomicOrdering::Relaxed) > 0,
        "premise: the helper hashed"
    );
    reads_verified(&path, keys, key);
}

/// The row the helper hashes as the pieces land is the row a re-read
/// of the finished section gives: a segment written with the helper
/// verifies, and is byte-identical past the superblock, whose
/// timestamp differs, to the same data written without one.
#[test]
fn the_helpers_row_is_the_re_reads() {
    let dir = fresh("helper-row");
    let write = |path: &Path, ahead: u64| {
        let sopts = SegmentOptions {
            write_piece: 4096,
            sync_ahead: ahead,
            // One seed for both bodies, which are compared byte for byte.
            seed: Some(test_seed()),
            ..Default::default()
        };
        let mut w = SegmentWriter::create(path, &sopts).unwrap();
        w.set_inline_max(256);
        for i in 0..3000u32 {
            let key = format!("key-{i:08}");
            w.begin(key.as_bytes()).unwrap();
            w.value(format!("value-{i:0100}").as_bytes());
            w.end_with(false).unwrap();
        }
        w.finish(1).unwrap();
    };
    let helped = dir.join("helped.sup");
    let alone = dir.join("alone.sup");
    write(&helped, 16384);
    write(&alone, 0);
    for p in [&helped, &alone] {
        crate::blob::Blob::open_with(
            crate::bytes::MmapBytes::open_store(p).unwrap(),
            crate::blob::BlobOptions {
                verify_index: true,
                ..Default::default()
            },
        )
        .unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    }
    let (a, b) = (
        std::fs::read(&helped).unwrap(),
        std::fs::read(&alone).unwrap(),
    );
    assert_eq!(a.len(), b.len());
    let body = crate::format::SUPER as usize;
    assert!(
        a[body..] == b[body..],
        "the body written with the helper is the body without"
    );
}

/// What a marker names is the end of the last marker a returned sync
/// covered (`DIRECT_MARK`), and not records a sync wrote ahead of
/// their own marker: those are no commit until the marker is behind a
/// sync too, and a marker after it that named them would have the
/// open refuse the file a crash leaves with that marker's page gone.
#[test]
fn a_marker_names_the_markers_a_sync_covered_and_no_record_past_them() {
    let dir = fresh("mark-names-marks");
    let path = dir.join("direct-00000001.tmp");
    let mut w = SegmentWriter::create(&path, &SegmentOptions::default()).unwrap();
    w.set_inline_max(256);
    w.set_run_start(1, true, Some(5)).unwrap();
    w.set_marks(true);
    let put = |w: &mut SegmentWriter, i: u32| {
        let key = format!("key-{i:08}");
        w.begin(key.as_bytes()).unwrap();
        w.value(format!("value-{i}").as_bytes());
        w.end_with(false).unwrap();
    };
    (0..100).for_each(|i| put(&mut w, i));
    w.mark().unwrap();
    w.sync().unwrap();
    // Records behind a sync, their marker after it; then a batch and
    // its marker with no sync.
    (100..200).for_each(|i| put(&mut w, i));
    w.sync().unwrap();
    w.mark().unwrap();
    (200..300).for_each(|i| put(&mut w, i));
    w.mark().unwrap();
    w.write_out().unwrap();
    drop(w);
    let file = std::fs::read(&path).unwrap();
    let mut head = [0u8; 8];
    head[4..].copy_from_slice(&DIRECT_MARK_NAMED);
    let marks: Vec<usize> = (0..file.len() - 7)
        .filter(|&q| file[q..q + 8] == head)
        .collect();
    assert_eq!(marks.len(), 3);
    let names = |q: usize| u32::from_le_bytes(file[q + 20..q + 24].try_into().unwrap());
    let first_end = (marks[0] + DIRECT_MARK_LEN - RunWalk::BASE) as u32;
    assert_eq!(
        [names(marks[0]), names(marks[1]), names(marks[2])],
        [0, first_end, first_end],
        "each marker names the end of the last marker a sync covered"
    );
    let walk = SegmentWriter::walk_run(&path).unwrap();
    assert_eq!((walk.len(), walk.named), (300, 0));
    drop(walk);
    // The second marker's bytes never on the device, the third's
    // there: the walk ends at the first, which is all the third names.
    let mut torn = file.clone();
    torn[marks[1]..marks[1] + DIRECT_MARK_LEN].fill(0);
    std::fs::write(&path, &torn).unwrap();
    let walk = SegmentWriter::walk_run(&path).unwrap();
    assert_eq!(walk.len(), 100);
    assert_eq!(
        walk.named, walk.end,
        "the third marker stands and names the first"
    );
    assert!(walk.whole(&path).is_ok());
    drop(walk);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A run's file that holds fewer records than the run's commits made lacks one
/// a commit answered for: cut to them it is refused, with nothing taken off it,
/// where one that holds as many or more is cut to them.
#[test]
fn a_runs_file_short_of_its_commits_is_refused_and_cut_nowhere() {
    let dir = fresh("run-short-of-commits");
    let path = dir.join("direct-00000001.tmp");
    let mut w = SegmentWriter::create(&path, &SegmentOptions::default()).unwrap();
    w.set_inline_max(256);
    w.set_run_start(1, true, Some(5)).unwrap();
    w.set_marks(true);
    for i in 0..3 {
        w.begin(format!("key-{i:08}").as_bytes()).unwrap();
        w.value(b"v");
        w.end_with(false).unwrap();
    }
    w.mark().unwrap();
    w.write_out().unwrap();
    drop(w);
    let file = std::fs::read(&path).unwrap();
    let e = SegmentWriter::cut_run(&path, 4).map(|run| run.len());
    let e = e.expect_err("a record short").to_string();
    assert!(e.contains("fewer records than its commits made"), "{e}");
    assert!(std::fs::read(&path).unwrap() == file, "the file it was");
    assert_eq!(SegmentWriter::cut_run(&path, 3).unwrap().len(), 3);
    assert!(
        std::fs::read(&path).unwrap() == file,
        "what its commits made"
    );
    assert_eq!(SegmentWriter::cut_run(&path, 2).unwrap().len(), 2);
    assert!(
        std::fs::metadata(&path).unwrap().len() < file.len() as u64,
        "cut"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A run says where what no sync covered begins by its last marker, found
/// from the file's end past room made ahead: a value that reads as a marker
/// and names the whole file is not taken for one, however many a value
/// holds, and a run with no seed, which cannot tell the two apart, or with
/// nothing committed in reach of its end, says nothing.
#[test]
fn a_run_says_where_what_no_sync_covered_begins_and_no_value_says_it() {
    let dir = fresh("run-doubt");
    let path = dir.join("direct-00000001.tmp");
    // Of a batch before it, whose CRC is not right; or, for a run of no
    // seed, of a batch of nothing, whose CRC is right wherever it stands.
    let forged = |n: usize, right: bool| -> Vec<u8> {
        let mut m = [0u8; DIRECT_MARK_LEN];
        m[4..8].copy_from_slice(&DIRECT_MARK_NAMED);
        m[20..24].copy_from_slice(&(1u32 << 30).to_le_bytes());
        if right {
            let crc = crate::block::crc32_resume(crc32(&[]), &m[12..24]) ^ seed_crc(0);
            m[8..12].copy_from_slice(&crc.to_le_bytes());
        } else {
            m[12..16].copy_from_slice(&4096u32.to_le_bytes());
        }
        m.repeat(n)
    };
    for (seed, tail, last) in [
        (true, 1, 20),
        (true, 1, 10_000),
        (true, 5000, 20),
        // What reads as a marker costs a hash each, and no more is hashed
        // than the file holds: the last commit's own is past that.
        (true, 5000, 10_000),
        (true, 50_000, 20),
        (false, 1, 20),
    ] {
        let mut w = SegmentWriter::create(&path, &SegmentOptions::default()).unwrap();
        w.set_inline_max(1 << 14);
        w.set_marks(true);
        let put = |w: &mut SegmentWriter, i: u32, v: &[u8]| {
            w.begin(format!("key-{i:08}").as_bytes()).unwrap();
            w.value(v);
            w.end_with(false).unwrap();
        };
        (0..100).for_each(|i| put(&mut w, i, &[7; 100]));
        w.mark().unwrap();
        w.sync().unwrap();
        let synced = RunWalk::BASE + w.recs_len;
        put(&mut w, 100, &vec![b'l'; last]);
        w.mark().unwrap();
        // Records of a commit that has no marker yet.
        for (i, _) in (0..tail).step_by(500).enumerate() {
            put(&mut w, 101 + i as u32, &forged(tail.min(500), !seed));
        }
        w.write_out().unwrap();
        drop(w);
        let mut file = std::fs::read(&path).unwrap();
        let note = run_note(0, false, seed.then_some(9));
        file[RUN_NOTE_OFF..RUN_NOTE_OFF + RUN_NOTE_BYTES].copy_from_slice(&note);
        // The markers as a run of that seed writes them.
        let mut head = [0u8; 8];
        head[4..].copy_from_slice(&DIRECT_MARK_NAMED);
        for q in (0..file.len() - 7)
            .filter(|&q| file[q..q + 8] == head)
            .take(2)
            .collect::<Vec<_>>()
        {
            let crc = u32::from_le_bytes(file[q + 8..q + 12].try_into().unwrap());
            file[q + 8..q + 12].copy_from_slice(&(crc ^ seed_crc(9)).to_le_bytes());
        }
        file.extend_from_slice(&[0; 300_000]);
        std::fs::write(&path, &file).unwrap();
        // The last holds more of the values than the look reaches past.
        let said = seed && tail < 50_000 && (tail, last) != (5000, 10_000);
        let want = if said { synced as u64 } else { 0 };
        assert_eq!(
            RunWalk::doubted(&path).unwrap(),
            want,
            "{seed} {tail} {last}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The search past a walk's end hashes a bounded stretch for each place
/// that looks like a marker, however far back the batch it names: a value
/// packed with such places over megabytes of records costs the file's
/// length and two strides a place, and a marker behind them, of a batch
/// that long, is still found by its CRC. And a span's CRC taken from the
/// prefixes is the span's.
#[test]
fn a_look_past_a_torn_run_hashes_a_bounded_stretch_a_place() {
    let base = RunWalk::BASE;
    let mut x = 7u64;
    let mut buf: Vec<u8> = (0..base + (2 << 20))
        .map(|_| {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1);
            (x >> 56) as u8
        })
        .collect();
    let end = buf.len();
    // The places: a head, a tag, and a length that reaches to the start.
    let mut places = 0u64;
    let marker = |buf: &mut Vec<u8>, good: bool| {
        let at = buf.len();
        let len = at - base;
        let mut m = [0u8; DIRECT_MARK_LEN];
        m[4..8].copy_from_slice(&DIRECT_MARK_NAMED);
        m[12..16].copy_from_slice(&(len as u32).to_le_bytes());
        m[20..24].copy_from_slice(&4321u32.to_le_bytes());
        if good {
            let crc = crate::block::crc32_resume(crc32(&buf[base..]), &m[12..24]) ^ seed_crc(5);
            m[8..12].copy_from_slice(&crc.to_le_bytes());
        }
        buf.extend_from_slice(&m);
    };
    while buf.len() < end + (64 << 10) {
        marker(&mut buf, false);
        places += 1;
    }
    let look = |buf: &[u8]| {
        SPANS_HASHED.with(|n| n.set(0));
        let named = RunWalk::named_from(buf, end, 5);
        (named, SPANS_HASHED.with(|n| n.get()))
    };
    let (named, hashed) = look(&buf);
    assert_eq!(named, 0, "none of them holds");
    let bound = buf.len() as u64 + places * 2 * PrefixSums::STRIDE as u64;
    assert!(
        places > 2_000 && hashed > 0 && hashed <= bound,
        "{hashed} bytes hashed over {places} places in {}",
        buf.len()
    );
    marker(&mut buf, true);
    assert_eq!(look(&buf).0, base as u64 + 4321, "the good one behind them");

    let mut sums = PrefixSums::new(&buf[..40_000]);
    for (from, to) in [
        (0, 0),
        (0, 40_000),
        (1, 8_193),
        (1, 8_194),
        (4_096, 12_289),
        (4_095, 20_480),
        (0, 8_193),
        (12_288, 40_000),
    ] {
        assert_eq!(sums.span(from, to), crc32(&buf[from..to]), "{from}..{to}");
    }
}

/// Records a sync wrote ahead of their marker are in that marker's
/// CRC: the recovery walk hashes every record since the last marker,
/// and a marker whose CRC left the synced records out would cut the
/// walk before the batch it covers.
#[test]
fn a_sync_before_the_marker_keeps_its_records_recoverable() {
    let dir = fresh("sync-then-mark");
    let path = dir.join("direct-00000001.tmp");
    let mut w = SegmentWriter::create(&path, &SegmentOptions::default()).unwrap();
    w.set_inline_max(256);
    w.set_marks(true);
    let put = |w: &mut SegmentWriter, i: u32| {
        let key = format!("key-{i:08}");
        w.begin(key.as_bytes()).unwrap();
        w.value(format!("value-{i}").as_bytes());
        w.end_with(false).unwrap();
    };
    for i in 0..100 {
        put(&mut w, i);
    }
    w.sync().unwrap();
    for i in 100..200 {
        put(&mut w, i);
    }
    w.mark().unwrap();
    w.sync().unwrap();
    drop(w);
    let recs = SegmentWriter::recover_direct(&path).unwrap();
    assert_eq!(recs.len(), 200, "both batches are behind the one marker");
    assert_eq!(recs[150].0, b"key-00000150".to_vec());
    assert_eq!(recs[150].1, b"value-150".to_vec());
}

/// The syncs a writer is told to spread (`set_sync_every`) are made in the
/// layout inline values take as in the one values in blocks do, with no
/// helper thread to make them, and a writer told of none makes none before
/// its finish.
#[test]
fn a_writers_syncs_are_spread_in_either_layout() {
    let dir = fresh("spread");
    let write = |inline: usize, every: usize| {
        let sopts = SegmentOptions {
            write_piece: 4096,
            sync_ahead: 0,
            ..Default::default()
        };
        let path = dir.join(format!("{inline}-{every}.sup"));
        let mut w = SegmentWriter::create(&path, &sopts).unwrap();
        w.set_inline_max(inline);
        w.set_sync_every(every);
        // The bytes ahead of the sync that covered them, at their most.
        let (mut synced, mut most) = (0, 0);
        for i in 0..4000u32 {
            w.begin(format!("key-{i:08}").as_bytes()).unwrap();
            w.value(format!("value-{i:0100}").as_bytes());
            w.end().unwrap();
            most = most.max(w.out.written - w.out.synced);
            synced = w.out.synced;
        }
        let ahead = w.out.written;
        assert!(ahead > 256 << 10, "inline {inline}: {ahead} bytes streamed");
        w.finish(1).unwrap();
        (synced, most)
    };
    for inline in [0, 256] {
        assert_eq!(
            write(inline, 0).0,
            0,
            "inline {inline}: a sync nobody asked"
        );
        let (synced, most) = write(inline, 64 << 10);
        assert!(synced > 0, "inline {inline}: no sync was spread");
        assert!(
            most < (64 << 10) + (64 << 10),
            "inline {inline}: {most} bytes went unsynced"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A section past its limit is refused at the finish in words that count the
/// keys the writer took, one that kept no copy of them as well.
#[test]
fn a_section_past_its_limit_is_refused_by_its_count_of_keys() {
    let dir = fresh("recs-limit");
    let o = SegmentOptions {
        max_recs: 4096,
        ..Default::default()
    };
    for deferred in [false, true] {
        let mut w = SegmentWriter::create(dir.join("s.sup"), &o).unwrap();
        w.set_inline_max(256);
        if deferred {
            w.set_deferred_keys().unwrap();
        }
        for i in 0..100u32 {
            let key = format!("key-{i:06}");
            if deferred {
                // The record's bytes are its caller's to write.
                w.put_encoded(key.as_bytes(), 128, 100).unwrap();
                w.out.write_all(&[7; 128]).unwrap();
            } else {
                w.put_one(key.as_bytes(), &[7; 100]).unwrap();
            }
        }
        let e = w.finish(1).expect_err("past the limit");
        assert!(e.to_string().contains(" 100 keys,"), "{deferred}: {e}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Blocks a writer put on its file beside the segment and the device did not
/// keep are damage to its finish, and never a segment that reads other bytes:
/// each finish holds what it copies back to what was written, one whose blocks
/// went there in two parts as well.
#[test]
fn a_finish_over_blocks_its_side_file_lost_is_refused() {
    let dir = fresh("lost-blocks");
    let o = SegmentOptions {
        checksums: false,
        ..Default::default()
    };
    for (lost, n) in [
        (None, 40),
        (Some(0), 40),
        (Some(20 << 20), 40),
        (Some(0), 17),
    ] {
        let path = dir.join("seg.sup");
        let mut w = SegmentWriter::create(&path, &o).unwrap();
        w.set_inline_max(256);
        for i in 0..n {
            w.put_one(format!("key-{i:08}").as_bytes(), &[i; 1 << 20])
                .unwrap();
        }
        let held = &w.pending_blocks;
        let parts = held.spilled >> 20;
        assert_eq!(parts, u64::from(n / 17) * 17, "premise: parts of 17");
        if let Some(at) = lost {
            // What a page dropped after a failed writeback reads as.
            held.file
                .as_ref()
                .unwrap()
                .write_all_at(&[0xff; 4096], at)
                .unwrap();
        }
        match w.finish(1) {
            Ok(_) => assert!(lost.is_none(), "{lost:?} of {n}: finished"),
            Err(e) => assert!(
                lost.is_some() && e.to_string().contains("no longer holds the blocks"),
                "{lost:?} of {n}: {e}"
            ),
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The blocks a records-first writer holds until its finish are held to a
/// bound: past it they go to a file with no name, and the segment is byte
/// for byte what a writer that held them all in memory makes. A store's own
/// writer (`PieceWriter`) has no such file and holds the smaller of its
/// blocks and its records.
#[test]
fn a_records_first_writers_blocks_are_held_to_a_bound() {
    let dir = fresh("held-blocks");
    const VALUE: usize = 1 << 20;
    let sopts = SegmentOptions {
        seed: Some(flatindex::Seed::draw()),
        ..Default::default()
    };
    let value = |i: u32| -> Vec<u8> {
        (0..VALUE as u32)
            .map(|b| (b.wrapping_mul(2654435761) >> 13) as u8 ^ i as u8)
            .collect()
    };
    let write = |name: &str, bound: bool| {
        let sub = dir.join(name);
        std::fs::create_dir_all(&sub).unwrap();
        let path = sub.join("seg.sup");
        let mut w = SegmentWriter::create(&path, &sopts).unwrap();
        w.set_inline_max(256);
        if !bound {
            w.pending_blocks.holds = Holds::All;
        }
        let mut most = 0;
        for i in 0..40u32 {
            w.begin(format!("key-{i:08}").as_bytes()).unwrap();
            w.value(&value(i));
            w.end().unwrap();
            assert_eq!(
                w.pending_blocks.bytes,
                w.pending_blocks.mem.iter().map(Vec::len).sum::<usize>()
            );
            most = most.max(w.pending_blocks.bytes);
            assert_eq!(
                std::fs::read_dir(&sub).unwrap().count(),
                1,
                "a second name beside the segment"
            );
        }
        let spilled = w.pending_blocks.spilled;
        assert_eq!(w.turns, 0, "a caller's writer holds its blocks");
        w.finish(1).unwrap();
        (path, most, spilled)
    };
    let (a, most, spilled) = write("bound", true);
    assert!(most <= HOLD_BLOCKS, "{most} bytes of blocks in memory");
    assert!(spilled > 0 && (spilled as usize) < 40 * VALUE, "{spilled}");
    let (b, all, none) = write("all", false);
    assert_eq!((all, none), (40 * VALUE, 0));
    // Past the superblock, which says the second each was made in.
    let body = |p: &Path| {
        std::fs::read(p)
            .unwrap()
            .split_off(crate::format::SUPER as usize)
    };
    assert!(body(&a) == body(&b), "the two segments differ");
    let blob = crate::blob::Blob::open(crate::bytes::MmapBytes::open_store(&a).unwrap()).unwrap();
    for i in 0..40u32 {
        let mut got = Vec::new();
        blob.read_all(format!("key-{i:08}").as_bytes(), |v| got.push(v.to_vec()))
            .unwrap();
        assert!(got == [value(i)], "key {i} reads another value");
    }
    // A block that could not be put on the file leaves its key out, and the
    // finish says so whatever is written after it.
    let mut w = SegmentWriter::create(dir.join("short.sup"), &sopts).unwrap();
    w.set_inline_max(256);
    w.pending_blocks.holds = Holds::All;
    w.pending_blocks.file = Some(vault::open(&a).unwrap());
    let failed = (0..40u32)
        .filter(|&i| {
            w.begin(format!("key-{i:08}").as_bytes()).unwrap();
            w.value(&value(i));
            w.end().is_err()
        })
        .count();
    assert!(failed > 0, "premise: a file open to read took the blocks");
    assert!(w.finish(1).is_err(), "a finish over a key left out");
    // Every block on the file and none in memory as the finish is asked, a
    // name with no room for a suffix (`vault::NAME_FITS`), and a directory
    // that takes no file: the segment holds every value.
    let long = format!("{}.sup", "s".repeat(196));
    for (name, n, on_file) in [("whole.sup", 17, 17), (&long, 34, 34), ("held.sup", 20, 0)] {
        let path = dir.join(name);
        let mut w = SegmentWriter::create(&path, &sopts).unwrap();
        w.set_inline_max(256);
        if on_file == 0 {
            w.pending_blocks.holds = Holds::Beside(dir.join("none/seg.sup").into());
        }
        for i in 0..n {
            w.put_one(format!("key-{i:08}").as_bytes(), &value(i))
                .unwrap();
        }
        let held = &w.pending_blocks;
        assert_eq!(held.spilled as usize, on_file * VALUE, "premise, {n}");
        assert_eq!(held.mem.is_empty(), on_file > 0, "premise, {n}");
        w.finish(1).unwrap();
        let blob =
            crate::blob::Blob::open(crate::bytes::MmapBytes::open_store(&path).unwrap()).unwrap();
        for i in 0..n {
            let mut got = Vec::new();
            blob.read_all(format!("key-{i:08}").as_bytes(), |v| got.push(v.to_vec()))
                .unwrap();
            assert!(got == [value(i)], "{n} values: key {i} reads another");
        }
    }
    let own = PieceWriter::create(&dir.join("own.sup"), &sopts, 0, 256).unwrap();
    assert!(
        matches!(own.0.pending_blocks.holds, Holds::Smaller),
        "a store's writer spills"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A file that stands under the name the held blocks' would take is left as
/// it is: the blocks go to one of another name, and to none where every name
/// tried is taken.
#[test]
fn a_file_of_the_held_blocks_name_is_left_alone() {
    let dir = fresh("held-name");
    const VALUE: usize = 1 << 20;
    // Past what the other tests of this process may number meanwhile.
    for standing in [2, 256] {
        let sub = dir.join(standing.to_string());
        std::fs::create_dir_all(&sub).unwrap();
        let path = sub.join("s.sup");
        let from = SPILLS.load(AtomicOrdering::Relaxed);
        let names: Vec<_> = (from..from + standing)
            .map(|n| held_name(&path, n))
            .collect();
        for n in &names {
            std::fs::write(n, b"another's").unwrap();
        }
        let mut w = SegmentWriter::create(&path, &SegmentOptions::default()).unwrap();
        w.set_inline_max(256);
        for i in 0..17u32 {
            w.put_one(format!("key-{i:08}").as_bytes(), &[i as u8; VALUE])
                .unwrap();
        }
        assert_eq!(w.pending_blocks.file.is_some(), standing == 2);
        w.finish(1).unwrap();
        for n in &names {
            assert_eq!(std::fs::read(n).unwrap(), b"another's", "{n:?}");
        }
        assert_eq!(
            std::fs::read_dir(&sub).unwrap().count() as u64,
            standing + 1
        );
        let blob =
            crate::blob::Blob::open(crate::bytes::MmapBytes::open_store(&path).unwrap()).unwrap();
        blob.read_all(b"key-00000003", |v| assert!(v == [3u8; VALUE]))
            .unwrap();
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A memtable entry is three words: a load first-touches one per key,
/// and the row's faults priced the fourth.
#[test]
fn an_entry_is_twenty_four_bytes() {
    assert_eq!(std::mem::size_of::<MemEntry>(), 24);
}

/// A streamed table reading its keys in place (`keys_in_stream`)
/// names each key where its record holds it, and the one whose record
/// runs across two of the arena's blocks with the key on the seam is
/// a copy marked `KEYS_BIAS`: every key reads back as written, and
/// every record's offset is the key's less its header, or found from
/// the head where the key is the copy.
#[test]
fn a_streamed_tables_keys_read_in_place_and_across_a_seam() {
    for compact in [false, true] {
        let mem = MemTable::new_ordered(
            BlockShape {
                index_populated: true,
                seed: crate::db::test_seed(),
                pool: None,
                tables: None,
            },
            compact,
        );
        let block = mem.vals.block_len();
        let value = vec![b'v'; 10];
        let (ext, tail) = MemTable::stream_ext(value.len());
        // A key length whose records, back to back from zero, put the
        // first seam inside a key: past the key's first byte and
        // before its last.
        let at = flatindex::RECORD_KEY_AT;
        let mut klen = 1000usize;
        let rec_len = loop {
            let l = flatindex::record_len_for(klen, &[ext], tail, compact).unwrap();
            let into = block % l;
            if into > at && into < at + klen {
                break l;
            }
            klen += 1;
        };
        let seam = block / rec_len;
        let key = |i: usize| {
            let mut k = vec![b'k'; klen];
            k[..8].copy_from_slice(&(i as u64).to_be_bytes());
            k
        };
        let n = seam + 3;
        for i in 0..n {
            let k = key(i);
            mem.append_ordered(unsafe { super::Writing::for_test() }, &k, &value)
                .unwrap();
            if i % 97 == 0 {
                mem.commit(unsafe { super::Writing::for_test() });
            }
        }
        mem.commit(unsafe { super::Writing::for_test() });
        let mut biased = 0;
        for i in 0..n {
            let e = mem.entry(i);
            assert_eq!(mem.key_of(e), key(i), "key {i} of {n}, compact {compact}");
            assert_eq!(
                mem.stream_rec_off(i),
                i * rec_len,
                "record {i}'s offset, compact {compact}"
            );
            if e.key_off & KEYS_BIAS != 0 {
                biased += 1;
                assert_eq!(i, seam, "the copied key is the one on the seam");
            } else {
                assert_eq!(e.key_off as usize, i * rec_len + at);
            }
        }
        assert_eq!(biased, 1, "one key crosses the seam, compact {compact}");
    }
}
