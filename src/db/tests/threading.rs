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
/// end, a run's writer's among it, and the trim of a store that closes,
/// due here at any memory, is not looked for.
#[cfg(target_os = "linux")]
#[test]
fn a_forked_childs_drop_waits_for_no_lock_held_at_the_fork() {
    let d = crate::scratch::path("fork-locks");
    let _ = std::fs::remove_dir_all(&d);
    let opts = super::Options {
        direct_ingest: true,
        seal_bytes: 64 << 20,
        forms_trim_bytes: 1,
        ..super::Options::default()
    };
    let mut db = super::Db::create(&d, opts).unwrap();
    for i in 0..64u32 {
        db.append(format!("k{i:04}").as_bytes(), &[7; 100]);
        db.commit().unwrap();
    }
    assert!(db.direct.is_some(), "premise: a run is open");
    forked_beside_held_locks(&db, drop);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// The same of a store that notes an ordered run for the next sync, closed with
/// commits none has covered and landed since (`Db::loose_runs`): what it keeps
/// of the run has none of the memory that goes back through those locks.
#[cfg(target_os = "linux")]
#[test]
fn a_forked_childs_drop_waits_for_no_lock_over_a_landed_run() {
    let d = crate::scratch::path("fork-loose");
    let _ = std::fs::remove_dir_all(&d);
    let opts = super::Options {
        sync: super::SyncPolicy::Explicit,
        seal_bytes: 4 << 20,
        ..super::Options::default()
    };
    let mut db = super::Db::create(&d, opts).unwrap();
    super::streaming_writes::landed_loose_run(&mut db, &mut 0);
    let word = db.loose_runs[0].helper.clone().expect("noted with it");
    let holds = std::sync::Arc::strong_count(&word);
    forked_beside_held_locks(&db, |db| {
        drop(db);
        // The word its helper left, which holds the pool of blocks.
        child_holds(std::sync::Arc::strong_count(&word) == holds);
    });
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// A run whose batch was dropped and which cannot be closed yet
/// (`Db::close_cut_run`), and one that stands as its last commit left it, in a
/// child its process forked: a write there that would close it
/// (`Db::leave_direct`, of the second) is refused, waits for nothing of the
/// parent's and leaves the run's file as it stood. The parent's next write closes
/// the run.
#[cfg(target_os = "linux")]
#[test]
fn a_forked_childs_write_closes_no_run_of_its_parents() {
    let policies = [super::SyncPolicy::Always, super::SyncPolicy::Explicit];
    for (sync, cut) in policies.into_iter().flat_map(|s| [(s, true), (s, false)]) {
        let d = crate::scratch::path("fork-cut-run");
        let _ = std::fs::remove_dir_all(&d);
        let opts = super::Options {
            sync,
            ..super::Options::default()
        };
        let mut db = super::Db::create(&d, opts).unwrap();
        db.put(b"k1", b"v");
        db.commit().unwrap();
        if cut {
            db.put(b"k2", b"dropped");
            db.refuse_blocks(super::BlockSite::Any, 0, u64::MAX);
            db.rollback().unwrap();
            db.refuse_blocks(super::BlockSite::Any, 0, 0);
        }
        assert_eq!(db.table_handed(), cut, "{sync:?}: premise: to be closed");
        let run = db.direct.as_ref().expect("premise: a run").tmp.clone();
        let was = std::fs::read(&run).unwrap();
        // Below the run's key where it is not cut, which ends it.
        let key = if cut { b"k3" } else { b"k0" };
        forked_beside_held_locks(&db, |mut db| {
            db.put(key, b"v");
            let e = db.pending_err.as_ref().map(|e| e.to_string());
            // The run stands as it did: one the write had taken to close would
            // leave the child's next write waiting without end.
            if db.direct.is_none() {
                // SAFETY: a call that ends the process and takes no pointer.
                unsafe { libc::_exit(3) };
            }
            std::mem::forget(db);
            let refused = super::forked::refusal().to_string();
            child_holds(e.is_some_and(|e| e.ends_with(&refused)));
        });
        assert!(
            std::fs::read(&run).unwrap() == was,
            "{sync:?}, {cut}: its file"
        );
        db.put(key, b"v");
        db.commit().unwrap();
        db.close().unwrap();
        let db = super::Db::open(&d, super::Options::default()).unwrap();
        for (k, n) in [(b"k1", 1), (b"k2", 0), (key, 1)] {
            assert_eq!(db.count(k).unwrap(), n, "{sync:?}, {cut}: {k:?}");
        }
        drop(db);
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// Nor does the store's close there, or a failure put for it, wait for where a
/// close gathers its failures (`Shared::met_closing`), which a thread of the
/// parent's may have held: the close answers the child's one refusal.
#[cfg(target_os = "linux")]
#[test]
fn a_forked_childs_close_waits_for_no_lock_over_its_failures() {
    let d = crate::scratch::path("fork-close");
    let _ = std::fs::remove_dir_all(&d);
    let mut db = super::Db::create(&d, super::Options::default()).unwrap();
    db.put(b"k", b"v");
    db.commit().unwrap();
    forked_beside_held_locks(&db, |db| {
        db.shared.put_maint_err(std::io::Error::other("a merge's"));
        let refused = super::forked::refusal().to_string();
        child_holds(db.close().is_err_and(|e| e.to_string().contains(&refused)));
    });
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// The same of the memory a scan of the writer's left with it, the last
/// holder of a frozen table's snapshot, and of what the parent had replaced
/// and a handle still held: a commit refused in the child sweeps, with that
/// handle's pin gone, and the handle's leave does, which starts no trim thread
/// there either.
#[cfg(target_os = "linux")]
#[test]
fn a_forked_child_frees_nothing_its_parent_had_replaced() {
    let d = crate::scratch::path("fork-retired");
    let _ = std::fs::remove_dir_all(&d);
    let opts = super::Options {
        seal_bytes: 64 << 20,
        forms_trim_bytes: 1,
        ..super::Options::default()
    };
    let mut db = super::Db::create(&d, opts).unwrap();
    let write = |db: &mut super::Db| {
        for i in 0..8000u32 {
            let k = i.wrapping_mul(2_654_435_761);
            db.append(format!("k{k:011}").as_bytes(), &[7; 100]);
        }
        db.commit().unwrap();
        db.scan(b"", usize::MAX, |_: &[u8], _: &[u8]| {}).unwrap();
    };
    write(&mut db);
    let h = db.reader().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    // Forms published over the partitions, for the snapshot's end to free:
    // a handle's scans beside commits.
    for _ in 0..4 {
        for i in 0..100u32 {
            let k = (i * 80).wrapping_mul(2_654_435_761);
            db.append(format!("k{k:011}").as_bytes(), &[8; 100]);
        }
        db.commit().unwrap();
        h.scan(b"", usize::MAX, |_: &[u8], _: &[u8]| {}).unwrap();
    }
    db.settle().unwrap();
    {
        let _op = db.op();
        let forms = &db.state().forms_bytes;
        let bytes = forms.load(super::AtomicOrdering::Relaxed);
        assert!(bytes > 0, "premise: forms published");
    }
    h.snapshot();
    db.flush().unwrap();
    write(&mut db);
    db.flush().unwrap();
    db.shared.await_owed_landing();
    assert!(
        db.shared.retired.len.load(super::AtomicOrdering::Relaxed) > 0,
        "premise: a state replaced and held"
    );
    // Staged here: a child's own write may wait for such a lock.
    db.append(b"z", b"z");
    // A child each.
    forked_beside_held_locks(&db, drop);
    forked_beside_held_locks(&(&db, &h), |(db, h)| {
        // SAFETY: the child's copy, which ends with it.
        let mut db = std::mem::ManuallyDrop::new(unsafe { std::ptr::read(db) });
        // What the snapshot holds is any sweep's to free from here.
        // As `Readers::unpin_snapshot` gives it up, whose count of a thread's
        // pins has none of a snapshot's.
        let pin = &db.shared.readers.slots[h.slot.expect("a handle's slot")];
        pin.upto.store(u64::MAX, super::AtomicOrdering::SeqCst);
        pin.epoch.store(u64::MAX, super::AtomicOrdering::SeqCst);
        assert!(db.commit().is_err());
    });
    forked_beside_held_locks(&(&db, &h), |(_, h)| {
        // SAFETY: as above.
        drop(unsafe { std::ptr::read(h) });
    });
    drop(h);
    db.rollback().unwrap();
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// The same of a handle that has written to a table it shares with the
/// writer, which leaves the list of those that have.
#[cfg(target_os = "linux")]
#[test]
fn a_forked_childs_drop_of_a_handle_that_wrote_waits_for_nothing() {
    let d = crate::scratch::path("fork-wrote");
    let _ = std::fs::remove_dir_all(&d);
    let opts = super::Options {
        atomicity: super::Atomicity::Write,
        sync: super::SyncPolicy::Unlogged,
        ..super::Options::default()
    };
    let mut db = super::Db::create(&d, opts).unwrap();
    db.put(b"a", b"1");
    db.commit().unwrap();
    let h = db.reader().unwrap();
    while !h.put(b"b", b"2").unwrap() {
        db.commit().unwrap();
    }
    assert!(h.wrote_shared.get(), "premise: a write of the handle's");
    forked_beside_held_locks(&(&db, &h), |(_, h)| {
        // SAFETY: the child's copy, which ends with it.
        drop(unsafe { std::ptr::read(h) });
    });
    drop(h);
    assert_eq!(db.shared.writer_slots.lock().unwrap().len(), 0);
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

/// The same of what the writer alone holds: its memo of decoded groups, whose
/// slab is a mapped block where a memory is stated, and a table a `sync`
/// handed to a seal, which the landing has replaced.
#[cfg(target_os = "linux")]
#[test]
fn a_forked_childs_drop_leaves_the_memo_and_a_handed_table() {
    let d = crate::scratch::path("fork-memo");
    for memo in [true, false] {
        let _ = std::fs::remove_dir_all(&d);
        let opts = super::Options {
            memory_budget: memo.then_some(1 << 30),
            adaptive_shape: !memo,
            seal_bytes: 1 << 40,
            ..super::Options::default()
        };
        let mut db = super::Db::create(&d, opts).unwrap();
        for i in 0..4000u32 {
            db.put(&(i * 7919 % 4000).to_be_bytes(), &[1; 100]);
        }
        db.commit().unwrap();
        if memo {
            let held = db.r.zmemo.slab_made();
            assert!(held >= 128 << 10, "premise: a mapped slab: {held}");
        } else {
            db.sync().unwrap();
            crate::bytes::wait_for("the handed table's replacing", || {
                db.tail_swaps() != (0, 0) && db.shared.retired.len() == 0 && {
                    let handed = db.mem_handed.as_ref().expect("premise: a table handed");
                    std::sync::Arc::strong_count(handed) == 1
                }
            });
        }
        forked_beside_held_locks(&db, drop);
        db.close().unwrap();
    }
    let _ = std::fs::remove_dir_all(&d);
}

/// And of what the parent's sweeps had handed to its trim thread, which the
/// child has not: it gives that up, and hands over nothing of its own.
#[cfg(target_os = "linux")]
#[test]
fn a_forked_child_gives_up_what_was_handed_over() {
    use super::snapshot_ends::{form_swept, hold_frees, threaded};
    let d = crate::scratch::path("fork-given");
    let _ = std::fs::remove_dir_all(&d);
    let db = super::Db::create(&d, threaded()).unwrap();
    let sh = db.shared.clone();
    hold_frees(&sh, true);
    form_swept(&sh, super::FREED_HERE);
    let freer = &sh.readers.freer;
    let parts = super::StateParts {
        alone: 7,
        forms: super::StateForms(Vec::new()),
        #[cfg(feature = "testing")]
        bytes: 0,
        _segs: Vec::new(),
        tables: Vec::new(),
    };
    freer.states.hand(super::RetireNode::alone(parts), freer);
    let none = || {
        let forms = sh.retired_forms.given.load(super::AtomicOrdering::Relaxed);
        let states = freer.states.given.load(super::AtomicOrdering::Relaxed);
        let bytes = freer
            .states
            .given_bytes
            .load(super::AtomicOrdering::Relaxed);
        assert_eq!(bytes == 0, states.is_null(), "counted with it: {bytes}");
        forms.is_null() && states.is_null()
    };
    assert!(!none(), "premise: handed over, and not freed");
    forked_beside_held_locks(&db, |db| {
        let left = none();
        form_swept(&sh, super::FREED_HERE);
        drop(db);
        if !(left && none()) {
            // SAFETY: the child's end, with nothing run on the way.
            unsafe { libc::_exit(1) };
        }
    });
    hold_frees(&sh, false);
    db.close().unwrap();
    assert!(none(), "the parent's own are freed");
    drop(sh);
    let _ = std::fs::remove_dir_all(&d);
}

/// `child` run on a copy of `of` in a forked child, every lock the store's
/// memory goes back through, and its trim thread's, held by another thread of
/// this process at the fork: each list of mapped blocks until the fork waits
/// for it, or has returned. One such fork at a time: a second thread that
/// took a list as the first let it go would hold it from a fork that has
/// the lock its own waits for.
#[cfg(target_os = "linux")]
fn forked_beside_held_locks<T: HasStore>(of: &T, child: impl FnOnce(T)) {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let shared = of.store();
    let (blocks, pieces) = (shared.block_pool.clone(), shared.piece_pool.clone());
    let (held, forked) = (std::sync::Barrier::new(2), std::sync::Barrier::new(2));
    let over = std::sync::atomic::AtomicBool::new(false);
    let status = std::thread::scope(|s| {
        s.spawn(|| {
            let _locks = (
                blocks.as_ref().map(|p| p.hold()),
                pieces.as_ref().map(|p| p.hold()),
                shared.trimmer.lock().unwrap(),
                shared.writer_slots.lock().unwrap(),
                shared.met_closing.lock().unwrap(),
            );
            super::blocks::hold_until_asked(
                || {
                    held.wait();
                },
                || over.load(super::AtomicOrdering::SeqCst),
            );
            forked.wait();
        });
        held.wait();
        // SAFETY: the child drops its copy and ends, or its alarm ends it.
        let pid = unsafe { libc::fork() };
        if pid == 0 {
            // SAFETY: calls with no memory of this process's in them.
            unsafe {
                libc::alarm(10);
                if !super::blocks::lists_are_free() {
                    libc::_exit(2);
                }
                child(std::ptr::read(of));
                libc::_exit(0);
            }
        }
        over.store(true, super::AtomicOrdering::SeqCst);
        forked.wait();
        let mut status = 0;
        // SAFETY: this test's own child, waited for once.
        assert_eq!(unsafe { libc::waitpid(pid, &mut status, 0) }, pid);
        status
    });
    assert_eq!(
        status, 0,
        "the child's end: 14 is its alarm, 512 a list left held, 768 its parent's run taken"
    );
}

/// The child's end, with nothing run on the way, where `so` is not.
#[cfg(target_os = "linux")]
fn child_holds(so: bool) {
    if !so {
        // SAFETY: a call that ends the process and takes no pointer.
        unsafe { libc::_exit(1) };
    }
}

/// What `forked_beside_held_locks` copies: a store, or one with a handle.
#[cfg(target_os = "linux")]
trait HasStore {
    fn store(&self) -> std::sync::Arc<super::Shared>;
}

#[cfg(target_os = "linux")]
impl HasStore for super::Db {
    fn store(&self) -> std::sync::Arc<super::Shared> {
        self.shared.clone()
    }
}

#[cfg(target_os = "linux")]
impl HasStore for (&super::Db, &super::Reader) {
    fn store(&self) -> std::sync::Arc<super::Shared> {
        self.0.shared.clone()
    }
}

/// A segment writer dropped, or finished, in a child its process forked: the
/// thread behind it is the parent's, and the child waits for none and reads
/// none of what it was making. The parent's writer goes on.
#[test]
fn a_forked_childs_segment_writer_waits_for_no_helper() {
    let d = crate::scratch::path("fork-helper");
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    let o = super::SegmentOptions {
        sync_ahead: 64 << 10,
        write_piece: 4096,
        ..Default::default()
    };
    let mut w = super::SegmentWriter::create(d.join("seg.sup"), &o).unwrap();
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

/// A store whose run's helper has pieces to write (`Options::held_runs_whole`),
/// in a child its process forked: each call that would wait for one is refused,
/// a write that ends the run among them, and the drop waits for none. Nor does
/// a write that ends it put on the parent's file what its commits left in
/// memory, with no piece to wait for, or wait for a lock held at the fork. The
/// parent's goes on, and holds every commit.
#[cfg(target_os = "linux")]
#[test]
fn a_forked_childs_store_waits_for_no_piece_of_a_run() {
    let d = crate::scratch::path("fork-behind");
    let _ = std::fs::remove_dir_all(&d);
    let fault = std::sync::Arc::new(super::HelperFault::default());
    fault.hold_writes(true);
    let mut opts = super::Options {
        sync: super::SyncPolicy::Explicit,
        ..Default::default()
    };
    opts.segment.helper_fault = Some(fault.clone());
    let mut db = super::Db::create(&d, opts).unwrap();
    let mut n = 0u64;
    let mut commit = |db: &mut super::Db| {
        for _ in 0..500 {
            db.put(&n.to_be_bytes(), &[7; 100]);
            n += 1;
        }
        db.commit()
    };
    while db
        .run_written_and_held()
        .is_none_or(|(w, h)| w + h < 5 << 20)
    {
        commit(&mut db).unwrap();
    }
    let shared = db.direct.as_ref().unwrap().w.0.out.helper.as_ref();
    let shared = shared.expect("premise: a helper").shared.clone();
    assert!(
        shared.asked.load(super::AtomicOrdering::Relaxed)
            > shared.landed.load(super::AtomicOrdering::Relaxed),
        "premise: pieces it has not written"
    );
    // Whether a write below the run's keys, which it cannot take, is refused
    // in the words of the module that answers a child.
    let ends = |db: &mut super::Db| {
        db.put(b"\0", b"below");
        let e = db.pending_err.as_ref().map(|e| e.to_string());
        e.is_some_and(|e| e == super::forked::refusal().to_string())
    };
    for end in ["a commit", "a sync", "a flush", "a write", "a drop"] {
        // Held at the fork, as the thread holds it at each piece.
        let refused = shared.refused.lock().unwrap();
        // SAFETY: the child ends its copy of the store and itself, or its
        // alarm ends it.
        let pid = unsafe { libc::fork() };
        if pid == 0 {
            // SAFETY: calls with no memory of this process's in them, and the
            // one use of the child's copy.
            unsafe {
                libc::alarm(10);
                let mut db = std::mem::ManuallyDrop::new(std::ptr::read(&db));
                let bad = match end {
                    "a commit" => (0..100).all(|_| commit(&mut db).is_ok()),
                    "a sync" => db.sync().is_ok(),
                    "a flush" => db.flush().is_ok(),
                    "a write" => !ends(&mut db),
                    _ => {
                        std::mem::ManuallyDrop::drop(&mut db);
                        false
                    }
                };
                libc::_exit(i32::from(bad));
            }
        }
        drop(refused);
        let mut status = 0;
        // SAFETY: this test's own child, waited for once.
        assert_eq!(unsafe { libc::waitpid(pid, &mut status, 0) }, pid);
        assert_eq!(status, 0, "{end}: 14 is the child's alarm");
    }
    fault.hold_writes(false);
    let (written, held) = db.run_pieces_written().unwrap();
    assert!(held > 0, "premise: commits short of a piece");
    let run = db.direct.as_ref().unwrap().tmp.clone();
    let long = || std::fs::metadata(&run).unwrap().len();
    assert_eq!(long(), written, "premise: and none of them on the file");
    forked_beside_held_locks(&db, |mut db| {
        let refused = ends(&mut db);
        std::mem::forget(db);
        child_holds(refused);
    });
    assert_eq!(long(), written, "the child's write reached the file");
    db.close().unwrap();
    let db = super::Db::open(&d, super::Options::default()).unwrap();
    let mut held = 0u64;
    db.scan(b"", usize::MAX, |key, _| {
        assert_eq!(key, held.to_be_bytes());
        held += 1;
    })
    .unwrap();
    assert_eq!(held, n, "every commit of the parent's");
    drop(db);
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
    // Dropped where the writer is done, and where it panicked: the scope
    // waits for the reader, which reads until it is stopped.
    struct Stops<'a>(&'a AtomicBool);
    impl Drop for Stops<'_> {
        fn drop(&mut self) {
            self.0.store(true, Relaxed);
        }
    }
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
        let stops = Stops(&stop);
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
        drop(stops);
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
/// by the store's count of its threads, and by who holds its shared state.
/// The work is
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
        let d = crate::scratch::path(&format!("past-{n}"));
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

/// A crash returns once the trim thread has ended, whose frees look at a
/// data file's room, and nothing starts another after it.
#[test]
fn a_crash_waits_for_the_trim_thread() {
    use super::AtomicOrdering::SeqCst;
    use std::sync::atomic::AtomicBool;
    let d = crate::scratch::path("crash-trim");
    let _ = std::fs::remove_dir_all(&d);
    let opts = super::Options {
        publish_in_background: true,
        // The trim's thread made with the store.
        forms_to_fit: true,
        ..super::Options::default()
    };
    let db = super::Db::create(&d, opts.clone()).unwrap();
    let sh = db.shared.clone();
    assert!(sh.trim_thread.get().is_some(), "premise: the thread");
    let (let_go, gone) = (AtomicBool::new(false), AtomicBool::new(false));
    let waited = std::thread::scope(|s| {
        // The thread is held short of its end until `shut` goes.
        let shut = sh.trim_gate.lock().unwrap();
        let going = s.spawn(|| {
            db.crash();
            gone.store(true, SeqCst);
            let_go.load(SeqCst)
        });
        let closed = || sh.trimmer.lock().unwrap().closed;
        crate::bytes::wait_for("the crash to end it", || closed() || gone.load(SeqCst));
        // As long as a crash that does not wait takes to return.
        let t = std::time::Instant::now();
        while !gone.load(SeqCst) && t.elapsed() < std::time::Duration::from_millis(100) {
            std::thread::yield_now();
        }
        let_go.store(true, SeqCst);
        drop(shut);
        going.join().unwrap()
    });
    assert!(waited, "the crash returned beside the trim thread");
    assert_eq!(sh.life.jobs.load(SeqCst), 0);
    super::start_trimmer(&sh, &opts);
    assert!(sh.trimmer.lock().unwrap().trimmer.is_none(), "one started");
    let _ = std::fs::remove_dir_all(&d);
}

/// A snapshot that stands is no thread's pin: its handle may be let go on
/// another, so a checked build counts none on the one that took it, however
/// it is taken, and one read under it counts and ends its own.
#[test]
#[cfg(debug_assertions)]
fn a_standing_snapshot_is_no_threads_pin() {
    use super::{pager, Db, Options, Reader};
    let d = crate::scratch::path("snap-pin");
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
