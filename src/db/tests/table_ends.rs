use super::*;

thread_local! {
    /// The blocks an arena this thread makes may hold, for a test that
    /// reaches the end of one: sixteen gigabytes of values otherwise.
    static ARENA_TOP: std::cell::Cell<usize> = const { std::cell::Cell::new(ARENA_BLOCKS) };
}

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
    // Two blocks: eight megabytes of a table's arena, two of a run's.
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
    let keys = 100;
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
