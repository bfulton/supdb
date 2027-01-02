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
        let dir = crate::scratch::path(&format!("table-ends-{what}"));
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

/// A run whose records fill its stream to the end, or to less than a marker
/// from it, commits. Refused its marker's place it was refused it by every
/// call after, and in a store that takes no write back (`Atomicity::Write`)
/// none of what it held could be committed, sealed or closed over again. A
/// record's length is a multiple of four.
#[test]
fn a_run_that_fills_its_stream_commits() {
    ARENA_TOP.with(|t| t.set(2));
    let end = 2 << STREAM_SHIFT;
    let key = |i: usize| format!("{i:020}").into_bytes();
    for (by_write, left) in [true, false]
        .into_iter()
        .flat_map(|w| [0, 4, DIRECT_MARK_LEN - 4, DIRECT_MARK_LEN].map(|left| (w, left)))
    {
        let what = format!("by write {by_write}, {left} bytes left");
        let dir = crate::scratch::path("table-ends-marker");
        let _ = std::fs::remove_dir_all(&dir);
        let mut opts = Options {
            seal_bytes: 1 << 20,
            ..Options::default()
        };
        if by_write {
            (opts.sync, opts.atomicity) = (SyncPolicy::Unlogged, Atomicity::Write);
        }
        let mut db = Db::create(&dir, opts.clone()).unwrap();
        let mut vals: Vec<usize> = Vec::new();
        let mut put = |db: &mut Db, v: usize| {
            db.append(&key(vals.len()), &vec![b'v'; v]);
            vals.push(v);
            let mem = {
                let _op = db.op();
                db.r.mem().clone()
            };
            assert!(mem.ordered, "{what}: the premise, a run");
            mem.stream_tail(db.wkey.writing())
        };
        let compact = opts.segment.compact_records;
        let rec = |v: usize| {
            let (ext, tail) = MemTable::stream_ext(v);
            flatindex::record_len_for(20, &[ext], tail, compact).unwrap()
        };
        let mut at = 0;
        while end - left - at > 2 * rec(100) {
            at = put(&mut db, 100);
        }
        // The last two to the byte.
        let (a, b) = (1..=200)
            .flat_map(|a| (1..=200).map(move |b| (a, b)))
            .find(|&(a, b)| at + rec(a) + rec(b) == end - left)
            .expect("two records that come to the place");
        put(&mut db, a);
        assert_eq!(put(&mut db, b), end - left, "{what}: the premise");
        db.commit().unwrap_or_else(|e| panic!("{what}: {e}"));
        db.append(&key(vals.len()), b"after");
        vals.push(5);
        db.commit()
            .unwrap_or_else(|e| panic!("{what}: the next: {e}"));
        let holds = |db: &Db, when: &str| {
            let mut n = 0;
            db.scan(b"", usize::MAX, |k, v| {
                assert!(k == key(n) && v.len() == vals[n], "{what}, {when}: {n}");
                n += 1;
            })
            .unwrap();
            assert_eq!(n, vals.len(), "{what}, {when}");
        };
        holds(&db, "before the close");
        db.close().unwrap();
        let db = Db::open(&dir, opts).unwrap();
        holds(&db, "reopened");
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
    // Whose marker has a place past the end, and nothing has one behind it.
    for left in [0, 10] {
        let a = ByteArena::with_shift(12, heap()).ending_at(3 << 12);
        let to = 3 * 4096 - left;
        a.reserve_contig(writing(), 5000).unwrap();
        let refused = std::io::Error::from_raw_os_error(libc::ENOMEM);
        let e = a.mark_past_end(writing(), 24, refused).unwrap_err();
        assert_eq!(e.raw_os_error(), Some(libc::ENOMEM), "short of the end");
        assert_eq!(a.tail(writing()), 5000);
        a.reserve_contig(writing(), to - 5000).unwrap();
        for _ in 0..2 {
            let e = a.reserve_contig(writing(), 24).unwrap_err();
            assert_eq!(a.mark_past_end(writing(), 24, e).unwrap(), to);
            assert_eq!((a.tail(writing()), a.used()), (to + 24, to + 24));
            a.write_contig(to, &[7; 24]);
            let read = |at: usize, n: usize| a.try_slice(at, n).unwrap().to_vec();
            let first = if left == 0 { 24 } else { left };
            let mark = [read(to, first), read(to + first, 24 - first)].concat();
            assert_eq!(mark, [7; 24]);
            let e = a.reserve_contig(writing(), 1).unwrap_err();
            a.mark_past_end(writing(), 1, e).unwrap_err();
            // And taken back, for the next commit to ask for again.
            a.rewind(writing(), to);
        }
        a.reserve_contig(writing(), left).unwrap();
        a.reserve_contig(writing(), 1).unwrap_err();
    }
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

/// What a dropped batch leaves is counted by all of it -- its chunks, its
/// keys with their entries, and the log's words for its writes and for their
/// taking out -- and a batch is weighed against what is committed by the
/// same bytes, to the byte.
#[test]
fn a_dropped_batch_is_weighed_by_all_it_leaves() {
    // SAFETY: each table is this test's own, written on its thread, a proof
    // at a time.
    let writing = || unsafe { Writing::for_test() };
    let rd = Readers::new(false);
    let keys = HOLLOW_FREE;
    // A committed value of `n` bytes, and a batch of new keys with none.
    let staged = |n: usize| {
        let m = MemTable::new(BlockShape {
            index_populated: false,
            seed: crate::db::test_seed(),
            pool: None,
            tables: None,
        })
        .unwrap();
        let write = |k: &[u8], v: &[u8]| {
            m.room(writing(), k.len(), MemTable::append_bytes(v), &rd)
                .unwrap();
            m.append(writing(), m.head.seed.hash(k), k, v, &rd)
        };
        write(b"live", &vec![b'v'; n]);
        m.commit(writing());
        for i in 0..keys {
            write(format!("{i:04}").as_bytes(), b"");
        }
        m
    };
    // A key: a chunk's header, an entry of 24 bytes, two slots of eight and
    // a word of the log. The value's own key takes as much.
    let one = 12 + 24 + 16 + 4;
    let even = keys * one - one;
    assert!(
        !staged(even).outweighed(writing()),
        "as much as is committed"
    );
    let m = staged(even - 1);
    assert!(m.outweighed(writing()), "a byte more");
    m.unlink_staged(writing()).unwrap();
    let left = m.hole_bytes.load(AtomicOrdering::Relaxed);
    assert_eq!(
        left,
        keys * (one + 4 + 4),
        "with each key and its second word"
    );
}

/// A list of a rolled back table's entries is what it holds by the entries
/// it names and not by their number: one that names a dropped batch's key in
/// a committed one's place is as long.
#[test]
fn a_list_of_a_tables_entries_is_held_to_the_ones_it_names() {
    let m = MemTable::new(BlockShape {
        index_populated: false,
        seed: crate::db::test_seed(),
        pool: None,
        tables: None,
    })
    .unwrap();
    // SAFETY: the table is this test's own, written on its thread, a proof
    // at a time.
    let writing = || unsafe { Writing::for_test() };
    let rd = Readers::new(false);
    let write = |k: &[u8]| {
        m.room(writing(), k.len(), MemTable::append_bytes(b"v"), &rd)
            .unwrap();
        m.append(writing(), m.head.seed.hash(k), k, b"v", &rd)
    };
    let held = |ids: &[u32]| m.all_held(ids.iter().copied());
    write(b"a");
    write(b"b");
    m.commit(writing());
    assert!(held(&[1, 0]) && !held(&[0]), "no batch dropped");
    write(b"c");
    m.unlink_staged(writing()).unwrap();
    assert_eq!((m.len(), m.entries_held()), (3, 2), "premise");
    assert!(held(&[1, 0]));
    assert!(!held(&[1, 2]), "a dropped key for a committed one");
    assert!(!held(&[0, 1, 2]) && !held(&[1]));
}

/// The logs of the tables that stood at a crash, more together than one
/// table addresses, open: the replay goes on in another table at a batch's
/// start, and seals the ones it filled. Every value stands once and in its
/// order, at that open and at the ones after it, with a crash behind each:
/// a log file goes with the seal that covers it and never with one before.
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
        // And where a seal rotates the log it ends at.
        for (seal_rotates_wal, name) in [(false, ""), (true, "-rotates")] {
            let of = Options {
                seal_rotates_wal,
                ..Options::default()
            };
            replayed_into_several(of, name, (first, n, top), filled, live, |_| ());
        }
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
    let dir = crate::scratch::path(&format!("table-ends-replay{name}-{first}-{top}"));
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        direct_ingest: false,
        seal_bytes: 4 << 20,
        // The tables below freeze under a hold on every landing, so none
        // may wait for the room the machine's memory leaves.
        seal_room: false,
        frozen_bytes: usize::MAX,
        memory_budget: Some(ROOM),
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

/// The seal's threshold grown with the store is held to what a table's
/// records are held to (`recs_bound`), however large the store: under the
/// key section's limit, and with it under either arena's end.
#[test]
fn a_grown_threshold_is_held_under_what_a_table_addresses() {
    let dir = crate::scratch::path("table-ends-threshold");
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
        sync: crate::db::SyncPolicy::Unlogged,
        atomicity: crate::db::Atomicity::Write,
        shared_writers: true,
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

/// A store of the one writer's hashed table with `held` keys of `bytes`
/// each committed in it.
fn hashed(name: &str, held: usize, bytes: usize) -> (std::path::PathBuf, Db) {
    let dir = crate::scratch::path(&format!("table-ends-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        direct_ingest: false,
        // A machine short of memory cuts no table under the puts.
        seal_room: false,
        ..Options::default()
    };
    let mut db = Db::create(&dir, opts).unwrap();
    for i in 0..held {
        db.append(format!("held-{i:03}").as_bytes(), &vec![b'v'; bytes]);
    }
    db.commit().unwrap();
    (dir, db)
}

/// The words that take a batch out are logged past the end of a block of the
/// table's log as a write's are, and the table's records are held to their
/// bound there too: the write after finds the block made and does not look.
#[test]
fn a_drop_that_begins_a_block_of_the_log_holds_the_records_to_their_bound() {
    // SAFETY: the table is this test's own, written on its thread, a proof
    // at a time.
    let writing = || unsafe { Writing::for_test() };
    let rd = Readers::new(false);
    let m = MemTable::new(BlockShape {
        index_populated: false,
        seed: crate::db::test_seed(),
        pool: None,
        tables: None,
    })
    .unwrap();
    let write = |k: &[u8]| {
        m.room(writing(), k.len(), MemTable::append_bytes(b"v"), &rd)
            .unwrap();
        m.append(writing(), m.head.seed.hash(k), k, b"v", &rd)
    };
    let block = 1usize << SLAB_SHIFT;
    while m.log_len() < block - 4 {
        write(b"live");
    }
    m.commit(writing());
    m.recs_bound.store(1, AtomicOrdering::Relaxed);
    for k in [b"a", b"b", b"c"] {
        write(k);
    }
    let full = || m.full.load(AtomicOrdering::Relaxed);
    assert!(
        m.log_len() < block && !full(),
        "premise: short of the block"
    );
    m.unlink_staged(writing()).unwrap();
    assert!(m.log_len() > block, "premise: past it");
    write(b"live");
    assert!(full());
}

/// The keys dropped batches brought are held to the ones the table holds by
/// number too: a scan walks every entry in its range, and a few large values
/// outweigh many keys. A batch at once, and as many keys by small ones.
#[test]
fn dropped_keys_are_held_to_the_number_of_the_held() {
    for batch in [5_000, 50] {
        let (dir, mut db) = hashed(&format!("number-{batch}"), 4, 1 << 20);
        for round in 0..5_000 / batch {
            for i in 0..batch {
                db.append(format!("new-{round:03}-{i:05}").as_bytes(), b"");
            }
            db.rollback().unwrap();
            let _e = db.entered();
            let (all, held) = (db.mem().len(), db.mem().entries_held());
            assert_eq!(held, 4);
            assert!(all <= 2 * held + HOLLOW_FREE, "{all} entries for {held}");
        }
        assert!(db.seal_waits().tables_remade < 100, "and not a batch each");
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

/// A dropped batch's tombstones are none of the table's: the store is asked
/// for tombstones after it as before it.
#[test]
fn a_dropped_batch_takes_its_tombstones_with_it() {
    let (dir, mut db) = hashed("tombs", 4, 1000);
    // What is committed before each turn: nothing, a delete, a put.
    for turn in 0..3 {
        match turn {
            0 => {}
            1 => db.delete(b"held-003"),
            _ => db.put(b"held-000", b"x"),
        }
        db.commit().unwrap();
        for round in 0..3 {
            db.delete(b"held-001");
            db.put(b"held-001", b"x");
            db.put(b"held-002", b"x");
            db.delete(b"new");
            db.rollback().unwrap();
            let _e = db.entered();
            let want = (usize::from(turn > 1), usize::from(turn > 0));
            assert_eq!(tombs_of(db.mem()), want, "turn {turn}, round {round}");
            assert_eq!(db.state().has_tombstones(), turn > 0);
        }
    }
    assert_eq!(db.seal_waits().tables_remade, 0, "premise: where it lies");
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A table's tombstones: its puts' and its deletes' (`MemTable::tombs`).
fn tombs_of(m: &MemTable) -> (usize, usize) {
    (m.tombs() % DELETED, m.tombs() / DELETED)
}

/// A delete with an append of its key right after it lies as a put does. A
/// dropped batch of them takes as many tombstones as it brought, and leaves
/// no fewer counted as deletes than there are.
#[test]
fn a_dropped_delete_that_lies_as_a_put_leaves_the_deletes_counted() {
    let (dir, mut db) = hashed("tombs-append", 8, 1000);
    db.delete(b"held-003");
    db.put(b"held-000", b"x");
    db.put(b"held-004", b"x");
    db.commit().unwrap();
    for round in 0..5 {
        for i in 5..8 {
            db.delete(format!("held-{i:03}").as_bytes());
            db.append(format!("held-{i:03}").as_bytes(), b"x");
        }
        db.rollback().unwrap();
        let _e = db.entered();
        let (puts, deletes) = tombs_of(db.mem());
        assert_eq!(puts + deletes, 3, "round {round}");
        assert!(deletes >= 1, "round {round}");
    }
    assert_eq!(db.seal_waits().tables_remade, 0, "premise: where it lies");
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A table made again counts a put's tombstone as a put's, and a delete's as
/// a delete's.
#[test]
fn a_table_made_again_counts_its_puts_and_its_deletes_apart() {
    let (dir, mut db) = hashed("tombs-remade", 4, 10);
    db.put(b"held-000", b"x");
    db.delete(b"held-001");
    db.put(b"held-001", b"x");
    db.commit().unwrap();
    db.append(b"big", &[b'v'; 1 << 20]);
    db.delete(b"held-002");
    db.rollback().unwrap();
    assert_eq!(db.seal_waits().tables_remade, 1, "premise");
    let _e = db.entered();
    assert_eq!(tombs_of(db.mem()), (2, 1));
    drop(_e);
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A key only a dropped batch wrote is no unsealed key.
#[test]
fn a_dropped_batchs_keys_are_counted_among_no_unsealed_keys() {
    let (dir, mut db) = hashed("unsealed", 1, 4000);
    for i in 0..10 {
        db.append(format!("new-{i}").as_bytes(), b"x");
    }
    db.rollback().unwrap();
    assert_eq!(db.seal_waits().tables_remade, 0, "premise: where it lies");
    assert_eq!(db.unsealed_keys(), 1);
    db.hold_seal_landing(true);
    db.seal().unwrap();
    {
        let _e = db.entered();
        assert!(db.mem().is_empty() && !db.frozen().is_empty(), "premise");
    }
    assert_eq!(db.unsealed_keys(), 1, "of the table its seal reads");
    db.hold_seal_landing(false);
    db.flush().unwrap();
    assert_eq!(db.unsealed_keys(), 0);
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A table a refused block kept from being made again is counted as none, and
/// its batch as one dropped.
#[test]
fn a_table_refused_is_not_counted_as_made_again() {
    let (dir, mut db) = hashed("refused", 1, 1);
    for i in 0..100 {
        db.append(format!("new-{i}").as_bytes(), &[b'x'; 100]);
    }
    db.refuse_blocks(BlockSite::Any, 0, u64::MAX);
    db.rollback().unwrap();
    assert_eq!(db.blocks_refused(), 1, "premise");
    db.refuse_blocks(BlockSite::Any, 0, 0);
    let w = db.seal_waits();
    assert_eq!((w.tables_remade, w.batches_dropped), (0, 1));
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

type Stop = (std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>);
/// Where a thread that filed the run of a key that begins `lone-` stops
/// before it holds the run to the sources' walk (`Reader::patch_block`).
static LONE: std::sync::Mutex<Option<Stop>> = std::sync::Mutex::new(None);

pub(super) fn lone_run_made(key: &[u8]) {
    if key.starts_with(b"lone-") {
        let stop = LONE.lock().unwrap().take();
        if let Some((there, go)) = stop {
            there.send(()).unwrap();
            // An end of its own, should the test wait for this thread first.
            let _ = go.recv_timeout(std::time::Duration::from_secs(30));
        }
    }
}

/// The upkeep's thread reads a key's chain, and the batch that wrote the key
/// is dropped by its commit's failed sync before the thread's checked build
/// reads the chain again to compare: the two differ, and nothing is wrong.
#[test]
fn a_batch_dropped_under_the_upkeeps_pass_fails_no_check_of_it() {
    let dir = crate::scratch::path("table-ends-lone");
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        direct_ingest: false,
        sync: SyncPolicy::Always,
        upkeep: Upkeep::Background(1),
        // No commit waits for the pass this holds.
        upkeep_pace_syncs_bp: 0,
        partition_bytes: Some(256 << 10),
        seal_max_pct: 0,
        // A machine short of memory cuts no table under the puts.
        seal_room: false,
        ..Options::default()
    };
    let mut db = Db::create(&dir, forms_room::room_to_build(opts)).unwrap();
    for i in 0..20_000 {
        db.append(format!("z-{i:06}").as_bytes(), b"old");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    assert!(db.levels().0 > 0, "premise: a partition for the forms");
    // Weight for the batch to be dropped where it lies, in a block of its
    // own: no form holds so long a value.
    db.append(b"z-005000-big", &[b'v'; 1 << 20]);
    db.commit().unwrap();
    let count = |db: &Db| {
        let mut n = 0;
        db.scan(b"", usize::MAX, |_, _| n += 1).unwrap();
        n
    };
    // The forms of the scans, filed by the passes of the commits after them.
    for i in 0..4 {
        assert_eq!(count(&db), 20_001 + i);
        db.append(b"z-001000", b"new");
        db.commit().unwrap();
        db.settle().unwrap();
    }
    let (there, at) = std::sync::mpsc::channel();
    let (go, wait) = std::sync::mpsc::channel();
    *LONE.lock().unwrap() = Some((there, wait));
    for i in 0..HOLLOW_FREE {
        db.append(format!("lone-{i:05}").as_bytes(), b"new");
    }
    let made = db.seal_waits().tables_remade;
    db.fail_next_wal_sync();
    // The sync fails once the thread has read the batch's chain.
    super::dirty::set_look(super::dirty::At::BeforeSync, move || {
        at.recv_timeout(std::time::Duration::from_secs(60))
            .expect("premise: the thread files the batch");
    });
    assert!(db.commit().is_err(), "premise");
    assert_eq!(
        db.seal_waits().tables_remade,
        made,
        "premise: where it lies"
    );
    drop(go);
    assert_eq!(count(&db), 20_005);
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Where a thread that made a copy of a block from its form stops before it
/// holds the copy to a build from the sources (`Reader::complete_forms`),
/// where the block begins at a key that begins `held-`.
static COPIED: std::sync::Mutex<Option<Stop>> = std::sync::Mutex::new(None);

pub(super) fn form_copied(first: Option<&[u8]>) {
    if first.is_some_and(|k| k.starts_with(b"held-")) {
        let stop = COPIED.lock().unwrap().take();
        if let Some((there, go)) = stop {
            there.send(()).unwrap();
            // An end of its own, should the test wait for this thread first.
            let _ = go.recv_timeout(std::time::Duration::from_secs(30));
        }
    }
}

/// The upkeep's thread copies a form that holds a batch, and the batch is
/// dropped by its commit's failed sync before the thread's checked build
/// reads the sources to compare: the two differ, nothing is wrong, and no
/// read answers the batch -- of a handle at the last commit, at a snapshot
/// from before the batch or from after its drop, or under `Dirty`, while the
/// thread stands there and once it has published the form; nor of a scan that
/// stood across it, nor the writer's own.
#[test]
fn a_form_that_holds_a_dropped_batch_is_read_by_none() {
    let dir = crate::scratch::path("table-ends-copied");
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        direct_ingest: false,
        sync: SyncPolicy::Always,
        upkeep: Upkeep::Background(1),
        // No commit waits for the pass this holds.
        upkeep_pace_syncs_bp: 0,
        partition_bytes: Some(256 << 10),
        seal_max_pct: 0,
        ..Options::default()
    };
    let mut db = Db::create(&dir, opts).unwrap();
    for i in 0..20_000 {
        db.append(format!("held-{i:06}").as_bytes(), b"old");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    assert!(db.levels().0 > 0, "premise: a partition for the forms");
    type Rows = Vec<(Vec<u8>, usize)>;
    let rows = |r: &Reader| {
        let mut out: Rows = Vec::new();
        r.scan(b"held-004990", 200, |k, v| out.push((k.to_vec(), v.len())))
            .unwrap();
        out
    };
    // Weight for the batch to be dropped where it lies, in a block of its
    // own: no form holds so long a value.
    db.append(b"held-015000-big", &[b'v'; 1 << 20]);
    // Three keys of one block, a form too light to be copied.
    for i in 5000..5003 {
        db.append(format!("held-{i:06}").as_bytes(), b"three");
    }
    db.commit().unwrap();
    let (latest, dirty, standing) = (
        db.reader().unwrap(),
        db.reader().unwrap(),
        db.reader().unwrap(),
    );
    // Two snapshots a moment, each for its first read alone: a handle that
    // has read holds forms of its own and asks for none published.
    let snapshots = || [db.reader().unwrap(), db.reader().unwrap()];
    let (before, after) = (snapshots(), snapshots());
    dirty.set_isolation(Isolation::Dirty);
    let want = rows(&db);
    // Not the one under `Dirty`, which reads first once the batch is dropped:
    // where one has read what is staged, a scan that stands is taken for
    // another, and the table is made again (`Readers::reads_staged`).
    for r in [&latest, &standing] {
        assert_eq!(rows(r), want);
    }
    let all = |when: &str, nth: usize| {
        for (r, who) in [
            (&latest, "latest"),
            (&before[nth], "a snapshot before the batch"),
            (&after[nth], "a snapshot after the drop"),
            (&dirty, "dirty"),
        ] {
            assert_eq!(rows(r), want, "{who}, {when}");
        }
    };
    let forms_at = |db: &Db| {
        let _op = db.op();
        db.state().forms_at.load(AtomicOrdering::Acquire)
    };
    // The forms at the last commit, which a scan that begins there walks.
    db.settle().unwrap();
    let position = {
        let _op = db.op();
        db.mem().committed_log()
    };
    if forms_at(&db) != position {
        assert_eq!(rows(&latest), want);
        {
            let _op = db.op();
            db.publish_for_handle();
        }
    }
    assert_eq!(forms_at(&db), position, "premise: the forms at the commit");
    // Of the state whose forms the batch's are published among.
    for r in &before {
        r.set_isolation(Isolation::Snapshot);
    }
    let within = |db: &mut Db| {
        let (there, at) = std::sync::mpsc::channel();
        let (go, wait) = std::sync::mpsc::channel();
        *COPIED.lock().unwrap() = Some((there, wait));
        // Two more keys of the block and new ones between them: enough to be
        // copied, and some that no source holds once the batch is gone.
        for k in [
            "held-005003",
            "held-005004",
            "held-005001-n",
            "held-005002-n",
        ] {
            db.append(k.as_bytes(), b"batch");
        }
        let named = {
            let _op = db.op();
            db.mem().log_len()
        };
        let made = db.seal_waits().tables_remade;
        db.fail_next_wal_sync();
        super::dirty::set_look(super::dirty::At::BeforeSync, move || {
            at.recv_timeout(std::time::Duration::from_secs(60))
                .expect("premise: the thread copies the form");
        });
        assert!(db.commit().is_err(), "premise");
        assert_eq!(
            db.seal_waits().tables_remade,
            made,
            "premise: where it lies"
        );
        for r in &after {
            r.set_isolation(Isolation::Snapshot);
        }
        all("beside the form", 0);
        drop(go);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        // The copy itself: the thread publishes the position before it fills,
        // and withdraws the form it copies.
        while dirty.published_kind(b"held-005001") != Some("copy") {
            assert!(
                std::time::Instant::now() < deadline,
                "premise: the pass publishes the copy"
            );
            std::thread::yield_now();
        }
        assert_eq!(forms_at(db), named, "premise: at the batch's position");
        all("past its publish", 1);
    };
    // A scan of the last commit that stands across all of it, from blocks
    // before the batch's.
    let mut stood: Rows = Vec::new();
    let mut first = true;
    let tries = db.canonical_tries();
    standing
        .scan(b"held-004700", 490, |k, v| {
            if std::mem::take(&mut first) {
                let now = db.canonical_tries();
                assert_eq!(
                    (now.0 - tries.0, now.1 - tries.1),
                    (1, 1),
                    "premise: a scan by the published forms"
                );
                within(&mut db);
            }
            if k >= &b"held-004990"[..] {
                stood.push((k.to_vec(), v.len()));
            }
        })
        .unwrap();
    assert_eq!(stood, want, "a scan that stood");
    assert_eq!(rows(&db), want, "the writer");
    all("past the writer's look", 1);
    // No commit follows a sync that failed, so no later one publishes them.
    db.append(b"held-019999", b"later");
    assert!(db.commit().is_err(), "a commit after a sync that failed");
    assert_eq!(rows(&db), want, "the writer, past the refusal");
    all("past the refusal", 1);
    drop((latest, before, after, dirty, standing));
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The writer's own forms take a batch by a scan of its own while it is
/// staged, and the batch is rolled back: the next commit's settle, whose
/// batch is of other blocks alone, puts the block right for good. A handle
/// that took the forms before the batch and stood still until that commit
/// reads what was committed, by the forms published at it, and so do the
/// writer and a snapshot.
#[test]
fn a_form_that_held_a_batch_rolled_back_is_put_right_by_a_commit_elsewhere() {
    let dir = crate::scratch::path("table-ends-rolled");
    let _ = std::fs::remove_dir_all(&dir);
    let opts = Options {
        direct_ingest: false,
        upkeep: Upkeep::Background(1),
        partition_bytes: Some(256 << 10),
        seal_max_pct: 0,
        ..Options::default()
    };
    let mut db = Db::create(&dir, opts).unwrap();
    for i in 0..20_000 {
        db.append(format!("roll-{i:06}").as_bytes(), b"old");
    }
    db.commit().unwrap();
    db.flush().unwrap();
    db.settle().unwrap();
    assert!(db.levels().0 > 0, "premise: a partition for the forms");
    type Rows = Vec<(Vec<u8>, usize)>;
    let rows = |r: &Reader| {
        let mut out: Rows = Vec::new();
        r.scan(b"roll-004990", 200, |k, v| out.push((k.to_vec(), v.len())))
            .unwrap();
        out
    };
    db.append(b"roll-015000-big", &[b'v'; 1 << 20]);
    for i in 5000..5003 {
        db.append(format!("roll-{i:06}").as_bytes(), b"three");
    }
    db.commit().unwrap();
    let (still, snap) = (db.reader().unwrap(), db.reader().unwrap());
    let want = rows(&db);
    assert_eq!((rows(&still), rows(&snap)), (want.clone(), want.clone()));
    for i in 5003..5030 {
        db.append(format!("roll-{i:06}").as_bytes(), b"batch");
    }
    db.append(b"roll-005001-n", b"batch");
    assert_ne!(
        rows(&db),
        want,
        "premise: the writer's forms hold the batch"
    );
    let made = db.seal_waits().tables_remade;
    db.rollback().unwrap();
    assert_eq!(
        db.seal_waits().tables_remade,
        made,
        "premise: where it lies"
    );
    for round in 0..3 {
        db.append(format!("roll-01{round}000").as_bytes(), b"later");
        db.commit().unwrap();
        db.settle().unwrap();
        {
            let _op = db.op();
            db.publish_for_handle();
        }
        let (at, position) = {
            let _op = db.op();
            (
                db.state().forms_at.load(AtomicOrdering::Acquire),
                db.mem().committed_log(),
            )
        };
        assert_eq!(at, position, "premise: the forms at the commit");
        snap.set_isolation(Isolation::Snapshot);
        assert_eq!(rows(&still), want, "a handle that stood, round {round}");
        assert_eq!(rows(&snap), want, "a snapshot, round {round}");
        assert_eq!(rows(&db), want, "the writer, round {round}");
    }
    drop((still, snap));
    drop(db);
    std::fs::remove_dir_all(&dir).unwrap();
}
