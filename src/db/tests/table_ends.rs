use super::*;

thread_local! {
    /// The blocks an arena this thread makes may hold, for a test that
    /// reaches the end of one: sixteen gigabytes of values otherwise.
    pub(super) static ARENA_TOP: std::cell::Cell<usize> = const { std::cell::Cell::new(ARENA_BLOCKS) };
}

/// The memory a test's store is told it has (`Options::memory_budget`) where
/// the test holds a seal's landing, or names a table no seal takes, while
/// the writer goes on: on a machine with little to spare the writer waits
/// for that landing. And where what the test asserts needs the room.
pub(super) const ROOM: u64 = 8 << 30;

/// `ByteArena::top` of an arena this thread makes; see `ARENA_TOP`.
pub(super) fn arena_top() -> usize {
    ARENA_TOP.with(|t| t.get())
}

fn heap() -> blocks::Source {
    blocks::Source::new(false, None)
}

/// A batch past what a table addresses is refused at its commit and leaves
/// nothing: the store reads what stood before it, and the next batch
/// commits. As puts into the hashed table, whose values pass the arena's
/// end; as keys that pass theirs; and as a run of ordered ingest, whose
/// records pass the stream's.
#[test]
fn a_batch_past_what_a_table_addresses_is_refused_at_its_commit() {
    // Two blocks: eight megabytes of a table's arena, four of a run's.
    ARENA_TOP.with(|t| t.set(2));
    let big = vec![7u8; 3 << 20];
    let small = vec![7u8; 200];
    let long = |round: usize, i: usize| format!("n{round}{i:06}{:k<60000}", "").into_bytes();
    type Batch<'a> = &'a dyn Fn(&mut Db, usize);
    let batches: [(&str, bool, Batch<'_>); 3] = [
        ("values", false, &|db, round| {
            for i in 0..4 {
                db.put(format!("n{round}{i}").as_bytes(), &big);
            }
        }),
        ("keys", false, &|db, round| {
            for i in 0..200 {
                db.put(&long(round, i), b"v");
            }
        }),
        ("run", true, &|db, round| {
            for i in 0..20_000 {
                db.append(format!("n{round}{i:06}").as_bytes(), &small);
            }
        }),
    ];
    for (what, direct_ingest, batch) in batches {
        let dir = std::env::temp_dir().join(format!(
            "supdb-next-table-ends-{what}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let opts = Options {
            direct_ingest,
            ..Options::default()
        };
        let mut db = Db::create(&dir, opts.clone()).unwrap();
        db.append(b"a", b"before");
        db.commit().unwrap();
        // SAFETY: this thread is the store's one writer, and reads it here
        // between its calls.
        let ordered = unsafe { &*db.r.shared.state.load(AtomicOrdering::Acquire) }
            .mem
            .ordered;
        assert_eq!(ordered, direct_ingest, "{what}: the premise");
        for round in 0..2 {
            batch(&mut db, round);
            let e = db
                .commit()
                .err()
                .unwrap_or_else(|| panic!("{what} {round}: took the batch"));
            assert_eq!(e.kind(), crate::ErrorKind::Refused, "{what}: {e}");
            assert!(e.to_string().contains("addresses"), "{what}: {e}");
            db.append(format!("n{round}z").as_bytes(), b"after");
            db.commit()
                .unwrap_or_else(|e| panic!("{what}: the next batch: {e}"));
        }
        let keys = |db: &Db| {
            let mut got = Vec::new();
            db.scan(b"", usize::MAX, |k, _| got.push(k.to_vec()))
                .unwrap();
            got
        };
        let want = [b"a".to_vec(), b"n0z".to_vec(), b"n1z".to_vec()];
        assert_eq!(keys(&db), want, "{what}");
        db.close().unwrap();
        let db = Db::open(&dir, opts).unwrap();
        assert_eq!(keys(&db), want, "{what}: reopened");
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
    ARENA_TOP.with(|t| t.set(ARENA_BLOCKS));
}

/// A key arena ends where the word that names a key in it does, the entry
/// slab at its last block, and a refusal at either takes nothing: the
/// tail and the length stand.
#[test]
fn a_tables_ends_refuse_and_take_nothing() {
    let shape = || BlockShape {
        index_populated: false,
        seed: crate::db::test_seed(),
        pool: None,
        tables: None,
    };
    let hashed = MemTable::new(shape()).unwrap();
    assert_eq!(hashed.keys.top << hashed.keys.shift, 1 << 32);
    assert_eq!(hashed.vals.top, ARENA_BLOCKS);
    let run = MemTable::new_ordered(shape(), false);
    assert_eq!(run.keys.top << run.keys.shift, KEYS_BIAS as usize);
    assert_eq!(run.vals.top, flatindex::MAX_RECS >> run.vals.shift);
    assert!(
        run.vals.top < ARENA_BLOCKS,
        "the stream ends before its blocks do"
    );
    // SAFETY: the structures below are this test's own, written on its
    // thread, a proof at a time.
    let writing = || unsafe { Writing::for_test() };
    let a = ByteArena::with_shift(12, heap()).ending_at(3 << 12);
    for _ in 0..3 {
        a.room(writing(), 4096).unwrap();
        a.reserve(writing(), 4096);
    }
    let at = a.tail(writing());
    for n in [0, 1, 5000] {
        let e = a.room(writing(), n).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput, "{n}: {e}");
    }
    assert_eq!(a.tail(writing()), at);
    // One value over the blocks that are left.
    let a = ByteArena::with_shift(12, heap()).ending_at(3 << 12);
    a.room(writing(), 4096).unwrap();
    a.reserve(writing(), 4096);
    assert!(a.room(writing(), 3 * 4096).is_err());
    a.room(writing(), 2 * 4096).unwrap();
    // And a stream, refused part way into its range.
    let a = ByteArena::with_shift(12, heap()).ending_at(3 << 12);
    a.reserve_contig(writing(), 5000).unwrap();
    assert!(a.reserve_contig(writing(), 3 * 4096).is_err());
    assert_eq!(a.tail(writing()), 5000);
    a.reserve_contig(writing(), 3 * 4096 - 5000).unwrap();
    assert!(a.reserve_contig(writing(), 1).is_err());
    // The slab, at its last number.
    let s = Slab::<u32>::new(heap());
    s.len
        .store(SLAB_BLOCKS << SLAB_SHIFT, AtomicOrdering::Relaxed);
    assert!(s.begins_block(), "the caller goes on to ask for the room");
    let e = s.room(writing()).unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput, "{e}");
}

/// A run's entry names a key its record holds across two blocks by a copy,
/// marked by the bit the copies' arena ends at: the last copy below it
/// reads back as the key it is, and the next is refused with nothing taken.
#[test]
fn a_runs_copied_keys_end_at_the_bit_that_marks_them() {
    let run = MemTable::new_ordered(
        BlockShape {
            index_populated: false,
            seed: crate::db::test_seed(),
            pool: None,
            tables: None,
        },
        false,
    );
    // SAFETY: the table is this test's own, written on its thread.
    let writing = || unsafe { Writing::for_test() };
    let key = |i: usize| format!("{i:03}{:k<4000}", "").into_bytes();
    // A value that leaves less of the stream's block than the next key.
    let value = vec![1u8; (1 << STREAM_SHIFT) - 6000];
    run.append_ordered(writing(), &key(0), &value).unwrap();
    let copied = |i: usize| run.entry(i).key_off & KEYS_BIAS != 0;
    assert!(!copied(0), "the first key is read in its record");
    // The arena's last block, with nothing laid in the ones before it.
    run.keys
        .tail
        .with(writing(), |t| t.next_block = run.keys.top - 1);
    run.append_ordered(writing(), &key(1), &value).unwrap();
    assert!(copied(1), "the premise: a key over two blocks");
    let off = (run.entry(1).key_off & !KEYS_BIAS) as usize;
    assert_eq!(off, KEYS_BIAS as usize - (1 << ARENA_SHIFT));
    run.keys.tail.with(writing(), |t| t.at = t.block_end);
    let (stream, len) = (run.vals.tail(writing()), run.len());
    let mut refused = None;
    for i in 2..6 {
        if let Err(e) = run.append_ordered(writing(), &key(i), &value) {
            refused = Some((i, e));
            break;
        }
    }
    let (i, e) = refused.expect("a copy past the bit was taken");
    assert!(e.to_string().contains("addresses"), "{e}");
    assert_eq!(run.len(), i);
    if i == len {
        assert_eq!(run.vals.tail(writing()), stream, "the stream is put back");
    }
    for i in 0..run.len() {
        assert_eq!(run.key_of(run.entry(i)), &key(i)[..], "{i}");
    }
}

/// A batch that an arena takes (`ByteArena::takes`) finds room for each of
/// its ranges, whatever their lengths and wherever the tail stands: a range
/// of over a block behind one that leaves its block near empty, pairs that
/// share no block, and small ones.
#[test]
fn what_an_arena_takes_it_has_room_for() {
    // SAFETY: the arenas below are this test's own, written on its thread,
    // a proof at a time.
    let writing = || unsafe { Writing::for_test() };
    let (mut taken, mut full) = (0, 0);
    for pair in [[1, 4097], [1, 8192], [2049, 2048], [4096, 1], [100, 700]] {
        for before in [0, 1, 4095, 4096, 9000] {
            for pairs in 1..12 {
                let a = ByteArena::with_shift(12, heap()).ending_at(20 << 12);
                let lay = |n: usize| {
                    a.room(writing(), n).map(|()| {
                        a.reserve(writing(), n);
                    })
                };
                lay(before).unwrap();
                if !a.takes(writing(), pairs * (pair[0] + pair[1])) {
                    full += 1;
                    continue;
                }
                taken += 1;
                for n in (0..pairs).flat_map(|_| pair) {
                    lay(n).unwrap_or_else(|e| panic!("{pair:?} x {pairs} at {before}: {e}"));
                }
            }
        }
    }
    assert!(taken > 50 && full > 50, "{taken} taken, {full} not");
}

/// A shared table whose cap lies past what it addresses is full there, by
/// its values, by a value over many blocks, by its entry numbers and, a
/// table of records, by the four gigabytes a slot and an entry name a
/// record in; and what it held reads.
#[test]
fn a_shared_table_is_full_at_the_end_of_what_it_addresses() {
    let made = |records: bool| {
        MemTable::new_shared(
            BlockShape {
                index_populated: false,
                seed: crate::db::test_seed(),
                pool: None,
                tables: None,
            },
            // Records are made under four gigabytes alone.
            if records {
                u32::MAX as usize - 1
            } else {
                64 << 30
            },
            1 << 12,
            false,
            true,
            records,
            false,
            false,
            records,
        )
        .unwrap()
    };
    let put = |m: &MemTable, l: &mut TableLocal, k: &[u8], v: &[u8]| {
        m.write_shared(l, None, m.hash(k), k, SharedWrite::Put(v))
            .unwrap()
    };
    ARENA_TOP.with(|t| t.set(1));
    let ends = [made(false), made(true)];
    ARENA_TOP.with(|t| t.set(ARENA_BLOCKS));
    let big = vec![1u8; 3 << 20];
    for m in &ends {
        let mut l = TableLocal::default();
        assert!(put(m, &mut l, b"held", b"v"));
        assert!(!put(m, &mut l, b"large", &big), "a value past the end");
        assert!(m.full());
        m.full.store(false, AtomicOrdering::Relaxed);
        let v = [2u8; 1000];
        let n = (0..)
            .take_while(|i: &usize| {
                assert!(i * 1000 < 2 << ARENA_SHIFT, "the arena never ended");
                put(m, &mut l, b"held", &v)
            })
            .count();
        assert!(n > 1000, "{n} puts");
        assert!(
            m.full() && m.shared_refusal().is_none(),
            "full, not refused"
        );
        let (_, e) = m.probe_entry(m.hash(b"held"), b"held").unwrap();
        assert_eq!(m.value_at(MemTable::head(e) as usize), v);
    }
    for records in [false, true] {
        // The slab's numbers.
        let m = made(records);
        let st = m.shared.as_deref().unwrap();
        let mut l = TableLocal::default();
        assert!(matches!(
            m.entries.room_shared(SLAB_BLOCKS << SLAB_SHIFT),
            Ok(false)
        ));
        if records {
            // The first stride past the four gigabytes.
            m.vals.shared_tail.store(1 << 32, AtomicOrdering::Relaxed);
            assert!(!put(&m, &mut l, b"k", b"v"), "a record nothing can name");
            assert!(!put(&m, &mut l, b"k", b"v"), "and again, promptly");
            assert_eq!(st.claimed.load(AtomicOrdering::Relaxed), 0);
        }
        // A write that finds every number given.
        let m = made(records);
        let st = m.shared.as_deref().unwrap();
        let mut l = TableLocal::default();
        st.claimed
            .store(SLAB_BLOCKS << SLAB_SHIFT, AtomicOrdering::Relaxed);
        assert!(matches!(m.claim_shared(st), Ok(None)), "no number is left");
        assert!(!put(&m, &mut l, b"k", b"v"));
        st.claimed.store(0, AtomicOrdering::Relaxed);
    }
}

/// The logs of the tables that stood at a crash, more together than one
/// table addresses, open: the replay goes on in another table at a batch's
/// start, and seals the ones it filled. Every value stands once and in its
/// order, at that open and at the ones after it, with a crash behind each:
/// a log file goes with the seal that covers it and never with one before.
/// Laid, every record: read where they lie they are one table, whatever they
/// come to (`logs_of_more_than_a_table_are_read_where_they_lie`).
#[test]
fn logs_of_more_than_a_table_replay_into_several() {
    // The big values of the first batch, the batches, the blocks a table
    // has at the opens, the tables the replay fills before the last, and
    // the log files the last lies over. Three batches a table; a table
    // begun in a file that another follows; a first batch past what an
    // empty table is sure to take, which begins no other; and a table a
    // batch, more of them than the frozen list has places.
    for (first, n, top, filled, live) in [
        (1, 7, 5, 2, 1),
        (2, 6, 6, 1, 2),
        (2, 6, 5, 2, 1),
        (1, 7, 3, 6, 1),
    ] {
        replayed_into_several(
            Options::default(),
            "",
            (first, n, top),
            filled,
            live,
            |_| (),
        );
    }
}

/// `logs_of_more_than_a_table_replay_into_several` of one shape, in a store
/// of `of`'s, its directory told apart by `name`, which `before` leaves with
/// what the crash's tables come after.
pub(super) fn replayed_into_several(
    of: Options,
    name: &str,
    (first, n, top): (usize, usize, usize),
    filled: u64,
    live: usize,
    before: impl Fn(&mut Db),
) {
    let dir = std::env::temp_dir().join(format!(
        "supdb-next-table-ends-replay{name}-{first}-{top}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        direct_ingest: false,
        seal_bytes: 4 << 20,
        // The tables below freeze under a hold on every landing, so none
        // may wait for the room the machine's memory leaves.
        seal_room: false,
        frozen_bytes: usize::MAX,
        memory_budget: Some(ROOM),
        // An open in doubt notes the log's records before it lays any, and
        // serves those of more than one table where they lie.
        found_log_bytes: usize::MAX,
        open_in_doubt: false,
        ..of
    };
    let wals = || {
        let names = crate::db::vault::names(&dir).unwrap();
        names.iter().filter(|n| n.starts_with("wal-")).count()
    };
    let bigs = |i: usize| if i == 0 { first } else { 1 };
    // Every key's values, by their first bytes, and the batches' own keys.
    let holds = |db: &Db, n: usize, what: &str| {
        for k in 0..3 {
            let mut got = Vec::new();
            db.read_all(format!("m{k}").as_bytes(), |v| {
                assert_eq!(v.len(), 3 << 20);
                got.push(v[0] as usize)
            })
            .unwrap();
            let want: Vec<usize> = (0..n)
                .filter(|i| i % 3 == k)
                .flat_map(|i| vec![i; bigs(i)])
                .collect();
            assert_eq!(got, want, "{what}: m{k}");
        }
        for i in 0..n {
            let mut got = 0;
            db.read_all(format!("b{i}").as_bytes(), |_| got += 1)
                .unwrap();
            assert_eq!(got, 1, "{what}: b{i}");
        }
    };
    let batch = |db: &mut Db, i: usize| {
        for _ in 0..bigs(i) {
            db.append(format!("m{}", i % 3).as_bytes(), &vec![i as u8; 3 << 20]);
        }
        db.put(format!("b{i}").as_bytes(), b"v");
        db.commit().unwrap();
    };
    let mut db = Db::create(&dir, opts.clone()).unwrap();
    before(&mut db);
    db.hold_seal_landing(true);
    for i in 0..n {
        batch(&mut db, i);
    }
    let files = wals();
    assert!(
        db.frozen_tables() >= 2 && files == 4,
        "{} tables frozen beside the live one, over {files} files",
        db.frozen_tables()
    );
    db.crash();
    ARENA_TOP.with(|t| t.set(top));
    let mut db = Db::open(&dir, opts.clone()).unwrap();
    holds(&db, n, "opened");
    db.settle().unwrap();
    assert_eq!(db.frozen_tables(), 0);
    let joins = db.shared.seal_counts.joins.load(AtomicOrdering::Relaxed);
    assert_eq!(joins, filled, "a seal for each table the replay filled");
    assert!(db.open_replayed[1] >= ((n - 1 + first) * (3 << 20)) as u64);
    assert!(db.mem_bytes < 10 << 20, "the live table's own bytes");
    {
        let _op = db.op();
        assert!(!db.segs().is_empty(), "the filled tables sealed");
        assert!(!db.mem().is_empty(), "the last one is live");
        assert_eq!(
            db.segs()
                .iter()
                .filter_map(|s| Db::name_end_seq(&s.name))
                .max(),
            Some(db.mem().from.load(AtomicOrdering::Relaxed)),
            "and begins where the segments end"
        );
    }
    holds(&db, n, "sealed");
    db.crash();
    assert_eq!(wals(), live, "the files under the live table stand alone");
    let mut db = Db::open(&dir, opts.clone()).unwrap();
    holds(&db, n, "opened again");
    batch(&mut db, n);
    holds(&db, n + 1, "a batch on");
    db.close().unwrap();
    let db = Db::open(&dir, opts).unwrap();
    holds(&db, n + 1, "closed and opened");
    drop(db);
    ARENA_TOP.with(|t| t.set(ARENA_BLOCKS));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The same logs read where they lie (`FoundLog`): one table over all of
/// them, which no arena holds, so the open begins no other; and its seal
/// writes every value once and in its order. So are they where the caller asks
/// for records laid, of an open in doubt, which finds the table too small for
/// them once it has noted them.
#[test]
fn logs_of_more_than_a_table_are_read_where_they_lie() {
    for found_log_bytes in [0, usize::MAX] {
        more_than_a_table_served(found_log_bytes);
    }
}

fn more_than_a_table_served(found_log_bytes: usize) {
    let dir = std::env::temp_dir().join(format!(
        "supdb-next-table-ends-served-{}-{}",
        found_log_bytes,
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        direct_ingest: false,
        seal_bytes: 4 << 20,
        seal_room: false,
        frozen_bytes: usize::MAX,
        memory_budget: Some(ROOM),
        found_log_bytes,
        ..Options::default()
    };
    const N: usize = 7;
    let holds = |db: &Db, what: &str| {
        for k in 0..3 {
            let mut got = Vec::new();
            db.read_all(format!("m{k}").as_bytes(), |v| {
                assert_eq!(v.len(), 3 << 20);
                got.push(v[0] as usize)
            })
            .unwrap();
            let want: Vec<usize> = (0..N).filter(|i| i % 3 == k).collect();
            assert_eq!(got, want, "{what}: m{k}");
        }
    };
    let mut db = Db::create(&dir, opts.clone()).unwrap();
    db.hold_seal_landing(true);
    for i in 0..N {
        db.append(format!("m{}", i % 3).as_bytes(), &vec![i as u8; 3 << 20]);
        db.commit().unwrap();
    }
    db.crash();
    // Three batches a table, as the case above has it.
    ARENA_TOP.with(|t| t.set(5));
    let mut db = Db::open(&dir, opts.clone()).unwrap();
    assert_eq!(db.seal_waits().found_logs, 1, "premise: served");
    assert_eq!(db.frozen_tables(), 1, "one table over every file");
    holds(&db, "opened");
    db.flush().unwrap();
    db.settle().unwrap();
    assert_eq!(db.frozen_tables(), 0, "sealed");
    holds(&db, "sealed");
    db.crash();
    let db = Db::open(&dir, opts).unwrap();
    assert_eq!(db.unsealed_keys(), 0, "nothing of it is replayed again");
    holds(&db, "opened again");
    drop(db);
    ARENA_TOP.with(|t| t.set(ARENA_BLOCKS));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Under `Options::manifest_pending` the slot that names a seal's segments
/// before their sync retires none of the log files the open found, which
/// the slot before it needs where a power cut leaves the segments torn;
/// the slot that names them durable does.
#[test]
fn a_pending_slot_keeps_the_logs_an_open_found() {
    let dir = std::env::temp_dir().join(format!(
        "supdb-next-table-ends-pending-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        direct_ingest: false,
        manifest_pending: true,
        seal_bytes: 1 << 20,
        memory_budget: Some(ROOM),
        ..Options::default()
    };
    let wals = || {
        let mut names = crate::db::vault::names(&dir).unwrap();
        names.retain(|n| n.starts_with("wal-"));
        names
    };
    // The log served where it lies, and laid.
    for (served, found_log_bytes) in [(1, 0), (0, usize::MAX)] {
        let opts = Options {
            found_log_bytes,
            ..opts.clone()
        };
        let mut db = Db::create(&dir, opts.clone()).unwrap();
        db.hold_seal_landing(true);
        for i in 0..3 {
            db.put(format!("k{i}").as_bytes(), &vec![i; 2 << 20]);
            db.commit().unwrap();
        }
        db.crash();
        let found = wals();
        assert!(found.len() >= 3, "{found:?} under the tables of the crash");
        let mut db = Db::open(&dir, opts).unwrap();
        assert_eq!(db.seal_waits().found_logs, served, "premise");
        db.hold_seal_durable(true);
        db.seal().unwrap();
        // Counted once the pending slot has landed and what it retires has
        // gone.
        let counts = &db.shared.seal_counts.publish_ns;
        crate::bytes::wait_for("the pending slot", || {
            counts.load(AtomicOrdering::Relaxed) > 0
        });
        let now = wals();
        assert!(
            found.iter().all(|n| now.contains(n)),
            "a pending slot retired a log file, {served}: {now:?} of {found:?}"
        );
        db.hold_seal_durable(false);
        db.flush().unwrap();
        db.close().unwrap();
        assert_eq!(wals().len(), 1, "the live file alone stands");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The seal's threshold grown with the store is held to what a table's
/// records are held to (`recs_bound`), however large the store: under the
/// key section's limit, and with it under either arena's end.
#[test]
fn a_grown_threshold_is_held_under_what_a_table_addresses() {
    let dir = std::env::temp_dir().join(format!(
        "supdb-next-table-ends-threshold-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let mut db = Db::create(&dir, Options::default()).unwrap();
    db.put(b"k", b"v");
    db.flush().unwrap();
    let bound = recs_bound(&db.opts);
    assert_eq!(bound, (1 << 30) - 1);
    let mut last = 0;
    for gb in [1u64, 8, 11, 50, 200, 2000] {
        // SAFETY: this thread is the one that reads the store: nothing of
        // it is in flight behind the flush but its own calls.
        unsafe { (*db.shared.state.load(AtomicOrdering::Acquire)).data_bytes = gb << 30 };
        let t = db.seal_threshold();
        assert!(t <= bound, "{gb} GiB: {t}");
        assert!(t >= last && t >= db.opts.seal_bytes, "{gb} GiB: {t}");
        assert_eq!(t == bound, gb > 11, "{gb} GiB: {t}");
        last = t;
    }
    drop(db);
    let _ = std::fs::remove_dir_all(&dir);
    // And the bytes a shared table is given by option, refused where its
    // records' offsets end.
    let shared = |bytes: usize| Options {
        sync: crate::db::SyncPolicy::Explicit,
        shared_writers: true,
        held_frames: false,
        scan_block_cache: false,
        direct_ingest: false,
        upkeep: crate::db::Upkeep::Inline,
        adaptive_shape: false,
        shared_table_bytes: bytes,
        ..Options::default()
    };
    let e = Db::create(&dir, shared(4 << 30)).err().expect("refused");
    assert!(e.to_string().contains("shared_table_bytes"), "{e}");
    assert!(!dir.exists(), "a refused create leaves nothing");
    check_options(&mut shared(u32::MAX as usize - 1)).unwrap();
}
