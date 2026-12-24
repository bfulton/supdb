/// A reader handle crosses threads, and the state it reads is shared
/// between them: the compiler holds both, which is what keeps a cell
/// out of a segment or a memtable.
#[test]
fn the_state_is_shared_and_the_handle_is_sent() {
    fn shared<T: Send + Sync>() {}
    fn sent<T: Send>() {}
    shared::<super::State>();
    shared::<super::Shared>();
    // The memtable's own `Sync` is asserted by hand, so what it holds
    // is asked here for itself.
    shared::<super::Snapshot>();
    shared::<super::FrozenSnaps>();
    // The form file hangs on a segment in an atomic pointer, which would
    // let a type that is not `Sync` in unasked.
    shared::<super::zfile::ZFile>();
    shared::<super::zfile::ZCell>();
    sent::<super::Reader>();
    // The writer's key moves with its `Db`.
    sent::<super::WriterKey>();
    sent::<super::Db>();
}

/// A forked child's drop of its copy of a store waits for no lock another
/// thread of its parent's held at the fork, which nothing in the child
/// lets go: the store's memory, which goes back through the pools of
/// blocks and pieces and the list of mapped ones, is left to the child's
/// end, a run's writer's among it.
#[cfg(target_os = "linux")]
#[test]
fn a_forked_childs_drop_waits_for_no_lock_held_at_the_fork() {
    let d = std::env::temp_dir().join(format!("supdb-next-fork-locks-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let opts = super::Options {
        direct_ingest: true,
        seal_bytes: 64 << 20,
        ..super::Options::default()
    };
    let mut db = super::Db::create(&d, opts).unwrap();
    for i in 0..64u32 {
        db.append(format!("k{i:04}").as_bytes(), &[7; 100]);
        db.commit().unwrap();
    }
    assert!(db.direct.is_some(), "premise: a run is open");
    let (blocks, pieces) = (db.shared.block_pool.clone(), db.shared.piece_pool.clone());
    let (held, forked) = (std::sync::Barrier::new(2), std::sync::Barrier::new(2));
    let status = std::thread::scope(|s| {
        s.spawn(|| {
            let _locks = (
                super::blocks::hold_live(),
                blocks.as_ref().map(|p| p.hold()),
                pieces.as_ref().map(|p| p.hold()),
            );
            held.wait();
            forked.wait();
        });
        held.wait();
        // SAFETY: the child drops its copy and ends, or its alarm ends it.
        let pid = unsafe { libc::fork() };
        if pid == 0 {
            // SAFETY: calls with no memory of this process's in them.
            unsafe {
                libc::alarm(10);
                drop(std::ptr::read(&db));
                libc::_exit(0);
            }
        }
        forked.wait();
        let mut status = 0;
        // SAFETY: this test's own child, waited for once.
        assert_eq!(unsafe { libc::waitpid(pid, &mut status, 0) }, pid);
        status
    });
    assert_eq!(status, 0, "the child's end: 14 is its alarm");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// A segment writer dropped, or finished, in a child its process forked: the
/// thread behind it is the parent's, and the child waits for none and reads
/// none of what it was making. The parent's writer goes on.
#[test]
fn a_forked_childs_segment_writer_waits_for_no_helper() {
    let d = std::env::temp_dir().join(format!("supdb-next-fork-helper-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    let o = super::SegmentOptions {
        sync_ahead: 64 << 10,
        write_piece: 4096,
        ..Default::default()
    };
    let mut w = super::SegmentWriter::create(&d.join("seg.sup"), &o).unwrap();
    w.set_inline_max(256);
    let mut n = 0u32;
    while w.out.helper.is_none() {
        w.put_one(format!("key-{n:08}").as_bytes(), &[7; 100])
            .unwrap();
        n += 1;
        assert!(n < 100_000, "premise: a helper starts");
    }
    // Held at the fork, as the thread holds it while it hashes: a child that
    // came to the lock would wait for good.
    let shared = w.out.helper.as_ref().unwrap().shared.clone();
    for end in ["a drop", "a finish", "a join"] {
        let row = shared.row.lock().unwrap();
        // SAFETY: the child ends its copy of the writer and itself, or its
        // alarm ends it.
        let pid = unsafe { libc::fork() };
        if pid == 0 {
            // SAFETY: calls with no memory of this process's in them, and the
            // one use of the child's copy.
            unsafe {
                libc::alarm(10);
                let mut w = std::ptr::read(&w);
                let bad = match end {
                    "a finish" => w.finish(1).is_ok(),
                    "a join" => w.out.join_helper().is_ok(),
                    _ => {
                        drop(w);
                        false
                    }
                };
                libc::_exit(i32::from(bad));
            }
        }
        drop(row);
        let mut status = 0;
        // SAFETY: this test's own child, waited for once.
        assert_eq!(unsafe { libc::waitpid(pid, &mut status, 0) }, pid);
        assert_eq!(status, 0, "{end}: 14 is the child's alarm");
    }
    w.finish(1).unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// The store's writer key, and the proof it lends, are one each: the
/// compiler refuses a copy, a clone or a default of either, which is
/// what keeps a table's writer-only state to the one thread that holds
/// the key. A type that is `Clone`, `Copy` or `Default` makes the call
/// below ambiguous and the module fails to compile (the construction
/// `static_assertions`'s `assert_not_impl_any!` uses). Where a key is
/// made is `tests/source.rs`'s to hold.
#[test]
fn the_writer_key_and_its_proof_neither_copy_nor_clone() {
    trait Ambiguous<A> {
        fn one() {}
    }
    impl<T: ?Sized> Ambiguous<()> for T {}
    struct IsClone;
    impl<T: Clone> Ambiguous<IsClone> for T {}
    struct IsCopy;
    impl<T: Copy> Ambiguous<IsCopy> for T {}
    struct IsDefault;
    impl<T: Default> Ambiguous<IsDefault> for T {}
    <super::WriterKey as Ambiguous<_>>::one();
    <super::Writing<'static> as Ambiguous<_>>::one();
}

/// A reader on another thread takes a commit's log length, entry
/// count and watermark as one commit's while the writer commits as
/// fast as it can. The writes are replayed first on a table of their
/// own, which names the count and the watermark every log length
/// belongs to; a batch updates keys as well as making them, so the
/// three quantities move apart.
#[test]
fn a_reader_takes_a_commit_whole() {
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
    let rd = super::Readers::new(false);
    let key = |i: u64| format!("k{:06}", i % 5000).into_bytes();
    let fill = |mem: &super::MemTable, mut on_commit: Box<dyn FnMut(&super::MemTable) + '_>| {
        let mut i = 0u64;
        for batch in 0..100_000u64 {
            for _ in 0..(batch % 3 + 1) {
                let k = key(i);
                let v = vec![b'v'; (i % 7) as usize + 1];
                mem.room(
                    unsafe { super::Writing::for_test() },
                    k.len(),
                    super::MemTable::append_bytes(&v),
                    &rd,
                )
                .unwrap();
                mem.append(
                    unsafe { super::Writing::for_test() },
                    mem.hash(&k),
                    &k,
                    &v,
                    &rd,
                );
                i += 1;
            }
            mem.commit(unsafe { super::Writing::for_test() });
            on_commit(mem);
        }
    };
    let mut want = std::collections::HashMap::new();
    want.insert(0usize, (0usize, 0u64));
    let dry = super::MemTable::new(super::BlockShape {
        index_populated: true,
        seed: crate::db::test_seed(),
        pool: None,
        tables: None,
    })
    .unwrap();
    fill(
        &dry,
        Box::new(|m: &super::MemTable| {
            let (log, len, wm) = m.committed_at();
            want.insert(log, (len, wm));
        }),
    );
    let mem = super::MemTable::new(super::BlockShape {
        index_populated: true,
        seed: crate::db::test_seed(),
        pool: None,
        tables: None,
    })
    .unwrap();
    let stop = AtomicBool::new(false);
    // The reader's reads, counted where the writer sees them.
    let reads = std::sync::atomic::AtomicU64::new(0);
    std::thread::scope(|s| {
        let reader = s.spawn(|| {
            let mut last = 0usize;
            while !stop.load(Relaxed) {
                let (log, len, wm) = mem.committed_at();
                assert_eq!(
                    want.get(&log),
                    Some(&(len, wm)),
                    "log length {log} read with entry count {len} and watermark {wm}"
                );
                assert!(log >= last, "the commit went backwards");
                last = log;
                reads.fetch_add(1, Relaxed);
            }
        });
        // The writer commits beside a reader that is reading: it waits
        // for the reader's first read before its first commit, and for
        // one read more at every sixty-fourth after. A reader whose
        // thread had not started when the writer was done read nothing
        // beside it, and the test held nothing. The wait ends where the
        // reader has, by a failure of its own, which the join answers.
        let mut seen = 0u64;
        let another = |seen: &mut u64| {
            while reads.load(Relaxed) == *seen && !reader.is_finished() {
                std::thread::yield_now();
            }
            *seen = reads.load(Relaxed);
        };
        another(&mut seen);
        let mut commits = 0u64;
        fill(
            &mem,
            Box::new(|_| {
                commits += 1;
                if commits.is_multiple_of(64) {
                    another(&mut seen);
                }
            }),
        );
        stop.store(true, Relaxed);
        reader.join().unwrap();
        let reads = reads.load(Relaxed);
        assert!(reads > 1000, "the reader read beside the writer: {reads}");
    });
}

/// A counted thread's count is given up after everything the thread held,
/// what its closure captured included, whether it returned or unwound: the
/// last holder of a store's state tears the store down, and whoever waits
/// for the count then finds that done. The held thing is parked in its
/// drop, the moment between the two, and the count read there.
#[test]
fn a_thread_gives_its_count_up_after_all_it_held() {
    use std::sync::mpsc::{channel, Receiver, Sender};
    struct Held(Sender<()>, Receiver<()>);
    impl Drop for Held {
        fn drop(&mut self) {
            self.0.send(()).unwrap();
            let _ = self.1.recv();
        }
    }
    for panics in [false, true] {
        let life = super::Life::new();
        let (dropping, at_drop) = channel();
        let (go, gone) = channel();
        let held = Held(dropping, gone);
        let builder = super::thread_named("supdb-held");
        let h = life
            .thread(builder, move || {
                // Captured, and not a local: used by reference alone.
                let _seen = &held;
                if panics {
                    std::panic::panic_any("a test's panic of a thread that holds");
                }
            })
            .unwrap();
        at_drop
            .recv_timeout(std::time::Duration::from_secs(60))
            .expect("the thread drops what it held");
        let counted = life.jobs.load(super::AtomicOrdering::SeqCst);
        go.send(()).unwrap();
        assert_eq!(h.join().is_err(), panics);
        assert_eq!(counted, 1, "panics {panics}: the count while it is dropped");
        assert_eq!(life.jobs.load(super::AtomicOrdering::SeqCst), 0);
    }
}

/// No thread of a store runs once its close or its drop has returned: read
/// by the store's count of its threads, and by who holds its shared state,
/// which the one thread that is not counted holds, the trim's. The work is
/// in flight as the store goes: a seal, the forms' builds, the writer's
/// builder ahead, held short of its work, or, with no builder to make, the
/// trim's thread, held short of its end. A handle has no thread of its own.
#[test]
fn no_thread_of_a_store_runs_past_its_close_or_its_drop() {
    use super::{AtomicOrdering::SeqCst, Options, Upkeep, ZPages};
    use std::sync::atomic::AtomicBool;
    for (n, (close, zpages)) in [
        (true, ZPages::Off),
        (false, ZPages::Off),
        (true, ZPages::Always),
        (false, ZPages::Always),
    ]
    .into_iter()
    .enumerate()
    {
        let what = format!("close {close}, forms {zpages:?}");
        let d = std::env::temp_dir().join(format!("supdb-next-past-{n}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let opts = Options {
            publish_in_background: true,
            upkeep: Upkeep::Background(1),
            direct_ingest: false,
            // A builder ahead over a store of any size.
            scan_cache_ahead_min_blocks: 0,
            ahead_in_core_scans_div: 0,
            // The trim's thread made with the store.
            forms_to_fit: true,
            zpages,
            ..Options::default()
        };
        let mut db = super::Db::create(&d, opts).unwrap();
        let batch = |db: &mut super::Db| {
            for i in 0..4000u32 {
                db.put(&i.to_be_bytes(), b"a value");
            }
            db.commit().unwrap();
        };
        batch(&mut db);
        db.flush().unwrap();
        db.settle().unwrap();
        let life = db.shared.life.clone();
        let held = std::sync::Arc::downgrade(&db.shared);
        let r = db.reader().unwrap();
        batch(&mut db);
        let gate = match zpages {
            ZPages::Off => &db.shared.ahead_gate,
            _ => &db.shared.trim_gate,
        }
        .clone();
        let shut = gate.lock().unwrap();
        for h in [&r, &*db] {
            h.scan(b"", 100, |_, _| {}).unwrap();
        }
        assert!(
            r.fs().ahead.borrow().is_none(),
            "{what}: a handle's builder"
        );
        // Over forms a scan has no block of its cache for one to build.
        assert_eq!(
            db.fs().ahead.borrow().is_some(),
            zpages == ZPages::Off,
            "{what}: premise, the writer's builder"
        );
        db.seal().unwrap();
        assert!(life.jobs.load(SeqCst) > 1, "{what}: premise, threads");
        assert!(
            db.shared.trim_thread.get().is_some(),
            "{what}: premise, the trim's thread"
        );
        // Let go a while after the store began to go, which is as long as
        // a store that waits for its threads takes; one that does not is
        // gone before.
        let gone = AtomicBool::new(false);
        let past = std::thread::scope(|s| {
            let (gone, life, held) = (&gone, &life, &held);
            let going = s.spawn(move || {
                if close {
                    db.close().unwrap();
                } else {
                    drop(db);
                }
                // The handle's hold of the state alone.
                let past = (life.jobs.load(SeqCst), held.strong_count());
                gone.store(true, SeqCst);
                past
            });
            let t = std::time::Instant::now();
            while !gone.load(SeqCst) && t.elapsed() < std::time::Duration::from_millis(100) {
                std::thread::yield_now();
            }
            drop(shut);
            going.join().unwrap()
        });
        assert_eq!(past, (0, 1), "{what}: threads, and holders of the state");
        drop(r);
        assert_eq!(held.strong_count(), 0, "{what}: the state is gone");
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// A snapshot that stands is no thread's pin: its handle may be let go on
/// another, so a checked build counts none on the one that took it, however
/// it is taken, and one read under it counts and ends its own.
#[test]
#[cfg(debug_assertions)]
fn a_standing_snapshot_is_no_threads_pin() {
    use super::{pager, Db, Options, Reader};
    let d = std::env::temp_dir().join(format!("supdb-next-snap-pin-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let mut db = Db::create(&d, Options::default()).unwrap();
    db.put(b"k", b"v");
    db.commit().unwrap();
    let r = db.reader().unwrap();
    let read = |r: &Reader| {
        let mut n = 0;
        r.read_all(b"k", |_| n += 1).unwrap();
        assert_eq!(n, 1);
    };
    let pins = pager::pins_here;
    assert_eq!(pins(), 0, "premise");
    r.snapshot();
    assert_eq!(pins(), 0, "a snapshot taken between reads");
    read(&r);
    assert_eq!(pins(), 0, "a read under it");
    r.release();
    assert_eq!(pins(), 0, "let go");
    r.read_all(b"k", |_| r.snapshot()).unwrap();
    assert_eq!(pins(), 0, "one taken inside a read");
    drop(r);
    assert_eq!(pins(), 0, "dropped with its handle");
    drop(db);
    let _ = std::fs::remove_dir_all(&d);
}
