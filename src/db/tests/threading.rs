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
